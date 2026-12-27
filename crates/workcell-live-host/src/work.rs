//! The work dir and the completed-`up` record in it (O1, E2, R11).

use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::Claim;
use crate::paths::{Host, PathError, check_safe_dir};
use crate::settings::{Bed, Mode};

const RECORD: &str = "completed";
const PART: &str = "completed.new";

/// Why the work dir or its completed-`up` record cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum WorkError {
    #[error(transparent)]
    Path(#[from] PathError),
    #[error("{} exists and has no marker from this program; use another WORKCELL_E2E_WORK", .0.display())]
    Foreign(PathBuf),
    #[error("cannot use {}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("no completed up is recorded in {} (up did not finish, or down ran); run up", .0.display())]
    NotCompleted(PathBuf),
    #[error("{} is incomplete; run up", .0.display())]
    Incomplete(PathBuf),
    #[error("{}: up ran in {ran} mode, check is in {now} mode; use the same mode, or run up", .record.display())]
    OtherMode {
        record: PathBuf,
        ran: String,
        now: &'static str,
    },
    #[error("{}: up ran with image {ran}, check has {now}; use the same tag, or run up", .record.display())]
    OtherTag {
        record: PathBuf,
        ran: String,
        now: String,
    },
    #[error("{}: the tag {image} names another image than the one up completed with; run up", .record.display())]
    OtherId { record: PathBuf, image: String },
}

fn at<T>(path: &Path, result: io::Result<T>) -> Result<T, WorkError> {
    result.map_err(|source| WorkError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn marker(bed: Bed) -> &'static str {
    match bed {
        Bed::Pod => ".created-by-wce2e-run-sh",
        Bed::Container => ".created-by-wce2e-container-sh",
    }
}

/// Whether `file` is there as a regular file. A link does not count.
pub(crate) fn is_marker(file: &Path) -> io::Result<bool> {
    match file.symlink_metadata() {
        Ok(meta) => Ok(meta.is_file()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// The proof that the work dir is ours.
#[derive(Debug)]
pub struct WorkDir {
    path: PathBuf,
    mark: &'static str,
}

impl WorkDir {
    /// Whose is the work dir at `path`? Changes nothing. An unsafe path is `Unknown`: whoever can
    /// change it could also have made the marker, so the marker proves nothing.
    #[must_use]
    pub fn claim(host: &Host, bed: Bed, path: &Path) -> Claim<Self> {
        match check_safe_dir(host, path) {
            Ok(false) => return Claim::Absent,
            Ok(true) => {}
            Err(e) => return Claim::Unknown(e.to_string()),
        }
        let mark = marker(bed);
        match is_marker(&path.join(mark)) {
            Ok(true) => Claim::Ours(Self {
                path: path.to_path_buf(),
                mark,
            }),
            Ok(false) => Claim::Foreign(format!("{} has no marker {mark}", path.display())),
            Err(e) => Claim::Unknown(format!("cannot read the marker in {}: {e}", path.display())),
        }
    }

    /// Makes the work dir for `up`, or takes one that is ours or empty.
    ///
    /// # Errors
    ///
    /// The path is not safe, the directory is foreign, or it cannot be made or marked.
    pub fn prepare(host: &Host, bed: Bed, path: &Path) -> Result<Self, WorkError> {
        let exists = check_safe_dir(host, path)?;
        let mark = marker(bed);
        let file = path.join(mark);
        if !exists {
            if let Some(parent) = path.parent() {
                let mut parents = DirBuilder::new();
                parents.recursive(true).mode(0o755);
                at(parent, parents.create(parent))?;
            }
            at(path, DirBuilder::new().mode(0o700).create(path))?;
        } else if !at(&file, is_marker(&file))? && at(path, fs::read_dir(path))?.next().is_some() {
            return Err(WorkError::Foreign(path.to_path_buf()));
        }
        at(
            path,
            fs::set_permissions(path, Permissions::from_mode(0o700)),
        )?;
        at(&file, fs::write(&file, ""))?;
        Ok(Self {
            path: path.to_path_buf(),
            mark,
        })
    }

    /// Where the work dir is.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Removes the completed-`up` record. None is fine.
    ///
    /// # Errors
    ///
    /// A file of the record is there and cannot be removed.
    pub fn clear_completed(&self) -> Result<(), WorkError> {
        for name in [RECORD, PART] {
            let file = self.path.join(name);
            match fs::remove_file(&file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => at(&file, Err(e))?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Records that `up` finished, so that the record is there whole or not at all.
    ///
    /// # Errors
    ///
    /// The record cannot be written.
    pub fn mark_completed(&self, mode: Mode, image: &str, id: &str) -> Result<(), WorkError> {
        let (part, record) = (self.path.join(PART), self.path.join(RECORD));
        let text = format!("{}\n{image}\n{id}\n", mode.as_str());
        at(&part, fs::write(&part, text))?;
        at(&record, fs::rename(&part, &record))
    }

    /// The record of an `up` that finished in `mode` with the tag `image`.
    ///
    /// # Errors
    ///
    /// There is no whole record, or it is of another mode or tag.
    pub fn require_completed(&self, mode: Mode, image: &str) -> Result<Completed, WorkError> {
        let record = self.path.join(RECORD);
        let text = match fs::read_to_string(&record) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(WorkError::NotCompleted(self.path.clone()));
            }
            read => at(&record, read)?,
        };
        let mut lines = text
            .split_inclusive('\n')
            .map_while(|l| l.strip_suffix('\n'));
        let (Some(ran), Some(tag), Some(id)) = (lines.next(), lines.next(), lines.next()) else {
            return Err(WorkError::Incomplete(record));
        };
        if ran != mode.as_str() {
            let (ran, now) = (ran.to_owned(), mode.as_str());
            return Err(WorkError::OtherMode { record, ran, now });
        }
        if tag != image {
            let (ran, now) = (tag.to_owned(), image.to_owned());
            return Err(WorkError::OtherTag { record, ran, now });
        }
        Ok(Completed {
            image: tag.to_owned(),
            id: id.to_owned(),
            record,
        })
    }

    /// Removes the work dir and all in it, following no link. The marker goes last but for the
    /// directory, so that what a kill leaves behind is still ours.
    ///
    /// # Errors
    ///
    /// Something cannot be removed.
    pub fn remove(self) -> Result<(), WorkError> {
        for entry in at(&self.path, fs::read_dir(&self.path))? {
            let entry = at(&self.path, entry)?;
            if entry.file_name() == self.mark {
                continue;
            }
            let path = entry.path();
            if at(&path, entry.file_type())?.is_dir() {
                at(&path, fs::remove_dir_all(&path))?;
            } else {
                at(&path, fs::remove_file(&path))?;
            }
        }
        let file = self.path.join(self.mark);
        at(&file, fs::remove_file(&file))?;
        at(&self.path, fs::remove_dir(&self.path))
    }
}

/// A completed-`up` record that matches the mode and the tag.
#[derive(Debug)]
pub struct Completed {
    record: PathBuf,
    image: String,
    id: String,
}

impl Completed {
    /// Checks that the tag still names the image that `up` completed with.
    ///
    /// # Errors
    ///
    /// `now`, the id that the tag names, is another one.
    pub fn require_id(&self, now: &str) -> Result<(), WorkError> {
        if now == self.id {
            return Ok(());
        }
        Err(WorkError::OtherId {
            record: self.record.clone(),
            image: self.image.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, symlink};

    use workcell_testkit::TempDir;

    use super::*;

    const IMAGE: &str = "workcell-e2e-pod:dev";

    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }

    /// A trust root, a host that trusts its owner and the path of a work dir in it.
    fn tree() -> (TempDir, Host, PathBuf) {
        let tmp = TempDir::new("live-host-work");
        chmod(tmp.path(), 0o755);
        let host = Host {
            root_uid: tmp.path().metadata().unwrap().uid(),
            trust_root: tmp.path().to_path_buf(),
            ..Host::real()
        };
        let path = tmp.path().join("workcell-e2e");
        (tmp, host, path)
    }

    fn ready() -> (TempDir, Host, PathBuf, WorkDir) {
        let (tmp, host, path) = tree();
        let work = WorkDir::prepare(&host, Bed::Pod, &path).unwrap();
        (tmp, host, path, work)
    }

    fn refusal(work: &WorkDir, mode: Mode, image: &str) -> String {
        let got = work.require_completed(mode, image);
        got.expect_err("must be refused").to_string()
    }

    #[test]
    fn record_content_and_clear() {
        let (_tmp, _host, path, work) = ready();
        work.clear_completed().unwrap();
        work.mark_completed(Mode::Claude, IMAGE, "sha256:01")
            .unwrap();
        let text = fs::read_to_string(path.join(RECORD)).unwrap();
        assert_eq!(text, "claude\nworkcell-e2e-pod:dev\nsha256:01\n");
        assert!(!path.join(PART).exists());
        fs::write(path.join(PART), "claude\n").unwrap();
        work.clear_completed().unwrap();
        assert!(!path.join(RECORD).exists() && !path.join(PART).exists());
    }

    #[test]
    fn missing_and_incomplete_record() {
        let (_tmp, _host, path, work) = ready();
        assert!(refusal(&work, Mode::Claude, IMAGE).contains("no completed up is recorded"));
        for text in ["", "claude\n", "claude\nx\n", "claude\nx\nid"] {
            fs::write(path.join(RECORD), text).unwrap();
            let message = refusal(&work, Mode::Claude, "x");
            assert!(message.contains("is incomplete"), "{text:?}: {message}");
        }
    }

    #[test]
    fn other_mode_tag_and_id() {
        let (_tmp, _host, _path, work) = ready();
        for (ran, now) in [
            (Mode::Claude, Mode::Opencode),
            (Mode::Opencode, Mode::Claude),
        ] {
            work.mark_completed(ran, IMAGE, "sha256:01").unwrap();
            // The mode is looked at before the tag.
            let message = refusal(&work, now, "other:dev");
            let want = format!(
                "up ran in {} mode, check is in {} mode",
                ran.as_str(),
                now.as_str()
            );
            assert!(message.contains(&want), "{message}");
            assert!(refusal(&work, ran, "other:dev").contains("use the same tag"));
            let done = work.require_completed(ran, IMAGE).unwrap();
            done.require_id("sha256:01").unwrap();
            let message = done.require_id("sha256:ff").unwrap_err().to_string();
            assert!(message.contains("names another image"), "{message}");
        }
    }

    #[test]
    fn failed_second_up_leaves_no_record() {
        let (_tmp, host, path, work) = ready();
        work.mark_completed(Mode::Claude, IMAGE, "sha256:01")
            .unwrap();
        let again = WorkDir::prepare(&host, Bed::Pod, &path).unwrap();
        again.clear_completed().unwrap();
        assert!(refusal(&again, Mode::Claude, IMAGE).contains("no completed up"));
    }

    #[test]
    fn empty_dir_is_taken_and_parents_are_made() {
        let (_tmp, host, path) = tree();
        let claim = || WorkDir::claim(&host, Bed::Pod, &path);
        assert!(matches!(claim(), Claim::Absent));
        fs::create_dir(&path).unwrap();
        chmod(&path, 0o755);
        assert!(matches!(claim(), Claim::Foreign(_)));
        WorkDir::prepare(&host, Bed::Pod, &path).unwrap();
        assert_eq!(path.metadata().unwrap().mode() & 0o7777, 0o700);
        assert!(matches!(claim(), Claim::Ours(_)));
        let deep = path.join("a/b/workcell-e2e");
        WorkDir::prepare(&host, Bed::Container, &deep).unwrap();
        assert!(deep.join(".created-by-wce2e-container-sh").is_file());
    }

    #[test]
    fn foreign_dir_and_other_beds_marker() {
        let (_tmp, host, path, _work) = ready();
        chmod(&path, 0o755);
        let claim = WorkDir::claim(&host, Bed::Container, &path);
        assert!(matches!(claim, Claim::Foreign(_)), "{claim:?}");
        let error = WorkDir::prepare(&host, Bed::Container, &path).unwrap_err();
        assert!(error.to_string().contains("another WORKCELL_E2E_WORK"));
        assert_eq!(path.metadata().unwrap().mode() & 0o7777, 0o755);
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
    }

    #[test]
    fn unsafe_path_is_refused_and_unknown() {
        let (tmp, mut host, _path) = tree();
        let real = tmp.path().join("real");
        fs::create_dir(&real).unwrap();
        chmod(&real, 0o755);
        let link = tmp.path().join("link");
        symlink(&real, &link).unwrap();
        let refused = |host: &Host, path: &Path| {
            let error = WorkDir::prepare(host, Bed::Pod, path).unwrap_err();
            assert!(matches!(error, WorkError::Path(_)), "{error}");
            let claim = WorkDir::claim(host, Bed::Pod, path);
            assert!(matches!(claim, Claim::Unknown(_)), "{claim:?}");
            assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
        };
        refused(&host, &link.join("workcell-e2e"));
        chmod(&real, 0o775);
        refused(&host, &real.join("workcell-e2e"));
        chmod(&real, 0o755);
        host.root_uid = host.root_uid.wrapping_add(1);
        refused(&host, &real.join("workcell-e2e"));
    }

    #[test]
    fn remove_follows_no_link() {
        let (tmp, _host, path, work) = ready();
        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("kept"), "").unwrap();
        fs::create_dir(path.join("sub")).unwrap();
        symlink(&outside, path.join("sub/link")).unwrap();
        symlink(&outside, path.join("link")).unwrap();
        work.remove().unwrap();
        assert!(!path.exists());
        assert!(outside.join("kept").is_file());
    }
}
