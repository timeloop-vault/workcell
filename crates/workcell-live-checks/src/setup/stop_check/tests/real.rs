//! The workflow runs on real processes; only serve's HTTP API is made up, and serve is a shell named
//! `workcell`. All run as one uid, so the uid rule is left to the fake `/proc` tests in `runs.rs`.

use std::cell::RefCell;
use std::path::Path;

use super::super::serve::Harness;
use super::*;
use crate::check_record::Before;

/// The serve stand-in. It starts a second step only once the first one ended.
const SERVE: &str = r"
echo $$ > workcell.pid
setsid sh step.sh /s/runs/NEW/ & first=$!
setsid sh -c 'echo stopped $$; exec >/dev/null; kill -STOP $$' /s/runs/NEW/stopped &
sh -c 'echo helper $$; exec >/dev/null; sleep infinity; :' /s/runs/NEW/helper &
setsid sh -c 'echo mine $$; exec >/dev/null; sleep infinity; :' /s/runs/MINE/step &
echo serve $$
exec >/dev/null
wait $first
setsid sh -c 'echo > second.up; sleep infinity; :' /s/runs/NEW/second &
echo $! > second.pid
sleep infinity & wait
";
const STEP: &str = "setsid sh child.sh & echo step $$; exec >/dev/null; wait";
const CHILD: &str = "setsid sh -c 'echo grand $$; exec sleep infinity >/dev/null' & \
                     echo child $$; exec >/dev/null; wait";

/// A run id that no other test, and no other copy of this test, has.
fn id_of(tag: &str) -> String {
    format!("{tag}-{}", std::process::id())
}

/// This uid, and this test as what stands for a shell outside the unit.
fn harness(reaper: u32) -> Harness {
    Harness {
        uid: rustix::process::getuid().as_raw(),
        reaper,
        outside: std::process::id(),
    }
}

impl Scratch {
    /// The stand-in that `script` is, run by a shell whose command name is `workcell`.
    fn serve(&mut self, script: &str, lines: usize) -> BTreeMap<String, ProcessId> {
        let link = self.dir.join("workcell");
        if !link.exists() {
            std::os::unix::fs::symlink("/bin/sh", link).unwrap();
        }
        std::fs::write(self.dir.join("serve.sh"), script).unwrap();
        self.start(&["./workcell", "serve.sh"], lines).1
    }

    /// A process of run `id` whose parent is gone.
    fn orphan(&mut self, id: &str) -> ProcessId {
        let script = format!(
            "setsid sh -c 'echo orphan $$; exec >/dev/null; sleep infinity; :' /s/runs/{id}/orphan & exit"
        );
        let orphan = self.session(&script, 1).1["orphan"];
        self.children.last_mut().unwrap().wait().unwrap();
        orphan
    }
}

/// `stop-check` for a run that is gone, before which the runs `before` were going.
fn check(
    dir: &Path,
    before: &[String],
    harness: Harness,
    serve: &mut dyn Serve,
    signalled: &RefCell<Vec<u32>>,
) {
    let record = dir.join("record");
    // No process has this pid: it is above what the kernel gives out.
    let word = Before::Runs(before.to_vec()).word();
    std::fs::write(&record, format!("4194305 1\nclaude\nnoon\n\n{word}\n")).unwrap();
    let unit = Unit {
        record: &record,
        procs: Procs::default(),
        state: dir,
        own: std::process::id(),
        saved_as: None,
        harness,
    };
    let mut lines = Vec::new();
    let done = stop_check(
        &unit,
        serve,
        &mut |process, _, signal| {
            signalled.borrow_mut().push(process.pid);
            signal_process(&Procs::default(), process, signal)
        },
        &mut |line| lines.push(line),
    );
    assert_eq!(done, Ok(true), "{lines:?}");
    assert_eq!(std::fs::read(record).unwrap(), b"");
}

fn alive(process: ProcessId) -> bool {
    Procs::default().is_alive(process).unwrap()
}

/// The pid in a file that the stand-in writes, once the line is complete.
fn written(path: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(path).ok()?;
    text.strip_suffix('\n')?.parse().ok()
}

/// serve's answers, from what the real processes do.
struct Live<'a> {
    dir: &'a Path,
    pids: &'a BTreeMap<String, ProcessId>,
    signalled: &'a RefCell<Vec<u32>>,
    asked: bool,
}

impl Serve for Live<'_> {
    fn restart(&mut self, _: &str, _: &mut dyn FnMut(String)) -> Result<(), String> {
        panic!("restarted");
    }

    fn runs(&mut self) -> Result<Option<Vec<(String, RunState)>>, String> {
        if !alive(self.pids["serve"]) {
            return Ok(None);
        }
        // Else the run would go on for ever and the test would hang.
        if self.asked && !self.signalled.borrow().contains(&self.pids["step"].pid) {
            return Err("the first step was not signalled".to_owned());
        }
        self.asked = true;
        let second = written(&self.dir.join("second.pid"));
        // Its end counts too: killed, or dead by itself, it may never write the file.
        let over = second.is_some_and(|pid| {
            let stat = Procs::default().stat(pid).unwrap();
            self.dir.join("second.up").exists() || !stat.is_some_and(|s| s.is_running())
        });
        let state = |going| {
            if going {
                RunState::Running
            } else {
                RunState::Failed
            }
        };
        Ok(Some(vec![
            (id_of("mine"), state(alive(self.pids["mine"]))),
            (id_of("new"), state(!over)),
        ]))
    }
}

#[test]
#[ignore = "needs setsid on PATH; run with `just outside-tests`"]
fn what_serve_runs_for_the_run_is_ended_and_nothing_else() {
    let mut scratch = Scratch::new("stop-check-serve");
    let (new, mine) = (id_of("new"), id_of("mine"));
    std::fs::write(scratch.dir.join("step.sh"), STEP).unwrap();
    std::fs::write(scratch.dir.join("child.sh"), CHILD).unwrap();
    let pids = scratch.serve(&SERVE.replace("NEW", &new).replace("MINE", &mine), 7);
    // It names the run, and its parent is this test, which stands for a shell outside the unit.
    let script =
        format!("echo up $$; exec sh -c 'sleep infinity; :' /s/runs/{new}/by-hand >/dev/null");
    let unrelated = scratch.session(&script, 1).0;
    let procs = Procs::default();
    let stopped = pids["stopped"];
    wait_until(
        || procs.stat(stopped.pid).unwrap().unwrap().state == 'T',
        || alive(stopped),
    );
    let signalled = RefCell::default();
    let mut serve = Live {
        dir: &scratch.dir,
        pids: &pids,
        signalled: &signalled,
        asked: false,
    };

    check(&scratch.dir, &[mine], harness(1), &mut serve, &signalled);

    for name in ["step", "child", "grand", "stopped"] {
        assert!(!alive(pids[name]), "{name}");
    }
    let second = written(&scratch.dir.join("second.pid")).unwrap();
    assert!(
        signalled.borrow().contains(&second),
        "the second step ended without being signalled"
    );
    let second = procs.identify(second).unwrap();
    assert!(!second.is_some_and(alive), "second");
    for name in ["serve", "mine", "helper"] {
        assert!(alive(pids[name]), "{name}");
    }
    assert!(alive(unrelated));
}

/// serve is down until it is started again, and then lists the cut-off run as failed.
struct Down<'a> {
    scratch: &'a mut Scratch,
    started: Option<ProcessId>,
}

impl Serve for Down<'_> {
    fn restart(&mut self, _: &str, _: &mut dyn FnMut(String)) -> Result<(), String> {
        let script =
            "echo $$ > workcell.pid; echo serve $$; exec >/dev/null; sleep infinity & wait";
        self.started = Some(self.scratch.serve(script, 1)["serve"]);
        Ok(())
    }

    fn runs(&mut self) -> Result<Option<Vec<(String, RunState)>>, String> {
        Ok(Some(vec![(id_of("cut"), RunState::Failed)]))
    }
}

#[test]
#[ignore = "needs setsid on PATH; run with `just outside-tests`"]
fn a_serve_that_is_down_is_started_and_an_orphan_of_the_run_is_ended() {
    let mut scratch = Scratch::new("stop-check-down");
    let orphan = scratch.orphan(&id_of("cut"));
    // Process 1, or a subreaper above this test.
    let reaper = Procs::default().stat(orphan.pid).unwrap().unwrap().ppid;
    let dir = scratch.dir.clone();
    let mut serve = Down {
        scratch: &mut scratch,
        started: None,
    };
    let harness = harness(reaper);

    check(&dir, &[], harness, &mut serve, &RefCell::default());

    let started = serve.started.expect("serve was not started");
    assert!(!alive(orphan));
    assert!(alive(started));
    assert_eq!(Procs::default().serve(&dir).unwrap(), Some(started));
}
