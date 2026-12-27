//! What is ended of the workflow runs, on a `/proc` of files and answers of a made-up serve.

use std::collections::VecDeque;

use super::super::serve::{Found, HARNESS, of_runs};
use super::*;
use crate::check_record::Before;

type Listed = Vec<(&'static str, RunState)>;

const RUNNING: RunState = RunState::Running;
const FAILED: RunState = RunState::Failed;

/// Answers in the order given; the last one stays. `None` is no answer.
struct Answers<'a> {
    fake: &'a Fake,
    given: VecDeque<Option<Listed>>,
    /// What a new step looks like when the answer of that number is given.
    step: Option<(usize, u32)>,
    asked: usize,
    restarted: Vec<String>,
    restart_fails: bool,
}

impl<'a> Answers<'a> {
    fn new(fake: &'a Fake, answers: impl IntoIterator<Item = Option<Listed>>) -> Self {
        Self {
            fake,
            given: answers.into_iter().collect(),
            step: None,
            asked: 0,
            restarted: Vec::new(),
            restart_fails: false,
        }
    }
}

impl Serve for Answers<'_> {
    fn restart(&mut self, mode: &str, _: &mut dyn FnMut(String)) -> Result<(), String> {
        self.restarted.push(mode.to_owned());
        if self.restart_fails {
            return Err("serve could not be started again".to_owned());
        }
        serve_up(self.fake);
        Ok(())
    }

    fn runs(&mut self) -> Result<Option<Vec<(String, RunState)>>, String> {
        if let Some((at, pid)) = self.step
            && at == self.asked
        {
            step(self.fake, pid, 60, "new");
        }
        self.asked += 1;
        let answer = if self.given.len() > 1 {
            self.given.pop_front().unwrap()
        } else {
            self.given[0].clone()
        };
        Ok(answer.map(|runs| {
            let owned = runs.into_iter().map(|(id, s)| (id.to_owned(), s));
            owned.collect()
        }))
    }
}

fn serve_up(fake: &Fake) {
    fake.add(60, 1, 60, 1002, "workcell");
    std::fs::write(fake.0.join("workcell.pid"), "60\n").unwrap();
}

/// A harness process whose command line names the session directory of run `id`.
fn step(fake: &Fake, pid: u32, parent: u32, id: &str) {
    fake.add(pid, parent, pid, 1000, "node");
    names(fake, pid, id);
}

/// Gives `pid` a command line that names the session directory of run `id`.
fn names(fake: &Fake, pid: u32, id: &str) {
    let settings = format!("/s/runs/{id}/_command/srt-settings.json");
    let cmdline = format!("srt\0--settings\0{settings}\0");
    std::fs::write(fake.0.join(format!("{pid}/cmdline")), cmdline).unwrap();
}

/// A record of a run that is gone.
fn cut_off(name: &str, before: &Before) -> Fake {
    let fake = Fake::new(name);
    fake.end(50);
    let text = format!("50 100\nclaude\nnoon\n\n{}\n", before.word());
    std::fs::write(fake.0.join("record"), text).unwrap();
    fake
}

fn runs(ids: &[&str]) -> Before {
    Before::Runs(ids.iter().map(|id| (*id).to_owned()).collect())
}

/// The outcome, the lines and the signalled pids.
fn stop(fake: &Fake, serve: &mut Answers<'_>) -> (Result<bool, String>, Vec<String>, Vec<u32>) {
    let unit = Unit {
        record: &fake.0.join("record"),
        procs: Procs::new(fake.0.path()),
        state: fake.0.path(),
        own: 90,
        saved_as: None,
        harness: HARNESS,
    };
    let (mut lines, mut killed) = (Vec::new(), Vec::new());
    let done = stop_check(
        &unit,
        serve,
        &mut |process, uid, signal| {
            assert_eq!((uid, signal), (1000, Signal::KILL));
            killed.push(process.pid);
            fake.kill(process, signal)
        },
        &mut |line| lines.push(line),
    );
    killed.sort_unstable();
    (done, lines, killed)
}

#[test]
fn a_run_and_what_is_below_it_end_and_nothing_else() {
    let fake = cut_off("runs-one", &runs(&[]));
    serve_up(&fake);
    step(&fake, 70, 60, "new");
    fake.add(71, 70, 71, 1000, "bwrap");
    fake.add(72, 71, 71, 1000, "sleep");
    fake.add(73, 1, 70, 1000, "orphan of the group");
    step(&fake, 74, 1, "new"); // an orphan of a serve that died
    // Each only one rule away from being taken: the uid rule, and that of serve's group.
    fake.add(61, 60, 61, 1001, "agentgateway");
    names(&fake, 61, "new");
    fake.add(62, 60, 60, 1000, "git guard");
    names(&fake, 62, "new");
    // By hand: the parent is outside the unit, or a shell of root.
    step(&fake, 80, 0, "new");
    fake.add(81, 1, 81, 0, "shell");
    step(&fake, 82, 81, "new");
    let mut serve = Answers::new(
        &fake,
        [
            None,
            Some(vec![("new", RUNNING)]),
            Some(vec![("new", FAILED)]),
        ],
    );

    let (done, lines, killed) = stop(&fake, &mut serve);

    assert_eq!(done, Ok(true), "{lines:?}");
    assert_eq!(killed, [70, 71, 72, 73, 74]);
    assert_eq!(
        lines.last().unwrap(),
        "stop-check: ended 5 process(es) that serve ran for the check run"
    );
    assert_eq!(serve.restarted, [""; 0]);
    assert!(fake.cleared());
}

#[test]
fn a_step_that_appears_later_is_ended_too() {
    let fake = cut_off("runs-second", &runs(&[]));
    serve_up(&fake);
    step(&fake, 70, 60, "new");
    let running = Some(vec![("new", RUNNING)]);
    let mut serve = Answers::new(
        &fake,
        [running.clone(), running, Some(vec![("new", FAILED)])],
    );
    serve.step = Some((1, 75));

    let (done, _, killed) = stop(&fake, &mut serve);

    assert_eq!((done, killed), (Ok(true), vec![70, 75]));
}

#[test]
fn a_run_that_was_going_before_is_left_alone() {
    let fake = cut_off("runs-before", &runs(&["mine"]));
    serve_up(&fake);
    step(&fake, 70, 60, "mine");
    step(&fake, 71, 60, "new");
    let mut serve = Answers::new(&fake, [Some(vec![("mine", RUNNING), ("new", FAILED)])]);

    let (done, _, killed) = stop(&fake, &mut serve);

    assert_eq!((done, killed), (Ok(true), vec![71]));
    assert!(fake.there(70));
}

#[test]
fn with_an_unknown_baseline_nothing_is_signalled_and_the_record_stays() {
    // serve is down, and is left so.
    let fake = cut_off("runs-unknown", &Before::Unknown);
    step(&fake, 70, 60, "new");
    let mut serve = Answers::new(&fake, [Some(vec![("new", RUNNING)])]);

    let (done, lines, killed) = stop(&fake, &mut serve);

    assert_eq!((done, killed), (Ok(false), Vec::new()));
    assert!(lines.last().unwrap().contains("is not known"), "{lines:?}");
    assert_eq!(serve.restarted, [""; 0]);
    assert!(!fake.cleared());
}

#[test]
fn a_serve_that_is_down_is_started_again_and_a_failure_keeps_the_record() {
    let fake = cut_off("runs-down", &runs(&[]));
    step(&fake, 70, 1, "new");
    let mut serve = Answers::new(&fake, [Some(vec![("new", FAILED)])]);
    serve.restart_fails = true;
    let (done, _, killed) = stop(&fake, &mut serve);
    assert_eq!(
        (done, killed),
        (
            Err("serve could not be started again: `down` and then `up` is the way out".to_owned()),
            Vec::new()
        )
    );
    assert!(!fake.cleared());
    let procs = Procs::new(fake.0.path());
    let claim = || check_record::claim(&fake.0.join("record"), &procs, "claude", "", None);
    let refusal = claim().unwrap_err();
    let message = refusal.message(crate::settings::Bed::Container, "unit");
    assert!(
        message.starts_with("an earlier check run was cut off (pid 50, started noon)"),
        "{message}"
    );
    assert!(message.ends_with("docker exec unit /stage/bin/workcell-live-checks stop-check"));

    serve.restart_fails = false;
    let (done, lines, killed) = stop(&fake, &mut serve);
    assert_eq!((done, killed), (Ok(true), vec![70]), "{lines:?}");
    assert_eq!(serve.restarted, ["claude", "claude"]);
    assert!(lines.contains(&"stop-check: serve is not running; starting it again".to_owned()));
    assert!(fake.cleared());
}

#[test]
fn a_run_that_is_ended_while_it_still_goes_is_swept_after() {
    let fake = Fake::new("runs-live");
    let text = format!("50 100\nclaude\nnoon\n\n{}\n", runs(&[]).word());
    std::fs::write(fake.0.join("record"), text).unwrap();
    serve_up(&fake);
    step(&fake, 70, 60, "new");
    let mut serve = Answers::new(&fake, [Some(vec![("new", FAILED)])]);
    let unit = Unit {
        record: &fake.0.join("record"),
        procs: Procs::new(fake.0.path()),
        state: fake.0.path(),
        own: 90,
        saved_as: None,
        harness: HARNESS,
    };

    let done = stop_check(
        &unit,
        &mut serve,
        &mut |p, _, s| fake.kill(p, s),
        &mut |_| {},
    );

    assert_eq!(done, Ok(true));
    assert!(!fake.there(50) && !fake.there(70) && fake.cleared());
}

#[test]
fn a_serve_that_is_a_zombie_is_started_again() {
    let fake = cut_off("runs-zombie", &runs(&[]));
    serve_up(&fake);
    let stat = format!("60 (workcell) Z 1 60 60{} 100 0\n", " 0".repeat(15));
    std::fs::write(fake.0.join("60/stat"), stat).unwrap();
    let mut serve = Answers::new(&fake, [Some(Vec::new())]);

    let (done, lines, _) = stop(&fake, &mut serve);

    assert_eq!((done, serve.restarted.len()), (Ok(true), 1), "{lines:?}");
}

#[test]
fn a_process_that_cannot_be_signalled_is_reported_and_the_record_stays() {
    let fake = cut_off("runs-unreached", &runs(&[]));
    serve_up(&fake);
    step(&fake, 70, 60, "new");
    let mut serve = Answers::new(&fake, [Some(vec![("new", RUNNING)])]);
    let unit = Unit {
        record: &fake.0.join("record"),
        procs: Procs::new(fake.0.path()),
        state: fake.0.path(),
        own: 90,
        saved_as: None,
        harness: HARNESS,
    };
    let mut lines = Vec::new();

    let done = stop_check(&unit, &mut serve, &mut |_, _, _| false, &mut |line| {
        lines.push(line);
    });

    assert_eq!(done, Ok(false), "{lines:?}");
    let report = "stop-check: pid 70 (uid 1000) could not be signalled and still runs";
    let hint = "stop-check: `down` and then `up` is the way out";
    assert_eq!(lines[lines.len() - 2..], [report, hint]);
    assert!(!fake.cleared());
}

#[test]
fn a_zombie_of_the_run_is_not_selected() {
    let fake = Fake::new("runs-zombie-step");
    step(&fake, 70, 1, "new");
    step(&fake, 71, 1, "new");
    let stat = format!("70 (node) Z 1 70 70{} 100 0\n", " 0".repeat(15));
    std::fs::write(fake.0.join("70/stat"), stat).unwrap();
    let procs = Procs::new(fake.0.path());
    let table = table(&procs).unwrap();
    let ids = ["new".to_owned()].into();

    let chosen = of_runs(&procs, &table, None, &ids, &mut Found::default(), HARNESS).unwrap();

    assert_eq!(chosen.iter().map(|e| e.pid).collect::<Vec<_>>(), [71]);
}
