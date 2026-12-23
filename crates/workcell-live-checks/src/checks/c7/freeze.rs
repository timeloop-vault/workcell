//! Item G holds the harness still while serve is stopped. A process that is stopped with SIGSTOP
//! cannot end by itself, but SIGKILL, also that of a parent's death, still ends it.
//!
//! What is frozen is every process of the run inside the sandbox: below a bwrap and not one. That
//! is the harness, its children and the shells and helpers around them, so that none of those ends
//! the harness by ending itself. srt and bwrap run on.
//!
//! A `claude` or `opencode` process alone is not enough: a version check or a start-up helper has
//! such a name too and is soon gone. The long-lived agent is the step's command, the program that
//! the engine told srt to start: srt's command line says `-- env TMPDIR=<tmp> <command>`, or the
//! same with the shell wrapper [`WRAPPER`] before `<command>`, which ends in `exec`. The process
//! inside the sandbox that runs `<command>` (as `argv[0]`, or as the script of an interpreter in
//! `argv[1]`) lives as long as the step. For opencode that is the harness itself, for Claude Code
//! the `claude-agent-acp` adapter, the parent of its `claude` processes. So nothing is frozen
//! until that process and a harness process are both there.
//!
//! Seeing, freezing and confirming are one loop ([`hold`]): a harness or an agent that is not
//! there, or that goes away while being frozen, means that what was frozen is continued and the
//! run is looked at again.
//!
//! One thing would wake a stopped process without a kill: the kernel sends SIGHUP and SIGCONT to a
//! process group with a stopped member when it loses its last parent in another group of the same
//! session. So no group of a frozen process may have such a parent that is not frozen.

use std::collections::{BTreeSet, HashMap};

use super::helper;
use super::tree::{HARNESS_UID, Proc, Snapshot, is_bwrap_name};
use crate::api::RunState;
use crate::identity::Identity;
use crate::procs::ProcessId;
use crate::settings::Mode;
use crate::wait::wait_until;

fn key(process: &Proc) -> (u32, u64) {
    (process.id.pid, process.id.start)
}

fn below_bwrap(process: &Proc, by_pid: &HashMap<u32, &Proc>) -> bool {
    let mut seen = BTreeSet::new();
    let mut parent = process.status.ppid;
    while let Some(next) = by_pid.get(&parent) {
        if is_bwrap_name(&next.status.name) {
            return true;
        }
        if !seen.insert(parent) {
            break;
        }
        parent = next.status.ppid;
    }
    false
}

/// A process whose end would wake the group of one of `inside`.
fn waker<'a>(
    snapshot: &'a Snapshot,
    inside: &[&Proc],
    by_pid: &HashMap<u32, &'a Proc>,
    frozen: &BTreeSet<(u32, u64)>,
) -> Option<&'a Proc> {
    let groups: BTreeSet<i32> = inside.iter().map(|p| p.group).filter(|&g| g != 0).collect();
    snapshot
        .procs
        .iter()
        .filter(|p| p.is_running() && groups.contains(&p.group))
        .filter_map(|p| Some((p, *by_pid.get(&p.status.ppid)?)))
        .find(|(p, parent)| {
            parent.group != p.group && parent.session == p.session && !frozen.contains(&key(parent))
        })
        .map(|(_, parent)| parent)
}

/// The script of the shell wrapper the engine is to put before the harness:
/// `/bin/sh -c <script> sh <cwd> <harness> <args..>`.
// To be replaced by the engine's constant for this script once that exists.
const WRAPPER: &str = "cd -P -- \"$1\" || exit 125; shift; exec \"$@\"";

/// Programs that are never taken for the step's command: a shell is only known as [`WRAPPER`].
const SHELLS: [&str; 3] = ["sh", "bash", "dash"];

/// The command srt was told to start, of the command line the engine gave it.
fn step_command<'a>(tree: &[&'a Proc]) -> Option<&'a str> {
    tree.iter().find_map(|p| {
        let srt = p.cmdline.windows(3).position(|words| {
            words[0] == "--" && words[1] == "env" && words[2].starts_with("TMPDIR=")
        })?;
        launched(&p.cmdline[srt + 3..])
    })
}

/// The program of what follows `env TMPDIR=<tmp>`: the first word, or the one behind the whole
/// of [`WRAPPER`].
fn launched(command: &[String]) -> Option<&str> {
    let program = match command {
        [shell, option, script, zero, _cwd, harness, ..]
            if shell == "/bin/sh" && option == "-c" && script == WRAPPER && zero == "sh" =>
        {
            harness
        }
        [program, ..] => program,
        [] => return None,
    };
    Some(base_name(program)).filter(|name| !SHELLS.contains(name))
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn runs_program(process: &Proc, program: &str) -> bool {
    process
        .cmdline
        .iter()
        .take(2)
        .any(|word| base_name(word) == program)
}

/// The run whose processes are held.
#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    pub run_id: &'a str,
    /// This program's pid.
    pub own: u32,
    pub mode: Mode,
}

/// What one pass over one look found.
#[derive(Debug, PartialEq)]
enum Pass {
    /// Something was stopped or is new: another look is needed.
    Settling,
    /// The agent or a harness process is not there.
    Absent(&'static str),
    /// Every one of so many processes inside the sandbox was seen stopped and none is new.
    Frozen(usize),
    /// The harness cannot be held, however long it is looked at.
    Broken(String),
}

/// What is sent to `signal` for a stop is in `frozen` before it is sent.
fn pass(
    snapshot: &Snapshot,
    target: Target<'_>,
    frozen: &mut Vec<ProcessId>,
    signal: &mut impl FnMut(&str, &[ProcessId]) -> Result<(), String>,
) -> Pass {
    if let Some(first) = snapshot.unread.first() {
        return Pass::Broken(format!("/proc could not be read fully: {first}"));
    }
    let mode = target.mode;
    let known: BTreeSet<(u32, u64)> = frozen.iter().map(|id| (id.pid, id.start)).collect();
    let by_pid: HashMap<u32, &Proc> = snapshot.procs.iter().map(|p| (p.id.pid, p)).collect();
    let tree = snapshot.run_tree(target.run_id, target.own, &known);
    let (inside, outside): (Vec<&Proc>, Vec<&Proc>) = tree.into_iter().partition(|p| {
        p.status.uid[0] == HARNESS_UID && !is_bwrap_name(&p.status.name) && below_bwrap(p, &by_pid)
    });
    if let Some(harness) = outside.iter().find(|p| p.is_harness(mode)) {
        return Pass::Broken(format!(
            "the harness process {} is not a uid-1000 process inside a bwrap",
            harness.id.pid
        ));
    }
    if !inside.iter().any(|p| p.is_harness(mode)) {
        return Pass::Absent("no harness process is inside the sandbox");
    }
    let agent = step_command(&outside);
    if !agent.is_some_and(|program| inside.iter().any(|p| runs_program(p, program))) {
        return Pass::Absent("the step's command is not running inside the sandbox");
    }
    if let Some(traced) = inside.iter().find(|p| p.state == 't') {
        return Pass::Broken(format!("process {} is being traced", traced.id.pid));
    }
    let new: Vec<ProcessId> = inside
        .iter()
        .filter(|p| !known.contains(&key(p)))
        .map(|p| p.id)
        .collect();
    let running: Vec<ProcessId> = inside
        .iter()
        .filter(|p| p.state != 'T')
        .map(|p| p.id)
        .collect();
    let settled = new.is_empty() && running.is_empty();
    frozen.extend(new);
    if !settled {
        if !running.is_empty()
            && let Err(why) = signal("STOP", &running)
        {
            return Pass::Broken(why);
        }
        return Pass::Settling;
    }
    if let Some(parent) = waker(snapshot, &inside, &by_pid, &known) {
        return Pass::Broken(format!(
            "the end of process {} {} would wake a frozen process",
            parent.id.pid, parent.status.name
        ));
    }
    Pass::Frozen(inside.len())
}

/// The run held still: the look that showed it, taken after the run was said to be running.
pub(super) struct Held {
    pub snapshot: Snapshot,
    /// How many processes inside the sandbox are frozen.
    pub stopped: usize,
}

/// Why the run is not held.
#[derive(Debug, PartialEq)]
pub(super) enum NotHeld {
    ServeEnded,
    /// The state of the run cannot be had.
    NoState(String),
    /// The run ended first, and why it was not held at the last look before that.
    RunOver(RunState, Option<&'static str>),
    Broken(String),
}

/// Looks and stops, pass after pass, until one look shows the run running, the agent and a
/// harness process of it frozen, and every process inside the sandbox stopped with no new one.
/// `state` is `None` while serve gives no answer. What was stopped and not continued is in
/// `frozen`, also after an `Err`.
pub(super) fn hold(
    target: Target<'_>,
    mut state: impl FnMut() -> Option<Result<RunState, String>>,
    mut look: impl FnMut() -> Snapshot,
    serve_runs: impl FnMut() -> bool,
    frozen: &mut Vec<ProcessId>,
    mut signal: impl FnMut(&str, &[ProcessId]) -> Result<(), String>,
) -> Result<Held, NotHeld> {
    let mut done = None;
    let mut absent = None;
    wait_until(
        || {
            // The state first: what is frozen is what was there when the run was already known
            // to be running.
            done = match state() {
                None => None,
                Some(Err(why)) => Some(Err(NotHeld::NoState(why))),
                Some(Ok(RunState::Running)) => {
                    let snapshot = look();
                    match pass(&snapshot, target, frozen, &mut signal) {
                        Pass::Settling => None,
                        Pass::Frozen(stopped) => Some(Ok(Held { snapshot, stopped })),
                        Pass::Broken(why) => Some(Err(NotHeld::Broken(why))),
                        Pass::Absent(why) => {
                            absent = Some(why);
                            thaw_for_another_look(frozen, &mut signal)
                                .err()
                                .map(|why| Err(NotHeld::Broken(why)))
                        }
                    }
                }
                Some(Ok(over)) => Some(Err(NotHeld::RunOver(over, absent))),
            };
            done.is_some()
        },
        serve_runs,
    );
    done.unwrap_or(Err(NotHeld::ServeEnded))
}

/// Continues what was frozen. It stays in `frozen` when that fails.
fn thaw_for_another_look(
    frozen: &mut Vec<ProcessId>,
    signal: &mut impl FnMut(&str, &[ProcessId]) -> Result<(), String>,
) -> Result<(), String> {
    if !frozen.is_empty() {
        signal("CONT", frozen)?;
        frozen.clear();
    }
    Ok(())
}

/// Sends `STOP` or `CONT` as uid 1000.
pub(super) fn signal(word: &str, ids: &[ProcessId]) -> Result<(), String> {
    let ids: Vec<String> = ids
        .iter()
        .map(|i| format!("{}:{}", i.pid, i.start))
        .collect();
    let mut args = vec![word];
    args.extend(ids.iter().map(String::as_str));
    helper::call(Identity::Harness, helper::SIGNAL, &args).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::super::tree::recorded::{OWN, RUN, bed as recorded_bed, proc};
    use super::*;

    const TARGET: Target<'static> = Target {
        run_id: RUN,
        own: OWN,
        mode: Mode::Claude,
    };

    /// The recorded bed in Claude mode: srt says which command it was told to run, the adapter
    /// (23) is below bwrap and `claude` (24) below the adapter.
    fn bed() -> Snapshot {
        let mut snapshot = recorded_bed();
        let srt = ["--", "env", "TMPDIR=/tmp/x", "claude-agent-acp"];
        snapshot.procs[2].cmdline.extend(srt.map(String::from));
        let mut adapter = proc(23, 22, "node", 1000);
        adapter.cmdline = vec!["node".into(), "/usr/local/bin/claude-agent-acp".into()];
        snapshot.procs[5] = adapter;
        snapshot.procs.insert(6, proc(24, 23, "claude", 1000));
        snapshot
    }

    /// The bed with the given processes stopped.
    fn stopped(mut snapshot: Snapshot, pids: &[u32]) -> Snapshot {
        for process in &mut snapshot.procs {
            if pids.contains(&process.id.pid) {
                process.state = 'T';
            }
        }
        snapshot
    }

    fn with_child() -> Snapshot {
        let mut snapshot = bed();
        snapshot.procs.push(proc(25, 24, "sh", 1000));
        snapshot
    }

    fn without(pids: &[u32]) -> Snapshot {
        let mut snapshot = bed();
        snapshot.procs.retain(|p| !pids.contains(&p.id.pid));
        // An orphan of the sandbox goes to its bwrap.
        for process in &mut snapshot.procs {
            if pids.contains(&process.status.ppid) {
                process.status.ppid = 22;
            }
        }
        snapshot
    }

    struct Ran {
        result: Result<usize, NotHeld>,
        sent: Vec<(String, Vec<u32>)>,
        frozen: Vec<u32>,
    }

    /// Runs `hold` over the states and the looks, each last one repeated for the states only.
    fn run(states: &[RunState], looks: Vec<Snapshot>, serve_runs: bool) -> Ran {
        let mut states = states.iter();
        let mut state = RunState::Running;
        let mut looks = looks.into_iter();
        let mut sent = Vec::new();
        let mut frozen = Vec::new();
        let result = hold(
            TARGET,
            || {
                state = states.next().copied().unwrap_or(state);
                Some(Ok(state))
            },
            || looks.next().expect("one look too many"),
            || serve_runs,
            &mut frozen,
            |word, ids| {
                sent.push((word.to_owned(), ids.iter().map(|i| i.pid).collect()));
                Ok(())
            },
        );
        Ran {
            result: result.map(|held| held.stopped),
            sent,
            frozen: frozen.iter().map(|i| i.pid).collect(),
        }
    }

    fn sent(word: &str, pids: &[u32]) -> (String, Vec<u32>) {
        (word.to_owned(), pids.to_vec())
    }

    #[test]
    fn until_all_are_stopped_and_none_is_new() {
        // Only what is below bwrap: not srt (20), its socat (21) or bwrap (22). A child born
        // while the harness is stopped is stopped too, and needs a further pass.
        let looks = vec![
            bed(),
            stopped(with_child(), &[23, 24]),
            stopped(with_child(), &[23, 24, 25]),
        ];
        let ran = run(&[], looks, true);
        assert_eq!(ran.result, Ok(3));
        assert_eq!(ran.sent, [sent("STOP", &[23, 24]), sent("STOP", &[25])]);
        assert_eq!(ran.frozen, [23, 24, 25]);
    }

    #[test]
    fn a_new_process_that_is_stopped_needs_another_pass() {
        let all = || stopped(with_child(), &[23, 24, 25]);
        let ran = run(&[], vec![bed(), all(), all()], true);
        assert_eq!(ran.result, Ok(3));
        assert_eq!(ran.sent, [sent("STOP", &[23, 24])]);
        assert_eq!(ran.frozen, [23, 24, 25]);
    }

    #[test]
    fn a_helper_that_comes_and_goes_before_the_agent_is_not_frozen() {
        // A `claude` without the adapter, then nothing, then the adapter without a `claude`.
        let looks = vec![
            without(&[23]),
            without(&[23, 24]),
            without(&[24]),
            bed(),
            stopped(bed(), &[23, 24]),
        ];
        let ran = run(&[], looks, true);
        assert_eq!(ran.result, Ok(2));
        assert_eq!(ran.sent, [sent("STOP", &[23, 24])]);
    }

    #[test]
    fn an_agent_that_leaves_while_frozen_is_thawed_and_looked_for_again() {
        for left in [23, 24] {
            let looks = vec![bed(), without(&[left]), bed(), stopped(bed(), &[23, 24])];
            let ran = run(&[], looks, true);
            assert_eq!(ran.result, Ok(2));
            assert_eq!(
                ran.sent,
                [
                    sent("STOP", &[23, 24]),
                    sent("CONT", &[23, 24]),
                    sent("STOP", &[23, 24])
                ]
            );
        }
    }

    #[test]
    fn the_run_ending_first_ends_the_wait() {
        use RunState::{Completed, Failed, Running};
        for over in [Completed, Failed] {
            // Without a look after it: the processes of a run that is over are not frozen.
            let ran = run(&[Running, over], vec![without(&[23])], true);
            let why = Some("the step's command is not running inside the sandbox");
            let no_harness = run(&[Running, over], vec![without(&[24])], true);
            assert_eq!(ran.result, Err(NotHeld::RunOver(over, why)));
            assert_eq!(
                no_harness.result,
                Err(NotHeld::RunOver(
                    over,
                    Some("no harness process is inside the sandbox")
                ))
            );
            assert_eq!(ran.sent, []);
        }
        // It ends while the harness is being frozen: what was signalled is kept for SIGCONT.
        let ran = run(&[Running, Failed], vec![bed()], true);
        assert_eq!(ran.result, Err(NotHeld::RunOver(Failed, None)));
        assert_eq!(ran.frozen, [23, 24]);
    }

    #[test]
    fn serve_dying_ends_the_wait() {
        // The condition is looked at once more after serve is gone.
        let ran = run(&[], vec![without(&[23]), without(&[23])], false);
        assert_eq!(ran.result, Err(NotHeld::ServeEnded));
        let mut frozen = Vec::new();
        let silent = hold(TARGET, || None, bed, || false, &mut frozen, |_, _| Ok(()));
        assert_eq!(silent.err(), Some(NotHeld::ServeEnded));
    }

    #[test]
    fn what_cannot_be_confirmed() {
        let mut unread = bed();
        unread.unread.push("x".into());
        let mut outside = bed();
        outside.procs.push(proc(30, 20, "claude", 1000));
        let mut traced = bed();
        traced.procs[5].state = 't';
        for snapshot in [unread, outside, traced] {
            let ran = run(&[], vec![snapshot], true);
            assert!(matches!(ran.result, Err(NotHeld::Broken(_))));
            assert_eq!(ran.sent, []);
        }
        let running = || Some(Ok(RunState::Running));
        let no = |_: &str, _: &[ProcessId]| Err("no".to_owned());
        let failing = hold(TARGET, running, bed, || true, &mut Vec::new(), no);
        assert_eq!(failing.err(), Some(NotHeld::Broken("no".into())));
        let refused = || Some(Err("HTTP 500".into()));
        let failing = hold(TARGET, refused, bed, || true, &mut Vec::new(), no);
        assert_eq!(failing.err(), Some(NotHeld::NoState("HTTP 500".into())));
        // A thaw that fails leaves what was frozen to the caller.
        let mut looks = [bed(), without(&[23])].into_iter();
        let mut frozen = Vec::new();
        let stuck = hold(
            TARGET,
            running,
            || looks.next().expect("one look too many"),
            || true,
            &mut frozen,
            |word, _| match word {
                "STOP" => Ok(()),
                _ => Err("stuck".into()),
            },
        );
        assert_eq!(stuck.err(), Some(NotHeld::Broken("stuck".into())));
        assert_eq!(frozen.len(), 2);
    }

    #[test]
    fn the_steps_command_is_read_from_the_command_line_of_srt() {
        let snapshot = bed();
        let all: Vec<&Proc> = snapshot.procs.iter().collect();
        assert_eq!(step_command(&all), Some("claude-agent-acp"));
        let found = all.iter().filter(|p| runs_program(p, "claude-agent-acp"));
        assert_eq!(found.map(|p| p.id.pid).collect::<Vec<_>>(), [23]);
        // opencode is the harness and the step's command in one.
        let mut snapshot = without(&[23, 24]);
        let srt = &mut snapshot.procs[2].cmdline;
        *srt.last_mut().unwrap() = "opencode".into();
        srt.push("acp".into());
        let mut agent = proc(23, 22, "opencode", 1000);
        agent.cmdline = vec!["opencode".into(), "acp".into()];
        snapshot.procs.push(agent);
        let target = Target {
            mode: Mode::Opencode,
            ..TARGET
        };
        let mut frozen = Vec::new();
        let first = pass(&snapshot, target, &mut frozen, &mut |_, _| Ok(()));
        assert_eq!(first, Pass::Settling);
    }

    /// The words of the wrapped launch of `harness`.
    fn wrapped<'a>(harness: &[&'a str]) -> Vec<&'a str> {
        [&["/bin/sh", "-c", WRAPPER, "sh", "/work/space"], harness].concat()
    }

    /// The first pass over a bed whose srt was told to run `command`.
    fn first_pass(mode: Mode, command: &[&str]) -> Pass {
        let mut snapshot = bed();
        if mode == Mode::Opencode {
            snapshot = without(&[23, 24]);
            let mut agent = proc(23, 22, "opencode", 1000);
            agent.cmdline = vec!["opencode".into(), "acp".into()];
            snapshot.procs.push(agent);
        }
        let srt = &mut snapshot.procs[2].cmdline;
        srt.truncate(srt.len() - 1);
        srt.extend(command.iter().map(|&word| word.to_owned()));
        let target = Target { mode, ..TARGET };
        pass(&snapshot, target, &mut Vec::new(), &mut |_, _| Ok(()))
    }

    const HARNESSES: [(Mode, &[&str]); 2] = [
        (Mode::Claude, &["/usr/local/bin/claude-agent-acp"]),
        (Mode::Opencode, &["opencode", "acp"]),
    ];

    #[test]
    fn the_harness_is_recognised_with_and_without_the_wrapper() {
        for (mode, harness) in HARNESSES {
            assert_eq!(first_pass(mode, harness), Pass::Settling);
            assert_eq!(first_pass(mode, &wrapped(harness)), Pass::Settling);
        }
    }

    #[test]
    fn a_shell_in_any_other_shape_is_not_recognised() {
        let absent = Pass::Absent("the step's command is not running inside the sandbox");
        for (mode, harness) in HARNESSES {
            let good = wrapped(harness);
            let changed = |at: usize, word| {
                let mut command = good.clone();
                command[at] = word;
                command
            };
            let other = [
                changed(0, "/usr/bin/sh"),
                changed(0, "/bin/bash"),
                changed(1, "-ec"),
                changed(2, "cd -P -- \"$1\"; shift; exec \"$@\""),
                changed(3, "bash"),
                // Too few arguments: no harness, and no directory before it.
                good[..5].to_vec(),
                [&good[..4], &harness[..1]].concat(),
                // A shell behind the wrapper.
                wrapped(&[&["/bin/sh"], harness].concat()),
            ];
            for command in other {
                assert_eq!(first_pass(mode, &command), absent, "{command:?}");
                let words: Vec<String> = command.iter().map(|&w| w.to_owned()).collect();
                assert_eq!(launched(&words), None, "{command:?}");
            }
        }
    }

    #[test]
    fn confirmed_only_while_it_stays_so() {
        let mut frozen = vec![bed().procs[5].id, bed().procs[6].id];
        let mut confirmed =
            |snapshot: &Snapshot| pass(snapshot, TARGET, &mut frozen, &mut |_, _| Ok(()));
        assert_eq!(confirmed(&stopped(bed(), &[23, 24])), Pass::Frozen(2));
        assert_eq!(confirmed(&bed()), Pass::Settling);
        assert_eq!(
            confirmed(&stopped(with_child(), &[23, 24, 25])),
            Pass::Settling
        );
    }

    #[test]
    fn no_unfrozen_parent_may_be_able_to_wake_a_frozen_group() {
        // srt's group, and the sandbox either in a session of its own or in srt's group.
        let grouped = |new_session: bool| {
            let mut snapshot = stopped(bed(), &[23, 24]);
            for process in &mut snapshot.procs {
                let (group, session) = match process.id.pid {
                    10 => (10, 10),
                    23 | 24 if new_session => (23, 23),
                    _ => (20, 10),
                };
                process.group = group;
                process.session = session;
            }
            snapshot
        };
        let mut frozen = vec![bed().procs[5].id, bed().procs[6].id];
        let mut confirmed =
            |snapshot: &Snapshot| pass(snapshot, TARGET, &mut frozen, &mut |_, _| Ok(()));
        assert_eq!(confirmed(&grouped(true)), Pass::Frozen(2));
        assert!(matches!(
            confirmed(&grouped(false)),
            Pass::Broken(why) if why.contains("would wake")
        ));
    }
}
