//! The session directory, the session environment and the srt wrapping
//! (docs/adr/0017-harness-environment-contract.md).
//!
//! The engine owns one directory per workflow run and agent: `<sessions_root>/<run_id>/<agent>/`.
//! It holds the harness's HOME (`home/`, where its config and session history live), its scratch
//! space (`tmp/`) and the srt settings file (`srt-settings.json`). The step's working directory
//! is not part of it and is never written to.
//!
//! This module only builds values and touches the session directory. Starting the child is
//! [`crate::launch::process`]'s job. Everything that becomes a path component is checked, never rewritten:
//! a name that is not plain is refused.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::harness::{Harness, LaunchSpec, SessionFile};
use crate::config::{HarnessUser, SandboxConfig};
use crate::launch::process::ChildEnv;
use crate::profile::Profile;

/// Variables a process needs in order to start, copied by name from the engine's environment
/// when set. A harness adds anything else through [`LaunchSpec::pass_through`]; nothing else is
/// inherited. HOME, TMPDIR and their Windows equivalents are not here: the engine sets them
/// itself, to session paths ([`owned_env`]).
///
/// - `PATH`: the child and its helpers find programs (node, git, shells) through it.
/// - Unix `LANG`: the character set of text the child reads and writes.
/// - Windows `SystemRoot`, `SystemDrive`, `windir`: the system libraries and sockets will not
///   load without them. `ComSpec`, `PATHEXT`: running `.cmd` shims. `ProgramFiles`,
///   `ProgramData`: where installed tools look for shared files.
///
/// None of these holds a secret value. The list never grows by itself.
pub const SESSION_BASE_ENV: &[&str] = &[
    "PATH",
    #[cfg(unix)]
    "LANG",
    #[cfg(windows)]
    "SystemRoot",
    #[cfg(windows)]
    "SystemDrive",
    #[cfg(windows)]
    "windir",
    #[cfg(windows)]
    "ComSpec",
    #[cfg(windows)]
    "PATHEXT",
    #[cfg(windows)]
    "ProgramFiles",
    #[cfg(windows)]
    "ProgramData",
];

/// File name of the srt settings inside the session directory.
pub const SRT_SETTINGS_FILE: &str = "srt-settings.json";

/// The command steps' start directory, below the session root.
const START_DIR: &str = "start";

/// Name of the empty marker file `prepare` puts in a run directory. `remove_run` deletes only a
/// directory that has it.
pub const RUN_MARKER: &str = ".workcell-run";

/// What kind of name was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameKind {
    /// A run id.
    RunId,
    /// An agent name.
    Agent,
    /// A harness session file path.
    FilePath,
}

impl std::fmt::Display for NameKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RunId => "run id",
            Self::Agent => "agent name",
            Self::FilePath => "session file path",
        })
    }
}

/// Why a session operation failed.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// A name that would become a path or path component is not plain.
    #[error("unsafe {kind} {name:?}")]
    UnsafeName {
        /// Which name.
        kind: NameKind,
        /// The refused name (never a secret).
        name: String,
    },
    /// A file system operation failed.
    #[error("{op} {}: {source}", path.display())]
    Io {
        /// What was being done.
        op: &'static str,
        /// The path it was done to.
        path: PathBuf,
        /// The underlying error.
        source: io::Error,
    },
    /// A path that must be a real directory is a symlink or something else. It is never followed.
    #[error("not a plain directory (symlink or other file): {}", path.display())]
    NotADirectory {
        /// The path.
        path: PathBuf,
    },
    /// A run directory exists but the engine did not create it (no marker file), so it is not
    /// deleted.
    #[error("not an engine-created run directory (no {RUN_MARKER} marker): {}", path.display())]
    NotARunDirectory {
        /// The directory.
        path: PathBuf,
    },
    /// A path that must be written as a string is not valid UTF-8.
    #[error("path is not valid UTF-8: {}", path.display())]
    NonUtf8Path {
        /// The path.
        path: PathBuf,
    },
    /// Giving a session path to the harness group failed. The engine's user must be a member of
    /// that group: it cannot change the group of its own files to one it is not in.
    #[error(
        "cannot give {} to group {gid}: the engine's user must be a member of the harness group (gid {gid}): {source}",
        path.display()
    )]
    GroupChown {
        /// The path.
        path: PathBuf,
        /// The harness group id.
        gid: u32,
        /// The underlying error.
        source: io::Error,
    },
    /// A session path the engine must change the group or mode of is not what it placed there
    /// (a symlink, or the wrong kind of file). It is never followed or changed.
    #[error("{} is {found}, expected {expected}; left unchanged", path.display())]
    NotPlainEntry {
        /// The path.
        path: PathBuf,
        /// What it should be: `a directory` or `a regular file`.
        expected: &'static str,
        /// What it is.
        found: &'static str,
    },
    /// A session path the engine must change the group or mode of is owned by another uid, for
    /// example a directory the harness created in place of one the engine placed. It is left
    /// unchanged.
    #[error(
        "{} is owned by uid {found_uid}, not by the engine (uid {engine_uid}); left unchanged",
        path.display()
    )]
    ForeignOwner {
        /// The path.
        path: PathBuf,
        /// The owner found.
        found_uid: u32,
        /// The engine's own uid.
        engine_uid: u32,
    },
    /// `harness_user` is set on a platform that cannot run the harness under another uid.
    #[error("harness_user is only supported on Unix")]
    HarnessUserUnsupported,
    /// The srt settings were asked for, but the sandbox kind is `none`, which has none.
    #[error("sandbox kind \"none\" has no srt settings")]
    NoSandbox,
    /// The srt settings could not be rendered.
    #[error("cannot render the srt settings: {0}")]
    Render(#[from] serde_json::Error),
}

fn io_err(op: &'static str, path: &Path) -> impl FnOnce(io::Error) -> SessionError {
    let path = path.to_path_buf();
    move |source| SessionError::Io { op, path, source }
}

/// A run id or agent name: non-empty, not `.` or `..`, no trailing `.`, only ASCII letters,
/// digits, `.`, `_`, `-`.
///
/// Names are compared by the file system. On a case-insensitive one (Windows, macOS: development
/// only) two names that differ only in case share a directory.
fn check_component(kind: NameKind, name: &str) -> Result<(), SessionError> {
    let plain = !name.is_empty()
        && name != "."
        && !name.ends_with('.')
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if plain {
        Ok(())
    } else {
        Err(SessionError::UnsafeName {
            kind,
            name: name.to_owned(),
        })
    }
}

/// A session file path: relative, forward slashes, no empty, `.` or `..` component, no backslash,
/// no `:` anywhere (drive letters and stream names, on every platform).
fn check_file_path(path: &str) -> Result<(), SessionError> {
    let plain = !path.is_empty()
        && !path.contains('\\')
        && !path.contains(':')
        && !Path::new(path).has_root()
        && !Path::new(path).is_absolute()
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
    if plain {
        Ok(())
    } else {
        Err(SessionError::UnsafeName {
            kind: NameKind::FilePath,
            name: path.to_owned(),
        })
    }
}

fn utf8(path: &Path) -> Result<&str, SessionError> {
    path.to_str().ok_or_else(|| SessionError::NonUtf8Path {
        path: path.to_path_buf(),
    })
}

/// Whether two environment variable names are the same variable: case-insensitive on Windows,
/// exact on Unix.
fn same_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// The paths of one session directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDir {
    /// `<sessions_root>/<run_id>/<agent>`.
    pub root: PathBuf,
    /// The harness's HOME: `<root>/home`.
    pub home: PathBuf,
    /// The harness's scratch space: `<root>/tmp`.
    pub tmp: PathBuf,
    /// The srt settings file: `<root>/srt-settings.json`.
    pub srt_settings: PathBuf,
}

impl SessionDir {
    /// The layout for a run and agent. Touches no file. Refuses a run id or agent name that is
    /// not plain.
    ///
    /// # Errors
    ///
    /// [`SessionError::UnsafeName`] when `run_id` or `agent` is not a plain path component.
    pub fn locate(sessions_root: &Path, run_id: &str, agent: &str) -> Result<Self, SessionError> {
        check_component(NameKind::RunId, run_id)?;
        check_component(NameKind::Agent, agent)?;
        let root = sessions_root.join(run_id).join(agent);
        Ok(Self {
            home: root.join("home"),
            tmp: root.join("tmp"),
            srt_settings: root.join(SRT_SETTINGS_FILE),
            root,
        })
    }

    /// Create the directory tree and write the harness's files under `home`, overwriting. Safe to
    /// call again. On Unix the directories get mode 0700. Every file path is checked before
    /// anything is written.
    ///
    /// The harness can write inside `home` and `tmp`, and the directory is reused by later steps,
    /// so nothing here follows a symlink. `home` and `tmp` that are symlinks are refused. Below
    /// `home`, a path component that is a symlink or not a directory is replaced by a real
    /// directory, and a final file is removed and created anew.
    ///
    /// Also puts the [`RUN_MARKER`] file in the run directory, which [`remove_run`] requires.
    ///
    /// # Errors
    ///
    /// As [`SessionDir::prepare_as`] with no user.
    pub fn prepare(&self, files: &[SessionFile]) -> Result<(), SessionError> {
        self.prepare_as(files, None)
    }

    /// [`SessionDir::prepare`] for a harness that runs as `user` (Unix only; on other platforms a
    /// `Some` fails with [`SessionError::HarnessUserUnsupported`] before anything is touched).
    ///
    /// With a user, the group of what the harness needs is set to `user.gid`: the run directory
    /// and the agent root get mode 0750, `home`, `tmp` and the directories below `home` get mode
    /// 2770 (setgid), and the files get mode 0660. The engine's user must be in that group.
    ///
    /// # Errors
    ///
    /// [`SessionError::HarnessUserUnsupported`] for a user on a non-Unix platform;
    /// [`SessionError::UnsafeName`] for a file path that is not plain;
    /// [`SessionError::NotADirectory`] when `home` or `tmp` is a symlink or not a directory;
    /// [`SessionError::Io`], [`SessionError::NotPlainEntry`] or [`SessionError::GroupChown`] when
    /// a path cannot be created, written, checked or given to the harness group.
    pub fn prepare_as(
        &self,
        files: &[SessionFile],
        user: Option<HarnessUser>,
    ) -> Result<(), SessionError> {
        #[cfg(not(unix))]
        if user.is_some() {
            return Err(SessionError::HarnessUserUnsupported);
        }
        let traverse = user.map(|u| GroupAccess::new(u.gid, 0o750));
        let shared = user.map(|u| GroupAccess::new(u.gid, 0o2770));
        for file in files {
            check_file_path(&file.path)?;
        }
        if let Some(run_dir) = self.root.parent() {
            if let Some(sessions_root) = run_dir.parent() {
                fs::create_dir_all(sessions_root).map_err(io_err("create", sessions_root))?;
            }
            ensure_dir(run_dir, Existing::Refuse, traverse)?;
            let marker = run_dir.join(RUN_MARKER);
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&marker)
            {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(io_err("create", &marker)(source)),
            }
        }
        ensure_dir(&self.root, Existing::Refuse, traverse)?;
        for dir in [&self.home, &self.tmp] {
            ensure_dir(dir, Existing::Refuse, shared)?;
        }
        for file in files {
            self.place_file(file, user.map(|u| u.gid))?;
        }
        Ok(())
    }

    fn place_file(&self, file: &SessionFile, gid: Option<u32>) -> Result<(), SessionError> {
        let mut current = self.home.clone();
        let mut parts = file.path.split('/').peekable();
        while let Some(part) = parts.next() {
            current.push(part);
            if parts.peek().is_some() {
                ensure_dir(
                    &current,
                    Existing::Replace,
                    gid.map(|g| GroupAccess::new(g, 0o2770)),
                )?;
            } else {
                remove_entry(&current)?;
                let mut out = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&current)
                    .map_err(io_err("create", &current))?;
                io::Write::write_all(&mut out, file.contents.as_bytes())
                    .map_err(io_err("write", &current))?;
                if let Some(gid) = gid {
                    GroupAccess::new(gid, 0o660).apply_handle(&out, &current)?;
                }
            }
        }
        Ok(())
    }

    /// `<root>/start`, the path [`SessionDir::prepare_start_dir`] creates. Touches no file.
    #[must_use]
    pub fn start_dir(&self) -> PathBuf {
        self.root.join(START_DIR)
    }

    /// Create `<root>/start`, the directory the process tree of a command step, or of an agent
    /// step under srt, is started in, with the owner and mode of `tmp`. Call after
    /// [`SessionDir::prepare_as`]. srt puts mask files into the directory it is started in, which
    /// must therefore not be the workspace.
    ///
    /// # Errors
    ///
    /// [`SessionError::NotADirectory`] when something else is at the path;
    /// [`SessionError::Io`], [`SessionError::NotPlainEntry`] or [`SessionError::GroupChown`] when
    /// it cannot be created, checked or given to the harness group.
    pub fn prepare_start_dir(&self, user: Option<HarnessUser>) -> Result<PathBuf, SessionError> {
        let start = self.start_dir();
        let shared = user.map(|u| GroupAccess::new(u.gid, 0o2770));
        ensure_dir(&start, Existing::Refuse, shared)?;
        Ok(start)
    }

    /// Write an agent step's srt settings file, overwriting: the content is
    /// [`agent_srt_settings_json`]. Call after [`SessionDir::prepare`]. With no sandbox nothing is
    /// written. With a `user` the file gets group `user.gid` and mode 0640 (readable, not
    /// replaceable: the agent root is 0750).
    ///
    /// # Errors
    ///
    /// [`SessionError::HarnessUserUnsupported`] for a user on a non-Unix platform;
    /// [`SessionError::NonUtf8Path`] when a path in the settings is not valid UTF-8;
    /// [`SessionError::Io`] or [`SessionError::GroupChown`] when the file cannot be written or
    /// given to the harness group.
    pub(crate) fn write_agent_srt_settings(
        &self,
        sandbox: &SandboxConfig,
        cwd: &Path,
        start: Option<&Path>,
        deny_write: &[PathBuf],
        user: Option<HarnessUser>,
    ) -> Result<(), SessionError> {
        self.write_settings_file(user, || match sandbox {
            SandboxConfig::None {} => Ok(None),
            SandboxConfig::Srt { .. } => {
                agent_srt_settings_json(sandbox, cwd, self, start, deny_write).map(Some)
            }
        })
    }

    /// The settings file of a command step, written like
    /// [`SessionDir::write_agent_srt_settings`] writes an agent step's: the allow-list as `sandbox`
    /// holds it, so without the model listener, one more writable directory, `extra_write`, and no
    /// deny list.
    pub(crate) fn write_srt_settings_with(
        &self,
        sandbox: &SandboxConfig,
        cwd: &Path,
        extra_write: Option<&Path>,
        user: Option<HarnessUser>,
    ) -> Result<(), SessionError> {
        self.write_settings_file(user, || match sandbox {
            SandboxConfig::None {} => Ok(None),
            SandboxConfig::Srt {
                weaker_nested,
                allowed_domains,
                deny_read,
                ..
            } => render_srt_settings(
                *weaker_nested,
                allowed_domains,
                deny_read,
                cwd,
                self,
                extra_write,
                &[],
            )
            .map(Some),
        })
    }

    /// Write what `render` returns to the settings file; `None` writes nothing. A `user` that the
    /// platform does not support is refused first.
    fn write_settings_file(
        &self,
        user: Option<HarnessUser>,
        render: impl FnOnce() -> Result<Option<String>, SessionError>,
    ) -> Result<(), SessionError> {
        #[cfg(not(unix))]
        if user.is_some() {
            return Err(SessionError::HarnessUserUnsupported);
        }
        let Some(json) = render()? else {
            return Ok(());
        };
        // Link-safe like `place_file`: drop whatever is there, then create a fresh file.
        remove_entry(&self.srt_settings)?;
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.srt_settings)
            .map_err(io_err("create", &self.srt_settings))?;
        io::Write::write_all(&mut out, json.as_bytes())
            .map_err(io_err("write", &self.srt_settings))?;
        if let Some(user) = user {
            GroupAccess::new(user.gid, 0o640).apply_handle(&out, &self.srt_settings)?;
        }
        Ok(())
    }
}

/// What to do with an existing entry that is a symlink or not a directory.
#[derive(Clone, Copy)]
enum Existing {
    /// Fail with [`SessionError::NotADirectory`].
    Refuse,
    /// Remove it (a symlink itself, never its target) and make a real directory.
    Replace,
}

/// A group and a mode to give a session path so a harness under another uid, in that group only,
/// can use it. Only used on Unix.
#[derive(Debug, Clone, Copy)]
struct GroupAccess {
    #[cfg_attr(not(unix), allow(dead_code))]
    gid: u32,
    #[cfg_attr(not(unix), allow(dead_code))]
    mode: u32,
}

impl GroupAccess {
    fn new(gid: u32, mode: u32) -> Self {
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
    fn apply_handle(self, handle: &fs::File, path: &Path) -> Result<(), SessionError> {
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
    fn apply_handle(self, _handle: &fs::File, _path: &Path) -> Result<(), SessionError> {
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
fn ensure_dir(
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
fn remove_entry(path: &Path) -> Result<(), SessionError> {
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

/// Make sure the workspace directory exists. A missing one is created, with its missing parents,
/// like a session `home`: mode 2770 and the harness group with a harness user, 0700 without. One
/// that exists must be a real directory and is left as it is: contents, owner and mode.
///
/// # Errors
///
/// [`SessionError::NotADirectory`] when something else, a symlink included, is at the path;
/// [`SessionError::HarnessUserUnsupported`] for a user on a non-Unix platform;
/// [`SessionError::Io`] or [`SessionError::GroupChown`] when it cannot be created or given to the
/// harness group.
pub(crate) fn provision_workspace(
    workspace: &Path,
    user: Option<HarnessUser>,
) -> Result<(), SessionError> {
    #[cfg(not(unix))]
    if user.is_some() {
        return Err(SessionError::HarnessUserUnsupported);
    }
    // `symlink_metadata` follows a link named with a trailing separator; the components have none.
    let workspace: PathBuf = workspace.components().collect();
    let workspace = workspace.as_path();
    match fs::symlink_metadata(workspace) {
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(SessionError::NotADirectory {
                path: workspace.to_path_buf(),
            });
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(source) => return Err(io_err("inspect", workspace)(source)),
    }
    if let Some(parent) = workspace.parent() {
        fs::create_dir_all(parent).map_err(io_err("create", parent))?;
    }
    ensure_dir(
        workspace,
        Existing::Refuse,
        user.map(|u| GroupAccess::new(u.gid, 0o2770)),
    )
}

/// Git's `safe.directory=<workspace>` as environment config pair number `index`, with
/// `GIT_CONFIG_COUNT` set to end after it. Git refuses a repository that another user owns, which
/// the engine-created workspace is to a harness user.
///
/// # Errors
///
/// [`SessionError::NonUtf8Path`] when the workspace path is not valid UTF-8.
pub(crate) fn safe_directory_env(
    index: usize,
    workspace: &Path,
) -> Result<[(String, String); 3], SessionError> {
    let path = utf8(workspace)?;
    // Git compares the text, so a trailing slash would not match.
    let path = match path.trim_end_matches('/') {
        "" => path,
        trimmed => trimmed,
    };
    Ok([
        ("GIT_CONFIG_COUNT".to_owned(), (index + 1).to_string()),
        (
            format!("GIT_CONFIG_KEY_{index}"),
            "safe.directory".to_owned(),
        ),
        (format!("GIT_CONFIG_VALUE_{index}"), path.to_owned()),
    ])
}

/// The variables the engine sets itself, to session paths, for `harness` on this platform. They
/// are never taken from the engine's environment.
///
/// Unix: `HOME`, `TMPDIR`. Windows (development only): `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`,
/// `TEMP`, `TMP`. Plus whatever the harness adds ([`Harness::session_env`]).
///
/// # Errors
///
/// [`SessionError::NonUtf8Path`] when a session path is not valid UTF-8.
pub fn owned_env(
    dir: &SessionDir,
    harness: &dyn Harness,
) -> Result<BTreeMap<String, String>, SessionError> {
    let mut env = owned_path_env(dir)?;
    env.extend(harness.session_env(&dir.home));
    Ok(env)
}

/// The part of [`owned_env`] that does not depend on a harness: the home and temp variables.
pub(crate) fn owned_path_env(dir: &SessionDir) -> Result<BTreeMap<String, String>, SessionError> {
    let home = utf8(&dir.home)?;
    let tmp = utf8(&dir.tmp)?;
    let mut env = BTreeMap::new();
    let mut set = |name: &str, value: &str| {
        env.insert(name.to_owned(), value.to_owned());
    };
    if cfg!(windows) {
        let roaming = dir.home.join("AppData").join("Roaming");
        let local = dir.home.join("AppData").join("Local");
        set("USERPROFILE", home);
        set("APPDATA", utf8(&roaming)?);
        set("LOCALAPPDATA", utf8(&local)?);
        set("TEMP", tmp);
        set("TMP", tmp);
    } else {
        set("HOME", home);
        set("TMPDIR", tmp);
    }
    Ok(env)
}

/// The environment for a harness child, built in this order, a later group winning on a clash:
///
/// 1. [`SESSION_BASE_ENV`] names that `lookup` finds (skipped when the spec sets the name).
/// 2. The spec's pass-through names that `lookup` finds.
/// 3. The spec's fixed pairs.
/// 4. `owned`, the engine-owned variables: they replace any variable of the same name, so
///    nothing from the engine's environment or the config can override them.
///
/// `ChildEnv::base` lists the base names that were found and survived.
pub fn session_env(
    spec: &LaunchSpec,
    owned: &BTreeMap<String, String>,
    lookup: impl Fn(&str) -> Option<String>,
) -> ChildEnv {
    let from_spec = spec.resolve_env(&lookup);
    let mut vars = BTreeMap::new();
    let mut base = Vec::new();
    for &name in SESSION_BASE_ENV {
        if from_spec.keys().any(|key| same_name(key, name)) || vars.contains_key(name) {
            continue;
        }
        if let Some(value) = lookup(name) {
            vars.insert(name.to_owned(), value);
            base.push(name.to_owned());
        }
    }
    vars.extend(from_spec);
    for (name, value) in owned {
        vars.retain(|key, _| !same_name(key, name));
        base.retain(|key| !same_name(key, name));
        vars.insert(name.clone(), value.clone());
    }
    ChildEnv { vars, base }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SrtSettings<'a> {
    enable_weaker_nested_sandbox: bool,
    network: SrtNetwork<'a>,
    filesystem: SrtFilesystem<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SrtNetwork<'a> {
    allowed_domains: &'a [String],
    denied_domains: [&'a str; 0],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SrtFilesystem<'a> {
    deny_read: &'a [String],
    allow_write: Vec<&'a str>,
    deny_write: Vec<&'a str>,
}

/// The srt settings for a session, pretty-printed with a trailing newline. Writable: the step's
/// working directory `cwd`, the session home and tmp. Nothing else is writable.
///
/// This is the plain builder for the given inputs. It is NOT an agent step's complete settings: it
/// adds no model listener, no start directory and no deny list. For those use
/// [`agent_srt_settings_json`].
///
/// # Errors
///
/// [`SessionError::NonUtf8Path`] when `cwd` or a session path is not valid UTF-8;
/// [`SessionError::Render`] when the settings cannot be serialized.
pub fn srt_settings_json(
    weaker_nested: bool,
    allowed_domains: &[String],
    deny_read: &[String],
    cwd: &Path,
    dir: &SessionDir,
) -> Result<String, SessionError> {
    render_srt_settings(
        weaker_nested,
        allowed_domains,
        deny_read,
        cwd,
        dir,
        None,
        &[],
    )
}

/// The complete srt settings of an agent step, pretty-printed with a trailing newline. The
/// executor itself writes its settings file with this content
/// (docs/adr/0037-per-step-sandbox-profiles-and-git-protection.md, D4).
///
/// The network allow-list is the agent profile's: the configured entries, then the model
/// listener's literal when `model_loopback_port` is set. `denyRead` is the configured list.
/// Writable: the step's working directory `cwd`, the session home and tmp, and `start` when given.
/// `denyWrite` is `deny_write`.
///
/// # Errors
///
/// [`SessionError::NoSandbox`] for [`SandboxConfig::None`], which has no settings;
/// [`SessionError::NonUtf8Path`] when a path in the settings is not valid UTF-8;
/// [`SessionError::Render`] when the settings cannot be serialized.
pub fn agent_srt_settings_json(
    sandbox: &SandboxConfig,
    cwd: &Path,
    dir: &SessionDir,
    start: Option<&Path>,
    deny_write: &[PathBuf],
) -> Result<String, SessionError> {
    let SandboxConfig::Srt {
        weaker_nested,
        allowed_domains,
        deny_read,
        model_loopback_port,
        ..
    } = sandbox
    else {
        return Err(SessionError::NoSandbox);
    };
    let profile = Profile::Agent {
        allowed_domains,
        model_loopback_port: *model_loopback_port,
    };
    render_srt_settings(
        *weaker_nested,
        &profile.allowed_domains(),
        deny_read,
        cwd,
        dir,
        start,
        deny_write,
    )
}

/// [`srt_settings_json`] with `extra_write` added to the writable paths and writes to
/// `deny_write` refused.
fn render_srt_settings(
    weaker_nested: bool,
    allowed_domains: &[String],
    deny_read: &[String],
    cwd: &Path,
    dir: &SessionDir,
    extra_write: Option<&Path>,
    deny_write: &[PathBuf],
) -> Result<String, SessionError> {
    let mut allow_write = vec![utf8(cwd)?, utf8(&dir.home)?, utf8(&dir.tmp)?];
    if let Some(path) = extra_write {
        allow_write.push(utf8(path)?);
    }
    let settings = SrtSettings {
        enable_weaker_nested_sandbox: weaker_nested,
        network: SrtNetwork {
            allowed_domains,
            denied_domains: [],
        },
        filesystem: SrtFilesystem {
            deny_read,
            allow_write,
            deny_write: deny_write
                .iter()
                .map(|path| utf8(path))
                .collect::<Result<_, _>>()?,
        },
    };
    let mut text = serde_json::to_string_pretty(&settings)?;
    text.push('\n');
    Ok(text)
}

/// The command and arguments to start the harness. With srt:
/// `<srt> --settings <settings> -- env TMPDIR=<tmp> <command> <args...>` (srt sets its own
/// `TMPDIR`, so the wrapped command sets ours again). Without a sandbox: the harness command and
/// arguments unchanged. A path that is not valid UTF-8 is written lossily here;
/// [`agent_srt_settings_json`] and [`owned_env`] refuse such paths first.
#[must_use]
pub fn wrap_command(
    sandbox: &SandboxConfig,
    spec: &LaunchSpec,
    dir: &SessionDir,
) -> (String, Vec<String>) {
    match sandbox {
        SandboxConfig::None {} => (spec.command.clone(), spec.args.clone()),
        SandboxConfig::Srt { command, .. } => {
            let mut args = vec![
                "--settings".to_owned(),
                dir.srt_settings.to_string_lossy().into_owned(),
                "--".to_owned(),
                "env".to_owned(),
                format!("TMPDIR={}", dir.tmp.to_string_lossy()),
                spec.command.clone(),
            ];
            args.extend(spec.args.iter().cloned());
            (command.clone(), args)
        }
    }
}

/// The script of the shell that changes into an agent step's working directory and then becomes
/// the harness; `$1` is the directory and the rest is the command. It is run as
/// `/bin/sh -c <script> sh <directory> <command> <args...>`, so a harness's own argv starts two
/// arguments after the script (`sh`, then the directory). Unlike the wrapper of command steps it
/// writes no start marker: the harness speaks ACP on its stdio, and nothing may be written before
/// it.
pub const AGENT_CWD_WRAPPER: &str = "cd -P -- \"$1\" || exit 125; shift; exec \"$@\"";

/// `spec` started through [`AGENT_CWD_WRAPPER`] in `cwd`, for a harness whose sandbox is started
/// somewhere else: `/bin/sh -c <script> sh <cwd> <command> <args...>`.
fn in_directory(spec: &LaunchSpec, cwd: &Path) -> Result<LaunchSpec, SessionError> {
    let mut args = vec![
        "-c".to_owned(),
        AGENT_CWD_WRAPPER.to_owned(),
        "sh".to_owned(),
        utf8(cwd)?.to_owned(),
        spec.command.clone(),
    ];
    args.extend(spec.args.iter().cloned());
    Ok(LaunchSpec {
        command: "/bin/sh".to_owned(),
        args,
        ..spec.clone()
    })
}

/// The complete program and arguments of an agent step: exactly what the executor itself spawns
/// (docs/adr/0037-per-step-sandbox-profiles-and-git-protection.md, D4). From the inside out:
///
/// 1. With a `start` directory, the harness is entered in `cwd` through [`AGENT_CWD_WRAPPER`],
///    because the caller spawns the command in `start`. Only whether `start` is given matters
///    here; its path is not part of the command.
/// 2. [`wrap_command`].
/// 3. With a `user`, the `setpriv` prefix that runs all of it as that user.
///
/// # Errors
///
/// [`SessionError::NonUtf8Path`] when `start` is given and `cwd` is not valid UTF-8.
pub fn agent_launch(
    sandbox: &SandboxConfig,
    spec: &LaunchSpec,
    dir: &SessionDir,
    cwd: &Path,
    start: Option<&Path>,
    user: Option<HarnessUser>,
) -> Result<(String, Vec<String>), SessionError> {
    let (command, args) = match start {
        Some(_) => wrap_command(sandbox, &in_directory(spec, cwd)?, dir),
        None => wrap_command(sandbox, spec, dir),
    };
    Ok(match user {
        Some(user) => harness_user_command(user, &command, &args),
        None => (command, args),
    })
}

/// The program and arguments that run `program args...` as `user` with no supplementary groups
/// and no capabilities: `setpriv --reuid U --regid G --clear-groups --inh-caps=-all
/// --ambient-caps=-all -- <program> <args...>`. `setpriv` is found through `PATH`. The caller
/// must hold `CAP_SETUID` and `CAP_SETGID`.
pub(crate) fn harness_user_command(
    user: HarnessUser,
    program: &str,
    args: &[String],
) -> (String, Vec<String>) {
    let mut out = vec![
        "--reuid".to_owned(),
        user.uid.to_string(),
        "--regid".to_owned(),
        user.gid.to_string(),
        "--clear-groups".to_owned(),
        "--inh-caps=-all".to_owned(),
        "--ambient-caps=-all".to_owned(),
        "--".to_owned(),
        program.to_owned(),
    ];
    out.extend(args.iter().cloned());
    ("setpriv".to_owned(), out)
}

/// Delete `<sessions_root>/<run_id>/` and everything in it, but only when it holds the
/// [`RUN_MARKER`] that [`SessionDir::prepare`] creates. A directory that is not there is success.
/// A symlink, a plain file or a directory without the marker is refused with
/// [`SessionError::NotARunDirectory`] and nothing is deleted.
///
/// # Errors
///
/// As [`remove_run_as`] with no user.
pub fn remove_run(sessions_root: &Path, run_id: &str) -> Result<(), SessionError> {
    remove_run_as(sessions_root, run_id, None)
}

/// The program and arguments that delete the contents of `dirs` as `user`:
/// `setpriv <drop flags> -- find <dirs...> -mindepth 1 -delete`. A path that is not absolute is
/// left out, so an argument can never be read as an option. `None` when no path is left.
pub(crate) fn clean_dirs_command(
    user: HarnessUser,
    dirs: &[PathBuf],
) -> Option<(String, Vec<String>)> {
    let mut args: Vec<String> = dirs
        .iter()
        .filter(|d| d.is_absolute())
        .map(|d| d.to_string_lossy().into_owned())
        .collect();
    if args.is_empty() {
        return None;
    }
    args.extend(["-mindepth", "1", "-delete"].map(str::to_owned));
    Some(harness_user_command(user, "find", &args))
}

/// The `home`, `tmp` and `start` directories of one run that are real directories (never symlinks),
/// for each agent directory in `run_dir`.
fn harness_owned_dirs(run_dir: &Path) -> Vec<Vec<PathBuf>> {
    let is_real_dir =
        |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
    let Ok(entries) = fs::read_dir(run_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|agent| is_real_dir(agent))
        .map(|agent| {
            ["home", "tmp", START_DIR]
                .iter()
                .map(|name| agent.join(name))
                .filter(|d| is_real_dir(d))
                .collect::<Vec<_>>()
        })
        .filter(|dirs| !dirs.is_empty())
        .collect()
}

/// [`remove_run`], and with `user` set first empties each agent's `home`, `tmp` and `start`
/// through a drop to that uid, because the harness creates owner-only directories there that the engine
/// (another uid) cannot remove. One helper per agent; its exit status is ignored, the final
/// removal reports what is left (Unix only: a set user fails earlier on other platforms).
pub fn remove_run_as(
    sessions_root: &Path,
    run_id: &str,
    user: Option<HarnessUser>,
) -> Result<(), SessionError> {
    check_component(NameKind::RunId, run_id)?;
    let dir = sessions_root.join(run_id);
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(SessionError::NotARunDirectory { path: dir }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(io_err("inspect", &dir)(source)),
    }
    match fs::symlink_metadata(dir.join(RUN_MARKER)) {
        Ok(meta) if meta.is_file() => {}
        _ => return Err(SessionError::NotARunDirectory { path: dir }),
    }
    if let Some(user) = user {
        for dirs in harness_owned_dirs(&dir) {
            if let Some((program, args)) = clean_dirs_command(user, &dirs) {
                let _ = std::process::Command::new(program)
                    .args(args)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }
    match fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_err("remove", &dir)(source)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::harness::{ClaudeCode, Opencode};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A unique temp directory, removed on drop, also when a test panics.
    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(name: &str) -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "workcell-session-{name}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const CANARY: &str = "canary-secret-value-do-not-leak";

    fn srt(domains: &[&str], deny: &[&str]) -> SandboxConfig {
        SandboxConfig::Srt {
            command: "srt".to_owned(),
            weaker_nested: false,
            allowed_domains: domains.iter().map(|s| (*s).to_owned()).collect(),
            deny_read: deny.iter().map(|s| (*s).to_owned()).collect(),
            model_loopback_port: None,
        }
    }

    /// Every file under `dir`, as (path, contents).
    fn all_files(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                all_files(&path, out);
            } else {
                let text = fs::read_to_string(&path).unwrap();
                out.push((path, text));
            }
        }
    }

    #[test]
    fn locate_lays_out_the_session_directory() {
        let root = Path::new("sessions");
        let dir = SessionDir::locate(root, "run-1.a_b", "coder").unwrap();
        let base = root.join("run-1.a_b").join("coder");
        assert_eq!(dir.root, base);
        assert_eq!(dir.home, base.join("home"));
        assert_eq!(dir.tmp, base.join("tmp"));
        assert_eq!(dir.srt_settings, base.join("srt-settings.json"));
    }

    #[test]
    fn locate_refuses_unsafe_names() {
        let root = Path::new("sessions");
        for bad in [
            "", ".", "..", "a/b", "a\\b", "a b", "é", "a:b", "../x", "a\0", "a.", "run.",
        ] {
            assert!(
                matches!(
                    SessionDir::locate(root, bad, "coder"),
                    Err(SessionError::UnsafeName {
                        kind: NameKind::RunId,
                        ..
                    })
                ),
                "run id {bad:?}"
            );
            assert!(
                matches!(
                    SessionDir::locate(root, "run", bad),
                    Err(SessionError::UnsafeName {
                        kind: NameKind::Agent,
                        ..
                    })
                ),
                "agent {bad:?}"
            );
        }
    }

    #[test]
    fn prepare_creates_the_tree_and_writes_the_claude_settings() {
        let tmp = TempRoot::new("prepare");
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        let files = ClaudeCode::new().session_files();
        dir.prepare(&files).unwrap();
        assert!(dir.home.is_dir() && dir.tmp.is_dir());
        let written = fs::read_to_string(dir.home.join(".claude").join("settings.json")).unwrap();
        assert_eq!(written, files[0].contents);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for d in [&dir.root, &dir.home, &dir.tmp] {
                assert_eq!(fs::metadata(d).unwrap().permissions().mode() & 0o777, 0o700);
            }
        }
    }

    #[test]
    fn prepare_is_idempotent_and_overwrites_a_changed_file() {
        let tmp = TempRoot::new("idem");
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        let files = ClaudeCode::new().session_files();
        dir.prepare(&files).unwrap();
        let target = dir.home.join(".claude").join("settings.json");
        fs::write(&target, "changed").unwrap();
        fs::write(dir.home.join("history"), "kept").unwrap();
        dir.prepare(&files).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), files[0].contents);
        assert_eq!(
            fs::read_to_string(dir.home.join("history")).unwrap(),
            "kept"
        );
    }

    #[test]
    fn prepare_with_no_files_still_creates_the_directories() {
        let tmp = TempRoot::new("nofiles");
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        dir.prepare(&Opencode::new().session_files()).unwrap();
        assert!(dir.home.is_dir() && dir.tmp.is_dir());
    }

    #[test]
    fn a_refused_file_path_writes_nothing() {
        let tmp = TempRoot::new("refuse");
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        let good = SessionFile {
            path: "ok.txt".to_owned(),
            contents: "x".to_owned(),
        };
        let bads = [
            "",
            "/abs",
            "C:/abs",
            "../escape",
            "a/../b",
            "./a",
            "a/./b",
            "a\\b",
            "a//b",
            "a/",
            "a:b",
            ".claude/x:stream",
        ];
        for bad in bads {
            let files = [
                good.clone(),
                SessionFile {
                    path: bad.to_owned(),
                    contents: "y".to_owned(),
                },
            ];
            assert!(
                matches!(
                    dir.prepare(&files),
                    Err(SessionError::UnsafeName {
                        kind: NameKind::FilePath,
                        ..
                    })
                ),
                "path {bad:?}"
            );
            assert!(!tmp.0.join("run").exists(), "path {bad:?} wrote something");
        }
    }

    fn lookup(name: &str) -> Option<String> {
        match name {
            "PATH" => Some("/bin".to_owned()),
            "LANG" => Some("C".to_owned()),
            "SystemRoot" => Some("C:\\Windows".to_owned()),
            "HOME" | "TMPDIR" | "TEMP" | "TMP" | "USERPROFILE" => Some("from-engine".to_owned()),
            "PASSED" | "CLASH" => Some("passed".to_owned()),
            "UNLISTED_SECRET" => Some(CANARY.to_owned()),
            _ => None,
        }
    }

    fn owned_for(spec_home: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("HOME".to_owned(), spec_home.to_owned()),
            ("TMPDIR".to_owned(), "session-tmp".to_owned()),
        ])
    }

    #[test]
    fn session_env_inherits_only_listed_names() {
        let spec = LaunchSpec::new("x").pass_through("PASSED").fixed("F", "1");
        let env = session_env(&spec, &BTreeMap::new(), lookup);
        assert!(!env.vars.values().any(|v| v == CANARY));
        assert!(!env.vars.contains_key("UNLISTED_SECRET"));
        assert!(!env.vars.contains_key("HOME"));
        assert!(!env.vars.contains_key("TMPDIR"));
        assert_eq!(env.vars["PATH"], "/bin");
        assert_eq!(env.vars["PASSED"], "passed");
        assert_eq!(env.vars["F"], "1");
        assert!(env.base.contains(&"PATH".to_owned()));
        assert!(!env.base.contains(&"PASSED".to_owned()));
    }

    #[test]
    fn session_env_later_groups_win() {
        let spec = LaunchSpec::new("x")
            .pass_through("CLASH")
            .pass_through("PATH")
            .fixed("CLASH", "fixed")
            .fixed("PATH", "/fixed");
        let env = session_env(&spec, &BTreeMap::new(), lookup);
        assert_eq!(env.vars["CLASH"], "fixed");
        assert_eq!(env.vars["PATH"], "/fixed");
        assert!(!env.base.contains(&"PATH".to_owned()));
    }

    #[test]
    fn engine_owned_variables_win_over_everything() {
        let spec = LaunchSpec::new("x")
            .pass_through("HOME")
            .pass_through("TMPDIR")
            .fixed("HOME", "fixed-home");
        let env = session_env(&spec, &owned_for("session-home"), lookup);
        assert_eq!(env.vars["HOME"], "session-home");
        assert_eq!(env.vars["TMPDIR"], "session-tmp");
        assert!(!env.vars.values().any(|v| v == "from-engine"));
    }

    #[test]
    fn engine_owned_names_compare_like_the_platform() {
        let spec = LaunchSpec::new("x").fixed("home", "fixed-home");
        let env = session_env(&spec, &owned_for("session-home"), lookup);
        assert_eq!(env.vars["HOME"], "session-home");
        // Same variable on Windows, a different one on Unix.
        assert_eq!(env.vars.contains_key("home"), !cfg!(windows));
    }

    #[test]
    fn owned_env_for_the_platform_and_harness() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let claude = owned_env(&dir, &ClaudeCode::new()).unwrap();
        let home = dir.home.to_str().unwrap();
        let tmp = dir.tmp.to_str().unwrap();
        if cfg!(windows) {
            assert_eq!(claude["USERPROFILE"], home);
            assert_eq!(claude["TEMP"], tmp);
            assert_eq!(claude["TMP"], tmp);
            assert!(claude["APPDATA"].ends_with("Roaming"));
            assert!(claude["LOCALAPPDATA"].ends_with("Local"));
            assert!(!claude.contains_key("HOME"));
        } else {
            assert_eq!(claude["HOME"], home);
            assert_eq!(claude["TMPDIR"], tmp);
            assert!(!claude.contains_key("USERPROFILE"));
        }
        assert_eq!(
            claude["CLAUDE_CONFIG_DIR"],
            dir.home.join(".claude").to_str().unwrap()
        );
        let other = owned_env(&dir, &Opencode::new()).unwrap();
        assert!(!other.contains_key("CLAUDE_CONFIG_DIR"));
    }

    #[test]
    fn a_missing_workspace_is_created_with_its_parents() {
        let tmp = TempRoot::new("ws-create");
        let workspace = tmp.0.join("a").join("work");
        provision_workspace(&workspace, None).unwrap();
        assert!(workspace.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&workspace).unwrap().permissions().mode();
            assert_eq!(mode & 0o7777, 0o700);
        }
    }

    #[test]
    fn an_existing_workspace_is_left_as_it_is() {
        let tmp = TempRoot::new("ws-keep");
        let workspace = tmp.0.join("work");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("kept"), "x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&workspace, fs::Permissions::from_mode(0o755)).unwrap();
        }
        provision_workspace(&workspace, None).unwrap();
        assert_eq!(fs::read_to_string(workspace.join("kept")).unwrap(), "x");
        assert_eq!(fs::read_dir(&workspace).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&workspace).unwrap().permissions().mode();
            assert_eq!(mode & 0o7777, 0o755);
        }
    }

    #[test]
    fn a_file_in_place_of_the_workspace_is_refused() {
        let tmp = TempRoot::new("ws-file");
        fs::create_dir_all(&tmp.0).unwrap();
        let workspace = tmp.0.join("work");
        fs::write(&workspace, "x").unwrap();
        assert!(matches!(
            provision_workspace(&workspace, None),
            Err(SessionError::NotADirectory { .. })
        ));
        assert_eq!(fs::read_to_string(&workspace).unwrap(), "x");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_in_place_of_the_workspace_is_refused() {
        let tmp = TempRoot::new("ws-link");
        fs::create_dir_all(tmp.0.join("target")).unwrap();
        for (name, target) in [("work", "target"), ("dangling", "absent")] {
            let link = tmp.0.join(name);
            std::os::unix::fs::symlink(tmp.0.join(target), &link).unwrap();
            assert!(matches!(
                provision_workspace(&link, None),
                Err(SessionError::NotADirectory { .. })
            ));
        }
        assert!(!tmp.0.join("absent").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_named_with_a_trailing_separator_is_refused() {
        let tmp = TempRoot::new("ws-link-slash");
        fs::create_dir_all(tmp.0.join("target")).unwrap();
        for (name, target) in [("work", "target"), ("dangling", "absent")] {
            let link = tmp.0.join(name);
            std::os::unix::fs::symlink(tmp.0.join(target), &link).unwrap();
            let slashed = PathBuf::from(format!("{}/", link.display()));
            assert!(
                matches!(
                    provision_workspace(&slashed, None),
                    Err(SessionError::NotADirectory { .. })
                ),
                "{name}"
            );
        }
        assert!(!tmp.0.join("absent").exists());
    }

    #[test]
    fn srt_settings_have_exactly_the_agreed_content() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let cwd = Path::new("work");
        let domains = vec!["example.com".to_owned(), "models.example.org".to_owned()];
        let deny = vec!["/run/secrets".to_owned()];
        let text = srt_settings_json(true, &domains, &deny, cwd, &dir).unwrap();
        assert!(text.ends_with("}\n"));
        assert_eq!(
            text,
            srt_settings_json(true, &domains, &deny, cwd, &dir).unwrap()
        );
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let expected = serde_json::json!({
            "enableWeakerNestedSandbox": true,
            "network": {
                "allowedDomains": ["example.com", "models.example.org"],
                "deniedDomains": []
            },
            "filesystem": {
                "denyRead": ["/run/secrets"],
                "allowWrite": [
                    cwd.to_str().unwrap(),
                    dir.home.to_str().unwrap(),
                    dir.tmp.to_str().unwrap()
                ],
                "denyWrite": []
            }
        });
        assert_eq!(value, expected);
    }

    #[test]
    fn write_agent_srt_settings_writes_for_srt_and_skips_none() {
        let tmp = TempRoot::new("srtfile");
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        dir.prepare(&[]).unwrap();
        dir.write_agent_srt_settings(&SandboxConfig::None {}, Path::new("work"), None, &[], None)
            .unwrap();
        assert!(!dir.srt_settings.exists());
        dir.write_agent_srt_settings(
            &srt(&["example.com"], &[]),
            Path::new("work"),
            None,
            &[],
            None,
        )
        .unwrap();
        let text = fs::read_to_string(&dir.srt_settings).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["network"]["allowedDomains"][0], "example.com");
        assert_eq!(
            value["filesystem"]["allowWrite"].as_array().unwrap().len(),
            3
        );
    }

    #[test]
    fn only_agent_step_settings_get_the_model_listener() {
        let tmp = TempRoot::new("model-port");
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        dir.prepare(&[]).unwrap();
        let listed = ["registry.example.com", "model-proxy.workcell.internal"];
        let allowed = || {
            let text = fs::read_to_string(&dir.srt_settings).unwrap();
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            value["network"]["allowedDomains"].clone()
        };
        for (port, want_agent) in [
            (Some(4000), vec![listed[0], listed[1], "127.0.0.1:4000"]),
            (None, listed.to_vec()),
        ] {
            let mut sandbox = srt(&listed, &[]);
            if let SandboxConfig::Srt {
                model_loopback_port,
                ..
            } = &mut sandbox
            {
                *model_loopback_port = port;
            }
            dir.write_agent_srt_settings(&sandbox, Path::new("work"), None, &[], None)
                .unwrap();
            assert_eq!(allowed(), serde_json::json!(want_agent), "{port:?}");
            // What command steps call.
            dir.write_srt_settings_with(&sandbox, Path::new("work"), None, None)
                .unwrap();
            assert_eq!(allowed(), serde_json::json!(listed), "{port:?}");
        }
    }

    #[test]
    fn wrap_command_for_both_sandbox_kinds() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp").args(["--a", "b"]);
        let (command, args) = wrap_command(&SandboxConfig::None {}, &spec, &dir);
        assert_eq!(command, "claude-agent-acp");
        assert_eq!(args, ["--a", "b"]);
        let (command, args) = wrap_command(&srt(&[], &[]), &spec, &dir);
        assert_eq!(command, "srt");
        assert_eq!(
            args,
            [
                "--settings".to_owned(),
                dir.srt_settings.to_str().unwrap().to_owned(),
                "--".to_owned(),
                "env".to_owned(),
                format!("TMPDIR={}", dir.tmp.to_str().unwrap()),
                "claude-agent-acp".to_owned(),
                "--a".to_owned(),
                "b".to_owned(),
            ]
        );
    }

    fn srt_with_model_port(port: Option<u16>) -> SandboxConfig {
        let mut sandbox = srt(&["example.com"], &["/run/secrets"]);
        if let SandboxConfig::Srt {
            model_loopback_port,
            ..
        } = &mut sandbox
        {
            *model_loopback_port = port;
        }
        sandbox
    }

    #[test]
    fn agent_srt_settings_json_is_what_the_executor_writes() {
        let tmp = TempRoot::new("public-settings");
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        dir.prepare(&[]).unwrap();
        let cwd = tmp.0.join("work");
        let start = tmp.0.join("start");
        let denied = [cwd.join(".git"), cwd.join("sub")];
        for port in [None, Some(4000)] {
            let sandbox = srt_with_model_port(port);
            for start in [None, Some(start.as_path())] {
                for deny_write in [&[][..], &denied[..]] {
                    let public = agent_srt_settings_json(&sandbox, &cwd, &dir, start, deny_write);
                    dir.write_agent_srt_settings(&sandbox, &cwd, start, deny_write, None)
                        .unwrap();
                    assert_eq!(
                        fs::read(&dir.srt_settings).unwrap(),
                        public.unwrap().into_bytes(),
                        "{port:?} {start:?} {deny_write:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn agent_srt_settings_json_refuses_no_sandbox() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        assert!(matches!(
            agent_srt_settings_json(&SandboxConfig::None {}, Path::new("work"), &dir, None, &[]),
            Err(SessionError::NoSandbox)
        ));
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn agent_launch_without_a_start_directory_is_the_wrapped_command() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp").args(["--a", "b"]);
        let cwd = Path::new("work");
        let none = SandboxConfig::None {};
        let (command, args) = agent_launch(&none, &spec, &dir, cwd, None, None).unwrap();
        assert_eq!(command, "claude-agent-acp");
        assert_eq!(args, ["--a", "b"]);
        let (command, args) = agent_launch(&srt(&[], &[]), &spec, &dir, cwd, None, None).unwrap();
        assert_eq!(command, "srt");
        assert_eq!(
            args,
            [
                "--settings",
                dir.srt_settings.to_str().unwrap(),
                "--",
                "env",
                &format!("TMPDIR={}", dir.tmp.to_str().unwrap()),
                "claude-agent-acp",
                "--a",
                "b",
            ]
        );
        assert!(!args.iter().any(|arg| arg == AGENT_CWD_WRAPPER));
    }

    #[test]
    fn agent_launch_with_a_start_directory_enters_the_working_directory_first() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp").args(["--a", "b"]);
        let cwd = Path::new("work");
        let start = Some(Path::new("start-directory"));
        let (command, args) = agent_launch(&srt(&[], &[]), &spec, &dir, cwd, start, None).unwrap();
        assert_eq!(command, "srt");
        assert_eq!(
            args,
            [
                "--settings",
                dir.srt_settings.to_str().unwrap(),
                "--",
                "env",
                &format!("TMPDIR={}", dir.tmp.to_str().unwrap()),
                "/bin/sh",
                "-c",
                AGENT_CWD_WRAPPER,
                "sh",
                "work",
                "claude-agent-acp",
                "--a",
                "b",
            ]
        );
        let script = args
            .iter()
            .position(|arg| arg == AGENT_CWD_WRAPPER)
            .unwrap();
        assert_eq!(args[script + 3..], ["claude-agent-acp", "--a", "b"]);
        // The start directory is where the caller spawns; it is not in the command.
        assert!(!args.iter().any(|arg| arg.contains("start-directory")));
        // Without a sandbox the start directory still means the wrapper.
        let none = SandboxConfig::None {};
        let (command, args) = agent_launch(&none, &spec, &dir, cwd, start, None).unwrap();
        assert_eq!(command, "/bin/sh");
        assert_eq!(
            args,
            strings(&[
                "-c",
                AGENT_CWD_WRAPPER,
                "sh",
                "work",
                "claude-agent-acp",
                "--a",
                "b"
            ])
        );
    }

    #[test]
    fn agent_launch_with_a_user_puts_setpriv_first() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp").args(["--a", "b"]);
        let cwd = Path::new("work");
        for sandbox in [SandboxConfig::None {}, srt(&[], &[])] {
            for start in [None, Some(Path::new("start-directory"))] {
                let (inner, inner_args) =
                    agent_launch(&sandbox, &spec, &dir, cwd, start, None).unwrap();
                let (command, args) =
                    agent_launch(&sandbox, &spec, &dir, cwd, start, Some(USER)).unwrap();
                assert_eq!(command, "setpriv");
                let mut want = drop_flags();
                want.push(inner);
                want.extend(inner_args);
                assert_eq!(args, want, "{} {start:?}", sandbox.kind_name());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn agent_launch_refuses_a_working_directory_that_is_not_utf8_only_when_it_is_an_argument() {
        use std::os::unix::ffi::OsStrExt;
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp");
        let cwd = Path::new(std::ffi::OsStr::from_bytes(b"/work/\xff"));
        let none = SandboxConfig::None {};
        assert!(matches!(
            agent_launch(&none, &spec, &dir, cwd, Some(Path::new("start")), None),
            Err(SessionError::NonUtf8Path { .. })
        ));
        assert!(agent_launch(&none, &spec, &dir, cwd, None, None).is_ok());
    }

    #[test]
    fn remove_run_removes_one_run_only() {
        let tmp = TempRoot::new("remove");
        let one = SessionDir::locate(&tmp.0, "one", "coder").unwrap();
        let two = SessionDir::locate(&tmp.0, "two", "coder").unwrap();
        one.prepare(&ClaudeCode::new().session_files()).unwrap();
        two.prepare(&ClaudeCode::new().session_files()).unwrap();
        remove_run(&tmp.0, "one").unwrap();
        assert!(!tmp.0.join("one").exists());
        assert!(two.home.is_dir());
        remove_run(&tmp.0, "one").unwrap();
        remove_run(&tmp.0, "never-existed").unwrap();
        assert!(matches!(
            remove_run(&tmp.0, ".."),
            Err(SessionError::UnsafeName {
                kind: NameKind::RunId,
                ..
            })
        ));
    }

    #[test]
    fn no_canary_reaches_a_file_or_the_environment() {
        let tmp = TempRoot::new("canary");
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        let harness = ClaudeCode::new();
        dir.prepare(&harness.session_files()).unwrap();
        dir.write_agent_srt_settings(
            &srt(&["example.com"], &["/run/secrets"]),
            Path::new("work"),
            None,
            &[],
            None,
        )
        .unwrap();
        let owned = owned_env(&dir, &harness).unwrap();
        let env = session_env(&harness.launch(), &owned, lookup);
        assert!(!env.vars.values().any(|v| v.contains(CANARY)));
        let mut files = Vec::new();
        all_files(&tmp.0, &mut files);
        assert!(files.len() >= 2);
        for (path, text) in files {
            assert!(!text.contains(CANARY), "{}", path.display());
        }
    }

    #[test]
    fn prepare_creates_the_run_marker() {
        let tmp = TempRoot::new("marker");
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        dir.prepare(&[]).unwrap();
        assert!(tmp.0.join("run").join(RUN_MARKER).is_file());
        dir.prepare(&[]).unwrap();
    }

    #[test]
    fn remove_run_needs_the_marker() {
        let tmp = TempRoot::new("nomarker");
        let foreign = tmp.0.join("foreign");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join("keep.txt"), "x").unwrap();
        assert!(matches!(
            remove_run(&tmp.0, "foreign"),
            Err(SessionError::NotARunDirectory { .. })
        ));
        assert!(foreign.join("keep.txt").is_file());
        remove_run(&tmp.0, "absent").unwrap();
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        dir.prepare(&[]).unwrap();
        remove_run(&tmp.0, "run").unwrap();
        assert!(!tmp.0.join("run").exists());
    }

    const USER: HarnessUser = HarnessUser {
        uid: 4242,
        gid: 4343,
    };

    fn drop_flags() -> Vec<String> {
        [
            "--reuid",
            "4242",
            "--regid",
            "4343",
            "--clear-groups",
            "--inh-caps=-all",
            "--ambient-caps=-all",
            "--",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    #[test]
    fn harness_user_command_has_the_exact_argv() {
        let extra = ["--a".to_owned(), "b c".to_owned()];
        let (program, argv) = harness_user_command(USER, "prog", &extra);
        assert_eq!(program, "setpriv");
        let mut want = drop_flags();
        want.extend(["prog", "--a", "b c"].map(str::to_owned));
        assert_eq!(argv, want);
        let (_, argv) = harness_user_command(USER, "prog", &[]);
        assert_eq!(argv.last().map(String::as_str), Some("prog"));
        assert_eq!(argv.len(), drop_flags().len() + 1);
    }

    #[test]
    fn the_planned_launch_command_wraps_the_inner_command_after_the_double_dash() {
        // The executor composes these two calls in `AcpExecutor::run`; the plan itself is only
        // built inside `run`, so this is the reachable level without spawning.
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp").args(["--a", "b"]);
        for sandbox in [SandboxConfig::None {}, srt(&["example.com"], &[])] {
            let (inner, inner_args) = wrap_command(&sandbox, &spec, &dir);
            let (command, args) = harness_user_command(USER, &inner, &inner_args);
            assert_eq!(command, "setpriv", "{}", sandbox.kind_name());
            let split = args.iter().position(|a| a == "--").unwrap();
            assert_eq!(args[..=split], drop_flags()[..], "{}", sandbox.kind_name());
            assert_eq!(args[split + 1], inner);
            assert_eq!(args[split + 2..], inner_args[..]);
        }
        // Without a user the command is the wrapped one, unchanged.
        let (command, args) = wrap_command(&SandboxConfig::None {}, &spec, &dir);
        assert_eq!(
            (command.as_str(), args.as_slice()),
            ("claude-agent-acp", &["--a".to_owned(), "b".to_owned()][..])
        );
    }

    #[test]
    fn clean_dirs_command_keeps_absolute_paths_and_drops_the_rest() {
        let a = std::env::temp_dir().join("a");
        let b = std::env::temp_dir().join("b");
        let (program, argv) = clean_dirs_command(
            USER,
            &[a.clone(), PathBuf::from("rel/dir"), b.clone(), "-rf".into()],
        )
        .unwrap();
        assert_eq!(program, "setpriv");
        let mut want = drop_flags();
        want.push("find".to_owned());
        want.push(a.to_string_lossy().into_owned());
        want.push(b.to_string_lossy().into_owned());
        want.extend(["-mindepth", "1", "-delete"].map(str::to_owned));
        assert_eq!(argv, want);
        assert_eq!(
            clean_dirs_command(USER, &[PathBuf::from("rel"), "-x".into()]),
            None
        );
        assert_eq!(clean_dirs_command(USER, &[]), None);
    }

    #[cfg(not(unix))]
    #[test]
    fn prepare_as_with_a_user_is_unsupported_and_creates_nothing() {
        let tmp = TempRoot::new("nounix");
        let sessions = tmp.0.join("s");
        let dir = SessionDir::locate(&sessions, "run", "coder").unwrap();
        assert!(matches!(
            dir.prepare_as(&[], Some(USER)),
            Err(SessionError::HarnessUserUnsupported)
        ));
        assert!(matches!(
            dir.write_agent_srt_settings(&srt(&[], &[]), Path::new("work"), None, &[], Some(USER)),
            Err(SessionError::HarnessUserUnsupported)
        ));
        assert!(!sessions.exists());
    }

    #[cfg(unix)]
    mod harness_user {
        use super::*;
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        /// The test process's own primary gid, read from a file it creates.
        fn own_gid(tmp: &TempRoot) -> u32 {
            let probe = tmp.0.join("gid-probe");
            fs::write(&probe, "x").unwrap();
            fs::metadata(&probe).unwrap().gid()
        }

        fn user_with(gid: u32) -> HarnessUser {
            HarnessUser { uid: 4242, gid }
        }

        fn mode(path: &Path) -> u32 {
            fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
        }

        fn gid_of(path: &Path) -> u32 {
            fs::symlink_metadata(path).unwrap().gid()
        }

        fn nested_file() -> Vec<SessionFile> {
            vec![SessionFile {
                path: ".config/app/settings.json".to_owned(),
                contents: "inside".to_owned(),
            }]
        }

        #[test]
        fn prepare_as_and_write_agent_srt_settings_set_modes_and_group() {
            let tmp = TempRoot::new("hu-modes");
            let gid = own_gid(&tmp);
            let user = user_with(gid);
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            dir.prepare_as(&nested_file(), Some(user)).unwrap();
            dir.write_agent_srt_settings(
                &srt(&["example.com"], &[]),
                Path::new("work"),
                None,
                &[],
                Some(user),
            )
            .unwrap();
            let run_dir = dir.root.parent().unwrap();
            let checks: Vec<(PathBuf, u32)> = vec![
                (run_dir.to_path_buf(), 0o750),
                (dir.root.clone(), 0o750),
                (dir.home.clone(), 0o2770),
                (dir.tmp.clone(), 0o2770),
                (dir.home.join(".config"), 0o2770),
                (dir.home.join(".config/app"), 0o2770),
                (dir.home.join(".config/app/settings.json"), 0o660),
                (dir.srt_settings.clone(), 0o640),
            ];
            for (path, want) in checks {
                assert_eq!(mode(&path), want, "mode of {}", path.display());
                assert_eq!(gid_of(&path), gid, "gid of {}", path.display());
            }
            assert_eq!(
                fs::read_to_string(dir.home.join(".config/app/settings.json")).unwrap(),
                "inside"
            );
        }

        #[test]
        fn prepare_as_again_fixes_wrong_modes() {
            let tmp = TempRoot::new("hu-fix");
            let gid = own_gid(&tmp);
            let user = user_with(gid);
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            dir.prepare_as(&nested_file(), Some(user)).unwrap();
            let run_dir = dir.root.parent().unwrap().to_path_buf();
            let file = dir.home.join(".config/app/settings.json");
            let paths = [
                run_dir.clone(),
                dir.root.clone(),
                dir.home.clone(),
                dir.tmp.clone(),
                dir.home.join(".config"),
                file.clone(),
            ];
            for p in &paths {
                fs::set_permissions(p, fs::Permissions::from_mode(0o777)).unwrap();
            }
            dir.prepare_as(&nested_file(), Some(user)).unwrap();
            assert_eq!(mode(&run_dir), 0o750);
            assert_eq!(mode(&dir.root), 0o750);
            assert_eq!(mode(&dir.home), 0o2770);
            assert_eq!(mode(&dir.tmp), 0o2770);
            assert_eq!(mode(&dir.home.join(".config")), 0o2770);
            assert_eq!(mode(&file), 0o660);
        }

        #[test]
        fn prepare_as_none_keeps_owner_only_modes() {
            let tmp = TempRoot::new("hu-none");
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            dir.prepare_as(&nested_file(), None).unwrap();
            let run_dir = dir.root.parent().unwrap();
            for p in [
                run_dir,
                &dir.root,
                &dir.home,
                &dir.tmp,
                &dir.home.join(".config"),
            ] {
                assert_eq!(mode(p), 0o700, "{}", p.display());
            }
        }

        /// A gid the process is not a member of, or `None` when it runs as root.
        fn foreign_gid() -> Option<u32> {
            let status = fs::read_to_string("/proc/self/status").ok()?;
            let field = |name: &str| -> Vec<u32> {
                status
                    .lines()
                    .find_map(|l| l.strip_prefix(name))
                    .map_or_else(Vec::new, |v| {
                        v.split_whitespace()
                            .filter_map(|n| n.parse().ok())
                            .collect()
                    })
            };
            if field("Uid:").contains(&0) {
                return None;
            }
            let mut known = field("Groups:");
            known.extend(field("Gid:"));
            (54321..=u32::MAX).find(|g| !known.contains(g))
        }

        #[test]
        fn a_gid_the_process_is_not_in_gives_group_chown() {
            let Some(gid) = foreign_gid() else {
                eprintln!("skipped: running as uid 0 (or no /proc), a group change cannot fail");
                return;
            };
            let tmp = TempRoot::new("hu-foreign");
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            match dir.prepare_as(&[], Some(user_with(gid))) {
                Err(SessionError::GroupChown { gid: got, .. }) => assert_eq!(got, gid),
                other => panic!("expected GroupChown, got {other:?}"),
            }
        }

        #[test]
        fn a_symlinked_home_is_refused_and_its_target_is_untouched() {
            let tmp = TempRoot::new("hu-linkhome");
            let gid = own_gid(&tmp);
            let outside = tmp.0.join("outside");
            fs::create_dir_all(&outside).unwrap();
            fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
            let (m, g) = (mode(&outside), gid_of(&outside));
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            fs::create_dir_all(&dir.root).unwrap();
            symlink(&outside, &dir.home).unwrap();
            assert!(matches!(
                dir.prepare_as(&nested_file(), Some(user_with(gid))),
                Err(SessionError::NotADirectory { .. })
            ));
            assert_eq!((mode(&outside), gid_of(&outside)), (m, g));
            assert!(
                fs::symlink_metadata(&dir.home)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert!(!outside.join(".config").exists());
        }

        #[test]
        fn a_symlinked_intermediate_directory_is_replaced_and_its_target_is_untouched() {
            let tmp = TempRoot::new("hu-linkmid");
            let gid = own_gid(&tmp);
            let outside = tmp.0.join("outside");
            fs::create_dir_all(&outside).unwrap();
            fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
            let (m, g) = (mode(&outside), gid_of(&outside));
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            dir.prepare_as(&[], Some(user_with(gid))).unwrap();
            symlink(&outside, dir.home.join(".config")).unwrap();
            dir.prepare_as(&nested_file(), Some(user_with(gid)))
                .unwrap();
            let config = dir.home.join(".config");
            let meta = fs::symlink_metadata(&config).unwrap();
            assert!(meta.is_dir() && !meta.file_type().is_symlink());
            assert_eq!(mode(&config), 0o2770);
            assert_eq!((mode(&outside), gid_of(&outside)), (m, g));
            assert!(!outside.join("app").exists());
        }

        #[test]
        fn remove_run_as_removes_the_run_even_when_the_helper_cannot_work() {
            let tmp = TempRoot::new("hu-remove");
            let gid = own_gid(&tmp);
            let user = user_with(gid);
            let sessions = tmp.0.join("s");
            let dir = SessionDir::locate(&sessions, "run", "coder").unwrap();
            dir.prepare_as(&nested_file(), Some(user)).unwrap();
            fs::write(dir.tmp.join("scratch"), "x").unwrap();
            // The test process has no CAP_SETUID, so setpriv fails or is missing; its status is
            // ignored and the engine removes the tree itself.
            remove_run_as(&sessions, "run", Some(user)).unwrap();
            assert!(!sessions.join("run").exists());
            remove_run_as(&sessions, "run", Some(user)).unwrap();
        }

        #[test]
        fn remove_run_as_still_checks_the_marker_and_the_run_id() {
            let tmp = TempRoot::new("hu-marker");
            let user = user_with(own_gid(&tmp));
            let sessions = tmp.0.join("s");
            let foreign = sessions.join("foreign");
            fs::create_dir_all(foreign.join("coder/home")).unwrap();
            fs::write(foreign.join("coder/home/keep.txt"), "x").unwrap();
            assert!(matches!(
                remove_run_as(&sessions, "foreign", Some(user)),
                Err(SessionError::NotARunDirectory { .. })
            ));
            assert!(foreign.join("coder/home/keep.txt").is_file());
            assert!(matches!(
                remove_run_as(&sessions, "..", Some(user)),
                Err(SessionError::UnsafeName {
                    kind: NameKind::RunId,
                    ..
                })
            ));
        }
    }

    #[cfg(unix)]
    mod symlinks {
        use super::*;
        use std::os::unix::fs::symlink;

        fn outside(tmp: &TempRoot) -> PathBuf {
            let outside = tmp.0.join("outside");
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("settings.json"), "outside").unwrap();
            outside
        }

        fn claude_file() -> Vec<SessionFile> {
            vec![SessionFile {
                path: ".claude/settings.json".to_owned(),
                contents: "inside".to_owned(),
            }]
        }

        #[test]
        fn a_symlinked_directory_component_is_replaced() {
            let tmp = TempRoot::new("linkdir");
            let outside = outside(&tmp);
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            dir.prepare(&[]).unwrap();
            symlink(&outside, dir.home.join(".claude")).unwrap();
            dir.prepare(&claude_file()).unwrap();
            let meta = fs::symlink_metadata(dir.home.join(".claude")).unwrap();
            assert!(meta.is_dir() && !meta.file_type().is_symlink());
            assert_eq!(
                fs::read_to_string(dir.home.join(".claude/settings.json")).unwrap(),
                "inside"
            );
            assert_eq!(
                fs::read_to_string(outside.join("settings.json")).unwrap(),
                "outside"
            );
        }

        #[test]
        fn a_symlinked_file_is_replaced() {
            let tmp = TempRoot::new("linkfile");
            let outside = outside(&tmp);
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            dir.prepare(&claude_file()).unwrap();
            let target = dir.home.join(".claude/settings.json");
            fs::remove_file(&target).unwrap();
            symlink(outside.join("settings.json"), &target).unwrap();
            dir.prepare(&claude_file()).unwrap();
            assert!(
                !fs::symlink_metadata(&target)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(fs::read_to_string(&target).unwrap(), "inside");
            assert_eq!(
                fs::read_to_string(outside.join("settings.json")).unwrap(),
                "outside"
            );
        }

        #[test]
        fn a_symlinked_srt_settings_file_is_replaced() {
            let tmp = TempRoot::new("linksrt");
            let outside = outside(&tmp);
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            dir.prepare(&[]).unwrap();
            symlink(outside.join("settings.json"), &dir.srt_settings).unwrap();
            dir.write_agent_srt_settings(
                &srt(&["example.com"], &[]),
                Path::new("work"),
                None,
                &[],
                None,
            )
            .unwrap();
            assert!(
                !fs::symlink_metadata(&dir.srt_settings)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            let text = fs::read_to_string(&dir.srt_settings).unwrap();
            assert!(text.contains("example.com"));
            assert_eq!(
                fs::read_to_string(outside.join("settings.json")).unwrap(),
                "outside"
            );
        }

        #[test]
        fn a_symlinked_home_or_tmp_is_refused() {
            for name in ["home", "tmp"] {
                let tmp = TempRoot::new("linkhome");
                let outside = outside(&tmp);
                let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
                fs::create_dir_all(&dir.root).unwrap();
                symlink(&outside, dir.root.join(name)).unwrap();
                assert!(
                    matches!(
                        dir.prepare(&claude_file()),
                        Err(SessionError::NotADirectory { .. })
                    ),
                    "{name}"
                );
                assert!(!outside.join(".claude").exists());
            }
        }

        #[test]
        fn a_symlinked_run_directory_is_not_removed() {
            let tmp = TempRoot::new("linkrun");
            let outside = outside(&tmp);
            let sessions = tmp.0.join("s");
            fs::create_dir_all(&sessions).unwrap();
            symlink(&outside, sessions.join("run")).unwrap();
            assert!(matches!(
                remove_run(&sessions, "run"),
                Err(SessionError::NotARunDirectory { .. })
            ));
            assert!(outside.join("settings.json").is_file());
        }
    }

    /// The handle-based group and mode changes. A symlink or other odd entry is only reachable
    /// through a race with the harness (`ensure_dir`, `place_file` and the srt settings look at
    /// or remove the entry first), so these call the primitives directly.
    #[cfg(unix)]
    mod open_entry {
        use super::*;
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        fn mode(path: &Path) -> u32 {
            fs::metadata(path).unwrap().permissions().mode() & 0o7777
        }

        fn own_gid(tmp: &TempRoot) -> u32 {
            let probe = tmp.0.join("gid-probe");
            fs::write(&probe, "x").unwrap();
            fs::metadata(&probe).unwrap().gid()
        }

        fn found(result: Result<(), SessionError>) -> (&'static str, &'static str) {
            match result {
                Err(SessionError::NotPlainEntry {
                    expected, found, ..
                }) => (expected, found),
                other => panic!("expected NotPlainEntry, got {other:?}"),
            }
        }

        /// A directory `target` (mode 0755) and a symlink `link` to it.
        fn linked_dir(tmp: &TempRoot) -> (PathBuf, PathBuf) {
            let target = tmp.0.join("target");
            fs::create_dir(&target).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
            let link = tmp.0.join("link");
            symlink(&target, &link).unwrap();
            (target, link)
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

        /// Make a FIFO at `path`; `None` (with a note) when `mkfifo` is not available.
        fn mkfifo(path: &Path) -> Option<()> {
            let made = std::process::Command::new("mkfifo")
                .arg(path)
                .status()
                .is_ok_and(|s| s.success());
            if !made {
                eprintln!("skipped: the mkfifo command is not available");
            }
            made.then_some(())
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
        fn a_fifo_in_a_placed_file_path_is_replaced_without_blocking() {
            let tmp = TempRoot::new("oe-fifo-place");
            let gid = own_gid(&tmp);
            let user = HarnessUser { uid: 4242, gid };
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            dir.prepare_as(&[], Some(user)).unwrap();
            let target = dir.home.join("settings.json");
            if mkfifo(&target).is_none() {
                return;
            }
            let files = [SessionFile {
                path: "settings.json".to_owned(),
                contents: "inside".to_owned(),
            }];
            // A blocking open would hang here, and `cargo test` names the hanging test.
            dir.prepare_as(&files, Some(user)).unwrap();
            assert!(fs::metadata(&target).unwrap().is_file());
            assert_eq!(mode(&target), 0o660);
        }

        #[test]
        fn a_symlink_in_the_session_tree_leaves_its_target_alone_with_and_without_a_user() {
            let tmp = TempRoot::new("oe-tree");
            let gid = own_gid(&tmp);
            let (target, _link) = linked_dir(&tmp);
            let before = (mode(&target), fs::metadata(&target).unwrap().gid());
            for (n, user) in [None, Some(HarnessUser { uid: 4242, gid })]
                .into_iter()
                .enumerate()
            {
                let dir =
                    SessionDir::locate(&tmp.0.join("s"), &format!("run{n}"), "coder").unwrap();
                dir.prepare_as(&[], user).unwrap();
                let slot = dir.home.join("slot");
                symlink(&target, &slot).unwrap();
                let files = [SessionFile {
                    path: "slot/settings.json".to_owned(),
                    contents: "inside".to_owned(),
                }];
                dir.prepare_as(&files, user).unwrap();
                assert!(fs::symlink_metadata(&slot).unwrap().is_dir());
                assert!(!target.join("settings.json").exists());
                assert_eq!(
                    (mode(&target), fs::metadata(&target).unwrap().gid()),
                    before
                );
            }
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
                // the engine can reach is its own; see the message test below.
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

        /// `original` (mode 0644, content "outside") and a second hard link `alias` to it.
        fn hard_linked_file(tmp: &TempRoot) -> (PathBuf, PathBuf) {
            let original = tmp.0.join("original.txt");
            fs::write(&original, "outside").unwrap();
            fs::set_permissions(&original, fs::Permissions::from_mode(0o644)).unwrap();
            let alias = tmp.0.join("alias.txt");
            fs::hard_link(&original, &alias).unwrap();
            (original, alias)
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

        #[test]
        fn a_hard_linked_file_in_a_placed_path_is_replaced_not_written_through() {
            let tmp = TempRoot::new("oe-hardlink-place");
            let gid = own_gid(&tmp);
            let user = HarnessUser { uid: 4242, gid };
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            dir.prepare_as(&[], Some(user)).unwrap();
            let (original, _alias) = hard_linked_file(&tmp);
            let target = dir.home.join("settings.json");
            fs::hard_link(&original, &target).unwrap();
            let files = [SessionFile {
                path: "settings.json".to_owned(),
                contents: "inside".to_owned(),
            }];
            dir.prepare_as(&files, Some(user)).unwrap();
            assert_eq!(fs::read_to_string(&target).unwrap(), "inside");
            assert_eq!(mode(&target), 0o660);
            assert_eq!(fs::metadata(&target).unwrap().gid(), gid);
            assert_eq!(fs::metadata(&target).unwrap().nlink(), 1);
            // The other links keep their content and mode.
            assert_eq!(fs::read_to_string(&original).unwrap(), "outside");
            assert_eq!(mode(&original), 0o644);
        }

        #[test]
        fn the_srt_settings_file_is_created_with_group_and_mode_and_replaces_an_entry() {
            let tmp = TempRoot::new("oe-srt");
            let gid = own_gid(&tmp);
            let user = HarnessUser { uid: 4242, gid };
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            dir.prepare_as(&[], Some(user)).unwrap();
            // A pre-existing hard link to an outside file sits where the settings go.
            let (original, _alias) = hard_linked_file(&tmp);
            fs::hard_link(&original, &dir.srt_settings).unwrap();
            dir.write_agent_srt_settings(
                &srt(&["example.com"], &[]),
                Path::new("work"),
                None,
                &[],
                Some(user),
            )
            .unwrap();
            assert!(
                fs::read_to_string(&dir.srt_settings)
                    .unwrap()
                    .contains("example.com")
            );
            assert_eq!(mode(&dir.srt_settings), 0o640);
            assert_eq!(fs::metadata(&dir.srt_settings).unwrap().gid(), gid);
            assert_eq!(fs::metadata(&dir.srt_settings).unwrap().nlink(), 1);
            assert_eq!(fs::read_to_string(&original).unwrap(), "outside");
            assert_eq!(mode(&original), 0o644);
        }

        #[test]
        fn the_entry_errors_read_clearly() {
            let plain = SessionError::NotPlainEntry {
                path: PathBuf::from("/s/run/coder/home"),
                expected: "a directory",
                found: "a symlink",
            }
            .to_string();
            assert!(plain.contains("/s/run/coder/home"), "{plain}");
            assert!(
                plain.contains("is a symlink, expected a directory"),
                "{plain}"
            );
            assert!(plain.contains("left unchanged"), "{plain}");
            let foreign = SessionError::ForeignOwner {
                path: PathBuf::from("/s/run/coder/home"),
                found_uid: 4242,
                engine_uid: 1000,
            }
            .to_string();
            assert!(foreign.contains("owned by uid 4242"), "{foreign}");
            assert!(foreign.contains("engine (uid 1000)"), "{foreign}");
            assert!(foreign.contains("left unchanged"), "{foreign}");
        }
    }
}
