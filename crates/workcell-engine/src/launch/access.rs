//! File and directory access that does not follow a link a harness may have planted.

use std::fs;
use std::io;
use std::path::Path;

use crate::launch::error::{SessionError, io_err};

/// What to do with an existing entry that is a symlink or not a directory.
#[derive(Clone, Copy)]
pub(super) enum Existing {
    /// Fail with [`SessionError::NotADirectory`].
    Refuse,
    /// Remove it (a symlink itself, never its target) and make a real directory.
    Replace,
}

/// A group and a mode to give a session path so a harness under another uid, in that group only,
/// can use it. Only used on Unix.
#[derive(Debug, Clone, Copy)]
pub(super) struct GroupAccess {
    #[cfg_attr(not(unix), allow(dead_code))]
    gid: u32,
    #[cfg_attr(not(unix), allow(dead_code))]
    mode: u32,
}

impl GroupAccess {
    pub(super) fn new(gid: u32, mode: u32) -> Self {
        Self { gid, mode }
    }

    /// Set the group, then the mode (a chown can clear setgid, so the order matters), both on one
    /// handle opened without following a symlink ([`open_engine_entry`]), so the harness cannot
    /// swap the path between the two calls. The engine's user must be in the group. Use this only
    /// where no creating handle exists (see [`GroupAccess::apply_handle`]).
    #[cfg(unix)]
    fn apply(self, path: &Path, kind: EntryKind) -> Result<(), SessionError> {
        let handle = open_engine_entry(path, kind)?;
        self.apply_handle(&handle, path)
    }

    // The non-Unix stub mirrors the Unix method so callers are the same on both.
    #[allow(clippy::unused_self)]
    #[cfg(not(unix))]
    fn apply(self, _path: &Path, _kind: EntryKind) -> Result<(), SessionError> {
        Err(SessionError::HarnessUserUnsupported)
    }

    /// [`GroupAccess::apply`] on a handle the engine already holds, for example the one returned by
    /// the `create_new` that made the file: no path is looked up, so nothing the harness does to
    /// the path can redirect the fchown or fchmod. `path` is for error messages only.
    #[cfg(unix)]
    pub(super) fn apply_handle(self, handle: &fs::File, path: &Path) -> Result<(), SessionError> {
        use std::os::unix::fs::{PermissionsExt, fchown};
        fchown(handle, None, Some(self.gid)).map_err(|source| SessionError::GroupChown {
            path: path.to_path_buf(),
            gid: self.gid,
            source,
        })?;
        handle
            .set_permissions(fs::Permissions::from_mode(self.mode))
            .map_err(io_err("set permissions of", path))
    }

    // The non-Unix stub mirrors the Unix method so callers are the same on both.
    #[allow(clippy::unused_self)]
    #[cfg(not(unix))]
    pub(super) fn apply_handle(self, _handle: &fs::File, _path: &Path) -> Result<(), SessionError> {
        Err(SessionError::HarnessUserUnsupported)
    }
}

/// What a session path must be for [`open_engine_entry`].
#[derive(Debug, Clone, Copy)]
enum EntryKind {
    Dir,
    // Only the tests open a file by path now; the engine creates files and uses the handle.
    #[cfg_attr(not(all(test, unix)), allow(dead_code))]
    File,
}

/// Open `path` without following a symlink and check, on the handle, that it is the expected kind
/// and owned by the engine's own uid. Flags: `O_NOFOLLOW | O_CLOEXEC` (std adds the latter),
/// read-only, plus `O_DIRECTORY` for a directory or `O_NONBLOCK` for a file (a planted FIFO then
/// cannot block the open). Group and mode changes go through the returned handle (fchown,
/// fchmod), never through the path.
#[cfg(unix)]
fn open_engine_entry(path: &Path, kind: EntryKind) -> Result<fs::File, SessionError> {
    use rustix::fs::OFlags;
    use rustix::io::Errno;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let (flags, expected) = match kind {
        EntryKind::Dir => (OFlags::NOFOLLOW | OFlags::DIRECTORY, "a directory"),
        EntryKind::File => (OFlags::NOFOLLOW | OFlags::NONBLOCK, "a regular file"),
    };
    let not_plain = |found: &'static str| SessionError::NotPlainEntry {
        path: path.to_path_buf(),
        expected,
        found,
    };
    let handle = fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits().cast_signed())
        .open(path)
        .map_err(|source| match Errno::from_io_error(&source) {
            // O_NOFOLLOW on a symlink; O_DIRECTORY on anything that is not a directory.
            Some(Errno::LOOP) => not_plain("a symlink"),
            Some(Errno::NOTDIR) => match fs::symlink_metadata(path) {
                Ok(meta) => not_plain(describe(meta.file_type())),
                Err(_) => not_plain("not a directory"),
            },
            _ => io_err("open", path)(source),
        })?;
    let meta = handle.metadata().map_err(io_err("inspect", path))?;
    let right_kind = match kind {
        EntryKind::Dir => meta.is_dir(),
        EntryKind::File => meta.is_file(),
    };
    if !right_kind {
        return Err(not_plain(describe(meta.file_type())));
    }
    // The effective uid: files the engine creates take the effective (fs) uid.
    let engine_uid = rustix::process::geteuid().as_raw();
    if meta.uid() != engine_uid {
        return Err(SessionError::ForeignOwner {
            path: path.to_path_buf(),
            found_uid: meta.uid(),
            engine_uid,
        });
    }
    // A hard link to another engine-owned file would let a chown or chmod reach that inode.
    if meta.is_file() && meta.nlink() != 1 {
        return Err(not_plain("a file with more than one hard link"));
    }
    Ok(handle)
}

#[cfg(unix)]
fn describe(file_type: fs::FileType) -> &'static str {
    if file_type.is_symlink() {
        "a symlink"
    } else if file_type.is_dir() {
        "a directory"
    } else if file_type.is_file() {
        "a regular file"
    } else {
        "another kind of file"
    }
}

/// Set mode 0700 on a directory the engine owns, on a handle ([`open_engine_entry`]).
#[cfg(unix)]
fn set_private_dir(path: &Path) -> Result<(), SessionError> {
    use std::os::unix::fs::PermissionsExt;
    open_engine_entry(path, EntryKind::Dir)?
        .set_permissions(fs::Permissions::from_mode(0o700))
        .map_err(io_err("set permissions of", path))
}

/// Make `dir` a real directory (mode 0700 on Unix, or `group`'s mode and group when given),
/// looking at it with `symlink_metadata` so a symlink is never followed. The parent must exist.
pub(super) fn ensure_dir(
    dir: &Path,
    existing: Existing,
    group: Option<GroupAccess>,
) -> Result<(), SessionError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => {
            #[cfg(unix)]
            {
                match group {
                    Some(access) => access.apply(dir, EntryKind::Dir)?,
                    None => set_private_dir(dir)?,
                }
            }
            return Ok(());
        }
        Ok(_) => match existing {
            Existing::Refuse => {
                return Err(SessionError::NotADirectory {
                    path: dir.to_path_buf(),
                });
            }
            Existing::Replace => remove_entry(dir)?,
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(source) => return Err(io_err("inspect", dir)(source)),
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(io_err("create", dir))?;
    match group {
        Some(access) => access.apply(dir, EntryKind::Dir),
        None => Ok(()),
    }
}

/// Remove whatever is at `path` without following a symlink; absent is fine.
pub(super) fn remove_entry(path: &Path) -> Result<(), SessionError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(io_err("inspect", path)(source)),
    };
    let result = if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        // A directory symlink on Windows is removed with remove_dir, not remove_file.
        fs::remove_file(path).or_else(|e| fs::remove_dir(path).map_err(|_| e))
    };
    result.map_err(io_err("remove", path))
}

/// The handle-based group and mode changes. A symlink or other odd entry is only reachable
/// through a race with the harness (`ensure_dir`, `place_file` and the srt settings look at
/// or remove the entry first), so these call the primitives directly.
#[cfg(test)]
#[cfg(unix)]
mod open_entry {
    use super::*;
    use crate::launch::testing::{TempRoot, hard_linked_file, linked_dir, mkfifo, mode, own_gid};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    fn found(result: Result<(), SessionError>) -> (&'static str, &'static str) {
        match result {
            Err(SessionError::NotPlainEntry {
                expected, found, ..
            }) => (expected, found),
            other => panic!("expected NotPlainEntry, got {other:?}"),
        }
    }

    #[test]
    fn a_symlink_where_a_directory_belongs_is_not_followed() {
        let tmp = TempRoot::new("oe-dirlink");
        let gid = own_gid(&tmp);
        let (target, link) = linked_dir(&tmp);
        let before = (mode(&target), fs::metadata(&target).unwrap().gid());
        let with_group = GroupAccess::new(gid, 0o2770).apply(&link, EntryKind::Dir);
        assert_eq!(found(with_group), ("a directory", "a symlink"));
        assert_eq!(found(set_private_dir(&link)), ("a directory", "a symlink"));
        assert_eq!(
            (mode(&target), fs::metadata(&target).unwrap().gid()),
            before
        );
    }

    #[test]
    fn a_symlink_where_a_file_belongs_is_not_followed() {
        let tmp = TempRoot::new("oe-filelink");
        let gid = own_gid(&tmp);
        let target = tmp.0.join("target.txt");
        fs::write(&target, "x").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        let link = tmp.0.join("link.txt");
        symlink(&target, &link).unwrap();
        let result = GroupAccess::new(gid, 0o660).apply(&link, EntryKind::File);
        assert_eq!(found(result), ("a regular file", "a symlink"));
        assert_eq!(mode(&target), 0o644);
        // A dangling link is a symlink too.
        let dangling = tmp.0.join("dangling");
        symlink(tmp.0.join("nowhere"), &dangling).unwrap();
        let result = GroupAccess::new(gid, 0o660).apply(&dangling, EntryKind::File);
        assert_eq!(found(result), ("a regular file", "a symlink"));
    }

    #[test]
    fn the_wrong_kind_of_entry_is_named() {
        let tmp = TempRoot::new("oe-kind");
        let gid = own_gid(&tmp);
        let file = tmp.0.join("f");
        fs::write(&file, "x").unwrap();
        let result = GroupAccess::new(gid, 0o2770).apply(&file, EntryKind::Dir);
        assert_eq!(found(result), ("a directory", "a regular file"));
        let dir = tmp.0.join("d");
        fs::create_dir(&dir).unwrap();
        let result = GroupAccess::new(gid, 0o660).apply(&dir, EntryKind::File);
        assert_eq!(found(result), ("a regular file", "a directory"));
    }

    #[test]
    fn a_fifo_where_a_file_belongs_does_not_block() {
        let tmp = TempRoot::new("oe-fifo");
        let gid = own_gid(&tmp);
        let fifo = tmp.0.join("fifo");
        if mkfifo(&fifo).is_none() {
            return;
        }
        // A blocking open would hang here, and `cargo test` names the hanging test.
        let result = GroupAccess::new(gid, 0o660).apply(&fifo, EntryKind::File);
        assert_eq!(found(result), ("a regular file", "another kind of file"));
    }

    #[test]
    fn the_happy_path_sets_group_and_mode_on_an_owned_entry() {
        let tmp = TempRoot::new("oe-happy");
        let gid = own_gid(&tmp);
        let dir = tmp.0.join("d");
        fs::create_dir(&dir).unwrap();
        GroupAccess::new(gid, 0o2770)
            .apply(&dir, EntryKind::Dir)
            .unwrap();
        assert_eq!(mode(&dir), 0o2770);
        set_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        let file = tmp.0.join("f");
        fs::write(&file, "x").unwrap();
        GroupAccess::new(gid, 0o640)
            .apply(&file, EntryKind::File)
            .unwrap();
        assert_eq!(mode(&file), 0o640);
        assert_eq!(fs::metadata(&file).unwrap().gid(), gid);
    }

    #[test]
    fn a_foreign_owned_entry_is_refused_when_the_test_can_make_one() {
        let tmp = TempRoot::new("oe-foreign");
        let gid = own_gid(&tmp);
        let engine_uid = rustix::process::getuid().as_raw();
        if engine_uid != 0 {
            // Without root there is no way to hand an entry to another uid, and every entry
            // the engine can reach is its own; see `the_entry_errors_read_clearly` in
            // `launch/error.rs`.
            eprintln!("skipped: needs root to create an entry owned by another uid");
            return;
        }
        let dir = tmp.0.join("d");
        fs::create_dir(&dir).unwrap();
        std::os::unix::fs::chown(&dir, Some(12345), Some(gid)).unwrap();
        let file = tmp.0.join("f");
        fs::write(&file, "x").unwrap();
        std::os::unix::fs::chown(&file, Some(12345), Some(gid)).unwrap();
        let before = (mode(&dir), mode(&file));
        for (path, kind) in [(&dir, EntryKind::Dir), (&file, EntryKind::File)] {
            let result = GroupAccess::new(gid, 0o660).apply(path, kind);
            assert!(
                matches!(
                    result,
                    Err(SessionError::ForeignOwner {
                        found_uid: 12345,
                        engine_uid: 0,
                        ..
                    })
                ),
                "{result:?}"
            );
        }
        assert!(matches!(
            set_private_dir(&dir),
            Err(SessionError::ForeignOwner { .. })
        ));
        assert_eq!((mode(&dir), mode(&file)), before);
    }

    #[test]
    fn a_file_with_a_second_hard_link_is_refused_and_left_unchanged() {
        let tmp = TempRoot::new("oe-hardlink");
        let gid = own_gid(&tmp);
        let (original, alias) = hard_linked_file(&tmp);
        let before = (mode(&original), fs::metadata(&original).unwrap().gid());
        for path in [&original, &alias] {
            let result = GroupAccess::new(gid, 0o660).apply(path, EntryKind::File);
            assert_eq!(
                found(result),
                ("a regular file", "a file with more than one hard link")
            );
        }
        assert_eq!(
            (mode(&original), fs::metadata(&original).unwrap().gid()),
            before
        );
        assert_eq!(mode(&alias), before.0);
        // With the second link gone the same file is accepted.
        fs::remove_file(&alias).unwrap();
        GroupAccess::new(gid, 0o660)
            .apply(&original, EntryKind::File)
            .unwrap();
        assert_eq!(mode(&original), 0o660);
    }
}
