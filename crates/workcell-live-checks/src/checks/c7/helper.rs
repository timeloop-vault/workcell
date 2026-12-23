//! What check 7 does under another uid than root, as a hidden subcommand of this program: serve's
//! files are read as uid 1002, the harness's fd tables as uid 1000.

use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::{Command, Stdio};

use workcell_engine::EventKind;

use crate::api::read_events;
use crate::identity::Identity;
#[cfg(unix)]
use crate::procs::{ProcessId, Procs};

/// The hidden subcommand.
pub(crate) const NAME: &str = "c7-helper";

/// Prints the API token file. The only reader of the output is the parent's pipe.
pub(crate) const TOKEN: &str = "token";
/// Lists a tree, one line per entry: see [`list`].
pub(super) const LIST: &str = "list";
/// Copies a file and makes the copy readable.
pub(super) const COPY: &str = "copy";
/// Removes a file; one that is not there is fine.
pub(super) const REMOVE: &str = "remove";
/// Lists the fd table of a pid: see [`fds`].
pub(super) const FDS: &str = "fds";

/// Sends `STOP` or `CONT` to processes, each given as `pid:start`: see [`signal`].
pub(super) const SIGNAL: &str = "signal";

/// Says whether the event log holds an end of a run: `yes` or `no`.
pub(super) const ENDED: &str = "ended";

/// Runs `op` of this program as `identity` and returns what it printed.
pub(crate) fn call(identity: Identity, op: &str, args: &[&str]) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    let mut command_line: Vec<OsString> = vec![exe.into(), NAME.into(), op.into()];
    command_line.extend(args.iter().map(OsString::from));
    let full = identity.argv(command_line);
    let out = Command::new(&full[0])
        .args(&full[1..])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot start the {op} helper: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "the {op} helper failed ({}): {}",
            out.status,
            why.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A name the harness chose cannot add a line or a field.
fn plain(path: &Path) -> String {
    path.to_string_lossy().replace(['\t', '\r', '\n'], "?")
}

#[cfg(unix)]
// The signature is shared with the other platforms, where it fails.
#[allow(clippy::unnecessary_wraps)]
fn owner(meta: &std::fs::Metadata) -> io::Result<(u32, u32, u32)> {
    use std::os::unix::fs::MetadataExt as _;
    Ok((meta.uid(), meta.gid(), meta.mode() & 0o7777))
}

#[cfg(not(unix))]
fn owner(_: &std::fs::Metadata) -> io::Result<(u32, u32, u32)> {
    Err(ErrorKind::Unsupported.into())
}

/// `E uid gid mode type path` for an entry, `D path` for what may not be read and `U path` for
/// what cannot be read otherwise, tab separated. What vanished meanwhile is left out.
fn list(path: &Path, out: &mut Vec<String>) {
    let failed = |out: &mut Vec<String>, error: &io::Error| match error.kind() {
        ErrorKind::NotFound => {}
        ErrorKind::PermissionDenied => out.push(format!("D\t{}", plain(path))),
        _ => out.push(format!("U\t{}", plain(path))),
    };
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) => return failed(out, &error),
    };
    let (uid, gid, mode) = match owner(&meta) {
        Ok(owner) => owner,
        Err(error) => return failed(out, &error),
    };
    let kind = if meta.is_dir() { "d" } else { "f" };
    out.push(format!(
        "E\t{uid}\t{gid}\t{mode:o}\t{kind}\t{}",
        plain(path)
    ));
    if !meta.is_dir() {
        return;
    }
    let entries = std::fs::read_dir(path).and_then(Iterator::collect::<io::Result<Vec<_>>>);
    match entries {
        Ok(entries) => entries.iter().for_each(|e| list(&e.path(), out)),
        Err(error) => failed(out, &error),
    }
}

/// `F fd target` for an fd, `U fd` for one whose target may not be read. An fd closed meanwhile is
/// left out.
fn fds(table: &Path) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(table)? {
        let entry = entry?;
        let fd = entry.file_name().to_string_lossy().into_owned();
        match std::fs::read_link(entry.path()) {
            Ok(target) => out.push(format!("F\t{fd}\t{}", plain(&target))),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => out.push(format!("U\t{fd}")),
        }
    }
    Ok(out)
}

/// Signals each process that is still the one named. All are tried; one that is gone is fine.
#[cfg(unix)]
fn signal(word: &str, ids: &[&str]) -> io::Result<()> {
    use rustix::process::{Pid, Signal, kill_process};
    let signal = match word {
        "STOP" => Signal::STOP,
        "CONT" => Signal::CONT,
        _ => return Err(ErrorKind::InvalidInput.into()),
    };
    let one = |id: &str| -> io::Result<()> {
        let invalid = || io::Error::from(ErrorKind::InvalidInput);
        let (pid, start) = id.split_once(':').ok_or_else(invalid)?;
        let process = ProcessId {
            pid: pid.parse().map_err(|_| invalid())?,
            start: start.parse().map_err(|_| invalid())?,
        };
        if !Procs::default()
            .is_alive(process)
            .map_err(io::Error::other)?
        {
            return Ok(());
        }
        let pid = i32::try_from(process.pid).ok().and_then(Pid::from_raw);
        match kill_process(pid.ok_or_else(invalid)?, signal) {
            Err(rustix::io::Errno::SRCH) => Ok(()),
            sent => Ok(sent?),
        }
    };
    let mut result = Ok(());
    for id in ids {
        result = result.and(one(id));
    }
    result
}

#[cfg(not(unix))]
fn signal(_: &str, _: &[&str]) -> io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

fn run(args: &[String]) -> io::Result<String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [TOKEN, file] => std::fs::read_to_string(file),
        [SIGNAL, word, ids @ ..] => signal(word, ids).map(|()| String::new()),
        [LIST, dir] => {
            let mut out = Vec::new();
            list(Path::new(dir), &mut out);
            Ok(out.join("\n"))
        }
        [COPY, from, to] => {
            std::fs::write(to, std::fs::read(from)?)?;
            // The umask must not keep the copy from the harness uid.
            #[cfg(unix)]
            std::fs::set_permissions(
                to,
                <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o644),
            )?;
            Ok(String::new())
        }
        [ENDED, database, run_id] => {
            let events = read_events(Path::new(database), run_id).map_err(io::Error::other)?;
            let ended = events
                .iter()
                .any(|e| matches!(e.kind, EventKind::RunCompleted | EventKind::RunFailed));
            // A log without the run says nothing about its end.
            if events.is_empty() {
                return Err(io::Error::other("the event log holds nothing of the run"));
            }
            Ok(if ended { "yes" } else { "no" }.to_owned())
        }
        [REMOVE, file] => match std::fs::remove_file(file) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(String::new()),
        },
        [FDS, pid] => {
            let pid: u32 = pid.parse().map_err(|_| ErrorKind::InvalidInput)?;
            Ok(fds(Path::new(&format!("/proc/{pid}/fd")))?.join("\n"))
        }
        _ => Err(ErrorKind::InvalidInput.into()),
    }
}

/// The subcommand itself.
pub(crate) fn main(args: &[String]) -> u8 {
    match run(args) {
        Ok(out) => {
            print!("{out}");
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::wait::wait_until;

    struct Temp(std::path::PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("wce2e-c7-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn args(args: &[&str]) -> Vec<String> {
        args.iter().map(|&a| a.to_owned()).collect()
    }

    #[test]
    fn lists_a_tree_with_types_and_modes() {
        let temp = Temp::new("list");
        std::fs::create_dir(temp.0.join("d")).unwrap();
        std::fs::write(temp.0.join("d/a\nb"), "x").unwrap();
        let dir = temp.0.to_string_lossy().into_owned();
        let out = run(&args(&[LIST, &dir])).unwrap();
        let kinds: Vec<_> = out
            .lines()
            .map(|line| line.split('\t').collect::<Vec<_>>())
            .map(|f| (f[0], f[4], f[5].strip_prefix(&dir).unwrap().to_owned()))
            .collect();
        assert_eq!(
            kinds,
            [
                ("E", "d", String::new()),
                ("E", "d", "/d".into()),
                ("E", "f", "/d/a?b".into())
            ]
        );
        assert_eq!(run(&args(&[LIST, &format!("{dir}/none")])).unwrap(), "");
    }

    #[test]
    fn copies_readably_and_removes() {
        let temp = Temp::new("copy");
        let from = temp.0.join("from").to_string_lossy().into_owned();
        let to = temp.0.join("to").to_string_lossy().into_owned();
        assert!(run(&args(&[COPY, &from, &to])).is_err());
        std::fs::write(&from, "x").unwrap();
        run(&args(&[COPY, &from, &to])).unwrap();
        let mode = owner(&std::fs::metadata(&to).unwrap()).unwrap().2;
        assert_eq!(mode, 0o644);
        run(&args(&[REMOVE, &to])).unwrap();
        run(&args(&[REMOVE, &to])).unwrap();
    }

    #[test]
    fn signals_only_the_very_process() {
        // It ends when its stdin closes, also if this test dies.
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let procs = Procs::default();
        let start = procs.identify(pid).unwrap().unwrap().start;
        let state = || procs.stat(pid).unwrap().unwrap().state;
        let send = |word, start: u64| run(&args(&[SIGNAL, word, &format!("{pid}:{start}")]));
        // Another start time is another process: this one is not stopped.
        send("STOP", start + 1).unwrap();
        let other = state();
        send("STOP", start).unwrap();
        let stopped = wait_until(|| state() == 'T', || state() != 'Z');
        send("CONT", start).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert_ne!(other, 'T');
        assert!(stopped);
        for bad in [["KILL", "1:1"], ["STOP", "1"]] {
            assert!(run(&args(&[SIGNAL, bad[0], bad[1]])).is_err());
        }
    }

    #[test]
    fn the_fd_table_holds_what_is_open() {
        let temp = Temp::new("fds");
        let held = temp.0.join("held");
        let _file = std::fs::File::create(&held).unwrap();
        let out = run(&args(&[FDS, &std::process::id().to_string()])).unwrap();
        assert!(out.lines().any(|l| l.ends_with(&*held.to_string_lossy())));
        assert!(run(&args(&[FDS, "0"])).is_err());
    }
}
