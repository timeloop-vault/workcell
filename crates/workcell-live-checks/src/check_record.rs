//! The record of the one `run` that is going in the unit: who it is, for `stop-check`, and a lock
//! that it holds for its whole life, by which a second `run` refuses. The run leads a session of
//! its own, so that what it started can be told from the rest.

use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::Path;

use rustix::fs::{FlockOperation, Mode, OFlags, flock};
use rustix::process::{getpid, getsid, setsid};

use crate::procs::{ProcError, ProcessId, Procs};
use crate::settings::Bed;

/// Where the record is. Only root can make a file in `/run`.
pub(crate) const PATH: &str = "/run/wce2e-check-run";
/// The program as the stage dir of both beds holds it (`workcell-live-host`).
const PROGRAM: &str = "/stage/bin/workcell-live-checks";

/// What the record says of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub process: ProcessId,
    pub mode: String,
    /// The start time, as the caller of `run` words it.
    pub started: String,
    /// Where the caller of `run` saves its output, as [`saved_field`] writes it.
    pub saved_as: String,
    pub before: Before,
}

/// The workflow runs that `serve` listed as not ended when the run was about to begin its checks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Before {
    /// Not written: no check had started, so the run caused nothing.
    #[default]
    NoCheckStarted,
    /// `serve` was up and could not be asked.
    Unknown,
    /// Their ids; none when `serve` was not up.
    Runs(Vec<String>),
}

impl Before {
    /// The line of the record.
    pub(crate) fn word(&self) -> String {
        match self {
            Self::NoCheckStarted => String::new(),
            Self::Unknown => "?".to_owned(),
            Self::Runs(ids) => format!("={}", ids.join(" ")),
        }
    }

    pub(crate) fn parse(line: &str) -> Self {
        match line.strip_prefix('=') {
            Some(ids) => Self::Runs(ids.split_whitespace().map(str::to_owned).collect()),
            None if line.is_empty() => Self::NoCheckStarted,
            None => Self::Unknown,
        }
    }
}

/// `--saved-as` as the record holds it: one line whatever the value, and no two values alike.
pub(crate) fn saved_field(saved_as: Option<&str>) -> String {
    saved_as.map_or_else(String::new, |path| format!("={}", path.escape_default()))
}

/// Why `run` does not start.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The lock is held. No record: the holder has not written it yet.
    #[error("a check run is still going")]
    Running(Option<Recorded>),
    /// The run is gone and processes of its session are not.
    #[error("processes of an earlier check run still run")]
    Survivors { session: u32, pids: Vec<u32> },
    /// The run is gone, has not cleared its record, and left no process of its session.
    #[error("an earlier check run was cut off")]
    CutOff(Recorded),
    #[error("cannot use the record of the check run: {0}")]
    Record(#[from] io::Error),
    #[error("{0}")]
    Proc(#[from] ProcError),
}

impl Refusal {
    /// The message, with the command that ends a run in the unit of `bed`.
    #[must_use]
    pub fn message(&self, bed: Bed, unit: &str) -> String {
        let exec = match bed {
            Bed::Container => format!("docker exec {unit}"),
            Bed::Pod => format!("k3s kubectl exec {unit} --"),
        };
        match self {
            Self::Running(recorded) => {
                let who = recorded.as_ref().map_or_else(
                    || "its record is not written yet".to_owned(),
                    |r| format!("pid {}, started {}", r.process.pid, r.started),
                );
                format!(
                    "a check run is still going ({who}); nothing was started. \
                     `workcell-live-checks stop-check`, run in the unit, ends it: \
                     {exec} {PROGRAM} stop-check"
                )
            }
            Self::Survivors { session, pids } => format!(
                "processes of an earlier check run still run (session {session}, pids {pids:?}); \
                 nothing was started. They cannot be proven to be that run's, as a session number \
                 can be reused: `down` and then `up` is the way out"
            ),
            Self::CutOff(r) => format!(
                "an earlier check run was cut off (pid {}, started {}); nothing was started. \
                 `workcell-live-checks stop-check`, run in the unit, ends what it left: \
                 {exec} {PROGRAM} stop-check",
                r.process.pid, r.started
            ),
            other => other.to_string(),
        }
    }
}

/// Makes this process the leader of a session, if it is not one.
pub(crate) fn lead_session() -> io::Result<()> {
    if getsid(None)? != getpid() {
        setsid()?;
    }
    Ok(())
}

/// The record file, a regular file of this uid, never through a link. `None` when there is none
/// and `create` is not asked for.
pub(crate) fn open(path: &Path, create: bool) -> io::Result<Option<File>> {
    let mut flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    flags.set(OFlags::CREATE, create);
    let file = match rustix::fs::open(path, flags, Mode::RUSR | Mode::WUSR) {
        Ok(file) => File::from(file),
        Err(rustix::io::Errno::NOENT) if !create => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::other("it is not a file of this user"));
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(Some(file))
}

/// The held lock. It is freed by name when dropped: a child that another thread has just forked
/// still has the file open, so closing it does not free the lock at once.
#[derive(Debug)]
pub(crate) struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        // The end of the process frees what is left.
        let _ = flock(&self.0, FlockOperation::Unlock);
    }
}

/// Takes the lock without waiting; `None` when another holds it.
pub(crate) fn lock(file: &File) -> io::Result<Option<Locked>> {
    match flock(file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(Locked(file.try_clone()?))),
        Err(rustix::io::Errno::WOULDBLOCK) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The record in `file`; `None` when it is cleared or not whole.
pub(crate) fn read(mut file: &File) -> io::Result<Option<Recorded>> {
    let mut text = String::new();
    file.rewind()?;
    file.read_to_string(&mut text)?;
    Ok(parse(&text))
}

fn parse(text: &str) -> Option<Recorded> {
    let mut lines = text.strip_suffix('\n')?.split('\n');
    let (pid, start) = lines.next()?.split_once(' ')?;
    Some(Recorded {
        process: ProcessId {
            pid: pid.parse().ok().filter(|pid| *pid > 1)?,
            start: start.parse().ok()?,
        },
        mode: lines.next()?.to_owned(),
        started: lines.next()?.to_owned(),
        saved_as: lines.next()?.to_owned(),
        before: Before::parse(lines.next().unwrap_or_default()),
    })
}

/// The running processes of the session that the recorded process led. Its number can have been
/// reused, so they are only reported.
pub(crate) fn survivors(procs: &Procs, leader: ProcessId) -> Result<Vec<u32>, ProcError> {
    let mut found = Vec::new();
    for pid in procs.pids()? {
        let member = procs.stat(pid)?.is_some_and(|stat| {
            u32::try_from(stat.session).is_ok_and(|s| s == leader.pid)
                && stat.start >= leader.start
                && stat.is_running()
        });
        if member && pid != leader.pid {
            found.push(pid);
        }
    }
    Ok(found)
}

/// The record of this run. It holds the lock until it is cleared or the process ends.
#[derive(Debug)]
pub struct Claim(Locked);

impl Claim {
    /// Adds `before` to the record.
    pub(crate) fn note(&self, before: &Before) -> io::Result<()> {
        let mut file = &self.0.0;
        file.seek(SeekFrom::End(0))?;
        file.write_all(format!("{}\n", before.word()).as_bytes())
    }

    /// Clears the record and frees the lock: the run ended normally.
    ///
    /// # Errors
    ///
    /// When the file cannot be written.
    pub fn clear(self) -> io::Result<()> {
        self.0.0.set_len(0)
    }
}

/// Takes the lock at `path` and records this process.
///
/// # Errors
///
/// [`Refusal`]: a run is going, or one was cut off or left processes behind, or none of it can be
/// told.
pub fn claim(
    path: &Path,
    procs: &Procs,
    mode: &str,
    started: &str,
    saved_as: Option<&str>,
) -> Result<Claim, Refusal> {
    let mut file = open(path, true)?.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let Some(held) = lock(&file)? else {
        return Err(Refusal::Running(read(&file)?));
    };
    if let Some(earlier) = read(&file)? {
        let leader = earlier.process;
        let pids = survivors(procs, leader)?;
        if !pids.is_empty() && !procs.is_alive(leader)? {
            let session = leader.pid;
            return Err(Refusal::Survivors { session, pids });
        }
        return Err(Refusal::CutOff(earlier));
    }
    let pid = std::process::id();
    let own = procs
        .identify(pid)?
        .ok_or_else(|| io::Error::other("this process is not in /proc"))?;
    let started = started.replace(char::is_control, " ");
    let saved = saved_field(saved_as);
    file.set_len(0)?;
    file.rewind()?;
    let text = format!("{pid} {}\n{mode}\n{started}\n{saved}\n", own.start);
    file.write_all(text.as_bytes())?;
    Ok(Claim(held))
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use workcell_testkit::TempDir;

    use super::*;

    #[test]
    fn a_held_lock_refuses_and_a_cleared_record_does_not() {
        let temp = TempDir::new("check-record");
        let (path, procs) = (temp.join("record"), Procs::default());
        let claim_it = || claim(&path, &procs, "claude", "noon\nish", Some("a\nb"));
        let held = claim_it().unwrap();
        let Err(refusal @ Refusal::Running(Some(_))) = claim_it() else {
            panic!("not refused");
        };
        let Refusal::Running(Some(recorded)) = &refusal else {
            unreachable!();
        };
        assert_eq!(recorded.saved_as, saved_field(Some("a\nb")));
        let pid = std::process::id();
        let message = refusal.message(Bed::Container, "unit");
        assert!(
            message.contains(&format!("(pid {pid}, started noon ish)")),
            "{message}"
        );
        assert!(message.ends_with(&format!("docker exec unit {PROGRAM} stop-check")));
        let message = refusal.message(Bed::Pod, "unit");
        assert!(message.ends_with(&format!("k3s kubectl exec unit -- {PROGRAM} stop-check")));
        held.clear().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"");
        claim_it().unwrap().clear().unwrap();
    }

    #[test]
    fn a_child_of_the_holder_does_not_keep_the_lock() {
        let temp = TempDir::new("check-record-child");
        let path = temp.join("record");
        let held = claim(&path, &Procs::default(), "claude", "", None).unwrap();
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // Once it answers, its exec is over.
        child.stdin.as_mut().unwrap().write_all(b"up\n").unwrap();
        let mut answer = [0; 3];
        child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut answer)
            .unwrap();
        let has_it = std::fs::read_dir(format!("/proc/{}/fd", child.id()))
            .unwrap()
            .any(|fd| std::fs::read_link(fd.unwrap().path()).is_ok_and(|to| to == path));
        assert!(!has_it);
        held.clear().unwrap();
        drop(child.stdin.take());
        child.wait().unwrap();
    }

    #[test]
    fn a_link_is_not_followed_and_no_value_forges_a_field() {
        let temp = TempDir::new("check-record-link");
        std::fs::write(temp.join("target"), "kept").unwrap();
        std::os::unix::fs::symlink(temp.join("target"), temp.join("record")).unwrap();
        assert!(open(&temp.join("record"), true).is_err());
        assert!(open(&temp.join("absent"), false).unwrap().is_none());
        assert_eq!(parse(""), None);
        assert_eq!(parse("1 5\nm\ns\n\n"), None);
        assert_eq!(parse("9 5\nm\ns\n"), None);
        assert!(!saved_field(Some("a\n9 5\r")).contains(char::is_control));
        assert_ne!(saved_field(Some("a\n")), saved_field(Some("a\\n")));
        assert_ne!(saved_field(Some("")), saved_field(None));
    }
}
