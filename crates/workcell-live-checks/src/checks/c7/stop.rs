//! Item G: serve is stopped while the harness of a run works, and nothing of the run outlives it.
//!
//! What is judged comes from the processes seen just before the stop, each by pid and start time:
//! the processes of the run, and every process of the harness uid that was not there before the
//! run. This program's own stop and start end serve and start it again, and both must
//! succeed. The run's session directory is not judged by whether it is left: the product keeps the
//! directory of an unfinished run for a retry. What is left must be removable by the two uids the
//! engine cleans up with.
//!
//! There is no time limit. A run that ends before the stop is not observed, and a process that
//! never ends is for the hang guard, after the evidence line that names it.

use std::collections::BTreeSet;
use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use super::fixed::{self, DATABASE, RUNS, STATE};
use super::helper;
use super::tree::{HARNESS_UID, Proc, Snapshot};
use super::watch::{self, Directory};
use crate::api::{Api, ApiError, RunState};
use crate::checks::CheckContext;
use crate::http::HttpError;
use crate::identity::Identity;
use crate::items::{ItemState, Items};
use crate::procs::{ProcError, ProcessId, Procs};
use crate::settings::Mode;
use crate::setup::{start, stop};
use crate::wait::wait_until;

const WORK: &str = "/work";
const SERVE_UID: u32 = 1002;

type Judged = (ItemState, String);

fn failed(detail: impl Into<String>) -> Judged {
    (ItemState::Failed, detail.into())
}

fn unseen(detail: impl Into<String>) -> Judged {
    (ItemState::NotObserved, detail.into())
}

/// A process as it was seen before the stop.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Member {
    id: ProcessId,
    name: String,
    uid: [u32; 4],
}

impl Member {
    fn of(process: &Proc) -> Self {
        Self {
            id: process.id,
            name: process.status.name.clone(),
            uid: process.status.uid,
        }
    }
}

fn named<'a>(members: impl IntoIterator<Item = &'a Member>) -> String {
    let names: Vec<String> = members
        .into_iter()
        .map(|m| format!("pid {} {}", m.id.pid, m.name))
        .collect();
    names.join(", ")
}

/// The processes of the harness uid, by pid and start time.
fn harness_processes(snapshot: &Snapshot) -> BTreeSet<(u32, u64)> {
    let harness = snapshot
        .procs
        .iter()
        .filter(|p| p.status.uid[0] == HARNESS_UID);
    harness.map(|p| (p.id.pid, p.id.start)).collect()
}

/// A process of the harness uid that runs and was not there before the run.
fn is_new(process: &Proc, baseline: &BTreeSet<(u32, u64)>) -> bool {
    process.status.uid[0] == HARNESS_UID
        && process.is_running()
        && !baseline.contains(&(process.id.pid, process.id.start))
}

/// The harness processes of the run.
fn harnesses(snapshot: &Snapshot, run_id: &str, own: u32, mode: Mode) -> usize {
    let tree = snapshot.run_tree(run_id, own, &BTreeSet::new());
    let harness = tree
        .iter()
        .filter(|p| p.is_harness(mode) && p.status.uid[0] == HARNESS_UID);
    harness.count()
}

/// What must be gone after the stop.
fn watched(
    snapshot: &Snapshot,
    run_id: &str,
    own: u32,
    serve: ProcessId,
    baseline: &BTreeSet<(u32, u64)>,
) -> Vec<Member> {
    let mut tree = snapshot.run_tree(run_id, own, &BTreeSet::new());
    // serve's own helpers name the run's directory too.
    tree.retain(|p| !(p.status.ppid == serve.pid && p.status.uid[0] == SERVE_UID));
    let mine = snapshot.descendants(own);
    for process in &snapshot.procs {
        let known = tree.iter().any(|p| p.id == process.id);
        if !known && !mine.contains(&process.id.pid) && is_new(process, baseline) {
            tree.push(process);
        }
    }
    tree.into_iter().map(Member::of).collect()
}

/// What of `members` still runs, and every process of the harness uid that is new since the run
/// and was not among them.
fn left(members: &[Member], snapshot: &Snapshot, baseline: &BTreeSet<(u32, u64)>) -> Vec<Member> {
    let running = snapshot.procs.iter().filter(|p| p.is_running());
    running
        .filter(|p| members.iter().any(|m| m.id == p.id) || is_new(p, baseline))
        .map(Member::of)
        .collect()
}

/// Why serve must not be stopped, if anything: without a running run that has a harness there is
/// nothing to outlive serve.
fn not_ready(
    state: &Result<RunState, String>,
    serve_runs: bool,
    harness: usize,
    unread: &[String],
    mode: Mode,
) -> Option<Judged> {
    let word = mode.word();
    if !serve_runs {
        return Some(failed("serve ended by itself before it was stopped"));
    }
    let state = match state {
        Ok(state) => *state,
        Err(why) => return Some(failed(why.clone())),
    };
    if state != RunState::Running || harness == 0 {
        return Some(unseen(format!(
            "just before the stop the run state was {state:?} and {harness} uid-1000 {word} \
             process(es) of the run existed, so there was nothing to outlive serve (serve was not \
             stopped)"
        )));
    }
    (!unread.is_empty()).then(|| {
        unseen(format!(
            "/proc could not be read fully just before the stop ({}), so what must end is not \
             known (serve was not stopped)",
            few(unread)
        ))
    })
}

fn few(list: &[String]) -> String {
    let few: Vec<&str> = list.iter().take(5).map(String::as_str).collect();
    few.join(", ")
}

/// A watched process with another id than the harness's.
fn wrong_ids(members: &[Member]) -> Option<Judged> {
    let wrong: Vec<&Member> = members
        .iter()
        .filter(|m| m.uid != [HARNESS_UID; 4])
        .collect();
    (!wrong.is_empty()).then(|| {
        failed(format!(
            "watched process(es) not of uid 1000: {}",
            named(wrong)
        ))
    })
}

/// How stopping or starting serve ended.
struct Ended {
    ok: bool,
    status: String,
}

/// Runs this program with `args`, and prints each line it says as evidence as it comes, so that
/// a wait that never ends is seen. The lines are redacted by `run`, whole.
fn bed_command(findings: &mut Findings<'_, '_>, exe: &Path, what: &str, args: &[String]) -> Ended {
    let mut ran = || -> std::io::Result<ExitStatus> {
        let (reader, writer) = std::io::pipe()?;
        let mut command = Command::new(exe);
        command
            .args(args)
            .current_dir(WORK)
            .stdin(Stdio::null())
            .stderr(writer.try_clone()?)
            .stdout(writer);
        let mut child = command.spawn()?;
        // The parent's copies of the writer are in the command.
        drop(command);
        // serve lets go of the pipe when it opens its log, so this ends with the command.
        for line in BufReader::new(reader).split(b'\n') {
            findings.say(&format!("G {what}: {}", String::from_utf8_lossy(&line?)));
        }
        child.wait()
    };
    match ran() {
        Ok(status) => Ended {
            ok: status.success(),
            status: format!("({status})"),
        },
        Err(error) => Ended {
            ok: false,
            status: format!("could not be run: {error}"),
        },
    }
}

/// What the stop and a look at serve and the gateway after it show.
fn judge_stop(
    stop_ok: bool,
    serve: &Result<bool, ProcError>,
    gateway: &Result<bool, ProcError>,
) -> Vec<Judged> {
    let mut findings = Vec::new();
    if !stop_ok {
        findings.push(failed("stopping serve failed"));
    }
    for (what, alive, lives) in [
        ("serve", serve, "serve still runs after the stop"),
        ("agentgateway", gateway, "agentgateway outlived serve"),
    ] {
        match alive {
            Ok(false) => {}
            Ok(true) => findings.push(failed(lives)),
            Err(error) => findings.push(unseen(format!(
                "it cannot be told whether {what} is gone: {error}"
            ))),
        }
    }
    findings
}

/// The event log says whether the run had ended when serve was stopped: an interrupted run has no
/// end in it.
fn judge_ended(answer: &Result<String, String>) -> Option<Judged> {
    match answer.as_deref() {
        Ok("no") => None,
        Ok(_) => Some(unseen(
            "the run had ended by the time serve was stopped, so there was nothing to outlive it",
        )),
        Err(why) => Some(unseen(format!(
            "it cannot be told whether the run was still running when serve stopped: {why}"
        ))),
    }
}

/// The session directory after the stop, and after it was removed by hand if it was left.
fn judge_leftover(found: &Directory, removed: Option<&Directory>) -> Option<Judged> {
    let unreadable =
        |why: &str| unseen(format!("the session directory cannot be looked at: {why}"));
    match (found, removed) {
        (Directory::Gone, _) | (Directory::Present, Some(Directory::Gone)) => None,
        (Directory::Unreadable(why), _)
        | (Directory::Present, Some(Directory::Unreadable(why))) => Some(unreadable(why)),
        (Directory::Present, _) => Some(failed(
            "the session directory left behind cannot be removed by uid 1002 and uid 1000",
        )),
    }
}

fn judge_restart(start: &Ended) -> Option<Judged> {
    (!start.ok).then(|| {
        failed(format!(
            "serve could not be started again: start --restart {}",
            start.status
        ))
    })
}

/// The findings of item G, each printed as soon as it is known.
struct Findings<'a, 'c> {
    context: &'a mut CheckContext<'c>,
    items: &'a mut Items,
    clean: bool,
}

impl Findings<'_, '_> {
    fn say(&mut self, text: &str) {
        self.context.evidence(text);
    }

    fn add(&mut self, findings: impl IntoIterator<Item = Judged>) {
        for (state, detail) in findings {
            self.clean = false;
            let line = self.items.record("G", state, &detail);
            self.context.evidence(&line);
        }
    }
}

/// What the look before the stop found.
struct Before {
    serve: ProcessId,
    gateway: ProcessId,
    run_id: String,
    baseline: BTreeSet<(u32, u64)>,
    members: Vec<Member>,
}

/// The state of the run, or why it cannot be had.
fn state_of(api: &Api, run_id: &str) -> Option<Result<RunState, String>> {
    match api.run(run_id) {
        Ok(run) => Some(Ok(run.state)),
        Err(ApiError::Http(HttpError::NoAnswer(_))) => None,
        Err(error) => Some(Err(watch::refused(&error, "GET /v1/runs/{id}", 200))),
    }
}

/// The state of the run first and the processes after it: what is watched is what was there when
/// the run was already known to be running.
fn state_then_processes(
    state: impl FnOnce() -> Result<RunState, String>,
    processes: impl FnOnce() -> Snapshot,
) -> (Result<RunState, String>, Snapshot) {
    let state = state();
    (state, processes())
}

/// Starts the run and waits for its harness. `Err` leaves serve as it is.
fn before(context: &mut CheckContext<'_>, procs: &Procs) -> Result<Before, Judged> {
    let mode = context.settings.mode;
    let workflow = context.settings.c7_g_workflow.clone();
    let found = |process: Result<Option<ProcessId>, ProcError>, what: &str| match process {
        Ok(Some(process)) => Ok(process),
        Ok(None) => Err(failed(format!("{what} is not running"))),
        Err(error) => Err(failed(format!("{what} cannot be told: {error}"))),
    };
    let serve = found(procs.serve(Path::new(STATE)), "serve")?;
    let gateway = found(procs.gateway(Path::new(STATE)), "agentgateway")?;
    let baseline = harness_processes(&Snapshot::take(procs));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let run_id = format!("c7-{stamp:x}-g");
    let api = watch::start(context, &workflow, &run_id).map_err(failed)?;
    context.evidence(&format!(
        "G waiting for a {} process of run {run_id}, or for the run to end",
        mode.word()
    ));
    let own = std::process::id();
    let serve_runs = || !matches!(procs.is_alive(serve), Ok(false));
    wait_until(
        || {
            harnesses(&Snapshot::take(procs), &run_id, own, mode) > 0
                || state_of(&api, &run_id).is_some_and(|s| s != Ok(RunState::Running))
        },
        serve_runs,
    );
    let (state, snapshot) = state_then_processes(
        || {
            let mut state = None;
            wait_until(
                || {
                    state = state_of(&api, &run_id);
                    state.is_some()
                },
                serve_runs,
            );
            state.unwrap_or_else(|| Err("serve gave no answer".into()))
        },
        || Snapshot::take(procs),
    );
    // Only living processes of the run count.
    let harness = harnesses(&snapshot, &run_id, own, mode);
    context.evidence(&format!(
        "G run state just before the stop: {state:?}; uid-1000 harness process(es) of the run: \
         {harness}"
    ));
    if let Some(why) = not_ready(&state, serve_runs(), harness, &snapshot.unread, mode) {
        return Err(why);
    }
    let members = watched(&snapshot, &run_id, own, serve, &baseline);
    context.evidence(&format!(
        "G processes to watch: {} ({})",
        members.len(),
        named(&members)
    ));
    Ok(Before {
        serve,
        gateway,
        run_id,
        baseline,
        members,
    })
}

/// Waits until nothing of the run is left, and returns what could not be read in the last look.
fn wait_for_the_end(findings: &mut Findings<'_, '_>, procs: &Procs, seen: &Before) -> Vec<String> {
    let mut unread = Vec::new();
    let mut announced = false;
    wait_until(
        || {
            let snapshot = Snapshot::take(procs);
            let left = left(&seen.members, &snapshot, &seen.baseline);
            if !left.is_empty() && !announced {
                announced = true;
                findings.say(&format!(
                    "G waiting for [{}] to end (what stays ends in the hang guard)",
                    named(&left)
                ));
            }
            unread = snapshot.unread;
            left.is_empty()
        },
        || true,
    );
    unread
}

/// Looks for the run's session directory and removes what is left, so that the bed is as before.
fn leftover(findings: &mut Findings<'_, '_>, exe: &Path, run_id: &str) {
    let run_dir = format!("{RUNS}/{run_id}");
    let found = Directory::look(Path::new(&run_dir));
    let removed = (found == Directory::Present).then(|| {
        fixed::remove_run(exe, run_id);
        Directory::look(Path::new(&run_dir))
    });
    findings.say(&format!(
        "G session directory of the stopped run: {}",
        match (&found, &removed) {
            (Directory::Gone, _) => "gone",
            (_, Some(Directory::Gone)) =>
                "left behind (the product keeps it for a retry); removed by hand",
            (Directory::Present, _) => "left behind and still there after the removal by hand",
            (Directory::Unreadable(_), _) => "cannot be looked at",
        }
    ));
    findings.add(judge_leftover(&found, removed.as_ref()));
}

/// Stops serve, judges what is left of the run and starts serve again.
fn forced_stop(findings: &mut Findings<'_, '_>, procs: &Procs, exe: &Path, seen: &Before) {
    let mode = findings.context.settings.mode;
    findings.add(wrong_ids(&seen.members));
    let began = Instant::now();
    let stop = bed_command(findings, exe, "stop", &[stop::INNER.to_owned()]);
    findings.say(&format!("G stop serve {}", stop.status));
    let serve = procs.is_alive(seen.serve);
    let gateway = procs.is_alive(seen.gateway);
    let serve_gone = matches!(serve, Ok(false));
    findings.add(judge_stop(stop.ok, &serve, &gateway));
    if serve_gone {
        let ended = helper::call(Identity::Serve, helper::ENDED, &[DATABASE, &seen.run_id]);
        findings.add(judge_ended(&ended));
        let unread = wait_for_the_end(findings, procs, seen);
        if unread.is_empty() {
            // For the record only: how long it took is never judged.
            findings.say(&format!(
                "G the last process of the run was gone {:.1} s after the stop began",
                began.elapsed().as_secs_f64()
            ));
        } else {
            findings.add([unseen(format!(
                "after the stop /proc could not be read fully ({}), so a surviving process cannot \
                 be ruled out",
                few(&unread)
            ))]);
        }
        leftover(findings, exe, &seen.run_id);
    }
    let restart = start::inner_args(mode, true);
    let start = bed_command(findings, exe, "start", &restart);
    findings.say(&format!("G start --restart {}", start.status));
    findings.add(judge_restart(&start));
}

/// Records item G, and that serve answers afterwards.
pub(super) fn record(context: &mut CheckContext<'_>, items: &mut Items, exe: &Path) {
    let procs = Procs::default();
    let mut findings = Findings {
        context,
        items,
        clean: true,
    };
    match before(findings.context, &procs) {
        Err(why) => findings.add([why]),
        Ok(seen) => {
            forced_stop(&mut findings, &procs, exe, &seen);
            if findings.clean {
                let names: BTreeSet<&str> = seen.members.iter().map(|m| m.name.as_str()).collect();
                let detail = format!(
                    "serve was stopped while the run was running with a uid-1000 harness; all {} \
                     watched process(es) ({}) are gone, no uid-1000 process that was not there \
                     before the run is left, agentgateway is gone and serve was started again",
                    seen.members.len(),
                    names.into_iter().collect::<Vec<_>>().join(", ")
                );
                let line = findings.items.record("G", ItemState::Ok, &detail);
                findings.say(&line);
            }
        }
    }
    let (answers, said) = fixed::serve_answers(exe);
    let (state, detail) = if answers {
        (
            ItemState::Ok,
            "serve answers again on 127.0.0.1:8080".into(),
        )
    } else {
        (
            ItemState::Failed,
            format!("serve does NOT answer after item G ({said})"),
        )
    };
    let line = items.record("serve after G", state, &detail);
    context.evidence(&line);
}

#[cfg(test)]
mod tests {
    use super::super::tree::recorded::{OWN, RUN, SERVE, bed, of_run, proc};
    use super::*;
    use ItemState::{Failed, NotObserved};

    fn pids(members: &[Member]) -> Vec<u32> {
        members.iter().map(|m| m.id.pid).collect()
    }

    fn states(findings: impl IntoIterator<Item = Judged>) -> Vec<ItemState> {
        findings.into_iter().map(|f| f.0).collect()
    }

    #[test]
    fn what_is_watched() {
        let mut snapshot = bed();
        // One that was there before, a stray one of the harness uid and a helper of serve.
        snapshot.procs.push(proc(40, 1, "sleep", 1000));
        snapshot.procs.push(proc(41, 1, "stray", 1000));
        snapshot.procs.push(of_run(proc(42, 10, "find", 1002)));
        let baseline = BTreeSet::from([(40, 400)]);
        let members = watched(&snapshot, RUN, OWN, SERVE, &baseline);
        assert_eq!(pids(&members), [20, 21, 22, 23, 41]);
        assert!(wrong_ids(&members).is_none());
        assert_eq!(harnesses(&snapshot, RUN, OWN, Mode::Claude), 1);
        assert_eq!(harnesses(&snapshot, RUN, OWN, Mode::Opencode), 0);
        let mut other = members;
        other[0].uid[1] = 0;
        assert_eq!(wrong_ids(&other).unwrap().0, Failed);
    }

    #[test]
    fn what_is_left() {
        let before = bed();
        let baseline = BTreeSet::new();
        let members = watched(&before, RUN, OWN, SERVE, &baseline);
        assert_eq!(pids(&left(&members, &before, &baseline)), [20, 21, 22, 23]);
        // Ended, a zombie, its pid taken by a process of another uid: all gone.
        let mut reused = proc(23, 1, "other", 1001);
        reused.id.start += 1;
        let mut zombie = proc(22, 1, "bwrap", 1000);
        zombie.state = 'Z';
        let mut after = Snapshot {
            procs: vec![reused, zombie],
            unread: Vec::new(),
        };
        assert_eq!(left(&members, &after, &baseline), []);
        // A child born after the look before the stop is found all the same.
        after.procs.push(proc(60, 1, "late", 1000));
        assert_eq!(pids(&left(&members, &after, &baseline)), [60]);
    }

    #[test]
    fn serve_is_stopped_only_under_a_running_harness() {
        let judged = |state: Result<RunState, String>, runs, harness, unread: &[String]| {
            not_ready(&state, runs, harness, unread, Mode::Claude).map(|j| j.0)
        };
        assert_eq!(judged(Ok(RunState::Running), true, 1, &[]), None);
        for ended in [RunState::Completed, RunState::Failed] {
            assert_eq!(judged(Ok(ended), true, 1, &[]), Some(NotObserved));
        }
        assert_eq!(
            judged(Ok(RunState::Running), true, 0, &[]),
            Some(NotObserved)
        );
        let unread = ["x".to_owned()];
        assert_eq!(
            judged(Ok(RunState::Running), true, 1, &unread),
            Some(NotObserved)
        );
        assert_eq!(judged(Err("HTTP 500".into()), true, 1, &[]), Some(Failed));
        assert_eq!(judged(Ok(RunState::Running), false, 1, &[]), Some(Failed));
    }

    #[test]
    fn the_processes_are_looked_at_after_the_state() {
        let asked = std::cell::Cell::new(false);
        let (state, snapshot) = state_then_processes(
            || {
                asked.set(true);
                Ok(RunState::Running)
            },
            || {
                assert!(asked.get());
                let mut snapshot = bed();
                // The harness ended while the state was asked for.
                snapshot.procs.retain(|p| p.id.pid != 23);
                snapshot
            },
        );
        let harness = harnesses(&snapshot, RUN, OWN, Mode::Claude);
        let why = not_ready(&state, true, harness, &[], Mode::Claude);
        assert_eq!(why.map(|j| j.0), Some(NotObserved));
    }

    #[test]
    fn the_stop() {
        let unreadable = || {
            Err(ProcError::Malformed {
                path: "stat".into(),
            })
        };
        assert_eq!(judge_stop(true, &Ok(false), &Ok(false)).len(), 0);
        assert_eq!(states(judge_stop(false, &Ok(false), &Ok(false))), [Failed]);
        assert_eq!(states(judge_stop(true, &Ok(true), &Ok(false))), [Failed]);
        let gateway = judge_stop(true, &Ok(false), &Ok(true));
        assert_eq!(gateway, [failed("agentgateway outlived serve")]);
        assert_eq!(
            states(judge_stop(true, &unreadable(), &unreadable())),
            [NotObserved, NotObserved]
        );
    }

    #[test]
    fn a_run_that_ended_first_is_not_observed() {
        assert_eq!(judge_ended(&Ok("no".into())), None);
        for answer in [Ok("yes".into()), Ok(String::new()), Err("no log".into())] {
            assert_eq!(judge_ended(&answer).unwrap().0, NotObserved);
        }
    }

    #[test]
    fn a_leftover_must_be_removable() {
        use Directory::{Gone, Present, Unreadable};
        let judged = |found, removed: Option<Directory>| {
            judge_leftover(&found, removed.as_ref()).map(|j| j.0)
        };
        assert_eq!(judged(Gone, None), None);
        assert_eq!(judged(Present, Some(Gone)), None);
        assert_eq!(judged(Present, Some(Present)), Some(Failed));
        let why = || Unreadable("denied".into());
        assert_eq!(judged(why(), None), Some(NotObserved));
        assert_eq!(judged(Present, Some(why())), Some(NotObserved));
    }

    #[test]
    fn serve_must_start_again() {
        let ended = |ok| Ended {
            ok,
            status: "(exit status: 1)".into(),
        };
        assert_eq!(judge_restart(&ended(true)), None);
        let (state, detail) = judge_restart(&ended(false)).unwrap();
        assert_eq!(state, Failed);
        assert!(detail.contains("serve could not be started again"));
    }
}
