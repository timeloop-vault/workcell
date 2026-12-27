//! Most cases run on a `/proc` of files, with a signaller that changes it. The real processes are
//! all of this uid, run in the test's temporary directory, and what is left there is killed.

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader};
use std::path::PathBuf;
use std::process::Child;

use workcell_testkit::TempDir;

use super::*;
use crate::api::RunState;

mod real;
mod runs;

/// A process that every fake `/proc` has at start 100.
fn id(pid: u32) -> ProcessId {
    ProcessId { pid, start: 100 }
}

/// A `/proc` of files. The directory is serve's state directory and holds the record too.
struct Fake(TempDir);

impl Fake {
    /// The run is pid 50, which leads its session.
    fn new(name: &str) -> Self {
        let fake = Self(TempDir::new(name));
        fake.add(50, 1, 50, 0, "sh");
        fake.record(id(50), Some("/r/one"));
        fake
    }

    /// `parent`, and `group` for both the process group and the session.
    fn add(&self, pid: u32, parent: u32, group: u32, uid: u32, comm: &str) {
        let dir = self.0.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let stat = format!(
            "{pid} ({comm}) S {parent} {group} {group}{} 100 0\n",
            " 0".repeat(15)
        );
        std::fs::write(dir.join("stat"), stat).unwrap();
        std::fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
        let caps = ["Inh", "Prm", "Eff", "Bnd", "Amb"].map(|c| format!("Cap{c}:\t0\n"));
        let status = format!(
            "Name:\t{comm}\nPPid:\t{parent}\nUid:\t{uid} {uid} {uid} {uid}\n\
             Gid:\t0 0 0 0\nGroups:\t\nNoNewPrivs:\t0\n{}",
            caps.concat()
        );
        std::fs::write(dir.join("status"), status).unwrap();
    }

    fn end(&self, pid: u32) {
        std::fs::remove_dir_all(self.0.join(pid.to_string())).unwrap();
    }

    fn there(&self, pid: u32) -> bool {
        self.0.join(pid.to_string()).exists()
    }

    fn record(&self, process: ProcessId, saved_as: Option<&str>) {
        let ProcessId { pid, start } = process;
        let saved = check_record::saved_field(saved_as);
        let text = format!("{pid} {start}\nclaude\nnoon\n{saved}\n");
        std::fs::write(self.0.join("record"), text).unwrap();
    }

    fn cleared(&self) -> bool {
        std::fs::read(self.0.join("record")).unwrap() == b""
    }

    fn stop_check(
        &self,
        saved_as: Option<&str>,
        signal: &mut Signaller<'_>,
    ) -> (Result<bool, String>, Vec<String>) {
        let unit = Unit {
            record: &self.0.join("record"),
            procs: Procs::new(self.0.path()),
            state: self.0.path(),
            own: 90,
            saved_as,
            harness: serve::HARNESS,
        };
        let mut lines = Vec::new();
        let done = stop_check(&unit, &mut NoServe, signal, &mut |line| lines.push(line));
        (done, lines)
    }

    /// Ends what is killed.
    fn kill(&self, process: ProcessId, signal: Signal) -> bool {
        if signal == Signal::KILL {
            self.end(process.pid);
        }
        true
    }
}

/// These records say that no check had started, so serve is not to be asked anything.
struct NoServe;

impl Serve for NoServe {
    fn restart(&mut self, _: &str, _: &mut dyn FnMut(String)) -> Result<(), String> {
        panic!("restarted");
    }

    fn runs(&mut self) -> Result<Option<Vec<(String, RunState)>>, String> {
        panic!("asked");
    }
}

fn none(_: ProcessId, _: u32, _: Signal) -> bool {
    panic!("signalled");
}

#[test]
fn members_are_ended_and_the_rest_left() {
    let fake = Fake::new("stop-check-fake");
    fake.add(51, 50, 50, 1000, "child");
    fake.add(52, 51, 52, 1000, "own session");
    fake.add(53, 1, 52, 1000, "orphan in it");
    fake.add(54, 1, 50, 1000, "orphan");
    fake.add(60, 50, 60, 1002, "workcell");
    fake.add(61, 60, 60, 1001, "agentgateway");
    fake.add(70, 1, 70, 1003, "forge");
    fake.add(90, 1, 90, 0, "stop-check");
    std::fs::write(fake.0.join("workcell.pid"), "60\n").unwrap();

    let (done, lines) = fake.stop_check(None, &mut |p, _, s| fake.kill(p, s));

    assert_eq!(done, Ok(true), "{lines:?}");
    assert!([50, 51, 52, 53, 54].iter().all(|pid| !fake.there(*pid)));
    assert!([60, 61, 70, 90].iter().all(|pid| fake.there(*pid)));
    assert!(fake.cleared());
    assert!(
        lines[1].ends_with("pid 50 and 4 other process(es)"),
        "{lines:?}"
    );
    let (done, lines) = fake.stop_check(None, &mut none);
    assert_eq!(done, Ok(true));
    assert_eq!(lines, ["stop-check: no check run is recorded"]);
}

#[test]
fn a_member_that_changed_uid_is_tried_again_and_one_not_reached_is_reported() {
    let fake = Fake::new("stop-check-unreached");
    fake.add(51, 50, 50, 0, "setpriv");
    fake.add(52, 50, 50, 1003, "kept");
    let mut tried = Vec::new();

    let (done, lines) = fake.stop_check(None, &mut |process, uid, signal| {
        tried.push((process.pid, uid));
        match (process.pid, uid) {
            // It drops its uid between the look and the signal.
            (51, 0) => fake.add(51, 50, 50, 1000, "child"),
            (52, _) => {}
            _ => return fake.kill(process, signal),
        }
        false
    });

    assert_eq!(done, Ok(false));
    let report = "stop-check: pid 52 (uid 1003) could not be signalled and still runs";
    assert_eq!(lines[1], report);
    assert!(!fake.there(50) && !fake.there(51) && !fake.cleared());
    assert!(tried.contains(&(51, 1000)));
    assert_eq!(tried.iter().filter(|t| t.0 == 52).count(), 1);
}

#[test]
fn an_error_touches_nothing_before_the_stop_and_resumes_the_run_after_it() {
    let fake = Fake::new("stop-check-error");
    let junk = || std::fs::write(fake.0.join("workcell.pid"), "junk").unwrap();
    junk();
    let (done, _) = fake.stop_check(None, &mut none);
    assert!(done.unwrap_err().contains("workcell.pid"));

    std::fs::remove_file(fake.0.join("workcell.pid")).unwrap();
    let mut sent = Vec::new();
    let (done, _) = fake.stop_check(None, &mut |_, _, signal| {
        sent.push(signal);
        junk();
        true
    });
    assert!(done.unwrap_err().ends_with("was sent SIGCONT"));
    assert_eq!(sent, [Signal::STOP, Signal::CONT]);
}

#[test]
fn with_saved_as_only_that_run_is_ended() {
    let fake = Fake::new("stop-check-saved");
    fake.record(id(50), Some("/r/one\n"));
    for other in ["/r/one", "/r/one\\n"] {
        let (done, lines) = fake.stop_check(Some(other), &mut none);
        assert_eq!(done, Ok(true));
        assert_eq!(
            lines,
            ["stop-check: another check run is going; it is left alone"]
        );
    }
    assert!(!fake.cleared());
    let (done, _) = fake.stop_check(Some("/r/one\n"), &mut |p, _, s| fake.kill(p, s));
    assert_eq!(done, Ok(true));
    assert!(!fake.there(50));
}

#[test]
fn a_reused_pid_and_survivors_are_signalled_by_nothing() {
    let fake = Fake::new("stop-check-gone");
    let earlier = ProcessId { pid: 50, start: 99 };
    fake.record(earlier, Some("/r/one"));
    let (done, lines) = fake.stop_check(None, &mut none);
    assert_eq!(done, Ok(true));
    assert!(lines[0].ends_with("is gone"), "{lines:?}");
    assert!(fake.cleared());

    fake.record(earlier, Some("/r/one"));
    fake.end(50);
    fake.add(51, 1, 50, 1000, "left");
    for asked in [None, Some("/r/one")] {
        let (done, lines) = fake.stop_check(asked, &mut none);
        assert_eq!(done, Ok(false));
        assert!(lines[1].contains("`down` and then `up`"), "{lines:?}");
    }
    let (done, lines) = fake.stop_check(Some("/r/two"), &mut none);
    assert_eq!(done, Ok(true));
    assert!(lines[0].ends_with("it is left alone"), "{lines:?}");
    let procs = Procs::new(fake.0.path());
    let refusal = check_record::claim(&fake.0.join("record"), &procs, "claude", "", None);
    assert!(matches!(
        refusal,
        Err(check_record::Refusal::Survivors { session: 50, pids }) if pids == [51]
    ));
}

#[test]
fn a_held_lock_without_a_record_is_not_taken_for_no_run() {
    let fake = Fake::new("stop-check-unwritten");
    std::fs::write(fake.0.join("record"), "").unwrap();
    let file = check_record::open(&fake.0.join("record"), false)
        .unwrap()
        .unwrap();
    let held = check_record::lock(&file).unwrap().unwrap();
    let (done, _) = fake.stop_check(None, &mut none);
    assert!(done.unwrap_err().contains("has not written its record"));
    drop(held);
    assert_eq!(fake.stop_check(None, &mut none).0, Ok(true));
}

#[test]
fn a_signal_reaches_only_the_very_process() {
    let mut child = Command::new("sleep").arg("infinity").spawn().unwrap();
    let procs = Procs::default();
    let process = procs.identify(child.id()).unwrap().unwrap();
    let reused = ProcessId {
        start: process.start + 1,
        ..process
    };
    assert!(!signal_process(&procs, reused, Signal::KILL));
    assert!(procs.is_alive(process).unwrap());
    assert!(signal_process(&procs, process, Signal::KILL));
    child.wait().unwrap();
}

/// The run: a child in a session of its own with a child of its own, an orphaned grandchild, a
/// stopped child, and a serve with a child, as a restart by a check leaves one. Each says its pid
/// once it is set up. A stand-in closes its stdout once all it owes is said and started, so the
/// stream ends when one that still owes a line dies.
const RUN: &str = r"
setsid sh -c 'sleep infinity >/dev/null & echo deep $!; exec >/dev/null; wait' & echo own_session $!
sh -c 'sleep infinity >/dev/null & echo orphan $!'
sleep infinity >/dev/null & kill -STOP $!; echo stopped $!
setsid sh -c 'printf workcell > /proc/$$/comm; echo $$ > workcell.pid; sleep infinity >/dev/null &
    echo gateway $!; echo serve $$; exec >/dev/null; wait' &
exec >/dev/null
wait
";

struct Scratch {
    dir: PathBuf,
    children: Vec<Child>,
    _temp: TempDir,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let temp = TempDir::new(name);
        Self {
            dir: temp.path().canonicalize().unwrap(),
            children: Vec::new(),
            _temp: temp,
        }
    }

    /// Starts `script` in a session of its own and reads `lines` of `name pid`.
    fn session(&mut self, script: &str, lines: usize) -> (ProcessId, BTreeMap<String, ProcessId>) {
        self.start(&["sh", "-c", script], lines)
    }

    fn start(&mut self, argv: &[&str], lines: usize) -> (ProcessId, BTreeMap<String, ProcessId>) {
        let mut child = Command::new("setsid")
            .args(argv)
            .current_dir(&self.dir)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let identify = |pid| Procs::default().identify(pid).unwrap().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap()).lines();
        let pids = (0..lines)
            .map(|_| {
                let line = reader
                    .next()
                    .expect("a stand-in ended before its line")
                    .unwrap();
                let (name, pid) = line.split_once(' ').unwrap();
                (name.to_owned(), identify(pid.parse().unwrap()))
            })
            .collect();
        let leader = identify(child.id());
        self.children.push(child);
        (leader, pids)
    }

    /// A process in a session of its own, once it is there.
    fn idle(&mut self) -> ProcessId {
        self.session("echo up $$; exec sleep infinity >/dev/null", 1)
            .0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let procs = Procs::default();
        // Until none is found: one that is being killed may have started another.
        loop {
            let mut found = false;
            for pid in procs.pids().unwrap_or_default() {
                let cwd = std::fs::read_link(format!("/proc/{pid}/cwd"));
                if cwd.is_ok_and(|cwd| cwd == self.dir)
                    && let Ok(Some(process)) = procs.identify(pid)
                {
                    found = true;
                    signal_process(&procs, process, Signal::KILL);
                }
            }
            if !found {
                break;
            }
            thread::sleep(POLL);
        }
        for child in &mut self.children {
            let _ = child.wait();
        }
    }
}

#[test]
#[ignore = "needs setsid on PATH; run with `just outside-tests`"]
fn the_run_and_its_members_are_ended_and_nothing_else() {
    let mut scratch = Scratch::new("stop-check");
    // It stands for `stop-check` itself, and `unrelated` for any other process.
    let own = scratch.idle();
    let unrelated = scratch.idle();
    let (run, pids) = scratch.session(RUN, 6);
    let record = scratch.dir.join("record");
    let text = format!("{} {}\nclaude\nnoon\n\n", run.pid, run.start);
    std::fs::write(&record, text).unwrap();
    let unit = Unit {
        record: &record,
        procs: Procs::default(),
        state: &scratch.dir,
        own: own.pid,
        saved_as: None,
        harness: serve::HARNESS,
    };
    let mut lines = Vec::new();

    let done = stop_check(
        &unit,
        &mut NoServe,
        &mut |process, _, signal| signal_process(&Procs::default(), process, signal),
        &mut |line| lines.push(line),
    );

    assert_eq!(done, Ok(true), "{lines:?}");
    let alive = |process| Procs::default().is_alive(process).unwrap();
    for name in ["own_session", "deep", "orphan", "stopped"] {
        assert!(!alive(pids[name]), "{name}: {lines:?}");
    }
    assert!(!alive(run));
    for process in [pids["serve"], pids["gateway"], own, unrelated] {
        assert!(alive(process), "{lines:?}");
    }
    assert_eq!(std::fs::read(record).unwrap(), b"");
}
