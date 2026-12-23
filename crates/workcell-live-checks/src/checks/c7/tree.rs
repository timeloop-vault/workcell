//! The processes of one run, for items E, G and H: serve, srt, bwrap, the harness and everything
//! below them, each known by pid and start time. The snapshot is gathered from `/proc`; what is
//! said about it is pure.
//!
//! A command line can hold a secret: it is only searched for the run's directory, never printed.

use std::collections::{BTreeSet, HashSet};

use crate::procs::{IdMap, ProcError, ProcessId, Procs, Status};
use crate::settings::Mode;

/// The uid of the harness (ADR-0022).
pub(super) const HARNESS_UID: u32 = 1000;

/// Whether a comm name is that of the harness of the mode.
pub(super) fn is_harness_name(name: &str, mode: Mode) -> bool {
    name.starts_with(mode.word())
}

/// Whether a comm name is that of bubblewrap.
pub(super) fn is_bwrap_name(name: &str) -> bool {
    name.starts_with("bwrap")
}

/// One id map of a process, as it was read with that process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Map {
    /// No line is a map that maps nothing.
    Lines(Vec<IdMap>),
    /// The process ended before its map could be read.
    Lost,
    /// Not readable or not understood while the process was still alive.
    Unreadable,
}

impl Map {
    /// `alive` is asked only for a map that was not read: whether the very process still runs.
    fn of(
        read: Result<Option<Vec<IdMap>>, ProcError>,
        alive: impl FnOnce() -> Result<bool, ProcError>,
    ) -> Self {
        match read {
            Ok(Some(lines)) => Self::Lines(lines),
            _ if matches!(alive(), Ok(false)) => Self::Lost,
            _ => Self::Unreadable,
        }
    }
}

/// `uid_map` and `gid_map`.
pub(super) type Maps = [Map; 2];

/// One process as one look at `/proc` saw it.
#[derive(Clone)]
pub(super) struct Proc {
    pub id: ProcessId,
    /// The state letter of `stat`.
    pub state: char,
    /// The process group and the session, of `stat`.
    pub group: i32,
    pub session: i32,
    pub status: Status,
    pub cmdline: Vec<String>,
    /// Read only for a process that holds capabilities.
    pub maps: Option<Maps>,
}

/// Whether any capability set is not zero (the bounding set aside).
pub(super) fn holds_caps(status: &Status) -> bool {
    [
        status.cap_inh,
        status.cap_prm,
        status.cap_eff,
        status.cap_amb,
    ] != [0; 4]
}

impl Proc {
    pub fn is_running(&self) -> bool {
        !matches!(self.state, 'Z' | 'X')
    }

    /// The harness of the mode, by its comm name.
    pub fn is_harness(&self, mode: Mode) -> bool {
        is_harness_name(&self.status.name, mode)
    }

    /// The srt process: what serve's own launch became once it dropped to the harness uid.
    pub fn is_srt(&self, serve: ProcessId) -> bool {
        self.status.ppid == serve.pid && self.status.uid[0] == HARNESS_UID
    }
}

/// The processes of the harness uid, by pid and start time.
pub(super) fn harness_processes(snapshot: &Snapshot) -> BTreeSet<(u32, u64)> {
    let harness = snapshot
        .procs
        .iter()
        .filter(|p| p.status.uid[0] == HARNESS_UID);
    harness.map(|p| (p.id.pid, p.id.start)).collect()
}

/// A process of the harness uid that runs and was not there before the run.
pub(super) fn is_new(process: &Proc, baseline: &BTreeSet<(u32, u64)>) -> bool {
    process.status.uid[0] == HARNESS_UID
        && process.is_running()
        && !baseline.contains(&(process.id.pid, process.id.start))
}

/// Every process of one look, and what could not be read. A process that ended meanwhile is in
/// neither.
#[derive(Default)]
pub(super) struct Snapshot {
    pub procs: Vec<Proc>,
    pub unread: Vec<String>,
}

impl Snapshot {
    pub fn take(procs: &Procs) -> Self {
        let mut snapshot = Self::default();
        let pids = match procs.pids() {
            Ok(pids) => pids,
            Err(error) => {
                snapshot.unread.push(error.to_string());
                return snapshot;
            }
        };
        for pid in pids {
            match read(procs, pid) {
                Ok(Some(process)) => snapshot.procs.push(process),
                Ok(None) => {}
                Err(error) => snapshot.unread.push(error.to_string()),
            }
        }
        snapshot
    }

    /// `root` and every pid below it.
    pub fn descendants(&self, root: u32) -> HashSet<u32> {
        let mut seen = HashSet::from([root]);
        let mut todo = vec![root];
        while let Some(parent) = todo.pop() {
            for child in self.procs.iter().filter(|p| p.status.ppid == parent) {
                if seen.insert(child.id.pid) {
                    todo.push(child.id.pid);
                }
            }
        }
        seen
    }

    /// The live processes of run `run_id`: those whose command line names the run's session
    /// directory (never the `setpriv` launcher, which is still the serve uid for a moment), those
    /// of `known` that still run (an orphan stays one of the run), and everything below either.
    /// `own` and what is below it is this program's, not the run's.
    pub fn run_tree(&self, run_id: &str, own: u32, known: &BTreeSet<(u32, u64)>) -> Vec<&Proc> {
        let marker = format!("/runs/{run_id}/");
        let mine = self.descendants(own);
        let roots = self.procs.iter().filter(|p| {
            known.contains(&(p.id.pid, p.id.start))
                || (p.status.name != "setpriv" && p.cmdline.iter().any(|a| a.contains(&marker)))
        });
        let mut keep = HashSet::new();
        for root in roots.filter(|p| !mine.contains(&p.id.pid)) {
            keep.extend(self.descendants(root.id.pid));
        }
        self.procs
            .iter()
            .filter(|p| keep.contains(&p.id.pid) && !mine.contains(&p.id.pid) && p.is_running())
            .collect()
    }

    /// Why this look does not show that no process of run `run_id` is left, or `None` when it
    /// does: all of `/proc` was read, [`Snapshot::run_tree`] is empty, and no process of the
    /// harness uid runs that is not in `baseline`, taken before the run.
    pub fn not_shown_gone(
        &self,
        run_id: &str,
        own: u32,
        known: &BTreeSet<(u32, u64)>,
        baseline: &BTreeSet<(u32, u64)>,
    ) -> Option<String> {
        if !self.unread.is_empty() {
            let few: Vec<&str> = self.unread.iter().take(5).map(String::as_str).collect();
            return Some(format!(
                "/proc could not be read fully ({})",
                few.join(", ")
            ));
        }
        let mine = self.descendants(own);
        let tree = self.run_tree(run_id, own, known);
        let left: Vec<String> = self
            .procs
            .iter()
            .filter(|p| {
                tree.iter().any(|t| t.id == p.id)
                    || (!mine.contains(&p.id.pid) && is_new(p, baseline))
            })
            .map(|p| format!("pid {} {}", p.id.pid, p.status.name))
            .collect();
        (!left.is_empty()).then(|| format!("still running: {}", left.join(", ")))
    }
}

/// `None` when the process ended while it was read, also when its pid was taken again. A process
/// that holds capabilities and ends after its status was read is kept: its sample is judged.
///
/// The id maps are read between the two looks at `stat`, so that they are of the same process as
/// the status: a pid and a start time.
fn read(procs: &Procs, pid: u32) -> Result<Option<Proc>, ProcError> {
    let Some(before) = procs.stat(pid)? else {
        return Ok(None);
    };
    let id = ProcessId {
        pid,
        start: before.start,
    };
    let Some(status) = procs.status(pid)? else {
        return Ok(None);
    };
    let maps = holds_caps(&status).then(|| {
        let alive = || procs.is_alive(id);
        [
            Map::of(procs.uid_map(pid), alive),
            Map::of(procs.gid_map(pid), alive),
        ]
    });
    let cmdline = match procs.cmdline(pid)? {
        Some(cmdline) => cmdline,
        None if maps.is_some() => Vec::new(),
        None => return Ok(None),
    };
    let state = match procs.stat(pid)? {
        Some(after) if after.start != before.start => return Ok(None),
        // A holder that was running when first seen stays in the run's tree for this sample.
        _ if maps.is_some() && before.is_running() => before.state,
        Some(after) => after.state,
        None if maps.is_some() => before.state,
        None => return Ok(None),
    };
    Ok(Some(Proc {
        id,
        state,
        group: before.pgrp,
        session: before.session,
        status,
        cmdline,
        maps,
    }))
}

#[cfg(test)]
pub(super) mod recorded {
    //! Processes as the bed shows them during a `hello` run, for the tests of check 7.

    use super::*;

    pub const RUN: &str = "c7-test";
    pub const OWN: u32 = 500;
    pub const SERVE: ProcessId = ProcessId {
        pid: 10,
        start: 100,
    };

    pub fn proc(pid: u32, parent: u32, name: &str, uid: u32) -> Proc {
        Proc {
            id: ProcessId {
                pid,
                start: u64::from(pid) * 10,
            },
            state: 'S',
            group: 0,
            session: 0,
            status: Status {
                name: name.into(),
                ppid: parent,
                uid: [uid; 4],
                gid: [uid; 4],
                groups: Vec::new(),
                cap_inh: 0,
                cap_prm: 0,
                cap_eff: 0,
                cap_bnd: 0,
                cap_amb: 0,
                no_new_privs: true,
            },
            cmdline: Vec::new(),
            maps: None,
        }
    }

    pub fn of_run(mut process: Proc) -> Proc {
        process.cmdline = vec![format!("/var/lib/wce2e/sessions/runs/{RUN}/coder/x")];
        process
    }

    /// serve, the gateway, this program, and srt with socat, bwrap and claude below it.
    pub fn bed() -> Snapshot {
        Snapshot {
            procs: vec![
                proc(10, 1, "workcell", 1002),
                proc(11, 10, "agentgateway", 1001),
                of_run(proc(20, 10, "node", 1000)),
                proc(21, 20, "socat", 1000),
                of_run(proc(22, 20, "bwrap", 1000)),
                proc(23, 22, "claude", 1000),
                proc(OWN, 1, "workcell-live-c", 0),
            ],
            unread: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::recorded::*;
    use super::*;

    fn pids(snapshot: &Snapshot, known: &BTreeSet<(u32, u64)>) -> Vec<u32> {
        let tree = snapshot.run_tree(RUN, OWN, known);
        tree.iter().map(|p| p.id.pid).collect()
    }

    #[test]
    fn the_run_tree() {
        let mut snapshot = bed();
        assert_eq!(pids(&snapshot, &BTreeSet::new()), [20, 21, 22, 23]);
        // The launcher, our own helper and a zombie are not of the run.
        snapshot.procs.push(of_run(proc(30, 10, "setpriv", 1002)));
        snapshot.procs.push(of_run(proc(501, OWN, "find", 1002)));
        let mut zombie = proc(24, 23, "sh", 1000);
        zombie.state = 'Z';
        snapshot.procs.push(zombie);
        assert_eq!(pids(&snapshot, &BTreeSet::new()), [20, 21, 22, 23]);
    }

    #[test]
    fn an_orphan_stays_until_it_ends_but_a_reused_pid_does_not() {
        let snapshot = Snapshot {
            procs: vec![proc(23, 1, "claude", 1000)],
            unread: Vec::new(),
        };
        assert_eq!(pids(&snapshot, &BTreeSet::from([(23, 230)])), [23]);
        assert_eq!(pids(&snapshot, &BTreeSet::from([(23, 1)])), [0_u32; 0]);
    }

    #[test]
    fn an_unread_map_is_lost_only_when_its_process_ended() {
        let failed = || ProcError::Malformed {
            path: "uid_map".into(),
        };
        let empty = Map::of(Ok(Some(Vec::new())), || Ok(true));
        assert_eq!(empty, Map::Lines(Vec::new()));
        for read in [|| Ok(None), || Err(())] {
            let read = || read().map_err(|()| failed());
            assert_eq!(Map::of(read(), || Ok(false)), Map::Lost);
            assert_eq!(Map::of(read(), || Ok(true)), Map::Unreadable);
            assert_eq!(Map::of(read(), || Err(failed())), Map::Unreadable);
        }
    }

    #[test]
    fn maps_are_read_with_a_holder_of_capabilities() {
        let root = std::env::temp_dir().join(format!("wce2e-c7-maps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (pid, caps) in [(7, "1"), (8, "0")] {
            let dir = root.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            let zero = "0000000000000000";
            let status = format!(
                "Name:\tbwrap\nPPid:\t1\nUid:\t1000 1000 1000 1000\nGid:\t1000 1000 1000 1000\n\
                 Groups:\t\nCapInh:\t{zero}\nCapPrm:\t{caps}\nCapEff:\t{zero}\nCapBnd:\t{zero}\n\
                 CapAmb:\t{zero}\nNoNewPrivs:\t1\n"
            );
            std::fs::write(dir.join("status"), status).unwrap();
            let stat = format!("{pid} (bwrap) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 5 0 0\n");
            std::fs::write(dir.join("stat"), stat).unwrap();
            std::fs::write(dir.join("cmdline"), "bwrap\0").unwrap();
            std::fs::write(dir.join("uid_map"), "0 1000 1\n").unwrap();
        }
        let snapshot = Snapshot::take(&Procs::new(&root));
        std::fs::remove_dir_all(&root).unwrap();
        assert!(snapshot.unread.is_empty(), "{:?}", snapshot.unread);
        let line = IdMap {
            inside: 0,
            outside: 1000,
            count: 1,
        };
        // There is no gid_map, and the process is still there.
        let holder = Some([Map::Lines(vec![line]), Map::Unreadable]);
        assert_eq!(snapshot.procs[0].maps, holder);
        assert_eq!(snapshot.procs[1].maps, None);
    }

    #[test]
    fn roles() {
        let snapshot = bed();
        let named = |predicate: &dyn Fn(&Proc) -> bool| {
            let found = snapshot.procs.iter().filter(|p| predicate(p));
            found.map(|p| p.id.pid).collect::<Vec<_>>()
        };
        assert_eq!(named(&|p| p.is_srt(SERVE)), [20]);
        assert_eq!(named(&|p| is_bwrap_name(&p.status.name)), [22]);
        assert_eq!(named(&|p| p.is_harness(Mode::Claude)), [23]);
        assert_eq!(named(&|p| p.is_harness(Mode::Opencode)), [0_u32; 0]);
    }
}
