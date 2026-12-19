//! The session directory, the session environment and the srt wrapping
//! (docs/adr/0017-harness-environment-contract.md).
//!
//! The engine owns one directory per workflow run and agent: `<sessions_root>/<run_id>/<agent>/`.
//! It holds the harness's HOME (`home/`, where its config and session history live), its scratch
//! space (`tmp/`) and the srt settings file (`srt-settings.json`). The step's working directory
//! is not part of it and is never written to.
//!
//! This module only builds values and touches the session directory. Starting the child is
//! [`super::process`]'s job. Everything that becomes a path component is checked, never rewritten:
//! a name that is not plain is refused.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::harness::{Harness, LaunchSpec, SessionFile};
use super::process::ChildEnv;
use crate::config::SandboxConfig;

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
    pub fn prepare(&self, files: &[SessionFile]) -> Result<(), SessionError> {
        for file in files {
            check_file_path(&file.path)?;
        }
        if let Some(run_dir) = self.root.parent() {
            if let Some(sessions_root) = run_dir.parent() {
                fs::create_dir_all(sessions_root).map_err(io_err("create", sessions_root))?;
            }
            ensure_dir(run_dir, Existing::Refuse)?;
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
        for dir in [&self.root, &self.home, &self.tmp] {
            ensure_dir(dir, Existing::Refuse)?;
        }
        for file in files {
            self.place_file(file)?;
        }
        Ok(())
    }

    fn place_file(&self, file: &SessionFile) -> Result<(), SessionError> {
        let mut current = self.home.clone();
        let mut parts = file.path.split('/').peekable();
        while let Some(part) = parts.next() {
            current.push(part);
            if parts.peek().is_some() {
                ensure_dir(&current, Existing::Replace)?;
            } else {
                remove_entry(&current)?;
                let mut out = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&current)
                    .map_err(io_err("create", &current))?;
                io::Write::write_all(&mut out, file.contents.as_bytes())
                    .map_err(io_err("write", &current))?;
            }
        }
        Ok(())
    }

    /// Write the srt settings file, overwriting. Call after [`SessionDir::prepare`].
    pub fn write_srt_settings(
        &self,
        sandbox: &SandboxConfig,
        cwd: &Path,
    ) -> Result<(), SessionError> {
        let SandboxConfig::Srt {
            weaker_nested,
            allowed_domains,
            deny_read,
            ..
        } = sandbox
        else {
            return Ok(());
        };
        let json = srt_settings_json(*weaker_nested, allowed_domains, deny_read, cwd, self)?;
        // Link-safe like `place_file`: drop whatever is there, then create a fresh file.
        remove_entry(&self.srt_settings)?;
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.srt_settings)
            .map_err(io_err("create", &self.srt_settings))?;
        io::Write::write_all(&mut out, json.as_bytes()).map_err(io_err("write", &self.srt_settings))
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

/// Make `dir` a real directory (mode 0700 on Unix), looking at it with `symlink_metadata` so a
/// symlink is never followed. The parent must exist.
fn ensure_dir(dir: &Path, existing: Existing) -> Result<(), SessionError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                    .map_err(io_err("set permissions of", dir))?;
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
    builder.create(dir).map_err(io_err("create", dir))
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

/// The variables the engine sets itself, to session paths, for `harness` on this platform. They
/// are never taken from the engine's environment.
///
/// Unix: `HOME`, `TMPDIR`. Windows (development only): `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`,
/// `TEMP`, `TMP`. Plus whatever the harness adds ([`Harness::session_env`]).
pub fn owned_env(
    dir: &SessionDir,
    harness: &dyn Harness,
) -> Result<BTreeMap<String, String>, SessionError> {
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
    env.extend(harness.session_env(&dir.home));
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
    allow_write: [&'a str; 3],
    deny_write: [&'a str; 0],
}

/// The srt settings for a session, pretty-printed with a trailing newline. Writable: the step's
/// working directory `cwd`, the session home and tmp. Nothing else is writable.
pub fn srt_settings_json(
    weaker_nested: bool,
    allowed_domains: &[String],
    deny_read: &[String],
    cwd: &Path,
    dir: &SessionDir,
) -> Result<String, SessionError> {
    let settings = SrtSettings {
        enable_weaker_nested_sandbox: weaker_nested,
        network: SrtNetwork {
            allowed_domains,
            denied_domains: [],
        },
        filesystem: SrtFilesystem {
            deny_read,
            allow_write: [utf8(cwd)?, utf8(&dir.home)?, utf8(&dir.tmp)?],
            deny_write: [],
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
/// [`SessionDir::write_srt_settings`] and [`owned_env`] refuse such paths first.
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

/// Delete `<sessions_root>/<run_id>/` and everything in it, but only when it holds the
/// [`RUN_MARKER`] that [`SessionDir::prepare`] creates. A directory that is not there is success.
/// A symlink, a plain file or a directory without the marker is refused with
/// [`SessionError::NotARunDirectory`] and nothing is deleted.
pub fn remove_run(sessions_root: &Path, run_id: &str) -> Result<(), SessionError> {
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
            "PASSED" => Some("passed".to_owned()),
            "CLASH" => Some("passed".to_owned()),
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
    fn write_srt_settings_writes_for_srt_and_skips_none() {
        let tmp = TempRoot::new("srtfile");
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        dir.prepare(&[]).unwrap();
        dir.write_srt_settings(&SandboxConfig::None {}, Path::new("work"))
            .unwrap();
        assert!(!dir.srt_settings.exists());
        dir.write_srt_settings(&srt(&["example.com"], &[]), Path::new("work"))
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
        dir.write_srt_settings(&srt(&["example.com"], &["/run/secrets"]), Path::new("work"))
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
            dir.write_srt_settings(&srt(&["example.com"], &[]), Path::new("work"))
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
}
