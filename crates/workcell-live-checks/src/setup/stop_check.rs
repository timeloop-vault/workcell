//! `stop-check`: ends a `run` that is still going, with all it started, and nothing else. The run is
//! proven by pid and start time through a pidfd, and stopped so that it starts nothing new. Its
//! members are its descendants and whatever shares a process group or session with one of them.
//! serve, what is below it (its gateway) and `stop-check` itself are never members; the forge,
//! which no run starts, is in none of the run's groups. A serve that check 7 is just restarting,
//! and which has not yet written its pid file or become `workcell`, does count as a member and is
//! ended. Root has no `CAP_KILL` in the unit, so each member is signalled as its own uid. With
//! `--saved-as` it acts only on the run that was told that path. Then what `serve` runs for the
//! check run is ended (`serve.rs`), and only then is the record cleared. There is no deadline: what
//! stays ends in the hang guard.

use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

use self::serve::{Real, Serve};
use super::{drop_to, stop};

pub(crate) mod serve;
use crate::check_record::{self, Recorded};
use crate::procs::{ProcError, ProcessId, Procs, Stat};
use crate::redact::Redactor;
use crate::run::Output;
use crate::wait::wait_until;

/// The hidden subcommand that ends the run.
pub(crate) const INNER: &str = "stop-check-inner";
/// The hidden subcommand that signals one process as the uid it is run as.
pub(crate) const SIGNAL: &str = "signal-process";

const STATE: &str = "/var/lib/wce2e/state";
/// How often the members are looked at again. It is not a limit on anything.
const POLL: Duration = Duration::from_millis(20);

/// Signals `process`, which runs as the uid, and says whether the signal was sent.
type Signaller<'a> = dyn FnMut(ProcessId, u32, Signal) -> bool + 'a;

/// Sends `signal` to this very process: the pidfd is opened first and the start time compared
/// after, so a process that has the pid by reuse is never hit.
pub(crate) fn signal_process(procs: &Procs, process: ProcessId, signal: Signal) -> bool {
    let pid = i32::try_from(process.pid).ok().filter(|pid| *pid > 1);
    let Some(pid) = pid.and_then(Pid::from_raw) else {
        return false;
    };
    let Ok(pidfd) = pidfd_open(pid, PidfdFlags::empty()) else {
        return false;
    };
    matches!(procs.identify(process.pid), Ok(Some(now)) if now == process)
        && pidfd_send_signal(&pidfd, signal).is_ok()
}

/// [`SIGNAL`] `<pid> <start> stop|cont|kill`; `None` when the arguments are not those.
pub(crate) fn signal_command(args: &[String]) -> Option<bool> {
    let [pid, start, word] = args else {
        return None;
    };
    let process = ProcessId {
        pid: pid.parse().ok()?,
        start: start.parse().ok()?,
    };
    let signal = match word.as_str() {
        "stop" => Signal::STOP,
        "cont" => Signal::CONT,
        "kill" => Signal::KILL,
        _ => return None,
    };
    Some(signal_process(&Procs::default(), process, signal))
}

/// Signals as `uid`: here when that is this process's, else through [`SIGNAL`] under `setpriv`.
fn signal_as(exe: &Path, process: ProcessId, uid: u32, signal: Signal) -> bool {
    if uid == rustix::process::geteuid().as_raw() {
        return signal_process(&Procs::default(), process, signal);
    }
    let word = match signal {
        Signal::STOP => "stop",
        Signal::CONT => "cont",
        _ => "kill",
    };
    let argv = drop_to(
        uid,
        uid,
        [
            exe.as_os_str().to_owned(),
            SIGNAL.into(),
            process.pid.to_string().into(),
            process.start.to_string().into(),
            word.into(),
        ],
    );
    Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

struct Entry {
    pid: u32,
    stat: Stat,
    /// The real uid, which decides who may signal it.
    uid: u32,
}

fn table(procs: &Procs) -> Result<Vec<Entry>, ProcError> {
    let mut entries = Vec::new();
    for pid in procs.pids()? {
        if let Some(stat) = procs.stat(pid)?
            && let Some(status) = procs.status(pid)?
        {
            let uid = status.uid[0];
            entries.push(Entry { pid, stat, uid });
        }
    }
    Ok(entries)
}

/// `roots` and everything below them.
fn below(table: &[Entry], roots: impl IntoIterator<Item = u32>) -> HashSet<u32> {
    let mut found: HashSet<u32> = roots.into_iter().collect();
    loop {
        let before = found.len();
        for entry in table {
            if found.contains(&entry.stat.ppid) {
                found.insert(entry.pid);
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

/// What is never a member: serve and what is below it, `own`, what is below it and its ancestors,
/// and process 1.
fn spared(procs: &Procs, state: &Path, table: &[Entry], own: u32) -> Result<HashSet<u32>, String> {
    let serve = procs.serve(state).map_err(|e| e.to_string())?;
    let mut spared = below(table, std::iter::once(own).chain(serve.map(|p| p.pid)));
    let mut next = own;
    while let Some(entry) = table.iter().find(|e| e.pid == next) {
        next = entry.stat.ppid;
        spared.insert(next);
    }
    spared.insert(1);
    Ok(spared)
}

/// The members of the run other than itself. `seen` holds the process groups and sessions of the
/// members found so far, so that an orphan is still found when its parent is gone.
fn members<'a>(
    table: &'a [Entry],
    run: ProcessId,
    spared: &HashSet<u32>,
    seen: &mut BTreeSet<i32>,
) -> Vec<&'a Entry> {
    let mut found = HashSet::from([run.pid]);
    let mut members = Vec::new();
    loop {
        let before = members.len();
        for entry in table {
            let ids = [entry.stat.pgrp, entry.stat.session];
            if spared.contains(&entry.pid)
                // Nothing older than the run is of the run.
                || entry.stat.start < run.start
                || !(found.contains(&entry.stat.ppid) || ids.iter().any(|id| seen.contains(id)))
                || !found.insert(entry.pid)
            {
                continue;
            }
            seen.extend(ids.into_iter().filter(|id| *id > 0));
            members.push(entry);
        }
        if members.len() == before {
            return members;
        }
    }
}

/// Where `stop-check` looks, who it is, and which run it was asked for.
struct Unit<'a> {
    record: &'a Path,
    procs: Procs,
    state: &'a Path,
    own: u32,
    /// `--saved-as`; without it, whichever run is recorded.
    saved_as: Option<&'a str>,
    harness: serve::Harness,
}

fn alive(procs: &Procs, process: ProcessId) -> Result<bool, String> {
    procs.is_alive(process).map_err(|e| e.to_string())
}

/// What is spared now, and the processes there are.
fn look(unit: &Unit<'_>) -> Result<(Vec<Entry>, HashSet<u32>), String> {
    let table = table(&unit.procs).map_err(|e| e.to_string())?;
    let spared = spared(&unit.procs, unit.state, &table, unit.own)?;
    Ok((table, spared))
}

/// Ends the proven, running `run`. `true` when nothing of it is left.
fn end(
    unit: &Unit<'_>,
    run: ProcessId,
    uid: u32,
    signal: &mut Signaller<'_>,
    say: &mut dyn FnMut(String),
) -> Result<bool, String> {
    // What cannot be told (serve's pid file, say) fails here, before anything is touched.
    look(unit)?;
    if !signal(run, uid, Signal::STOP) && alive(&unit.procs, run)? {
        return Err(format!("pid {} could not be stopped", run.pid));
    }
    end_stopped(unit, run, uid, signal, say).map_err(|why| {
        // Never left frozen. What is safe to end can no longer be told.
        signal(run, uid, Signal::CONT);
        format!("{why}; the check run was sent SIGCONT")
    })
}

fn end_stopped(
    unit: &Unit<'_>,
    run: ProcessId,
    uid: u32,
    signal: &mut Signaller<'_>,
    say: &mut dyn FnMut(String),
) -> Result<bool, String> {
    let procs = &unit.procs;
    // The run leads its session.
    let mut seen = BTreeSet::from([i32::try_from(run.pid).map_err(|e| e.to_string())?]);
    let mut ended = BTreeSet::new();
    // By uid too: a member can change it between the look and the signal, and is then tried again.
    let mut unreached = BTreeSet::new();
    let still = loop {
        // Looked for anew each time: a member can start serve until it is ended.
        let (table, spared) = look(unit)?;
        let (failed, left): (Vec<_>, Vec<_>) = members(&table, run, &spared, &mut seen)
            .into_iter()
            .filter(|e| e.stat.is_running())
            .partition(|e| unreached.contains(&(e.pid, e.stat.start, e.uid)));
        if left.is_empty() {
            break failed.iter().map(|e| (e.pid, e.uid)).collect::<Vec<_>>();
        }
        for entry in left {
            let process = ProcessId {
                pid: entry.pid,
                start: entry.stat.start,
            };
            if signal(process, entry.uid, Signal::KILL) {
                ended.insert(entry.pid);
            } else if alive(procs, process)? {
                unreached.insert((entry.pid, entry.stat.start, entry.uid));
            }
        }
        thread::sleep(POLL);
    };
    // Never the command line, which can hold secrets.
    for (pid, uid) in &still {
        say(format!(
            "stop-check: pid {pid} (uid {uid}) could not be signalled and still runs"
        ));
    }
    if !signal(run, uid, Signal::KILL) && alive(procs, run)? {
        return Err(format!("pid {} could not be ended", run.pid));
    }
    let mut failed = None;
    wait_until(
        || match alive(procs, run) {
            Ok(alive) => !alive,
            Err(error) => {
                failed = Some(error);
                true
            }
        },
        || true,
    );
    if let Some(error) = failed {
        return Err(error);
    }
    say(format!(
        "stop-check: ended the check run pid {} and {} other process(es)",
        run.pid,
        ended.len()
    ));
    Ok(still.is_empty())
}

/// `true` when no run that was asked for, and nothing of one, is left.
fn stop_check(
    unit: &Unit<'_>,
    serve: &mut dyn Serve,
    signal: &mut Signaller<'_>,
    say: &mut dyn FnMut(String),
) -> Result<bool, String> {
    let io = |e: io::Error| format!("cannot use {}: {e}", unit.record.display());
    let proc = |e: ProcError| e.to_string();
    let none = "stop-check: no check run is recorded";
    let Some(file) = check_record::open(unit.record, false).map_err(io)? else {
        say(none.to_owned());
        return Ok(true);
    };
    let recorded = check_record::read(&file).map_err(io)?;
    let running = match &recorded {
        Some(recorded) => unit.procs.is_alive(recorded.process).map_err(proc)?,
        None => false,
    };
    let wanted = unit
        .saved_as
        .map(|path| check_record::saved_field(Some(path)));
    if let Some(recorded) = &recorded
        && wanted.is_some_and(|wanted| wanted != recorded.saved_as)
    {
        say(if running {
            "stop-check: another check run is going; it is left alone".to_owned()
        } else {
            "stop-check: the recorded check run is another one; it is left alone".to_owned()
        });
        return Ok(true);
    }
    let Some(Recorded {
        process,
        mode,
        started,
        ..
    }) = recorded.clone().filter(|_| running)
    else {
        let Some(_held) = check_record::lock(&file).map_err(io)? else {
            return Err(
                "a check run holds the lock and has not written its record; run stop-check again"
                    .to_owned(),
            );
        };
        let Some(gone) = recorded else {
            say(none.to_owned());
            return Ok(true);
        };
        let process = gone.process;
        say(format!(
            "stop-check: the recorded check run (pid {}) is gone",
            process.pid
        ));
        let pids = check_record::survivors(&unit.procs, process).map_err(proc)?;
        if pids.is_empty() {
            return after(unit, &file, &gone, serve, signal, say);
        }
        say(format!(
            "stop-check: processes of its session still run (pids {pids:?}); they cannot be \
             proven to be its, so none is signalled: `down` and then `up` is the way out"
        ));
        return Ok(false);
    };
    // Its session is taken for its own below, so it must lead it.
    let leads = unit.procs.stat(process.pid).map_err(proc)?;
    if !leads.is_some_and(|s| u32::try_from(s.session).is_ok_and(|s| s == process.pid)) {
        return Err(format!(
            "pid {} does not lead its session; not touching it",
            process.pid
        ));
    }
    let Some(status) = unit.procs.status(process.pid).map_err(proc)? else {
        return Err(format!(
            "pid {} just ended; run stop-check again",
            process.pid
        ));
    };
    say(format!(
        "stop-check: ending the check run pid {} (mode {mode}, started {started})",
        process.pid
    ));
    // With something left, the record stays: the next `run` then refuses.
    if !end(unit, process, status.uid[0], signal, say)? {
        return Ok(false);
    }
    let Some(_held) = check_record::lock(&file).map_err(io)? else {
        return Err("a check run holds the lock; run stop-check again".to_owned());
    };
    // Read again: the run may have added to it until it was stopped.
    match check_record::read(&file).map_err(io)? {
        Some(recorded) => after(unit, &file, &recorded, serve, signal, say),
        None => Ok(true),
    }
}

/// What is left once the check run itself is gone; the record is cleared when all of it is done.
/// The caller holds the lock.
fn after(
    unit: &Unit<'_>,
    file: &File,
    gone: &Recorded,
    serve: &mut dyn Serve,
    signal: &mut Signaller<'_>,
    say: &mut dyn FnMut(String),
) -> Result<bool, String> {
    let clean = serve::end_runs(unit, gone, serve, signal, say).map_err(serve::way_out)?;
    if clean {
        file.set_len(0)
            .map_err(|e| format!("cannot clear {}: {e}", unit.record.display()))?;
    }
    Ok(clean)
}

/// [`INNER`].
pub(crate) fn inner(saved_as: Option<&str>) -> u8 {
    let unit = Unit {
        record: Path::new(check_record::PATH),
        procs: Procs::default(),
        state: Path::new(STATE),
        own: std::process::id(),
        saved_as,
        harness: serve::HARNESS,
    };
    let done = std::env::current_exe()
        .map_err(|e| format!("cannot find this program: {e}"))
        .and_then(|exe| {
            stop_check(
                &unit,
                &mut Real { exe: &exe },
                &mut |process, uid, signal| signal_as(&exe, process, uid, signal),
                &mut |line| println!("{line}"),
            )
        });
    match done {
        Ok(clean) => u8::from(!clean),
        Err(why) => {
            println!("stop-check: {why}");
            1
        }
    }
}

/// `stop-check`: [`INNER`] with the same arguments under the hang guard, every line redacted.
pub(crate) fn run(args: &[String], out: &mut dyn io::Write) -> u8 {
    let redactor = Redactor::default();
    let mut output = Output::new(&redactor, out);
    let mut inner = vec![INNER.to_owned()];
    inner.extend_from_slice(args);
    stop::guarded(&inner, &mut output)
}

#[cfg(test)]
mod tests;
