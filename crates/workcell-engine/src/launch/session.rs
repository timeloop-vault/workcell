//! The session directory (docs/adr/0017-harness-environment-contract.md).
//!
//! The engine owns one directory per workflow run and agent: `<sessions_root>/<run_id>/<agent>/`.
//! It holds the harness's HOME (`home/`, where its config and session history live), its scratch
//! space (`tmp/`) and the srt settings file (`srt-settings.json`). The step's working directory
//! is not part of it and is never written to.
//!
//! This module lays out the session directory, places its files and writes its srt settings file.
//! [`crate::launch::srt`] renders the settings text, and [`crate::launch::process`] starts the
//! child. Everything that becomes a path component is checked, never rewritten: a name that is
//! not plain is refused.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::{HarnessUser, SandboxConfig};
use crate::launch::access::{Existing, GroupAccess, ensure_dir, remove_entry};
use crate::launch::error::{NameKind, SessionError, check_component, check_file_path, io_err};
use crate::launch::spec::SessionFile;
use crate::launch::srt::{agent_srt_settings_json, render_srt_settings};

/// File name of the srt settings inside the session directory.
pub const SRT_SETTINGS_FILE: &str = "srt-settings.json";

/// The command steps' start directory, below the session root.
pub(super) const START_DIR: &str = "start";

/// Name of the empty marker file `prepare` puts in a run directory. `remove_run` deletes only a
/// directory that has it.
pub const RUN_MARKER: &str = ".workcell-run";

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
    /// [`remove_run`]: crate::launch::remove::remove_run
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

#[cfg(test)]
mod tests;
