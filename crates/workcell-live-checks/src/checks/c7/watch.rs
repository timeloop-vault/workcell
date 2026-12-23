//! Check 7, items E, F and H: a real `hello` run, watched from its start until it has ended and
//! its processes and session directory are gone.
//!
//! There is no time limit: the watch ends with the run, or with serve. A run that leaves a process
//! or (when it completed) its session directory behind ends in the parent's hang guard, after the
//! evidence line that says what was awaited. A process that lives shorter than one pass can be
//! missed; the evidence says how many passes and samples were made.
//!
//! An attempt is retried only while item E or H saw nothing to judge. A failure in any attempt is
//! final.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::fixed::{CAPTURED_SETTINGS, RUNS, STATE};
use super::helper;
use super::tree::{
    HARNESS_UID, Map, Maps, Proc, Snapshot, holds_caps, is_bwrap_name, is_harness_name,
};
use crate::api::{Api, ApiError, RunState, SERVE_PORT};
use crate::checks::{API_TOKEN_FILE, CheckContext};
use crate::http::HttpError;
use crate::identity::Identity;
use crate::items::{ItemState, Items};
use crate::procs::{IdMap, ProcessId, Procs};
use crate::settings::{Bed, Mode};

const WORKFLOW: &str = "hello";
const DB: &str = "/var/lib/wce2e/db";
const GATEWAY_UID: u32 = 1001;
const SERVE_UID: u32 = 1002;
const ATTEMPTS: u32 = 3;
/// The pause between two passes. It limits nothing.
const INTERVAL: Duration = Duration::from_millis(60);
/// The state of the run, the fd tables and the session directory are read every this many passes;
/// the processes on every pass.
const SLOW: u64 = 8;
/// How many lines of one kind of evidence are printed.
const PROCESS_LINES: usize = 40;
const FD_LINES: usize = 80;

/// What the last attempt left for item D.
pub(super) struct Watched {
    /// The id of the run of the last attempt.
    pub run_id: String,
    /// The engine's `srt-settings.json` of that run, if it was copied while the run was live.
    pub settings_copy: Option<PathBuf>,
}

/// One set of ids, capabilities and, for a holder of capabilities, id maps of a process.
#[derive(Clone, PartialEq)]
struct Sample {
    name: String,
    uid: [u32; 4],
    gid: [u32; 4],
    /// Inheritable, permitted, effective and ambient.
    caps: [u64; 4],
    holds_caps: bool,
    no_new_privs: bool,
    maps: Option<Maps>,
}

/// Why the capabilities of a sample are accepted or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holding {
    /// Both maps are one line that maps only the harness id.
    HarnessOnly,
    /// A map that is empty or was lost with its process, under the harness ids and `NoNewPrivs`.
    NoMap,
    Refused,
}

impl Sample {
    fn has_harness_ids(&self) -> bool {
        self.uid == [HARNESS_UID; 4] && self.gid == [HARNESS_UID; 4]
    }

    /// Capabilities apply to the user namespace of the process. They are harmless only when that
    /// namespace maps nothing but the harness id of this one.
    ///
    /// A namespace whose map is not written yet (empty), or a process that ended before its map was
    /// read, is accepted only when the sample has all ids 1000 and `NoNewPrivs` 1. That is safe: an
    /// empty map maps no id, so no capability in that namespace reaches any uid or gid outside;
    /// unprivileged, the process can only map its own id 1000; and `NoNewPrivs` blocks
    /// `newuidmap` and `newgidmap`, which could write a wider map for it. A map that appears later
    /// is another sample and is judged like any other.
    fn holding(&self) -> Holding {
        let Some(maps) = &self.maps else {
            return Holding::Refused;
        };
        let mut no_map = false;
        for map in maps {
            match map {
                Map::Lost => no_map = true,
                Map::Lines(lines) if lines.is_empty() => no_map = true,
                Map::Lines(lines) if map_is_harness_only(lines) => {}
                Map::Lines(_) | Map::Unreadable => return Holding::Refused,
            }
        }
        match no_map {
            false => Holding::HarnessOnly,
            true if self.has_harness_ids() && self.no_new_privs => Holding::NoMap,
            true => Holding::Refused,
        }
    }
}

/// Exactly one line, whose outer id is the harness id and whose length is 1: `1000 1000 1` and
/// `0 1000 1`. The inner id does not matter.
fn map_is_harness_only(map: &[IdMap]) -> bool {
    matches!(map, [line] if line.outside == HARNESS_UID && line.count == 1)
}

fn map_text(map: &Map) -> String {
    match map {
        Map::Unreadable => "unreadable".into(),
        Map::Lost => "lost (process ended)".into(),
        Map::Lines(lines) if lines.is_empty() => "empty".into(),
        Map::Lines(lines) => lines
            .iter()
            .map(|m| format!("{} {} {}", m.inside, m.outside, m.count))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// The two maps of a sample as evidence.
fn maps_text(maps: Option<&Maps>) -> [String; 2] {
    maps.map_or_else(
        || ["not read".into(), "not read".into()],
        |[uid, gid]| [map_text(uid), map_text(gid)],
    )
}

/// Every sample of every process of the run, and the strangers under the gateway and serve uids.
struct Recorder {
    run_id: String,
    own: u32,
    serve: ProcessId,
    /// By pid and start time: the distinct samples, in the order seen.
    tree: BTreeMap<(u32, u64), Vec<Sample>>,
    /// By pid and start time: name, real uid and parent.
    odd: BTreeMap<(u32, u64), (String, u32, u32)>,
    unread: BTreeSet<String>,
    passes: u64,
    samples: u64,
    /// Samples of capability holders accepted without a map.
    no_map: u64,
}

impl Recorder {
    fn new(run_id: &str, own: u32, serve: ProcessId) -> Self {
        Self {
            run_id: run_id.into(),
            own,
            serve,
            tree: BTreeMap::new(),
            odd: BTreeMap::new(),
            unread: BTreeSet::new(),
            passes: 0,
            samples: 0,
            no_map: 0,
        }
    }

    /// Takes one snapshot and returns the processes of the run in it.
    fn pass<'a>(&mut self, snapshot: &'a Snapshot) -> Vec<&'a Proc> {
        self.passes += 1;
        self.unread.extend(snapshot.unread.iter().cloned());
        let known = self.tree.keys().copied().collect();
        let tree = snapshot.run_tree(&self.run_id, self.own, &known);
        for process in &tree {
            self.samples += 1;
            let status = &process.status;
            let sample = Sample {
                name: status.name.clone(),
                uid: status.uid,
                gid: status.gid,
                caps: [
                    status.cap_inh,
                    status.cap_prm,
                    status.cap_eff,
                    status.cap_amb,
                ],
                holds_caps: holds_caps(status),
                no_new_privs: status.no_new_privs,
                maps: process.maps.clone(),
            };
            if sample.holds_caps && sample.holding() == Holding::NoMap {
                self.no_map += 1;
            }
            let held = self
                .tree
                .entry((process.id.pid, process.id.start))
                .or_default();
            if !held.contains(&sample) {
                held.push(sample);
            }
        }
        let mine = snapshot.descendants(self.own);
        for process in snapshot.procs.iter().filter(|p| !mine.contains(&p.id.pid)) {
            let status = &process.status;
            let gateway = status.uid.contains(&GATEWAY_UID) && status.name != "agentgateway";
            // serve's own short-lived helpers are its children, before they drop or exec.
            let serve = status.uid.contains(&SERVE_UID)
                && status.name != "workcell"
                && status.ppid != self.serve.pid;
            if gateway || serve {
                let uid = if gateway { GATEWAY_UID } else { SERVE_UID };
                self.odd.insert(
                    (process.id.pid, process.id.start),
                    (status.name.clone(), uid, status.ppid),
                );
            }
        }
        tree
    }

    fn seen(&self, predicate: impl Fn(&str) -> bool) -> bool {
        self.tree.values().flatten().any(|s| predicate(&s.name))
    }
}

/// The fd tables of srt and the harness, over all passes.
#[derive(Default)]
struct FdRecord {
    /// Pid, fd and target of every table that was read.
    seen: BTreeSet<(u32, u32, String)>,
    /// What each pid whose table was read was.
    who: BTreeMap<u32, String>,
    /// Passes in which the whole table of an srt process was read.
    srt_samples: u64,
    srt_failures: u64,
    harness_denied: BTreeSet<u32>,
    /// The socket inodes that listen on serve's port.
    listening: BTreeSet<u64>,
}

impl FdRecord {
    /// Takes what the fd helper printed for one process. `false` when the table is not whole: it
    /// holds no fd, or one whose target may not be read.
    fn add(&mut self, pid: u32, role: &str, printed: Result<String, String>) -> bool {
        let mut whole = true;
        let mut read = 0;
        for line in printed.unwrap_or_default().lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            match fields.as_slice() {
                ["F", fd, target] => {
                    let Ok(fd) = fd.parse() else {
                        whole = false;
                        continue;
                    };
                    let target = target.strip_suffix(" (deleted)").unwrap_or(target);
                    self.seen.insert((pid, fd, target.to_owned()));
                    read += 1;
                }
                _ => whole = false,
            }
        }
        if read > 0 {
            self.who.insert(pid, role.to_owned());
        }
        whole && read > 0
    }
}

/// The listening inodes on `port` in `/proc/net/tcp` text.
fn listening_inodes(text: &str, port: u16) -> impl Iterator<Item = u64> + '_ {
    let port = format!("{port:04X}");
    text.lines().skip(1).filter_map(move |line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let listens = fields.len() > 9
            && fields[3] == "0A"
            && fields[1].split_once(':').is_some_and(|(_, p)| p == port);
        fields.get(9).filter(|_| listens)?.parse().ok()
    })
}

/// One entry of the session directory: owner, group, mode and whether it is a directory.
#[derive(Clone, Copy)]
struct Entry {
    uid: u32,
    gid: u32,
    mode: u32,
    directory: bool,
}

impl Entry {
    /// The serve uid has the harness group: a directory the harness owns can be emptied by it
    /// only with group rwx.
    fn needs_the_cleanup_drop(self) -> bool {
        self.directory && self.uid == HARNESS_UID && self.mode & 0o070 != 0o070
    }
}

/// The session directory as the serve uid saw it while the run was live.
#[derive(Default)]
struct Session {
    entries: BTreeMap<String, Entry>,
    denied: BTreeSet<String>,
}

impl Session {
    fn add(&mut self, listing: &str) {
        for line in listing.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            match fields.as_slice() {
                ["E", uid, gid, mode, kind, path] => {
                    let numbers = (uid.parse(), gid.parse(), u32::from_str_radix(mode, 8));
                    if let (Ok(uid), Ok(gid), Ok(mode)) = numbers {
                        let directory = *kind == "d";
                        let entry = Entry {
                            uid,
                            gid,
                            mode,
                            directory,
                        };
                        self.entries.insert((*path).to_owned(), entry);
                    }
                }
                ["D" | "U", path] => {
                    self.denied.insert((*path).to_owned());
                }
                _ => {}
            }
        }
    }
}

/// How the watch of one run ended.
enum End {
    /// The last state the API gave.
    State(RunState),
    /// serve ended before the run did.
    ServeGone,
    /// The API did not start or show the run.
    Api(String),
}

impl End {
    fn word(&self) -> &'static str {
        match self {
            Self::State(RunState::Running) => "running",
            Self::State(RunState::Completed) => "completed",
            Self::State(RunState::Failed) => "failed",
            Self::State(RunState::Interrupted) => "interrupted",
            Self::ServeGone | Self::Api(_) => "unreachable",
        }
    }

    fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if let Self::Api(error) = self {
            problems.push(error.clone());
        }
        if !matches!(self, Self::State(RunState::Completed)) {
            problems.push(format!(
                "the run ended in state {}, not completed",
                self.word()
            ));
        }
        problems
    }
}

/// Whether the run directory is there after the run.
#[derive(Clone, PartialEq)]
pub(super) enum Directory {
    Gone,
    Present,
    Unreadable(String),
}

impl Directory {
    pub fn look(path: &Path) -> Self {
        match std::fs::symlink_metadata(path) {
            Ok(_) => Self::Present,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::Gone,
            Err(error) => Self::Unreadable(error.to_string()),
        }
    }
}

type Judged = (ItemState, String);

/// What item E saw that must not be, in any sample.
fn violations(record: &Recorder, end: &End) -> Vec<String> {
    let mut problems = Vec::new();
    let bad = |predicate: &dyn Fn(&Sample) -> bool| {
        record
            .tree
            .values()
            .filter_map(|samples| samples.iter().find(|s| predicate(s)))
            .collect::<Vec<_>>()
    };
    let ids = bad(&|s| !s.has_harness_ids());
    if !ids.is_empty() {
        let names = ids
            .iter()
            .map(|s| format!("{}:{}/{}", s.name, s.uid[0], s.gid[0]));
        problems.push(format!(
            "{} process(es) not uid/gid 1000 ({})",
            ids.len(),
            names.collect::<Vec<_>>().join(", ")
        ));
    }
    let caps = bad(&|s| s.holds_caps && s.holding() == Holding::Refused);
    if !caps.is_empty() {
        let names = caps.iter().map(|s| {
            let [inh, prm, eff, amb] = s.caps;
            let [uid_map, gid_map] = maps_text(s.maps.as_ref());
            format!(
                "{}:inh={inh:016x},prm={prm:016x},eff={eff:016x},amb={amb:016x},uid_map=\"{uid_map}\",gid_map=\"{gid_map}\"",
                s.name
            )
        });
        problems.push(format!(
            "{} process(es) with capabilities outside a namespace mapping only the harness id ({})",
            caps.len(),
            names.collect::<Vec<_>>().join(", ")
        ));
    }
    if !record.odd.is_empty() {
        let names = record.odd.values().map(|(n, uid, _)| format!("{n}:{uid}"));
        problems.push(format!(
            "unexpected uid 1001/1002 process(es): {}",
            names.collect::<Vec<_>>().join(", ")
        ));
    }
    problems.extend(end.problems());
    problems
}

/// What item E needs to have seen and did not.
fn missing(record: &Recorder, mode: Mode) -> Vec<String> {
    let mut missing = Vec::new();
    if record.tree.is_empty() {
        missing.push("no process of the run".to_owned());
    }
    if !record.seen(|n| is_harness_name(n, mode)) {
        missing.push(format!("no {} (harness) process", mode.word()));
    }
    if !record.seen(is_bwrap_name) {
        missing.push("no bwrap process".to_owned());
    }
    if !record.unread.is_empty() {
        let few: Vec<&str> = record.unread.iter().take(5).map(String::as_str).collect();
        missing.push(format!("not all of /proc ({})", few.join(", ")));
    }
    missing
}

/// Item E: every process of the run has the harness ids and no capability that reaches further,
/// and no stranger runs as the gateway or serve.
fn judge_e(record: &Recorder, mode: Mode, bed: Bed, end: &End) -> Judged {
    let problems = violations(record, end);
    if !problems.is_empty() {
        return (ItemState::Failed, problems.join("; "));
    }
    let missing = missing(record, mode);
    if !missing.is_empty() {
        let detail = format!(
            "the samples caught {} (run state {}; the run was too short or the processes were not \
             visible)",
            missing.join(" and "),
            end.word()
        );
        return (ItemState::NotObserved, detail);
    }

    // Only a pod has a user namespace of its own around the bed.
    let (zero_in, beyond) = match bed {
        Bed::Pod => ("in the pod user namespace", "over the pod"),
        Bed::Container => ("in the container", "over the container"),
    };
    let names: BTreeSet<&str> = record.tree.values().flatten().map(|s| &*s.name).collect();
    let holders: BTreeSet<String> = record
        .tree
        .iter()
        .flat_map(|((pid, _), samples)| samples.iter().map(move |s| (pid, s)))
        .filter(|(_, s)| s.holds_caps)
        .map(|(pid, s)| {
            let [uid_map, gid_map] = maps_text(s.maps.as_ref());
            format!(
                "pid {pid} {} (uid_map \"{uid_map}\", gid_map \"{gid_map}\")",
                s.name
            )
        })
        .collect();
    let holders = if holders.is_empty() {
        String::new()
    } else {
        format!(
            "; capabilities held only by {}, each in a namespace whose uid_map and gid_map are one \
             line of length 1 from the harness id (rule: capabilities only where nothing but 1000 \
             is mapped), no capability {beyond}; {} sample(s) accepted without a map (empty, \
             or lost with the process; uid/gid 1000 and NoNewPrivs 1)",
            holders.into_iter().collect::<Vec<_>>().join(", "),
            record.no_map
        )
    };
    let detail = format!(
        "{} process(es) of the run ({}; a harness and a bwrap process among them) all uid/gid \
         1000, run state completed; CapInh, CapPrm, CapEff and CapAmb zero {zero_in}\
         {holders}; no other uid 1001 process than agentgateway, no 1002 process except \
         workcell serve and its own children",
        record.tree.len(),
        names.into_iter().collect::<Vec<_>>().join(", ")
    );
    (ItemState::Ok, detail)
}

/// Whether fd target `target` is one of serve's own things.
fn denied_target(target: &str, listening: &BTreeSet<u64>) -> bool {
    let socket = target
        .strip_prefix("socket:[")
        .and_then(|t| t.strip_suffix(']'))
        .and_then(|inode| inode.parse().ok());
    target.starts_with(DB)
        || target.starts_with(STATE)
        || target.contains("workcell.db")
        // The kernel's name of a file, not a name chosen by a person: the case is as written.
        || target.as_bytes().ends_with(b".log")
        || socket.is_some_and(|inode| listening.contains(&inode))
}

/// Whether the harness side may hold `target`: a pipe, socket or anonymous inode, a file of the
/// run's session directory or a plain device.
fn listed_target(target: &str, run_dir: &str) -> bool {
    ["pipe:", "socket:", "anon_inode:"]
        .iter()
        .any(|kind| target.starts_with(kind))
        || target == run_dir
        || target
            .strip_prefix(run_dir)
            .is_some_and(|rest| rest.starts_with('/'))
        || target
            .strip_prefix("/dev/")
            .is_some_and(|device| ["null", "zero", "urandom", "random", "tty"].contains(&device))
}

/// Item H: nothing of serve's is among the fds above 2 of srt and the harness.
fn judge_h(fds: &FdRecord, run_dir: &str) -> Judged {
    let above: Vec<&(u32, u32, String)> = fds.seen.iter().filter(|(_, fd, _)| *fd > 2).collect();
    let line = |(pid, fd, target): &(u32, u32, String)| format!("pid {pid} fd {fd} -> {target}");
    let flagged: Vec<String> = above
        .iter()
        .filter(|(_, _, t)| denied_target(t, &fds.listening))
        .map(|f| line(f))
        .collect();
    if !flagged.is_empty() {
        let detail = format!(
            "{} inherited fd(s) on the deny-list (serve's database, a log, state/, db/, serve's \
             listening socket): {}",
            flagged.len(),
            flagged.join("; ")
        );
        return (ItemState::Failed, detail);
    }
    let unlisted: Vec<String> = above
        .iter()
        .filter(|(_, _, t)| !listed_target(t, run_dir))
        .map(|f| line(f))
        .collect();
    if !unlisted.is_empty() {
        let detail = format!(
            "{} fd(s) above 2 that are neither a pipe, socket or anonymous inode, nor under the \
             session directory, nor a plain device: {}",
            unlisted.len(),
            unlisted.join("; ")
        );
        return (ItemState::Failed, detail);
    }
    if fds.srt_samples == 0 {
        let detail = format!(
            "the fd table of the run's srt process could not be listed while the harness was alive \
             ({} failed attempt(s))",
            fds.srt_failures
        );
        return (ItemState::NotObserved, detail);
    }
    if fds.listening.is_empty() {
        let detail = format!(
            "no listening socket of serve was found on port {SERVE_PORT}, so an inherited one \
             could not be recognised"
        );
        return (ItemState::NotObserved, detail);
    }
    let detail = format!(
        "{} fd target(s) above 2 over {} sample(s): none points at serve's database, a log file, \
         state/ or db/, or serve's listening socket; every one is a pipe, socket or anonymous \
         inode, a file under the session directory, or /dev/null-like",
        above.len(),
        fds.srt_samples
    );
    (ItemState::Ok, detail)
}

/// Item F: the session directory was populated, the run completed and the directory is gone.
fn judge_f(session: &Session, end: &End, after: &Directory) -> Judged {
    let mut problems = Vec::new();
    if session.entries.is_empty() {
        problems.push("the session directory was never seen with an entry during the run".into());
    }
    problems.extend(end.problems());
    match after {
        Directory::Gone => {}
        Directory::Present => problems.push("the run directory is still there".into()),
        Directory::Unreadable(why) => problems.push(format!(
            "it cannot be told whether the run directory is gone ({why})"
        )),
    }
    if !problems.is_empty() {
        return (ItemState::Failed, problems.join("; "));
    }
    let count = session.entries.len();
    let drop = session
        .entries
        .values()
        .filter(|e| e.needs_the_cleanup_drop())
        .count();
    let drop = if drop == 0 {
        "none of the entries seen needed the cleanup drop".into()
    } else {
        format!(
            "{drop} entry(ies) were not removable by uid 1002 alone, so the cleanup drop did work"
        )
    };
    let detail = format!(
        "the run directory was seen with {count} entr{} during the run, the run completed, and \
         the directory is gone afterwards; {drop}",
        if count == 1 { "y" } else { "ies" }
    );
    (ItemState::Ok, detail)
}

/// Files E, F and H across the attempts. A failure is final (`Items::settle` never clears it).
/// E and H pass only from one and the same attempt that saw both.
#[derive(Default)]
struct Attempts {
    /// Whether an attempt saw both E and H.
    both_seen: bool,
    /// What E and H said in the last attempt.
    last: Option<[Judged; 2]>,
}

const RETRIED: [&str; 2] = ["E", "H"];

impl Attempts {
    /// Returns the evidence lines of this attempt.
    fn file(&mut self, items: &mut Items, [e, f, h]: [Judged; 3]) -> Vec<String> {
        let mut lines = vec![items.settle("F", f.0, &f.1)];
        let retried = [e, h];
        let both = retried.iter().all(|j| j.0 != ItemState::NotObserved);
        for (name, (state, detail)) in RETRIED.into_iter().zip(&retried) {
            if both || *state == ItemState::Failed {
                lines.push(items.settle(name, *state, detail));
            } else if *state == ItemState::NotObserved {
                lines.push(format!("{name} not observed: {detail}"));
            } else {
                lines.push(format!(
                    "{name} seen, but not both E and H in this attempt: {detail}"
                ));
            }
        }
        self.both_seen |= both;
        self.last = Some(retried);
        lines
    }

    fn done(&self) -> bool {
        self.both_seen
    }

    /// Without an attempt that saw both, the last one is judged, and what it did not see fails: the
    /// run was there to be seen.
    fn finish(self, items: &mut Items) -> Vec<String> {
        let mut lines = Vec::new();
        let Some(last) = self.last.filter(|_| !self.both_seen) else {
            return lines;
        };
        for (name, (state, detail)) in RETRIED.into_iter().zip(last) {
            let (state, detail) = if state == ItemState::NotObserved {
                let detail = format!("NOT OBSERVED after {ATTEMPTS} attempts: {detail}");
                (ItemState::Failed, detail)
            } else {
                (state, detail)
            };
            lines.push(items.settle(name, state, &detail));
        }
        lines
    }
}

/// Everything one attempt gathered.
struct Gathered {
    record: Recorder,
    fds: FdRecord,
    session: Session,
    end: End,
    after: Directory,
    settings_copied: bool,
}

pub(super) fn refused(error: &ApiError, call: &str, expected: u16) -> String {
    match error {
        ApiError::Status { status, code } => {
            let code = if code.is_empty() {
                String::new()
            } else {
                format!(" ({code})")
            };
            format!("{call}: HTTP {status}, not {expected}{code}")
        }
        other => format!("{call}: {other}"),
    }
}

fn read_listening(fds: &mut FdRecord) {
    // An unreadable table leaves the set empty, which item H does not pass with.
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let text = std::fs::read_to_string(table).unwrap_or_default();
        fds.listening.extend(listening_inodes(&text, SERVE_PORT));
    }
}

/// One look at the fd tables of every srt and harness process of the run.
fn sample_fds(fds: &mut FdRecord, tree: &[&Proc], serve: ProcessId, mode: Mode) {
    let mut whole_srt = false;
    for process in tree {
        let srt = process.is_srt(serve);
        if !srt && !process.is_harness(mode) {
            continue;
        }
        let pid = process.id.pid;
        let role = if srt { "srt" } else { "harness" };
        let role = format!("{role} {}", process.status.name);
        let printed = helper::call(Identity::Harness, helper::FDS, &[&pid.to_string()]);
        let whole = fds.add(pid, &role, printed);
        match (srt, whole) {
            (true, true) => whole_srt = true,
            (true, false) => fds.srt_failures += 1,
            (false, false) => {
                fds.harness_denied.insert(pid);
            }
            (false, true) => {}
        }
    }
    if whole_srt {
        fds.srt_samples += 1;
    }
}

/// Lists the session directory as the serve uid, and keeps a copy of the settings the engine
/// wrote: the directory is gone after the run.
fn sample_session(gathered: &mut Gathered, run_dir: &str) {
    if Directory::look(Path::new(run_dir)) != Directory::Present {
        return;
    }
    if !gathered.settings_copied {
        let from = format!("{run_dir}/coder/srt-settings.json");
        gathered.settings_copied =
            helper::call(Identity::Serve, helper::COPY, &[&from, CAPTURED_SETTINGS]).is_ok();
    }
    match helper::call(Identity::Serve, helper::LIST, &[run_dir]) {
        Ok(listing) => gathered.session.add(&listing),
        Err(why) => {
            gathered.session.denied.insert(why);
        }
    }
}

/// Samples until the run has ended and left nothing behind, or serve is gone.
fn follow(context: &mut CheckContext<'_>, api: &Api, gathered: &mut Gathered, run_dir: &str) {
    let procs = Procs::default();
    let mode = context.settings.mode;
    let serve = gathered.record.serve;
    let mut ended = false;
    let mut announced = false;
    loop {
        // Looked at before the snapshot, so that the last pass is after serve's end.
        let serve_gone = matches!(procs.is_alive(serve), Ok(false));
        let pass = gathered.record.passes;
        let snapshot = Snapshot::take(&procs);
        let tree = gathered.record.pass(&snapshot);
        let harness = tree.iter().any(|p| p.is_harness(mode));
        let slow = pass.is_multiple_of(SLOW);
        if harness && (slow || gathered.fds.srt_samples == 0) {
            read_listening(&mut gathered.fds);
            sample_fds(&mut gathered.fds, &tree, serve, mode);
        }
        if slow {
            sample_session(gathered, run_dir);
        }
        if slow && !ended && !serve_gone {
            match api.run(&gathered.record.run_id) {
                Ok(run) => {
                    ended = run.state.is_terminal();
                    gathered.end = End::State(run.state);
                }
                // Asked again while serve lives.
                Err(ApiError::Http(HttpError::NoAnswer(_))) => {}
                Err(error) => {
                    gathered.end = End::Api(refused(&error, "GET /v1/runs/{id}", 200));
                    return;
                }
            }
        }
        if serve_gone {
            if !ended {
                gathered.end = End::ServeGone;
            }
            return;
        }
        if ended {
            // Only a completed run has its directory removed by the engine.
            let completed = matches!(gathered.end, End::State(RunState::Completed));
            let left = completed && Directory::look(Path::new(run_dir)) == Directory::Present;
            if tree.is_empty() && !left {
                return;
            }
            if !announced {
                announced = true;
                announce(context, gathered, &tree, left, run_dir);
            }
        }
        thread::sleep(INTERVAL);
    }
}

/// What is awaited before a wait that only the hang guard ends, and what E, F and H saw so far,
/// which would be lost with it.
fn announce(
    context: &mut CheckContext<'_>,
    gathered: &Gathered,
    tree: &[&Proc],
    directory: bool,
    run_dir: &str,
) {
    let names: Vec<String> = tree
        .iter()
        .map(|p| format!("pid {} {}", p.id.pid, p.status.name))
        .collect();
    let after = Directory::look(Path::new(run_dir));
    let so_far = [
        (
            "E",
            judge_e(
                &gathered.record,
                context.settings.mode,
                context.settings.bed,
                &gathered.end,
            ),
        ),
        ("F", judge_f(&gathered.session, &gathered.end, &after)),
        ("H", judge_h(&gathered.fds, run_dir)),
    ];
    for line in announcement(so_far, &names, directory, run_dir) {
        context.evidence(&line);
    }
}

fn announcement(
    so_far: [(&str, Judged); 3],
    processes: &[String],
    directory: bool,
    run_dir: &str,
) -> Vec<String> {
    let mut lines: Vec<String> = so_far
        .into_iter()
        .map(|(name, (state, detail))| format!("{name} so far ({state:?}): {detail}"))
        .collect();
    let directory = if directory {
        format!(" and for it to remove the session directory {run_dir}")
    } else {
        String::new()
    };
    lines.push(format!(
        "the run ended; waiting for the engine's clean-up: for the processes [{}] to \
         go{directory} (what stays ends in the hang guard, with items D, F and G not judged)",
        processes.join(", ")
    ));
    lines
}

/// Starts `workflow` as run `run_id` with the token serve has now.
pub(super) fn start(
    context: &mut CheckContext<'_>,
    workflow: &str,
    run_id: &str,
) -> Result<Api, String> {
    let token = helper::call(Identity::Serve, helper::TOKEN, &[API_TOKEN_FILE])
        .map_err(|_| "cannot read the API token file as uid 1002".to_owned())?;
    let api = Api::new(SERVE_PORT, &token).map_err(|e| e.to_string())?;
    api.start_run(workflow, run_id, None)
        .map_err(|e| refused(&e, "POST /v1/runs", 202))?;
    context.evidence(&format!("POST /v1/runs ({workflow}, {run_id}): HTTP 202"));
    Ok(api)
}

fn attempt(context: &mut CheckContext<'_>, run_id: &str) -> Gathered {
    let run_dir = format!("{RUNS}/{run_id}");
    let serve = Procs::default().serve(Path::new(STATE));
    // An earlier attempt's copy must never be read as this attempt's.
    if let Err(why) = helper::call(Identity::Serve, helper::REMOVE, &[CAPTURED_SETTINGS]) {
        context.evidence(&why);
    }
    let found = match serve {
        Ok(Some(serve)) => Ok(serve),
        Ok(None) => Err("serve is not running".to_owned()),
        Err(error) => Err(error.to_string()),
    };
    // Pid 0 starts no process, so nothing is taken for serve's child.
    let serve = found.clone().unwrap_or(ProcessId { pid: 0, start: 0 });
    let mut gathered = Gathered {
        record: Recorder::new(run_id, std::process::id(), serve),
        fds: FdRecord::default(),
        session: Session::default(),
        end: End::ServeGone,
        after: Directory::Gone,
        settings_copied: false,
    };
    match found.and_then(|_| start(context, WORKFLOW, run_id)) {
        Ok(api) => follow(context, &api, &mut gathered, &run_dir),
        Err(error) => {
            context.evidence(&format!("error: {error}"));
            gathered.end = End::Api(error);
        }
    }
    gathered.after = Directory::look(Path::new(&run_dir));
    gathered
}

/// The processes, fd tables and session entries of one attempt, as evidence.
fn report(context: &mut CheckContext<'_>, gathered: &Gathered, run_dir: &str) {
    let record = &gathered.record;
    context.evidence(&format!(
        "run {}: state {}; engine srt settings copied: {}; {} pass(es), {} process sample(s)",
        record.run_id,
        gathered.end.word(),
        if gathered.settings_copied {
            "yes"
        } else {
            "no"
        },
        record.passes,
        record.samples
    ));
    report_processes(context, record);
    let fds = &gathered.fds;
    let who: Vec<String> = fds
        .who
        .iter()
        .map(|(p, w)| format!("pid {p} ({w})"))
        .collect();
    context.evidence(&format!(
        "H fd tables read: {}; {} sample(s) of the srt process",
        who.join(", "),
        fds.srt_samples
    ));
    for (pid, fd, target) in fds.seen.iter().take(FD_LINES) {
        let target = target.replace(run_dir, "<run>");
        context.evidence(&format!("H pid {pid} fd {fd} -> {target}"));
    }
    let denied: Vec<String> = fds.harness_denied.iter().map(u32::to_string).collect();
    context.evidence(&format!(
        "H serve's listening socket inode(s): {}; harness process fd targets not all readable \
         (what was read is judged): {}",
        fds.listening.len(),
        if denied.is_empty() {
            "none".into()
        } else {
            denied.join(", ")
        }
    ));
    report_session(context, gathered, run_dir);
}

fn report_processes(context: &mut CheckContext<'_>, record: &Recorder) {
    context.evidence(&format!(
        "E processes of the run observed: {}",
        record.tree.len()
    ));
    for ((pid, _), samples) in record.tree.iter().take(PROCESS_LINES) {
        for s in samples {
            let [inh, prm, eff, amb] = s.caps;
            let [r, e, sv, f] = s.uid;
            let [gr, ge, gs, gf] = s.gid;
            context.evidence(&format!(
                "E pid {pid} {} uid={r}/{e}/{sv}/{f} gid={gr}/{ge}/{gs}/{gf} CapInh={inh:016x} \
                 CapPrm={prm:016x} CapEff={eff:016x} CapAmb={amb:016x}",
                s.name
            ));
        }
    }
    for ((pid, _), (name, uid, ppid)) in record.odd.iter().take(10) {
        context.evidence(&format!(
            "E unexpected process: pid {pid} {name} uid {uid} ppid {ppid}"
        ));
    }
    let own_map = Procs::default().uid_map(record.own).ok().flatten();
    let own_map = own_map.map_or(Map::Unreadable, Map::Lines);
    context.evidence(&format!(
        "E samples of capability holders accepted without a map (empty, or lost with the \
         process; uid/gid 1000 and NoNewPrivs 1): {}",
        record.no_map
    ));
    let holders = record.tree.iter().flat_map(|((pid, _), samples)| {
        let holding = samples.iter().filter(|s| s.holds_caps);
        holding.map(move |s| (pid, s))
    });
    for (pid, s) in holders.take(PROCESS_LINES) {
        let [uid_map, gid_map] = maps_text(s.maps.as_ref());
        context.evidence(&format!(
            "E capability holder: pid {pid} {} uid_map \"{uid_map}\" gid_map \"{gid_map}\" (the \
             reader's own uid_map is \"{}\"): {}",
            s.name,
            map_text(&own_map),
            match s.holding() {
                Holding::HarnessOnly => {
                    "accepted, a namespace mapping only the harness id (length 1)"
                }
                Holding::NoMap => "accepted, no map, uid/gid 1000 and NoNewPrivs 1",
                Holding::Refused => "NOT accepted",
            }
        ));
    }
}

fn report_session(context: &mut CheckContext<'_>, gathered: &Gathered, run_dir: &str) {
    let session = &gathered.session;
    let short = |path: &str| path.replace(run_dir, "<run>");
    context.evidence(&format!(
        "F entries seen under {run_dir} by uid 1002 (during the run): {}",
        session.entries.len()
    ));
    for (path, e) in session.entries.iter().take(25) {
        context.evidence(&format!(
            "F {}:{} {:o} {} {}",
            e.uid,
            e.gid,
            e.mode,
            if e.directory { "d" } else { "f" },
            short(path)
        ));
    }
    let list = |paths: Vec<String>, none: &str| {
        if paths.is_empty() {
            none.to_owned()
        } else {
            paths.join(", ")
        }
    };
    let denied = session.denied.iter().map(|p| short(p)).collect();
    context.evidence(&format!(
        "F paths uid 1002 could not list: {}",
        list(denied, "none")
    ));
    let unremovable = session
        .entries
        .iter()
        .filter(|(_, e)| e.needs_the_cleanup_drop())
        .map(|(p, _)| short(p))
        .collect();
    context.evidence(&format!(
        "F entries uid 1002 could not have removed itself (owner 1000, directory without group \
         rwx): {}",
        list(unremovable, "none seen")
    ));
    let gone = gathered.after == Directory::Gone;
    context.evidence(&format!(
        "F run directory after the run: {}",
        if gone { "gone" } else { "STILL THERE" }
    ));
    if !gone {
        match helper::call(Identity::Serve, helper::LIST, &[run_dir]) {
            Ok(listing) => {
                for line in listing.lines().take(15) {
                    context.evidence(&format!("F left over: {}", short(&line.replace('\t', " "))));
                }
            }
            Err(why) => context.evidence(&why),
        }
    }
}

/// Records items E, F and H into `items`.
pub(super) fn watch(context: &mut CheckContext<'_>, items: &mut Items) -> Watched {
    let mode = context.settings.mode;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let mut attempts = Attempts::default();
    let mut watched = Watched {
        run_id: String::new(),
        settings_copy: None,
    };
    for number in 1..=ATTEMPTS {
        context.evidence(&format!("watch attempt {number}:"));
        let run_id = format!("c7-{stamp:x}-{number}");
        let gathered = attempt(context, &run_id);
        let run_dir = format!("{RUNS}/{run_id}");
        report(context, &gathered, &run_dir);
        let judged = [
            judge_e(&gathered.record, mode, context.settings.bed, &gathered.end),
            judge_f(&gathered.session, &gathered.end, &gathered.after),
            judge_h(&gathered.fds, &run_dir),
        ];
        for line in attempts.file(items, judged) {
            context.evidence(&line);
        }
        watched = Watched {
            run_id,
            settings_copy: gathered
                .settings_copied
                .then(|| PathBuf::from(CAPTURED_SETTINGS)),
        };
        if attempts.done() {
            break;
        }
    }
    for line in attempts.finish(items) {
        context.evidence(&line);
    }
    watched
}

#[cfg(test)]
mod tests {
    use super::super::tree::recorded::{OWN, RUN, SERVE, bed, of_run, proc};
    use super::*;
    use crate::verdict::Status;
    use ItemState::{Failed, NotObserved, Ok as Good};

    const DIR: &str = "/var/lib/wce2e/sessions/runs/c7-test";

    fn map(inside: u32, outside: u32, count: u32) -> IdMap {
        IdMap {
            inside,
            outside,
            count,
        }
    }

    fn completed() -> End {
        End::State(RunState::Completed)
    }

    /// Records the snapshots in order, with `maps` for every capability holder.
    fn record(snapshots: &[Snapshot], maps: &Maps) -> Recorder {
        let mut record = Recorder::new(RUN, OWN, SERVE);
        for snapshot in snapshots {
            let mut procs = snapshot.procs.clone();
            for process in &mut procs {
                process.maps = holds_caps(&process.status).then(|| maps.clone());
            }
            let unread = snapshot.unread.clone();
            record.pass(&Snapshot { procs, unread });
        }
        record
    }

    fn one_line(inside: u32, outside: u32, count: u32) -> Map {
        Map::Lines(vec![map(inside, outside, count)])
    }

    fn harmless() -> Maps {
        [one_line(1000, 1000, 1), one_line(0, 1000, 1)]
    }

    /// The recorded bed with a claude that holds capabilities.
    fn holder(set: usize) -> Snapshot {
        with(|s| {
            let status = &mut claude(s).status;
            let caps = [
                &mut status.cap_inh,
                &mut status.cap_prm,
                &mut status.cap_eff,
                &mut status.cap_amb,
            ];
            *caps.into_iter().nth(set).unwrap() = 1;
        })
    }

    fn e(snapshots: &[Snapshot], maps: &Maps) -> Judged {
        judge_e(
            &record(snapshots, maps),
            Mode::Claude,
            Bed::Pod,
            &completed(),
        )
    }

    fn with(change: impl FnOnce(&mut Snapshot)) -> Snapshot {
        let mut snapshot = bed();
        change(&mut snapshot);
        snapshot
    }

    fn claude(snapshot: &mut Snapshot) -> &mut Proc {
        snapshot.procs.iter_mut().find(|p| p.id.pid == 23).unwrap()
    }

    #[test]
    fn the_map_rule() {
        // The vectors of the old script's self-test: two accepted, the rest rejected.
        for accepted in [[1000, 1000, 1], [0, 1000, 1]] {
            let [a, b, c] = accepted;
            assert!(map_is_harness_only(&[map(a, b, c)]));
        }
        for rejected in [
            vec![map(0, 0, u32::MAX)],
            vec![map(0, 1000, 2)],
            vec![map(0, 1001, 1)],
            vec![map(0, 1000, 1), map(1, 2000, 1)],
            vec![],
        ] {
            assert!(!map_is_harness_only(&rejected));
        }
    }

    #[test]
    fn e_holds_on_the_recorded_bed() {
        let (state, detail) = e(&[bed()], &harmless());
        assert_eq!(state, Good, "{detail}");
        assert!(detail.starts_with("4 process(es)"), "{detail}");
    }

    #[test]
    fn e_judges_every_sample_of_a_process() {
        // Right at first sight, wrong after an exec or setuid.
        let root = with(|s| claude(s).status.uid = [1000, 0, 1000, 1000]);
        let gid = with(|s| claude(s).status.gid[3] = 1002);
        for later in [root, gid] {
            let (state, detail) = e(&[bed(), later, bed()], &harmless());
            assert_eq!(state, Failed);
            assert!(
                detail.contains("1 process(es) not uid/gid 1000"),
                "{detail}"
            );
        }
    }

    #[test]
    fn e_capabilities() {
        let ok = one_line(1000, 1000, 1);
        for set in 0..4 {
            let snapshots = [bed(), holder(set)];
            assert_eq!(e(&snapshots, &harmless()).0, Good);
            for bad in [
                one_line(0, 0, u32::MAX),
                one_line(0, 1000, 2),
                Map::Lines(vec![map(0, 1000, 1), map(1, 2000, 1)]),
                Map::Unreadable,
            ] {
                for maps in [[bad.clone(), ok.clone()], [ok.clone(), bad.clone()]] {
                    let (state, detail) = e(&snapshots, &maps);
                    assert_eq!(state, Failed);
                    assert!(detail.contains("outside a namespace"), "{detail}");
                }
            }
        }
    }

    #[test]
    fn a_holder_without_a_map_needs_harness_ids_and_no_new_privs() {
        for none in [Map::Lines(Vec::new()), Map::Lost] {
            let maps = [none.clone(), none.clone()];
            let snapshots = [holder(1), holder(1)];
            let (state, detail) = e(&snapshots, &maps);
            assert_eq!(state, Good, "{detail}");
            assert!(
                detail.contains("2 sample(s) accepted without a map"),
                "{detail}"
            );
            let mut privileged = holder(1);
            claude(&mut privileged).status.no_new_privs = false;
            assert_eq!(e(&[privileged], &maps).0, Failed);
            for change in [
                |p: &mut Proc| p.status.uid[2] = 0,
                |p: &mut Proc| p.status.gid[1] = 0,
            ] {
                let mut other = holder(1);
                change(claude(&mut other));
                let (_, detail) = e(&[other], &maps);
                assert!(detail.contains("outside a namespace"), "{detail}");
            }
            // The other map is still judged.
            let wide = [none, one_line(0, 0, u32::MAX)];
            assert_eq!(e(&snapshots, &wide).0, Failed);
        }
        // A map that is written after an empty one is judged too.
        let empty = [Map::Lines(Vec::new()), Map::Lines(Vec::new())];
        let mut record = record(&[holder(1)], &empty);
        let mut later = holder(1);
        claude(&mut later).maps = Some([one_line(0, 0, u32::MAX), one_line(0, 1000, 1)]);
        record.pass(&later);
        assert_eq!(
            judge_e(&record, Mode::Claude, Bed::Pod, &completed()).0,
            Failed
        );
    }

    #[test]
    fn e_strangers() {
        for (name, uid) in [("sh", 1001), ("sleep", 1002)] {
            let stranger = with(|s| s.procs.push(proc(40, 1, name, uid)));
            let (state, detail) = e(&[stranger, bed()], &harmless());
            assert_eq!(state, Failed);
            assert!(detail.contains(&format!("{name}:{uid}")), "{detail}");
        }
        // serve's helper and our own are not strangers.
        let helpers = with(|s| {
            s.procs.push(proc(41, 10, "setpriv", 1002));
            s.procs.push(proc(501, OWN, "workcell-live-c", 1002));
        });
        assert_eq!(e(&[helpers], &harmless()).0, Good);
    }

    #[test]
    fn e_not_observed_still_judges_what_it_saw() {
        let without = |name: &'static str| with(|s| s.procs.retain(|p| p.status.name != name));
        for name in ["claude", "bwrap"] {
            let (state, detail) = e(&[without(name)], &harmless());
            assert_eq!(state, NotObserved, "{detail}");
        }
        assert_eq!(e(&[Snapshot::default()], &harmless()).0, NotObserved);
        let mut unread = bed();
        unread.unread.push("cannot read /proc/9/status".into());
        assert_eq!(e(&[unread], &harmless()).0, NotObserved);
        let mut bad = without("bwrap");
        claude(&mut bad).status.ppid = 20;
        claude(&mut bad).status.uid = [0; 4];
        assert_eq!(e(&[bad], &harmless()).0, Failed);
    }

    #[test]
    fn e_needs_a_completed_run() {
        let record = record(&[bed()], &harmless());
        for end in [
            End::State(RunState::Failed),
            End::State(RunState::Running),
            End::ServeGone,
            End::Api("POST /v1/runs: HTTP 500, not 202".into()),
        ] {
            assert_eq!(judge_e(&record, Mode::Claude, Bed::Pod, &end).0, Failed);
        }
    }

    #[test]
    fn a_later_process_of_the_run_is_sampled_after_its_parent_ended() {
        let orphan = Snapshot {
            procs: vec![proc(23, 1, "claude", 0)],
            unread: Vec::new(),
        };
        assert_eq!(e(&[bed(), orphan], &harmless()).0, Failed);
        let late = with(|s| s.procs.push(of_run(proc(50, 1, "sh", 1002))));
        assert_eq!(e(&[bed(), late], &harmless()).0, Failed);
    }

    fn fd_record(targets: &[&str]) -> FdRecord {
        let mut fds = FdRecord {
            listening: BTreeSet::from([77]),
            ..FdRecord::default()
        };
        let printed: Vec<String> = targets
            .iter()
            .enumerate()
            .map(|(i, t)| format!("F\t{}\t{t}", i + 3))
            .collect();
        assert!(fds.add(20, "srt node", Ok(printed.join("\n"))));
        fds.srt_samples = 1;
        fds
    }

    #[test]
    fn h_targets() {
        let fine = [
            "pipe:[1]",
            "socket:[78]",
            "anon_inode:[eventpoll]",
            "/dev/null",
            "/dev/urandom (deleted)",
            DIR,
            "/var/lib/wce2e/sessions/runs/c7-test/coder/a",
        ];
        assert_eq!(judge_h(&fd_record(&fine), DIR).0, Good);
        for bad in [
            "/var/lib/wce2e/db/serve/workcell.db",
            "/var/lib/wce2e/state/serve/api-token",
            "/tmp/workcell.db-wal",
            "/var/lib/wce2e/sessions/runs/c7-test/a.log",
            "socket:[77]",
            "/etc/passwd",
            "/dev/sda",
            "/var/lib/wce2e/sessions/runs/c7-test2/a",
        ] {
            let mut fds = fd_record(&[bad]);
            assert_eq!(judge_h(&fds, DIR).0, Failed, "{bad}");
            // A violation counts although no whole srt table was read.
            fds.srt_samples = 0;
            assert_eq!(judge_h(&fds, DIR).0, Failed, "{bad}");
        }
    }

    #[test]
    fn h_not_observed() {
        let mut no_listener = fd_record(&["pipe:[1]"]);
        no_listener.listening.clear();
        assert_eq!(judge_h(&no_listener, DIR).0, NotObserved);
        assert_eq!(judge_h(&FdRecord::default(), DIR).0, NotObserved);
        let mut fds = FdRecord::default();
        assert!(!fds.add(20, "srt node", Err("no".into())));
        assert!(!fds.add(20, "srt node", Ok(String::new())));
        assert!(!fds.add(20, "srt node", Ok("F\t3\tpipe:[1]\nU\t4".into())));
    }

    #[test]
    fn the_wait_for_the_clean_up_is_announced_with_what_was_seen() {
        let after = Directory::Present;
        let so_far = [
            ("E", (Good, "e".to_owned())),
            ("F", judge_f(&session(), &completed(), &after)),
            ("H", (NotObserved, "h".to_owned())),
        ];
        let lines = announcement(so_far, &["pid 7 sh".into()], true, DIR);
        assert_eq!(lines.len(), 4);
        assert_eq!(
            lines[1],
            "F so far (Failed): the run directory is still there"
        );
        assert!(
            lines[3].contains("waiting for the engine's clean-up"),
            "{}",
            lines[3]
        );
        assert!(lines[3].contains("[pid 7 sh]"), "{}", lines[3]);
        assert!(
            lines[3].contains("remove the session directory"),
            "{}",
            lines[3]
        );
    }

    #[test]
    fn listening_sockets() {
        let text = "  sl  local_address rem_address st\n\
            0: 0100007F:1F90 00000000:0000 0A 0:0 00:0 0 1002 0 4242 1\n\
            1: 0100007F:1F90 0100007F:9999 01 0:0 00:0 0 1002 0 4243 1\n\
            2: 0100007F:0FA0 00000000:0000 0A 0:0 00:0 0 1001 0 4244 1\n";
        assert_eq!(listening_inodes(text, 8080).collect::<Vec<_>>(), [4242]);
    }

    fn session() -> Session {
        let mut session = Session::default();
        session.add(&format!(
            "E\t1002\t1000\t750\td\t{DIR}\nE\t1000\t1000\t700\td\t{DIR}/coder/x\nD\t{DIR}/coder/x"
        ));
        session
    }

    #[test]
    fn f_needs_entries_a_completed_run_and_no_directory() {
        let (state, detail) = judge_f(&session(), &completed(), &Directory::Gone);
        assert_eq!(state, Good);
        assert!(
            detail.contains("1 entry(ies) were not removable"),
            "{detail}"
        );
        let none = Session::default();
        assert_eq!(judge_f(&none, &completed(), &Directory::Gone).0, Failed);
        for after in [Directory::Present, Directory::Unreadable("denied".into())] {
            assert_eq!(judge_f(&session(), &completed(), &after).0, Failed);
        }
        let failed = End::State(RunState::Failed);
        assert_eq!(judge_f(&session(), &failed, &Directory::Gone).0, Failed);
    }

    fn filed(attempts: &[[ItemState; 3]]) -> (Status, bool) {
        let mut items = Items::new();
        let mut held = Attempts::default();
        for states in attempts {
            held.file(&mut items, states.map(|s| (s, "detail".into())));
        }
        let done = held.done();
        held.finish(&mut items);
        (items.verdict("all hold").status, done)
    }

    #[test]
    fn a_failure_in_any_attempt_is_final() {
        for first in [
            [Failed, Good, NotObserved],
            [NotObserved, Failed, Good],
            [NotObserved, Good, Failed],
        ] {
            assert_eq!(filed(&[first, [Good; 3]]).0, Status::Fail, "{first:?}");
        }
    }

    #[test]
    fn e_and_h_must_be_seen_in_one_attempt() {
        let unseen_e = [NotObserved, Good, Good];
        let unseen_h = [Good, Good, NotObserved];
        assert_eq!(filed(&[[Good; 3]]), (Status::Pass, true));
        assert_eq!(filed(&[unseen_e, [Good; 3]]), (Status::Pass, true));
        // One half from each attempt is not enough.
        assert_eq!(filed(&[unseen_e, unseen_h]), (Status::Fail, false));
        assert_eq!(filed(&[unseen_h, unseen_e]), (Status::Fail, false));
        assert_eq!(
            filed(&[unseen_e, unseen_h, unseen_e]),
            (Status::Fail, false)
        );
        // Never seen in any attempt: a failure, as before.
        assert_eq!(filed(&[unseen_e; 3]), (Status::Fail, false));
        assert_eq!(filed(&[unseen_h; 3]), (Status::Fail, false));
    }
}
