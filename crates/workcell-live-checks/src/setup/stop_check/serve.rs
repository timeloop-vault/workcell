//! What `serve` runs for a check run: `run` notes the workflow runs that are going before its
//! checks, and `stop-check` ends the processes of every run beyond those, until `serve` lists none
//! of them as running. A `serve` that is down is started again first.
//!
//! A process is one of a run only if all of this holds. It runs as the harness uid, so it is never
//! `serve` (1002) or its gateway (1001). It is not in `serve`'s process group, where the git guard
//! helper is. Its command line names the run's session directory, and the highest harness process
//! above it is a child of `serve` or an orphan (a child of process 1). So a process that someone
//! started by hand, which hangs under a shell or has its parent outside the unit, is left alone.
//! What is below such a process, or in its process group, is of the run too, and stays of it when
//! its parent is gone.

use std::collections::{BTreeSet, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use rustix::process::Signal;

use super::{Entry, POLL, STATE, Signaller, Unit, alive, below, table};
use crate::api::{Api, ApiError, RunState, SERVE_PORT};
use crate::check_record::{Before, Recorded};
use crate::checks::API_TOKEN_FILE;
use crate::checks::c7::helper;
use crate::http::HttpError;
use crate::identity::Identity;
use crate::procs::{ProcessId, Procs};
use crate::settings::Mode;
use crate::setup::{start, sys};
use crate::verdict::ChildExit;

/// The hidden subcommand that prints which workflow runs are going.
pub(crate) const RUNS_GOING: &str = "runs-going";
/// What its line starts with.
const MARK: &str = "RUNS-GOING ";
/// What says which processes are the harness's. Only tests give other values than [`HARNESS`]:
/// all their processes have one uid, and the reaper may not be 1.
#[derive(Clone, Copy)]
pub(super) struct Harness {
    /// The uid the harness runs as.
    pub uid: u32,
    /// The pid that an orphan becomes a child of.
    pub reaper: u32,
    /// A pid whose children were started by hand; no walk up the parents passes it.
    pub outside: u32,
}
pub(super) const HARNESS: Harness = Harness {
    uid: 1000,
    reaper: 1,
    outside: 1,
};
const CONNECT_SECONDS: u32 = 5;
const WAY_OUT: &str = "`down` and then `up` is the way out";
const SERVE_ENDED: &str = "serve ended while it was asked for its runs: run `stop-check` again, \
                           which starts it again";

/// What is asked of `serve`.
pub(super) trait Serve {
    /// Starts it again, as check 7 does.
    fn restart(&mut self, mode: &str, say: &mut dyn FnMut(String)) -> Result<(), String>;

    /// Every run it knows; `None` when it gave no answer this time.
    fn runs(&mut self) -> Result<Option<Vec<(String, RunState)>>, String>;
}

/// The unit's `serve`.
pub(super) struct Real<'a> {
    pub exe: &'a Path,
}

/// The token is new on every start of `serve`, so it is read each time.
fn list() -> Result<Option<Vec<(String, RunState)>>, String> {
    let token = helper::call(Identity::Serve, helper::TOKEN, &[API_TOKEN_FILE])?;
    let api = Api::new(SERVE_PORT, &token).map_err(|e| e.to_string())?;
    match api.list_runs(CONNECT_SECONDS) {
        Ok(runs) => Ok(Some(runs)),
        Err(ApiError::Http(HttpError::NoAnswer(_))) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

impl Serve for Real<'_> {
    fn restart(&mut self, mode: &str, say: &mut dyn FnMut(String)) -> Result<(), String> {
        let mode = Mode::parse(mode).ok_or("the record names no known mode")?;
        let exe: PathBuf = self.exe.into();
        let out = Command::new(exe)
            .args(start::inner_args(mode, true))
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .stdout(Stdio::piped())
            .output()
            .map_err(|e| format!("cannot start serve again: {e}"))?;
        // Not the tail of serve's log: nothing here knows what to redact in it.
        for line in String::from_utf8_lossy(&out.stdout)
            .lines()
            .take_while(|line| !line.starts_with("--- tail of "))
        {
            say(line.to_owned());
        }
        out.status
            .success()
            .then_some(())
            .ok_or_else(|| "serve could not be started again".to_owned())
    }

    fn runs(&mut self) -> Result<Option<Vec<(String, RunState)>>, String> {
        list()
    }
}

/// [`RUNS_GOING`]. Nothing is going when `serve` is not up.
pub(crate) fn runs_going_inner() -> u8 {
    let serve = live_serve(&Procs::default(), Path::new(STATE));
    let before = going(&serve, list);
    println!("{MARK}{}", before.word());
    0
}

/// The serve process if it runs. A zombie still has its pid and name, and is gone.
fn live_serve(procs: &Procs, state: &Path) -> Result<Option<ProcessId>, String> {
    let Some(serve) = procs.serve(state).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    Ok(alive(procs, serve)?.then_some(serve))
}

fn going(
    serve: &Result<Option<ProcessId>, String>,
    list: impl FnOnce() -> Result<Option<Vec<(String, RunState)>>, String>,
) -> Before {
    match serve {
        Ok(None) => Before::Runs(Vec::new()),
        Err(_) => Before::Unknown,
        Ok(Some(_)) => match list() {
            Ok(Some(runs)) => Before::Runs(
                runs.into_iter()
                    .filter(|(_, state)| matches!(state, RunState::Running | RunState::Interrupted))
                    .map(|(id, _)| id)
                    .collect(),
            ),
            _ => Before::Unknown,
        },
    }
}

/// [`RUNS_GOING`] under the hang guard, as a `serve` that is frozen never answers.
///
/// # Errors
///
/// When its process group could not be confirmed dead, so no check may start.
pub(crate) fn runs_going() -> Result<Before, String> {
    let mut before = Before::Unknown;
    let exit = sys::guarded(Identity::Root, &[RUNS_GOING.to_owned()], &mut |line| {
        if let Some(word) = String::from_utf8_lossy(line).strip_prefix(MARK) {
            before = Before::parse(word);
        }
    });
    looked(&exit, before)
}

/// What the end of [`RUNS_GOING`] leaves of the runs it printed.
fn looked(exit: &io::Result<ChildExit>, before: Before) -> Result<Before, String> {
    match exit {
        Ok(ChildExit::NotKilled) => Err("the look at serve's runs left a process group that \
                                          could not be confirmed dead"
            .to_owned()),
        Ok(ChildExit::Code(0)) => Ok(before),
        _ => Ok(Before::Unknown),
    }
}

/// What was found of the runs so far, so that an orphan is still found when its parent is gone.
#[derive(Default)]
pub(super) struct Found {
    processes: HashSet<(u32, u64)>,
    groups: BTreeSet<i32>,
}

/// The running processes of the runs `ids`, by the rule at the top of this file.
pub(super) fn of_runs<'a>(
    procs: &Procs,
    table: &'a [Entry],
    serve: Option<ProcessId>,
    ids: &BTreeSet<String>,
    found: &mut Found,
    harness: Harness,
) -> Result<Vec<&'a Entry>, String> {
    let Harness {
        uid,
        reaper,
        outside,
    } = harness;
    let entry = |pid| table.iter().find(|e| e.pid == pid);
    let serve_group = serve.and_then(|s| entry(s.pid)).map(|e| e.stat.pgrp);
    let may_be = |e: &Entry| e.pid > 1 && e.uid == uid && Some(e.stat.pgrp) != serve_group;
    // serve by pid too, as in tests it has the harness uid.
    let stop = [0, 1, reaper, outside, serve.map_or(0, |s| s.pid)];
    let anchored = |start: &'a Entry| {
        let mut top = start;
        // Bounded, as a table read while processes end could hold a loop of parents.
        for _ in 0..table.len() {
            match entry(top.stat.ppid) {
                Some(parent) if parent.uid == uid && !stop.contains(&parent.pid) => top = parent,
                _ => break,
            }
        }
        top.stat.ppid == reaper || serve.is_some_and(|s| s.pid == top.stat.ppid)
    };
    let markers: Vec<String> = ids.iter().map(|id| format!("/runs/{id}/")).collect();
    let mut roots = Vec::new();
    for e in table.iter().filter(|e| may_be(e)) {
        let known =
            found.processes.contains(&(e.pid, e.stat.start)) || found.groups.contains(&e.stat.pgrp);
        let named = !known
            && anchored(e)
            && procs
                .cmdline(e.pid)
                .map_err(|e| e.to_string())?
                .is_some_and(|args| {
                    args.iter()
                        .any(|a| markers.iter().any(|m| a.contains(m.as_str())))
                });
        if known || named {
            roots.push(e.pid);
        }
    }
    let tree = below(table, roots);
    let members: Vec<&Entry> = table
        .iter()
        .filter(|e| tree.contains(&e.pid) && may_be(e))
        .collect();
    for e in &members {
        found.processes.insert((e.pid, e.stat.start));
        if e.stat.pgrp > 0 {
            found.groups.insert(e.stat.pgrp);
        }
    }
    Ok(members
        .into_iter()
        .filter(|e| e.stat.is_running())
        .collect())
}

/// Ends what `serve` runs beyond the runs that were going before the check run `gone`. `true`
/// when nothing of that is left.
pub(super) fn end_runs(
    unit: &Unit<'_>,
    gone: &Recorded,
    serve: &mut dyn Serve,
    signal: &mut Signaller<'_>,
    say: &mut dyn FnMut(String),
) -> Result<bool, String> {
    if gone.before == Before::NoCheckStarted {
        return Ok(true);
    }
    // Before any restart: serve would resume a cut-off run, and nothing here would end it.
    let Before::Runs(before) = &gone.before else {
        say(
            "stop-check: which workflow runs were going before this check run is not known, so no \
             process of a workflow run is signalled: `down` and then `up` is the way out"
                .to_owned(),
        );
        return Ok(false);
    };
    let running = || live_serve(&unit.procs, unit.state);
    if running()?.is_none() {
        say("stop-check: serve is not running; starting it again".to_owned());
        serve.restart(&gone.mode, say)?;
    }
    let mut ids = BTreeSet::new();
    let mut found = Found::default();
    let mut ended = HashSet::new();
    let mut unreached = BTreeSet::new();
    let still = loop {
        // Asked anew each time: the end of a step can make its workflow start the next one.
        let Some(runs) = serve.runs()? else {
            if running()?.is_none() {
                return Err(SERVE_ENDED.to_owned());
            }
            thread::sleep(POLL);
            continue;
        };
        let mut active = false;
        for (id, state) in runs {
            if !before.contains(&id) {
                active |= state == RunState::Running;
                ids.insert(id);
            }
        }
        let table = table(&unit.procs).map_err(|e| e.to_string())?;
        let (failed, left): (Vec<_>, Vec<_>) = of_runs(
            &unit.procs,
            &table,
            running()?,
            &ids,
            &mut found,
            unit.harness,
        )?
        .into_iter()
        .partition(|e| unreached.contains(&(e.pid, e.stat.start, e.uid)));
        // A run with a process that cannot be signalled may never end.
        if left.is_empty() && (!active || !failed.is_empty()) {
            break failed.iter().map(|e| (e.pid, e.uid)).collect::<Vec<_>>();
        }
        for entry in left {
            let process = ProcessId {
                pid: entry.pid,
                start: entry.stat.start,
            };
            if signal(process, entry.uid, Signal::KILL) {
                ended.insert(process);
            } else if alive(&unit.procs, process)? {
                unreached.insert((entry.pid, entry.stat.start, entry.uid));
            }
        }
        thread::sleep(POLL);
    };
    for (pid, uid) in &still {
        say(format!(
            "stop-check: pid {pid} (uid {uid}) could not be signalled and still runs"
        ));
    }
    if !ended.is_empty() {
        say(format!(
            "stop-check: ended {} process(es) that serve ran for the check run",
            ended.len()
        ));
    }
    if !still.is_empty() {
        say(format!("stop-check: {WAY_OUT}"));
    }
    Ok(still.is_empty())
}

/// Adds the way out to a failure of [`end_runs`], unless `stop-check` again may help.
pub(super) fn way_out(why: String) -> String {
    if why == SERVE_ENDED {
        return why;
    }
    format!("{why}: {WAY_OUT}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_names_the_way_out_and_an_ended_serve_a_second_try() {
        assert_eq!(way_out("no".to_owned()), format!("no: {WAY_OUT}"));
        assert_eq!(way_out(SERVE_ENDED.to_owned()), SERVE_ENDED);
    }

    #[test]
    fn the_end_of_the_look_at_the_runs() {
        let runs = || Before::Runs(vec!["a".into()]);
        let after = |exit| looked(&exit, runs());
        assert_eq!(after(Ok(ChildExit::Code(0))), Ok(runs()));
        assert!(after(Ok(ChildExit::NotKilled)).is_err());
        for exit in [Ok(ChildExit::Code(1)), Ok(ChildExit::HangGuard)] {
            assert_eq!(after(exit), Ok(Before::Unknown));
        }
        assert_eq!(after(Err(io::Error::other("x"))), Ok(Before::Unknown));
    }

    #[test]
    fn what_is_going_before_the_checks() {
        let up = Ok(Some(ProcessId { pid: 2, start: 1 }));
        let listed = || {
            let runs = [
                ("a", RunState::Running),
                ("b", RunState::Completed),
                ("c", RunState::Interrupted),
                ("d", RunState::Failed),
            ];
            Ok(Some(runs.map(|(id, s)| (id.to_owned(), s)).to_vec()))
        };
        let before = going(&up, listed);
        assert_eq!(before, Before::Runs(vec!["a".into(), "c".into()]));
        assert_eq!(Before::parse(&before.word()), before);
        let none = going(&Ok(None), || panic!("asked"));
        assert_eq!(none, Before::Runs(Vec::new()));
        assert_eq!(Before::parse(&none.word()), none);
        assert_eq!(going(&up, || Ok(None)), Before::Unknown);
        assert_eq!(going(&up, || Err("x".into())), Before::Unknown);
        assert_eq!(going(&Err("x".into()), listed), Before::Unknown);
        assert_eq!(Before::parse(&Before::Unknown.word()), Before::Unknown);
        assert_eq!(Before::parse(""), Before::NoCheckStarted);
    }
}
