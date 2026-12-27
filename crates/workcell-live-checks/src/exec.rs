//! Child processes on Linux.

use std::ffi::OsString;
use std::io::{self, ErrorKind, Read, Write as _};
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{Pid, Signal, getuid, kill_process_group};

use crate::checks;
use crate::guard::{Step, next_step};
use crate::identity::Identity;
use crate::procs::Procs;
use crate::run::Children;
use crate::setup::{drop_to, forge};
use crate::verdict::ChildExit;

/// The hidden subcommand that signals a process group.
pub(crate) use crate::setup::sys::KILL_GROUP;

/// How often the output and the child are looked at. It is not a limit on anything.
const POLL: Duration = Duration::from_millis(20);
/// The longest line a check may print. Far above any real one; it only bounds memory.
const MAX_LINE: usize = 1024 * 1024;
/// The most one check may print, for the same reason.
const MAX_OUTPUT: usize = 16 * 1024 * 1024;

pub(crate) struct Processes {
    exe: PathBuf,
}

impl Processes {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self {
            exe: std::env::current_exe()?,
        })
    }

    /// Runs this program with `args` as `identity` in its own process group under the hang
    /// guard, and hands over its output lines.
    pub(crate) fn guarded(
        &self,
        identity: Identity,
        args: &[String],
        stdin: &str,
        line: &mut dyn FnMut(&[u8]),
    ) -> io::Result<ChildExit> {
        let mut command_line: Vec<OsString> = vec![self.exe.clone().into()];
        command_line.extend(args.iter().map(OsString::from));
        let full = identity.argv(command_line);
        let mut command = Command::new(&full[0]);
        command.args(&full[1..]);
        supervise(
            command,
            stdin,
            Errors::Merged,
            line,
            hang_guard(),
            |child| self.kill(child),
        )
    }

    /// Kills the child's process group and says whether it is confirmed dead. Root has no
    /// `CAP_KILL` in the unit, so the group is signalled once as each uid a member can have.
    fn kill(&self, child: &mut Child) -> bool {
        confirm_dead(child, |group| {
            let mut reached = signal_own(group);
            let number = group.as_raw_nonzero().to_string();
            let command = || {
                [
                    self.exe.clone().into_os_string(),
                    KILL_GROUP.into(),
                    number.clone().into(),
                ]
            };
            let as_identity = |identity: Identity| identity.argv(command());
            for (argv, uid) in [
                (as_identity(Identity::Harness), 1000),
                (as_identity(Identity::Gateway), 1001),
                (as_identity(Identity::Serve), 1002),
                // `start` runs git and openssl as the forge uid.
                (drop_to(forge::UID, forge::UID, command()), forge::UID),
            ] {
                let signalled = Command::new(&argv[0])
                    .args(&argv[1..])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if signalled {
                    reached.push(uid);
                }
            }
            reached
        })
    }
}

/// Signals a group as this process. The uid it ran as, if a member was reached.
fn signal_own(group: Pid) -> Vec<u32> {
    let reached = kill_process_group(group, Signal::KILL).is_ok();
    reached.then(|| getuid().as_raw()).into_iter().collect()
}

/// Signals the child's group with `signal`, which returns the uids it reached a member as, until
/// no member runs any more. `false` when a member runs as a uid no signal reached, or `/proc`
/// cannot say. There is no deadline: a process that was sent SIGKILL ends.
fn confirm_dead(child: &mut Child, mut signal: impl FnMut(Pid) -> Vec<u32>) -> bool {
    let group = Pid::from_child(child);
    let procs = Procs::default();
    loop {
        let reached = signal(group);
        match running_uids(&procs, group) {
            Some(uids) if uids.is_empty() => return child.wait().is_ok(),
            Some(uids) if uids.iter().all(|uid| reached.contains(uid)) => thread::sleep(POLL),
            _ => {
                // Reaps the child if it did end. Waiting for one that did not would be the hang.
                let _ = child.try_wait();
                return false;
            }
        }
    }
}

/// The real uid of each member of `group` that still runs, or `None` when that cannot be told.
fn running_uids(procs: &Procs, group: Pid) -> Option<Vec<u32>> {
    let mut uids = Vec::new();
    for pid in procs.pids().ok()? {
        // A zombie no longer runs, and whoever adopted it may never reap it.
        let member = procs
            .stat(pid)
            .ok()?
            .is_some_and(|stat| stat.pgrp == group.as_raw_nonzero().get() && stat.is_running());
        if member && let Some(status) = procs.status(pid).ok()? {
            uids.push(status.uid[0]);
        }
    }
    Some(uids)
}

/// The step decision of a real run: [`next_step`] on the time since now.
fn hang_guard() -> impl FnMut(bool) -> Step {
    let started = Instant::now();
    move |exited| next_step(exited, started.elapsed())
}

/// Where the child's stderr goes.
#[derive(Clone, Copy)]
enum Errors {
    /// Into the output lines, with stdout.
    Merged,
    /// To the stderr of this process.
    Inherited,
}

/// Runs `command` in its own process group, writes `stdin` to it and hands over its output lines
/// until it ends. `step` decides when to give up, and `kill` kills the group and says whether it
/// is confirmed dead; it is called whenever this stops watching a child that was not seen to end.
///
/// An error means that nothing was started.
fn supervise(
    mut command: Command,
    stdin: &str,
    errors: Errors,
    line: &mut dyn FnMut(&[u8]),
    mut step: impl FnMut(bool) -> Step,
    kill: impl FnOnce(&mut Child) -> bool,
) -> io::Result<ChildExit> {
    let (mut reader, writer) = io::pipe()?;
    command
        .stdin(Stdio::piped())
        // Its own process group, so that the hang guard reaches what it started.
        .process_group(0);
    if let Errors::Merged = errors {
        command.stderr(writer.try_clone()?);
    }
    let mut child = command.stdout(writer).spawn()?;
    // The parent's copies of the writer are in the command.
    drop(command);
    if let Some(mut pipe) = child.stdin.take() {
        // A child that does not read its secrets is judged by what it prints.
        let _ = pipe.write_all(stdin.as_bytes());
    }

    let mut lines = Lines::default();
    let watched = watch(&mut child, &mut reader, &mut lines, line, &mut step);
    let (mut exit, dead) = match watched {
        // It ended by itself, and printed no more than it may.
        Ok(Some(exit)) if !lines.over => (exit, true),
        Ok(ended) => {
            let why = if ended.is_some() || lines.over {
                ChildExit::OutputCap
            } else {
                ChildExit::HangGuard
            };
            (why, kill(&mut child))
        }
        Err(error) => {
            line(format!("the check process could not be watched: {error}").as_bytes());
            (ChildExit::Signal, kill(&mut child))
        }
    };
    if matches!(exit, ChildExit::HangGuard) {
        // What it wrote before it was killed. A failed read loses only that.
        let _ = lines.drain(&mut reader, line);
        if lines.over {
            exit = ChildExit::OutputCap;
        }
    }
    lines.end(matches!(exit, ChildExit::Code(_)), line);
    if !dead {
        let group = Pid::from_child(&child).as_raw_nonzero();
        line(format!("process group {group} could not be confirmed dead").as_bytes());
        exit = ChildExit::NotKilled;
    }
    Ok(exit)
}

/// Reads the output until the child ends (its exit), or until `step` or the output cap says to
/// kill it (`None`).
fn watch(
    child: &mut Child,
    reader: &mut io::PipeReader,
    lines: &mut Lines,
    line: &mut dyn FnMut(&[u8]),
    step: &mut impl FnMut(bool) -> Step,
) -> io::Result<Option<ChildExit>> {
    let flags = fcntl_getfl(&*reader)?;
    fcntl_setfl(&*reader, flags | OFlags::NONBLOCK)?;
    loop {
        // Looked at before the read: what an ended child wrote is then all in the pipe.
        let status = child.try_wait()?;
        let step = step(status.is_some());
        let got = lines.read(reader, line)?;
        if lines.over {
            return Ok(None);
        }
        match step {
            Step::Finish => {
                lines.drain(reader, line)?;
                let code = status.and_then(|s| s.code());
                return Ok(Some(code.map_or(ChildExit::Signal, ChildExit::Code)));
            }
            Step::Kill => return Ok(None),
            Step::Wait if !got => thread::sleep(POLL),
            Step::Wait => {}
        }
    }
}

/// What `bwrap --version` prints, or nothing when it cannot be run, fails or is stopped.
pub(crate) fn bwrap_version() -> String {
    let mut command = Command::new("bwrap");
    command.arg("--version");
    version_output(command, hang_guard())
}

/// The stdout of `command` if it ran to a successful end, else nothing.
fn version_output(command: Command, step: impl FnMut(bool) -> Step) -> String {
    let mut output = Vec::new();
    let exit = supervise(
        command,
        "",
        Errors::Inherited,
        &mut |line| {
            output.extend_from_slice(line);
            output.push(b'\n');
        },
        step,
        |child| confirm_dead(child, signal_own),
    );
    match exit {
        Ok(ChildExit::Code(0)) => String::from_utf8_lossy(&output).into_owned(),
        _ => String::new(),
    }
}

/// Sends SIGKILL to a process group, as the uid of this process.
pub(crate) fn kill_group(group: i32) -> bool {
    Pid::from_raw(group)
        .filter(|_| group > 1)
        .is_some_and(|group| kill_process_group(group, Signal::KILL).is_ok())
}

/// Output split into lines as it arrives, up to [`MAX_LINE`] and [`MAX_OUTPUT`]. A line that is
/// not whole is never handed over: a secret cut in half would pass the redaction.
#[derive(Default)]
struct Lines {
    partial: Vec<u8>,
    total: usize,
    /// A cap was reached; nothing more is read.
    over: bool,
    /// No writer of the pipe is left.
    eof: bool,
}

impl Lines {
    /// One read without blocking; `false` when there is nothing now.
    fn read(&mut self, from: &mut impl Read, line: &mut dyn FnMut(&[u8])) -> io::Result<bool> {
        if self.over {
            return Ok(false);
        }
        let mut buffer = [0; 8192];
        let n = match from.read(&mut buffer) {
            Ok(0) => {
                self.eof = true;
                0
            }
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => 0,
            Err(e) => return Err(e),
        };
        for byte in &buffer[..n] {
            self.total += 1;
            if self.total > MAX_OUTPUT {
                self.stop(
                    &format!("(output withheld from here: more than {MAX_OUTPUT} bytes)"),
                    line,
                );
                break;
            }
            if *byte == b'\n' {
                line(&self.partial);
                self.partial.clear();
            } else if self.partial.len() == MAX_LINE {
                self.stop(
                    &format!("(output withheld from here: a line of more than {MAX_LINE} bytes)"),
                    line,
                );
                break;
            } else {
                self.partial.push(*byte);
            }
        }
        Ok(n > 0)
    }

    /// Reads all that is there now, up to the cap.
    fn drain(&mut self, from: &mut impl Read, line: &mut dyn FnMut(&[u8])) -> io::Result<()> {
        while self.read(from, line)? {}
        Ok(())
    }

    fn stop(&mut self, note: &str, line: &mut dyn FnMut(&[u8])) {
        self.over = true;
        self.partial.clear();
        line(note.as_bytes());
    }

    /// Hands over a last line without a line break, if it is whole: the writer ended by itself
    /// (`ended`) and no other writer is left.
    fn end(&mut self, ended: bool, line: &mut dyn FnMut(&[u8])) {
        if !self.partial.is_empty() {
            if ended && self.eof {
                line(&self.partial);
            } else {
                line(b"(an unfinished line of output is withheld)");
            }
            self.partial.clear();
        }
    }
}

impl Children for Processes {
    fn remove_old_hello(&mut self) -> ChildExit {
        // It belongs to the harness uid and /work is sticky, so only that uid can remove it.
        let argv = Identity::Harness.argv(["rm", "-f", "/work/hello.txt"]);
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        supervise(
            command,
            "",
            Errors::Merged,
            &mut |_| {},
            hang_guard(),
            |child| self.kill(child),
        )
        .unwrap_or(ChildExit::Signal)
    }

    fn clear_leftovers(&mut self, line: &mut dyn FnMut(&[u8])) -> ChildExit {
        let args = [checks::CLEAR_LEFTOVERS.to_owned()];
        self.guarded(Identity::Root, &args, "", line)
            .unwrap_or(ChildExit::Signal)
    }

    fn check(
        &mut self,
        identity: Identity,
        args: &[String],
        stdin: &str,
        line: &mut dyn FnMut(&[u8]),
    ) -> ChildExit {
        let mut check = vec!["check".to_owned()];
        check.extend_from_slice(args);
        self.guarded(identity, &check, stdin, line)
            .unwrap_or_else(|e| {
                line(format!("the check process could not be run: {e}").as_bytes());
                ChildExit::Signal
            })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rustix::process::kill_process;
    use workcell_testkit::TempDir;

    use super::*;
    use crate::gate::check_bwrap;

    fn kill_as_self(child: &mut Child) -> bool {
        confirm_dead(child, signal_own)
    }

    fn run(
        command: Command,
        stdin: &str,
        step: impl FnMut(bool) -> Step,
        kill: impl FnOnce(&mut Child) -> bool,
    ) -> (ChildExit, Vec<String>) {
        let mut lines = Vec::new();
        let exit = supervise(
            command,
            stdin,
            Errors::Merged,
            &mut |line| lines.push(String::from_utf8_lossy(line).into_owned()),
            step,
            kill,
        )
        .unwrap();
        (exit, lines)
    }

    /// A directory of one test, and the working directory of all it starts. Dropping it, also in a
    /// failing test, kills whatever still runs there.
    struct Scratch {
        dir: PathBuf,
        // Removes the directory when dropped, which is after `drop` has killed what runs there.
        _temp: TempDir,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            let temp = TempDir::new(name);
            Self {
                // As `/proc` names it.
                dir: temp.path().canonicalize().unwrap(),
                _temp: temp,
            }
        }

        fn command(&self, program: &str, args: &[&str]) -> Command {
            let mut command = Command::new(program);
            command.args(args).current_dir(&self.dir);
            command
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            for pid in Procs::default().pids().unwrap_or_default() {
                let cwd = std::fs::read_link(format!("/proc/{pid}/cwd"));
                if cwd.is_ok_and(|cwd| cwd == self.dir)
                    && let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw)
                {
                    let _ = kill_process(pid, Signal::KILL);
                }
            }
        }
    }

    /// Never gives up, however long the child takes.
    fn patient(exited: bool) -> Step {
        if exited { Step::Finish } else { Step::Wait }
    }

    fn supervised(
        scratch: &Scratch,
        program: &str,
        args: &[&str],
        stdin: &str,
    ) -> (ChildExit, Vec<String>) {
        run(scratch.command(program, args), stdin, patient, kill_as_self)
    }

    /// A step that fires the guard once the child made `marker`.
    fn kill_once(marker: &Path) -> impl FnMut(bool) -> Step {
        move |exited| {
            // A child that failed before it made the marker is not waited for.
            if exited {
                return Step::Finish;
            }
            if marker.exists() {
                Step::Kill
            } else {
                Step::Wait
            }
        }
    }

    #[test]
    fn output_and_exit_code_come_back() {
        let scratch = Scratch::new("output");
        let (exit, lines) = supervised(&scratch, "cat", &[], "one\ntwo\n");
        assert_eq!(exit, ChildExit::Code(0));
        assert_eq!(lines, ["one", "two"]);
        assert_eq!(supervised(&scratch, "false", &[], "").0, ChildExit::Code(1));
    }

    #[test]
    fn stderr_is_output_too() {
        let scratch = Scratch::new("stderr");
        let (exit, lines) = supervised(&scratch, "cat", &["/nonexistent/file"], "");
        assert_eq!(exit, ChildExit::Code(1));
        assert_eq!(lines.len(), 1);
    }

    #[test]
    fn the_guard_kills_the_group_and_drains_the_pipe() {
        let scratch = Scratch::new("kill");
        let marker = scratch.dir.join("marker");
        // More than one read, less than the pipe holds, and a line cut off by the kill.
        let script = "i=0; while [ $i -lt 40 ]; do printf '%0500d\\n' $i; i=$((i+1)); done; \
                      printf half; sleep infinity & : > \"$1\"; wait";
        let (exit, lines) = run(
            scratch.command("sh", &["-c", script, "sh", marker.to_str().unwrap()]),
            "",
            kill_once(&marker),
            kill_as_self,
        );
        assert_eq!(exit, ChildExit::HangGuard);
        assert_eq!(lines.len(), 41);
        assert_eq!(lines[40], "(an unfinished line of output is withheld)");
    }

    #[test]
    fn a_group_that_is_not_confirmed_dead_is_reported() {
        let scratch = Scratch::new("unconfirmed");
        let (exit, lines) = run(
            scratch.command("sleep", &["infinity"]),
            "",
            |_| Step::Kill,
            |child| {
                // No signal reaches anybody, so the running member is not accounted for.
                let confirmed = confirm_dead(child, |_| Vec::new());
                assert!(kill_as_self(child));
                confirmed
            },
        );
        assert_eq!(exit, ChildExit::NotKilled);
        assert!(
            lines[0].ends_with("could not be confirmed dead"),
            "{lines:?}"
        );
    }

    #[test]
    fn too_much_output_kills_the_check() {
        let long = "y".repeat(1000);
        let scratch = Scratch::new("cap");
        let (exit, lines) = supervised(&scratch, "yes", &[&long], "");
        assert_eq!(exit, ChildExit::OutputCap);
        let (note, whole) = lines.split_last().unwrap();
        assert!(note.starts_with("(output withheld"), "{note}");
        assert!(whole.iter().all(|line| *line == long));

        let (exit, lines) = supervised(&scratch, "cat", &["/dev/zero"], "");
        assert_eq!(exit, ChildExit::OutputCap);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("a line of more than"), "{}", lines[0]);
    }

    #[test]
    fn a_last_line_is_handed_over_only_when_it_is_whole() {
        let last = |ended: bool, closed: bool| {
            let mut lines = Lines::default();
            let mut got = Vec::new();
            let mut line = |l: &[u8]| got.push(String::from_utf8_lossy(l).into_owned());
            let mut from: &[u8] = b"tail";
            assert!(lines.read(&mut from, &mut line).unwrap());
            if closed {
                assert!(!lines.read(&mut from, &mut line).unwrap());
            }
            lines.end(ended, &mut line);
            got.join("")
        };
        assert_eq!(last(true, true), "tail");
        for (ended, closed) in [(false, true), (true, false)] {
            assert!(last(ended, closed).contains("withheld"));
        }
    }

    #[test]
    fn a_stopped_version_call_is_refused() {
        let script = "echo bubblewrap 0.12.0; exec sleep infinity";
        let scratch = Scratch::new("version");
        let output = version_output(scratch.command("sh", &["-c", script]), |_| Step::Kill);
        assert_eq!(output, "");
        assert!(check_bwrap(&output, "bubblewrap 0.12.0\n", "i").is_err());
        let output = version_output(scratch.command("echo", &["bubblewrap 0.12.0"]), patient);
        assert_eq!(output, "bubblewrap 0.12.0\n");
    }
}
