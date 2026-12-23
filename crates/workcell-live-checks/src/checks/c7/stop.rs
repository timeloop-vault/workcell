//! Item G: serve is stopped while the harness of a run works, and nothing of the run outlives it.
//!
//! The harness is frozen first ([`super::freeze`]), so that it cannot end by itself: what ends it
//! after the stop is a kill. serve then resumes the run; item G waits for that run to be over, so
//! that it is not left to the next check. When serve is not stopped, the run it started is waited
//! for in the same way.
//!
//! What is judged comes from the processes seen just before the stop, each by pid and start time:
//! the processes of the run, and every process of the harness uid that was not there before the
//! run. This program's own stop and start end serve and start it again, and both must
//! succeed. The run's session directory is not judged by whether it is left: the product keeps the
//! directory of an unfinished run for a retry. What is left must be removable by the two uids the
//! engine cleans up with. It is removed by hand only when it is shown that no process of the run
//! is left; otherwise it stays, and whether it can be removed is not observed.
//!
//! There is no time limit. A run that ends before its harness is held frozen is not observed, and
//! a process that never ends is for the hang guard, after the evidence line that names it.

use std::collections::BTreeSet;
use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use super::fixed::{self, DATABASE, RUNS, STATE};
use super::freeze::{self, Held, NotHeld, Target};
use super::helper;
use super::tree::{HARNESS_UID, Proc, Snapshot, harness_processes, is_new};
use super::watch::{self, Directory};
use crate::api::{Api, ApiError, RunState, SERVE_PORT};
use crate::checks::{API_TOKEN_FILE, CheckContext};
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

/// Why serve is not stopped: the run is not held still.
fn not_held(why: NotHeld, serve_runs: bool, mode: Mode) -> Judged {
    let word = mode.word();
    if !serve_runs {
        return failed("serve ended by itself before it was stopped");
    }
    match why {
        NotHeld::ServeEnded => failed("serve ended by itself before it was stopped"),
        NotHeld::NoState(why) => failed(why),
        NotHeld::RunOver(state, last) => {
            let last = last.map_or_else(String::new, |last| format!(" (at the last look {last})"));
            unseen(format!(
                "the run state became {state:?} before a uid-1000 {word} process of it and the \
                 step's command were held frozen{last}, so there was nothing to outlive serve \
                 (serve was not stopped)"
            ))
        }
        NotHeld::Broken(why) => unseen(format!(
            "the harness could not be confirmed as frozen ({why}), so it might end by itself \
             (serve was not stopped)"
        )),
    }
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

/// What was done about a session directory that was left behind.
enum ByHand {
    /// Not removed: why it is not shown that no process of the run is left.
    Kept(String),
    /// Removed, and what the look after it found.
    Tried(Directory),
}

/// Calls `remove` for a directory that was found, unless `not_gone` says why it is not shown that
/// no process of the run is left (see [`crate::remove::remove_tree`]).
fn by_hand(
    found: &Directory,
    not_gone: impl FnOnce() -> Option<String>,
    remove: impl FnOnce() -> Directory,
) -> Option<ByHand> {
    (*found == Directory::Present).then(|| match not_gone() {
        Some(why) => ByHand::Kept(why),
        None => ByHand::Tried(remove()),
    })
}

/// Why serve may still start a process of a run: it runs, and the run's state cannot be had.
fn may_start_more(serve_runs: bool, state: Option<&Result<RunState, String>>) -> Option<String> {
    let terminal = matches!(state, Some(Ok(state)) if state.is_terminal());
    (serve_runs && !terminal)
        .then(|| "the run's state cannot be had, so serve may start another process of it".into())
}

/// The session directory after the stop, and what was done about it if it was left.
fn judge_leftover(found: &Directory, hand: Option<&ByHand>) -> Option<Judged> {
    let unreadable =
        |why: &str| unseen(format!("the session directory cannot be looked at: {why}"));
    match (found, hand) {
        (Directory::Gone, _) | (Directory::Present, Some(ByHand::Tried(Directory::Gone))) => None,
        (Directory::Unreadable(why), _)
        | (Directory::Present, Some(ByHand::Tried(Directory::Unreadable(why)))) => {
            Some(unreadable(why))
        }
        (Directory::Present, Some(ByHand::Kept(why))) => Some(unseen(format!(
            "the session directory was left behind and not removed by hand, since it is not \
             shown that no process of the run is left ({why}), so whether it can be removed is \
             not observed"
        ))),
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
    /// How many processes in the sandbox were frozen.
    stopped: usize,
}

/// The state of the run, or why it cannot be had.
fn state_of(api: &Api, run_id: &str) -> Option<Result<RunState, String>> {
    match api.run(run_id) {
        Ok(run) => Some(Ok(run.state)),
        Err(ApiError::Http(HttpError::NoAnswer(_))) => None,
        Err(error) => Some(Err(watch::refused(&error, "GET /v1/runs/{id}", 200))),
    }
}

/// Starts the run and holds its agent and harness frozen. `Err` leaves serve as it is. What was
/// sent SIGSTOP and not continued is in `frozen`, and the id of a run that was started is in
/// `started`, also after an `Err`.
fn before(
    context: &mut CheckContext<'_>,
    procs: &Procs,
    frozen: &mut Vec<ProcessId>,
    started: &mut Option<String>,
    baseline: &BTreeSet<(u32, u64)>,
) -> Result<Before, Judged> {
    let mode = context.settings.mode;
    let workflow = context.settings.c7_g_workflow.clone();
    let found = |process: Result<Option<ProcessId>, ProcError>, what: &str| match process {
        Ok(Some(process)) => Ok(process),
        Ok(None) => Err(failed(format!("{what} is not running"))),
        Err(error) => Err(failed(format!("{what} cannot be told: {error}"))),
    };
    let serve = found(procs.serve(Path::new(STATE)), "serve")?;
    let gateway = found(procs.gateway(Path::new(STATE)), "agentgateway")?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let run_id = format!("c7-{stamp:x}-g");
    let api = watch::start(context, &workflow, &run_id).map_err(failed)?;
    *started = Some(run_id.clone());
    context.evidence(&format!(
        "G waiting for a {} process of run {run_id}, or for the run to end",
        mode.word()
    ));
    let own = std::process::id();
    let serve_runs = || !matches!(procs.is_alive(serve), Ok(false));
    let target = Target {
        run_id: &run_id,
        own,
        mode,
    };
    let Held { snapshot, stopped } = freeze::hold(
        target,
        || state_of(&api, &run_id),
        || Snapshot::take(procs),
        serve_runs,
        frozen,
        freeze::signal,
    )
    .map_err(|why| not_held(why, serve_runs(), mode))?;
    if !serve_runs() {
        return Err(failed("serve ended by itself before it was stopped"));
    }
    context.evidence(&format!(
        "G run state just before the stop: {:?}; uid-1000 harness process(es) of the run: {}",
        RunState::Running,
        harnesses(&snapshot, &run_id, own, mode)
    ));
    context.evidence(&format!(
        "G frozen with SIGSTOP and seen in state T: {stopped} process(es) inside the sandbox"
    ));
    let members = watched(&snapshot, &run_id, own, serve, baseline);
    context.evidence(&format!(
        "G processes to watch: {} ({})",
        members.len(),
        named(&members)
    ));
    Ok(Before {
        serve,
        gateway,
        run_id,
        baseline: baseline.clone(),
        members,
        stopped,
    })
}

/// Sends SIGCONT to what still runs of the frozen processes. Only after the findings are recorded:
/// it can add a failure, never take one away.
fn thaw(findings: &mut Findings<'_, '_>, procs: &Procs, frozen: &[ProcessId]) {
    let still: Vec<ProcessId> = frozen
        .iter()
        .filter(|&&id| !matches!(procs.is_alive(id), Ok(false)))
        .copied()
        .collect();
    if still.is_empty() {
        return;
    }
    match freeze::signal("CONT", &still) {
        Ok(()) => findings.say(&format!(
            "G SIGCONT sent to {} frozen process(es) that still ran",
            still.len()
        )),
        Err(why) => findings.add([failed(format!(
            "frozen process(es) could not be continued: {why}"
        ))]),
    }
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
fn leftover(findings: &mut Findings<'_, '_>, procs: &Procs, exe: &Path, seen: &Before) {
    let run_id = &seen.run_id;
    let run_dir = format!("{RUNS}/{run_id}");
    let found = Directory::look(Path::new(&run_dir));
    let hand = by_hand(
        &found,
        || {
            let own = std::process::id();
            let known = seen.members.iter().map(|m| (m.id.pid, m.id.start));
            Snapshot::take(procs).not_shown_gone(run_id, own, &known.collect(), &seen.baseline)
        },
        || {
            fixed::remove_run(exe, run_id);
            Directory::look(Path::new(&run_dir))
        },
    );
    findings.say(&format!(
        "G session directory of the stopped run: {}",
        match (&found, &hand) {
            (Directory::Gone, _) => "gone",
            (_, Some(ByHand::Tried(Directory::Gone))) =>
                "left behind (the product keeps it for a retry); removed by hand",
            (_, Some(ByHand::Kept(_))) => "left behind and not removed by hand",
            (Directory::Present, _) => "left behind and still there after the removal by hand",
            (Directory::Unreadable(_), _) => "cannot be looked at",
        }
    ));
    findings.add(judge_leftover(&found, hand.as_ref()));
}

/// Stops serve, judges what is left of the run and starts serve again. Says whether it started.
fn forced_stop(
    findings: &mut Findings<'_, '_>,
    procs: &Procs,
    exe: &Path,
    seen: &Before,
    frozen: &[ProcessId],
) -> bool {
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
        leftover(findings, procs, exe, seen);
    }
    // Something is left here only if serve did not stop, which is recorded by now.
    thaw(findings, procs, frozen);
    let restart = start::inner_args(mode, true);
    let start = bed_command(findings, exe, "start", &restart);
    findings.say(&format!("G start --restart {}", start.status));
    findings.add(judge_restart(&start));
    start.ok
}

/// Whether nothing more happens to a run: it is terminal and no process of it is left. A state
/// that cannot be had leaves the processes to tell.
fn run_is_over(state: Option<&Result<RunState, String>>, processes: usize) -> bool {
    let terminal = match state {
        Some(Ok(state)) => state.is_terminal(),
        Some(Err(_)) => true,
        None => false,
    };
    terminal && processes == 0
}

/// Which run is waited for before item G is left.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Left {
    /// The one serve resumes after it was stopped under it and started again.
    Resumed,
    /// The one serve was not stopped under.
    NotStopped,
}

impl Left {
    fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Resumed => ("the resumed run", "which serve resumes after its start"),
            Self::NotStopped => ("the run not stopped", "which serve was not stopped under"),
        }
    }
}

/// Waits until the run is over, so that it does not run on into the next check, and removes a
/// session directory it left (a resume makes it again) if it is shown that no process of the run
/// is left. How the run ends changes no verdict;
/// serve ending meanwhile fails G. A serve that had ended before (recorded by then) answers
/// nothing, so only the processes are waited for.
fn wait_for_the_run(
    findings: &mut Findings<'_, '_>,
    procs: &Procs,
    exe: &Path,
    run_id: &str,
    left: Left,
    baseline: &BTreeSet<(u32, u64)>,
) {
    let (name, which) = left.words();
    findings.say(&format!(
        "G waiting until run {run_id}, {which}, is terminal and its processes are gone"
    ));
    let serve = match procs.serve(Path::new(STATE)) {
        Ok(Some(serve)) => Some(serve),
        Ok(None) if left == Left::NotStopped => None,
        other => {
            findings.add([failed(format!(
                "serve cannot be found to wait for {name}: {other:?}"
            ))]);
            return;
        }
    };
    let alive = || serve.is_none_or(|serve| !matches!(procs.is_alive(serve), Ok(false)));
    let api = match serve {
        Some(_) => helper::call(Identity::Serve, helper::TOKEN, &[API_TOKEN_FILE])
            .and_then(|token| Api::new(SERVE_PORT, &token).map_err(|e| e.to_string())),
        None => Err("serve is not running".to_owned()),
    };
    let own = std::process::id();
    let mut known = BTreeSet::new();
    let mut state = None;
    wait_until(
        || {
            // The state first: a run that is terminal starts no process any more.
            state = match &api {
                Ok(api) => state_of(api, run_id),
                Err(why) => Some(Err(why.clone())),
            };
            let snapshot = Snapshot::take(procs);
            let tree = snapshot.run_tree(run_id, own, &known);
            let processes = tree.len();
            let seen: Vec<_> = tree.iter().map(|p| (p.id.pid, p.id.start)).collect();
            known.extend(seen);
            run_is_over(state.as_ref(), processes)
        },
        alive,
    );
    if !alive() {
        findings.add([failed(format!("serve ended while {name} was waited for"))]);
        return;
    }
    findings.say(&format!("G {name} is over: {state:?}"));
    let run_dir = format!("{RUNS}/{run_id}");
    let hand = by_hand(
        &Directory::look(Path::new(&run_dir)),
        || {
            may_start_more(serve.is_some(), state.as_ref())
                .or_else(|| Snapshot::take(procs).not_shown_gone(run_id, own, &known, baseline))
        },
        || {
            fixed::remove_run(exe, run_id);
            Directory::look(Path::new(&run_dir))
        },
    );
    if let Some(hand) = hand {
        let done = match hand {
            ByHand::Tried(Directory::Gone) => "removed by hand".to_owned(),
            ByHand::Tried(_) => "still there after the removal by hand".to_owned(),
            ByHand::Kept(why) => format!(
                "not removed by hand, since it is not shown that no process of the run is left \
                 ({why})"
            ),
        };
        findings.say(&format!("G session directory {name} left: {done}"));
    }
}

/// Records item G, and that serve answers afterwards.
pub(super) fn record(context: &mut CheckContext<'_>, items: &mut Items, exe: &Path) {
    let procs = Procs::default();
    let mut findings = Findings {
        context,
        items,
        clean: true,
    };
    let mut frozen = Vec::new();
    let mut started = None;
    let baseline = harness_processes(&Snapshot::take(&procs));
    match before(
        findings.context,
        &procs,
        &mut frozen,
        &mut started,
        &baseline,
    ) {
        Err(why) => {
            findings.add([why]);
            thaw(&mut findings, &procs, &frozen);
            if let Some(run_id) = &started {
                let left = Left::NotStopped;
                wait_for_the_run(&mut findings, &procs, exe, run_id, left, &baseline);
            }
        }
        Ok(seen) => {
            let restarted = forced_stop(&mut findings, &procs, exe, &seen, &frozen);
            if findings.clean {
                let names: BTreeSet<&str> = seen.members.iter().map(|m| m.name.as_str()).collect();
                let detail = format!(
                    "serve was stopped while the run was running with a uid-1000 harness, frozen \
                     with SIGSTOP ({} process(es) in the sandbox) so that it could not end by \
                     itself; all {} watched process(es) ({}) are gone, no uid-1000 process that \
                     was not there before the run is left, agentgateway is gone and serve was \
                     started again",
                    seen.stopped,
                    seen.members.len(),
                    names.into_iter().collect::<Vec<_>>().join(", ")
                );
                let line = findings.items.record("G", ItemState::Ok, &detail);
                findings.say(&line);
            }
            if restarted {
                let (run_id, left) = (&seen.run_id, Left::Resumed);
                wait_for_the_run(&mut findings, &procs, exe, run_id, left, &baseline);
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
    fn serve_is_stopped_only_under_a_held_run() {
        let judged = |why, runs| not_held(why, runs, Mode::Claude);
        for ended in [RunState::Completed, RunState::Failed] {
            let (state, detail) = judged(NotHeld::RunOver(ended, Some("no harness")), true);
            assert_eq!(state, NotObserved);
            assert!(detail.contains("at the last look no harness"), "{detail}");
        }
        assert_eq!(judged(NotHeld::Broken("x".into()), true).0, NotObserved);
        assert_eq!(judged(NotHeld::NoState("HTTP 500".into()), true).0, Failed);
        assert_eq!(judged(NotHeld::ServeEnded, true).0, Failed);
        assert_eq!(judged(NotHeld::Broken("x".into()), false).0, Failed);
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
    fn a_started_run_is_waited_for() {
        let state = |state| Some(Ok(state));
        assert!(!run_is_over(state(RunState::Running).as_ref(), 0));
        assert!(!run_is_over(None, 0));
        for ended in [RunState::Completed, RunState::Failed, RunState::Interrupted] {
            assert!(run_is_over(state(ended).as_ref(), 0));
            assert!(!run_is_over(state(ended).as_ref(), 1));
        }
        assert!(run_is_over(Some(&Err("HTTP 500".into())), 0));
    }

    #[test]
    fn a_leftover_must_be_removable() {
        use Directory::{Gone, Present, Unreadable};
        let judged = |found, removed: Option<Directory>| {
            let hand = removed.map(ByHand::Tried);
            judge_leftover(&found, hand.as_ref()).map(|j| j.0)
        };
        assert_eq!(judged(Gone, None), None);
        assert_eq!(judged(Present, Some(Gone)), None);
        assert_eq!(judged(Present, Some(Present)), Some(Failed));
        let why = || Unreadable("denied".into());
        assert_eq!(judged(why(), None), Some(NotObserved));
        assert_eq!(judged(Present, Some(why())), Some(NotObserved));
    }

    #[test]
    fn a_leftover_is_removed_only_when_nothing_of_the_run_is_left() {
        use Directory::{Gone, Present};
        let none = BTreeSet::new();
        let look = |snapshot: &Snapshot, baseline: &BTreeSet<(u32, u64)>| {
            snapshot.not_shown_gone(RUN, OWN, &none, baseline)
        };
        let empty = Snapshot::default;
        let mut partial = empty();
        partial.unread.push("cannot read /proc/9/status".into());
        let mut stray = empty();
        stray.procs.push(proc(41, 1, "stray", 1000));
        for snapshot in [&partial, &stray, &bed()] {
            let not_gone = look(snapshot, &none);
            assert!(not_gone.is_some());
            let hand = by_hand(&Present, || not_gone, || unreachable!("removed"));
            let (state, detail) = judge_leftover(&Present, hand.as_ref()).unwrap();
            assert_eq!(state, NotObserved);
            assert!(detail.contains("not removed by hand"), "{detail}");
        }
        for (snapshot, baseline) in [
            (empty(), none.clone()),
            (stray, BTreeSet::from([(41, 410)])),
        ] {
            let hand = by_hand(&Present, || look(&snapshot, &baseline), || Gone);
            assert!(matches!(hand, Some(ByHand::Tried(Gone))));
        }
        let absent = by_hand(&Gone, || unreachable!("looked"), || unreachable!("removed"));
        assert!(absent.is_none());
    }

    #[test]
    fn a_serve_that_may_go_on_with_the_run_keeps_its_directory() {
        let unknown = Err("HTTP 500".into());
        assert!(may_start_more(true, Some(&unknown)).is_some());
        assert!(may_start_more(true, None).is_some());
        assert!(may_start_more(true, Some(&Ok(RunState::Running))).is_some());
        assert_eq!(may_start_more(true, Some(&Ok(RunState::Failed))), None);
        assert_eq!(may_start_more(false, Some(&unknown)), None);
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
