//! What `/proc` says about processes, and the gateway lookup of `gwpid.sh`.
//!
//! Every read answers `Ok(None)` for something that is not there (a process that ended) and an
//! error for something that is there and cannot be read or understood.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// The uid of the gateway (ADR-0022).
const GATEWAY_UID: u32 = 1001;
/// The errno of a read from a process that just ended.
const ESRCH: i32 = 3;

#[derive(Debug, thiserror::Error)]
pub enum ProcError {
    #[error("cannot read {}: {source}", path.display())]
    Unreadable { path: PathBuf, source: io::Error },
    #[error("cannot understand {}", path.display())]
    Malformed { path: PathBuf },
}

/// The fields of `/proc/<pid>/status` the checks judge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub name: String,
    pub ppid: u32,
    /// Real, effective, saved and filesystem.
    pub uid: [u32; 4],
    pub gid: [u32; 4],
    pub groups: Vec<u32>,
    pub cap_inh: u64,
    pub cap_prm: u64,
    pub cap_eff: u64,
    pub cap_bnd: u64,
    pub cap_amb: u64,
    pub no_new_privs: bool,
}

/// The fields of `/proc/<pid>/stat` the checks use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub state: char,
    pub ppid: u32,
    /// The process group; 0 for one outside this pid namespace.
    pub pgrp: i32,
    /// The session; 0 as for `pgrp`.
    pub session: i32,
    /// Clock ticks after boot.
    pub start: u64,
}

impl Stat {
    /// Not a zombie and not dead.
    #[must_use]
    pub fn is_running(&self) -> bool {
        !matches!(self.state, 'Z' | 'X')
    }
}

/// A process, not only a pid: a reused pid has another start time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProcessId {
    pub pid: u32,
    pub start: u64,
}

/// One line of `uid_map` or `gid_map`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdMap {
    pub inside: u32,
    pub outside: u32,
    pub count: u32,
}

/// `None` when a field is missing or not as the kernel writes it.
#[must_use]
pub fn parse_status(text: &str) -> Option<Status> {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .map(str::trim)
    };
    let numbers = |name: &str| {
        field(name)?
            .split_whitespace()
            .map(|n| n.parse().ok())
            .collect::<Option<Vec<u32>>>()
    };
    let caps = |name: &str| u64::from_str_radix(field(name)?, 16).ok();
    Some(Status {
        name: field("Name")?.to_owned(),
        ppid: field("PPid")?.parse().ok()?,
        uid: numbers("Uid")?.try_into().ok()?,
        gid: numbers("Gid")?.try_into().ok()?,
        groups: numbers("Groups")?,
        cap_inh: caps("CapInh")?,
        cap_prm: caps("CapPrm")?,
        cap_eff: caps("CapEff")?,
        cap_bnd: caps("CapBnd")?,
        cap_amb: caps("CapAmb")?,
        no_new_privs: match field("NoNewPrivs")? {
            "0" => false,
            "1" => true,
            _ => return None,
        },
    })
}

/// The command name may hold spaces and brackets, so fields are counted after the last `)`.
#[must_use]
pub fn parse_stat(text: &str) -> Option<Stat> {
    let mut fields = text.get(text.rfind(')')? + 1..)?.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let ppid = fields.next()?.parse().ok()?;
    let pgrp = fields.next()?.parse().ok()?;
    let session = fields.next()?.parse().ok()?;
    // Field 22; the four taken were 3 to 6.
    let start = fields.nth(15)?.parse().ok()?;
    Some(Stat {
        state,
        ppid,
        pgrp,
        session,
        start,
    })
}

/// The arguments; none for a kernel thread or a zombie.
#[must_use]
pub fn parse_cmdline(bytes: &[u8]) -> Vec<String> {
    if bytes.is_empty() {
        return Vec::new();
    }
    bytes
        .strip_suffix(b"\0")
        .unwrap_or(bytes)
        .split(|&b| b == 0)
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect()
}

/// `None` when a line is not three numbers. No line is a map that maps nothing.
#[must_use]
pub fn parse_id_map(text: &str) -> Option<Vec<IdMap>> {
    text.lines()
        .map(|line| {
            let mut fields = line.split_whitespace().map(|n| n.parse().ok());
            let map = IdMap {
                inside: fields.next()??,
                outside: fields.next()??,
                count: fields.next()??,
            };
            fields.next().is_none().then_some(map)
        })
        .collect()
}

fn read(path: PathBuf) -> Result<Option<Vec<u8>>, ProcError> {
    match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if is_gone(&error) => Ok(None),
        Err(source) => Err(ProcError::Unreadable { path, source }),
    }
}

fn is_gone(error: &io::Error) -> bool {
    error.kind() == ErrorKind::NotFound || (cfg!(unix) && error.raw_os_error() == Some(ESRCH))
}

fn read_as<T>(path: PathBuf, parse: impl Fn(&str) -> Option<T>) -> Result<Option<T>, ProcError> {
    let Some(bytes) = read(path.clone())? else {
        return Ok(None);
    };
    parse(&String::from_utf8_lossy(&bytes))
        .map(Some)
        .ok_or(ProcError::Malformed { path })
}

/// A `/proc` tree.
#[derive(Clone, Debug)]
pub struct Procs {
    root: PathBuf,
}

impl Default for Procs {
    fn default() -> Self {
        Self::new("/proc")
    }
}

impl Procs {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn file(&self, pid: u32, name: &str) -> PathBuf {
        self.root.join(pid.to_string()).join(name)
    }

    /// Every pid that is listed.
    ///
    /// # Errors
    ///
    /// When the tree cannot be listed.
    pub fn pids(&self) -> Result<Vec<u32>, ProcError> {
        let unreadable = |source| ProcError::Unreadable {
            path: self.root.clone(),
            source,
        };
        let mut pids = Vec::new();
        for entry in std::fs::read_dir(&self.root).map_err(unreadable)? {
            let name = entry.map_err(unreadable)?.file_name();
            pids.extend(name.to_str().and_then(|n| n.parse::<u32>().ok()));
        }
        pids.sort_unstable();
        Ok(pids)
    }

    /// # Errors
    ///
    /// When it is there and cannot be read or understood.
    pub fn stat(&self, pid: u32) -> Result<Option<Stat>, ProcError> {
        read_as(self.file(pid, "stat"), parse_stat)
    }

    /// # Errors
    ///
    /// As [`Procs::stat`].
    pub fn status(&self, pid: u32) -> Result<Option<Status>, ProcError> {
        read_as(self.file(pid, "status"), parse_status)
    }

    /// # Errors
    ///
    /// As [`Procs::stat`].
    pub fn comm(&self, pid: u32) -> Result<Option<String>, ProcError> {
        read_as(self.file(pid, "comm"), |text| {
            Some(text.trim_end().to_owned())
        })
    }

    /// The arguments can hold secrets: judge them, never print them.
    ///
    /// # Errors
    ///
    /// As [`Procs::stat`].
    pub fn cmdline(&self, pid: u32) -> Result<Option<Vec<String>>, ProcError> {
        Ok(read(self.file(pid, "cmdline"))?.map(|bytes| parse_cmdline(&bytes)))
    }

    /// # Errors
    ///
    /// As [`Procs::stat`].
    pub fn uid_map(&self, pid: u32) -> Result<Option<Vec<IdMap>>, ProcError> {
        read_as(self.file(pid, "uid_map"), parse_id_map)
    }

    /// # Errors
    ///
    /// As [`Procs::stat`].
    pub fn gid_map(&self, pid: u32) -> Result<Option<Vec<IdMap>>, ProcError> {
        read_as(self.file(pid, "gid_map"), parse_id_map)
    }

    /// The process that has `pid` now.
    ///
    /// # Errors
    ///
    /// As [`Procs::stat`].
    pub fn identify(&self, pid: u32) -> Result<Option<ProcessId>, ProcError> {
        Ok(self.stat(pid)?.map(|stat| ProcessId {
            pid,
            start: stat.start,
        }))
    }

    /// Whether this very process still runs: not gone, not a zombie, its pid not reused.
    ///
    /// # Errors
    ///
    /// As [`Procs::stat`].
    pub fn is_alive(&self, process: ProcessId) -> Result<bool, ProcError> {
        Ok(self
            .stat(process.pid)?
            .is_some_and(|stat| stat.start == process.start && stat.is_running()))
    }

    /// The serve process of `start.sh`: the pid in `<state>/workcell.pid`, if that process is
    /// `workcell`.
    ///
    /// # Errors
    ///
    /// When the pid file or the process cannot be read or understood.
    pub fn serve(&self, state: &Path) -> Result<Option<ProcessId>, ProcError> {
        let Some(pid) = read_as(state.join("workcell.pid"), |t| t.trim().parse().ok())? else {
            return Ok(None);
        };
        let Some(process) = self.identify(pid)? else {
            return Ok(None);
        };
        Ok((self.comm(pid)?.as_deref() == Some("workcell")).then_some(process))
    }

    /// The gateway: the confirmed child of serve, named `agentgateway` and running as the gateway
    /// uid. It is never looked up by name alone.
    ///
    /// # Errors
    ///
    /// When serve cannot be read, or no gateway is found and a process could not be read.
    pub fn gateway(&self, state: &Path) -> Result<Option<ProcessId>, ProcError> {
        let Some(serve) = self.serve(state)? else {
            return Ok(None);
        };
        let mut unread = None;
        for pid in self.pids()? {
            match self.gateway_child(serve.pid, pid) {
                Ok(Some(child)) => return Ok(Some(child)),
                Ok(None) => {}
                Err(error) => unread = Some(error),
            }
        }
        unread.map_or(Ok(None), Err)
    }

    fn gateway_child(&self, serve: u32, pid: u32) -> Result<Option<ProcessId>, ProcError> {
        let Some(stat) = self.stat(pid)? else {
            return Ok(None);
        };
        if stat.ppid != serve || self.comm(pid)?.as_deref() != Some("agentgateway") {
            return Ok(None);
        }
        // The effective uid is what owns `/proc/<pid>`, which `gwpid.sh` looks at.
        let ours = self
            .status(pid)?
            .is_some_and(|status| status.uid[1] == GATEWAY_UID);
        Ok(ours.then_some(ProcessId {
            pid,
            start: stat.start,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = "Name:\tbwrap\nState:\tS (sleeping)\nPid:\t7\nPPid:\t3\n\
        Uid:\t1000\t1001\t1002\t1003\nGid:\t1000\t1000\t1000\t1000\nGroups:\t1000 4 \n\
        CapInh:\t0000000000000000\nCapPrm:\t00000000000000c0\nCapEff:\t0000000000000001\n\
        CapBnd:\t000001ffffffffff\nCapAmb:\t0000000000000000\nNoNewPrivs:\t1\n";

    fn stat_text(comm: &str, state: char, ppid: u32, start: u64) -> String {
        format!("9 ({comm}) {state} {ppid} 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {start} 0 0\n")
    }

    #[test]
    fn status_fields() {
        let status = parse_status(STATUS).unwrap();
        assert_eq!((status.name.as_str(), status.ppid), ("bwrap", 3));
        assert_eq!(status.uid, [1000, 1001, 1002, 1003]);
        assert_eq!(status.groups, [1000, 4]);
        assert_eq!((status.cap_prm, status.cap_eff), (0xc0, 1));
        assert_eq!(status.cap_bnd, 0x1ff_ffff_ffff);
        assert!(status.no_new_privs);
        assert!(parse_status(&STATUS.replace("Groups:\t1000 4 ", "Groups:\t")).is_some());
        assert_eq!(parse_status(&STATUS.replace("CapAmb", "Other")), None);
        assert_eq!(parse_status(&STATUS.replace("\t1003", "")), None);
    }

    #[test]
    fn stat_cmdline_and_id_maps() {
        assert_eq!(
            parse_stat(&stat_text("a) (b", 'R', 4, 555)),
            Some(Stat {
                state: 'R',
                ppid: 4,
                pgrp: 1,
                session: 1,
                start: 555
            })
        );
        // A kernel thread, or a group outside the pid namespace.
        assert_eq!(
            parse_stat(&stat_text("x", 'S', 2, 5).replace(" 2 1 1 ", " 2 0 0 ")).map(|s| s.pgrp),
            Some(0)
        );
        assert_eq!(parse_stat("9 (x) S 1"), None);
        assert_eq!(parse_cmdline(b"a\0\0b c\0"), ["a", "", "b c"]);
        assert_eq!(parse_cmdline(b""), [""; 0]);
        let map = |inside, outside, count| IdMap {
            inside,
            outside,
            count,
        };
        assert_eq!(
            parse_id_map("         0       1000          1\n"),
            Some(vec![map(0, 1000, 1)])
        );
        assert_eq!(parse_id_map(""), Some(Vec::new()));
        for bad in ["0 1000", "0 1000 1 2", "a b c"] {
            assert_eq!(parse_id_map(bad), None, "{bad}");
        }
    }

    struct FakeProc(PathBuf);

    impl FakeProc {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("wce2e-procs-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn add(&self, pid: u32, comm: &str, parent: u32, euid: u32) {
            let dir = self.0.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
            std::fs::write(dir.join("stat"), stat_text(comm, 'S', parent, 100)).unwrap();
            let uid = format!("Uid:\t{euid}\t{euid}\t{euid}\t{euid}");
            let status = STATUS.replace("Uid:\t1000\t1001\t1002\t1003", &uid);
            std::fs::write(dir.join("status"), status).unwrap();
        }
    }

    impl Drop for FakeProc {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn gateway_is_the_confirmed_child_of_serve() {
        let fake = FakeProc::new("gateway");
        let procs = Procs::new(&fake.0);
        assert_eq!(procs.gateway(&fake.0).unwrap(), None);
        std::fs::write(fake.0.join("workcell.pid"), "10\n").unwrap();
        assert_eq!(procs.gateway(&fake.0).unwrap(), None);
        fake.add(10, "workcell", 1, 1002);
        fake.add(11, "agentgateway", 1, 1001); // not serve's child
        fake.add(12, "agentgateway", 10, 1000); // not the gateway uid
        fake.add(13, "claude", 10, 1001); // not the gateway
        assert_eq!(procs.gateway(&fake.0).unwrap(), None);
        fake.add(14, "agentgateway", 10, 1001);
        assert_eq!(
            procs.gateway(&fake.0).unwrap(),
            Some(ProcessId {
                pid: 14,
                start: 100
            })
        );
    }

    #[test]
    fn absent_unreadable_and_reused() {
        let fake = FakeProc::new("states");
        let procs = Procs::new(&fake.0);
        fake.add(5, "x", 1, 0);
        let five = procs.identify(5).unwrap().unwrap();
        assert!(procs.is_alive(five).unwrap());
        assert!(!procs.is_alive(ProcessId { start: 99, ..five }).unwrap());
        std::fs::write(fake.0.join("5/stat"), stat_text("x", 'Z', 1, 100)).unwrap();
        assert!(!procs.is_alive(five).unwrap());
        assert!(procs.status(6).unwrap().is_none());
        // A directory where a file is expected: there, and not readable.
        std::fs::create_dir_all(fake.0.join("7/status")).unwrap();
        assert!(matches!(procs.status(7), Err(ProcError::Unreadable { .. })));
        std::fs::write(fake.0.join("5/status"), "Name:\tx\n").unwrap();
        assert!(matches!(procs.status(5), Err(ProcError::Malformed { .. })));
        assert_eq!(procs.pids().unwrap(), [5, 7]);
    }
}
