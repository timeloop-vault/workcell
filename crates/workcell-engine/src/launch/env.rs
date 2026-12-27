//! The environment of a harness or command child: base names and the engine-owned variables.

use std::collections::BTreeMap;
use std::path::Path;

use crate::acp::Harness;
use crate::launch::error::{SessionError, utf8};
use crate::launch::process::ChildEnv;
use crate::launch::session::SessionDir;
use crate::launch::spec::LaunchSpec;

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

/// Whether two environment variable names are the same variable: case-insensitive on Windows,
/// exact on Unix.
fn same_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{ClaudeCode, Opencode};
    use crate::launch::testing::{CANARY, lookup};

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
}
