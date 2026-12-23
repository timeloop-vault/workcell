//! The srt sandbox of a check, built with the engine's own code: the settings file, the launch
//! command and the choice of which settings file to use.
//!
//! `engine.json` does not list serve's API token file in `deny_read`: `workcell serve` adds it at
//! start-up (`deny_token_file` in the binary crate). [`SandboxRun::hide_token_file`] does the same.

use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use workcell_engine::acp::{
    LaunchSpec, PLACEHOLDER_CREDENTIAL, SessionDir, SessionError, harness_user_command,
    srt_settings_json, wrap_command,
};
use workcell_engine::{EngineConfig, EngineConfigError, HarnessUser, SandboxConfig};

/// The model proxy, as the harness sees it.
const BASE_URL: &str = "http://model-proxy.workcell.internal:4000";

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("the engine config is absent")]
    ConfigAbsent,
    #[error("the engine config cannot be read: {0}")]
    ConfigUnreadable(io::Error),
    #[error(transparent)]
    Config(#[from] EngineConfigError),
    #[error("the engine config has no such agent")]
    UnknownAgent,
    #[error("the engine config does not use srt")]
    NoSrt,
    #[error("the engine config names no harness user")]
    NoHarnessUser,
    #[error("the API token file cannot be resolved: {0}")]
    TokenPath(io::Error),
    #[error("the API token file path is not UTF-8")]
    TokenPathNotUtf8,
    #[error(transparent)]
    Session(#[from] SessionError),
}

/// Reads and validates `engine.json`.
///
/// # Errors
///
/// When it is absent, unreadable or not a valid engine config.
pub fn load_config(path: &Path) -> Result<EngineConfig, SandboxError> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            SandboxError::ConfigAbsent
        } else {
            SandboxError::ConfigUnreadable(error)
        }
    })?;
    Ok(EngineConfig::from_json(&text)?)
}

/// The sandbox of one run and agent.
#[derive(Clone, Debug)]
pub struct SandboxRun {
    pub dir: SessionDir,
    sandbox: SandboxConfig,
    user: HarnessUser,
    cwd: PathBuf,
}

impl SandboxRun {
    /// Touches no file. `sessions_root` replaces the config's, for a session that is reproduced
    /// outside the engine's tree. `cwd` is the step's working directory.
    ///
    /// # Errors
    ///
    /// When the config has no such agent, no srt or no harness user, or a name is not plain.
    pub fn new(
        config: &EngineConfig,
        sessions_root: Option<&Path>,
        run_id: &str,
        agent: &str,
        cwd: &Path,
    ) -> Result<Self, SandboxError> {
        if !config.agents.contains_key(agent) {
            return Err(SandboxError::UnknownAgent);
        }
        let environment = config.environment();
        if !matches!(environment.sandbox, SandboxConfig::Srt { .. }) {
            return Err(SandboxError::NoSrt);
        }
        let root = sessions_root.unwrap_or(&environment.sessions_root);
        Ok(Self {
            dir: SessionDir::locate(root, run_id, agent)?,
            sandbox: environment.sandbox,
            user: environment
                .harness_user
                .ok_or(SandboxError::NoHarnessUser)?,
            cwd: cwd.to_owned(),
        })
    }

    /// Adds serve's token file to `deny_read` as serve does: the absolute path, then the resolved
    /// one, each only if not listed yet. `file` is the path serve got as `--auth-token-file`.
    ///
    /// # Errors
    ///
    /// When the path cannot be resolved or is not UTF-8.
    pub fn hide_token_file(&mut self, file: &Path) -> Result<(), SandboxError> {
        let absolute = std::path::absolute(file).map_err(SandboxError::TokenPath)?;
        let resolved = std::fs::canonicalize(file).map_err(SandboxError::TokenPath)?;
        let SandboxConfig::Srt { deny_read, .. } = &mut self.sandbox else {
            return Err(SandboxError::NoSrt);
        };
        for path in [absolute, resolved] {
            let entry = path.to_str().ok_or(SandboxError::TokenPathNotUtf8)?;
            if !deny_read.iter().any(|listed| listed == entry) {
                deny_read.push(entry.to_owned());
            }
        }
        Ok(())
    }

    /// The settings the engine would write for this run.
    ///
    /// # Errors
    ///
    /// When a path is not UTF-8.
    pub fn settings_json(&self) -> Result<String, SandboxError> {
        let SandboxConfig::Srt {
            weaker_nested,
            allowed_domains,
            deny_read,
            ..
        } = &self.sandbox
        else {
            return Err(SandboxError::NoSrt);
        };
        Ok(srt_settings_json(
            *weaker_nested,
            allowed_domains,
            deny_read,
            &self.cwd,
            &self.dir,
        )?)
    }

    /// Creates the session directories and writes the settings file, as the engine does, under the
    /// uid of the caller. `share_with` is the harness user when the caller is another user.
    ///
    /// # Errors
    ///
    /// When the engine's code cannot make them.
    pub fn write(&self, share_with: Option<HarnessUser>) -> Result<(), SandboxError> {
        self.dir.prepare_as(&[], share_with)?;
        self.dir
            .write_srt_settings_as(&self.sandbox, &self.cwd, share_with)?;
        Ok(())
    }

    /// `program args...` inside srt with the `settings` file, under the harness user, as the engine
    /// wraps a harness. The environment is cleared but for what the bed scripts set: `PATH`, the
    /// session `HOME` and `TMPDIR`, and the placeholders a Claude Code harness gets. A caller adds
    /// its own with [`Command::env`].
    ///
    /// # Errors
    ///
    /// When the config does not use srt.
    pub fn command(
        &self,
        settings: &Path,
        program: &str,
        args: &[&str],
        path_variable: OsString,
    ) -> Result<Command, SandboxError> {
        let (command, args) = self.argv(settings, program, args)?;
        let mut command = Command::new(command);
        command
            .args(args)
            .current_dir(&self.cwd)
            .env_clear()
            .env("PATH", path_variable)
            .env("HOME", &self.dir.home)
            .env("TMPDIR", &self.dir.tmp)
            .env("ANTHROPIC_BASE_URL", BASE_URL)
            .env("CLAUDE_CODE_OAUTH_TOKEN", PLACEHOLDER_CREDENTIAL)
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
        Ok(command)
    }

    fn argv(
        &self,
        settings: &Path,
        program: &str,
        args: &[&str],
    ) -> Result<(String, Vec<String>), SandboxError> {
        if !matches!(self.sandbox, SandboxConfig::Srt { .. }) {
            return Err(SandboxError::NoSrt);
        }
        let mut spec = LaunchSpec::new(program);
        spec.args = args.iter().map(|&a| a.to_owned()).collect();
        let dir = SessionDir {
            srt_settings: settings.to_owned(),
            ..self.dir.clone()
        };
        let (command, args) = wrap_command(&self.sandbox, &spec, &dir);
        Ok(harness_user_command(self.user, &command, &args))
    }
}

/// Which settings file a check launches srt with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The copy check 4 took of the engine's file while its run was live.
    Captured,
    /// The engine's file in the session directory, which is still there.
    Live,
    /// Written here from `engine.json`.
    Reproduced,
}

impl Source {
    /// The order of `sandbox.sh`. Without a run id neither file exists.
    #[must_use]
    pub fn choose(captured_present: bool, live_present: bool) -> Self {
        if captured_present {
            Self::Captured
        } else if live_present {
            Self::Live
        } else {
            Self::Reproduced
        }
    }

    /// What the check reports.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Captured => "captured engine file",
            Self::Live => "live session file",
            Self::Reproduced => "reproduced from engine.json",
        }
    }
}

/// Whether two settings files say the same, once each one's session directory is set aside.
///
/// # Errors
///
/// When a text is not JSON.
pub fn same_settings(
    first: &str,
    first_session: &Path,
    second: &str,
    second_session: &Path,
) -> Result<bool, serde_json::Error> {
    let neutral = |text: &str, session: &Path| {
        let mut value: Value = serde_json::from_str(text)?;
        replace(&mut value, &session.to_string_lossy());
        Ok::<_, serde_json::Error>(value)
    };
    Ok(neutral(first, first_session)? == neutral(second, second_session)?)
}

fn replace(value: &mut Value, session: &str) {
    match value {
        Value::String(text) => *text = text.replace(session, "@"),
        Value::Array(items) => items.iter_mut().for_each(|v| replace(v, session)),
        Value::Object(map) => map.values_mut().for_each(|v| replace(v, session)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("wce2e-sandbox-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn config(sessions_root: &Path) -> EngineConfig {
        let text = serde_json::json!({
            "version": workcell_engine::ENGINE_CONFIG_VERSION,
            "sessions_root": if cfg!(windows) { "C:\\sessions" } else { "/sessions" },
            "sandbox": {"kind": "srt", "command": "srt", "weaker_nested": true,
                "allowed_domains": ["example.com"], "deny_read": ["/run/secrets"]},
            "harness_user": {"uid": 1000, "gid": 1000},
            "agents": {"coder": {"harness": "claude-code", "command": "claude-agent-acp",
                "args": [], "env_passthrough": [], "env_fixed": {}, "permissions": {}}},
        });
        let mut config = EngineConfig::from_json(&text.to_string()).unwrap();
        sessions_root
            .to_str()
            .unwrap()
            .clone_into(&mut config.sessions_root);
        config
    }

    fn run(temp: &TempDir) -> SandboxRun {
        SandboxRun::new(&config(&temp.0), None, "r1", "coder", Path::new("work")).unwrap()
    }

    #[test]
    fn settings_equal_what_the_engine_writes() {
        let temp = TempDir::new("equal");
        let token = temp.0.join("api-token");
        std::fs::write(&token, "not-a-real-token").unwrap();
        let mut run = run(&temp);
        run.hide_token_file(&token).unwrap();
        run.hide_token_file(&token).unwrap();

        // The engine's side: its config with serve's two entries, its own writer.
        let mut sandbox = config(&temp.0).environment().sandbox;
        let SandboxConfig::Srt { deny_read, .. } = &mut sandbox else {
            panic!("srt");
        };
        for path in [
            std::path::absolute(&token).unwrap(),
            std::fs::canonicalize(&token).unwrap(),
        ] {
            let entry = path.to_str().unwrap().to_owned();
            if !deny_read.contains(&entry) {
                deny_read.push(entry);
            }
        }
        let dir = SessionDir::locate(&temp.0, "r1", "coder").unwrap();
        dir.prepare(&[]).unwrap();
        dir.write_srt_settings(&sandbox, Path::new("work")).unwrap();
        let written = std::fs::read_to_string(&dir.srt_settings).unwrap();

        assert_eq!(run.settings_json().unwrap(), written);
        run.write(None).unwrap();
        assert_eq!(
            std::fs::read_to_string(&run.dir.srt_settings).unwrap(),
            written
        );
    }

    #[test]
    fn srt_command_line() {
        let temp = TempDir::new("argv");
        let run = run(&temp);
        let (command, args) = run
            .argv(Path::new("captured.json"), "bash", &["probe.sh"])
            .unwrap();
        assert_eq!(command, "setpriv");
        let tmpdir = format!("TMPDIR={}", run.dir.tmp.to_string_lossy());
        let expected = [
            "--reuid",
            "1000",
            "--regid",
            "1000",
            "--clear-groups",
            "--inh-caps=-all",
            "--ambient-caps=-all",
            "--",
            "srt",
            "--settings",
            "captured.json",
            "--",
            "env",
            &tmpdir,
            "bash",
            "probe.sh",
        ];
        assert_eq!(args, expected);
    }

    #[test]
    fn refusals() {
        let temp = TempDir::new("refusals");
        let config = config(&temp.0);
        let new = |run_id, agent| SandboxRun::new(&config, None, run_id, agent, Path::new("w"));
        assert!(matches!(new("r", "other"), Err(SandboxError::UnknownAgent)));
        assert!(matches!(new("..", "coder"), Err(SandboxError::Session(_))));
        assert!(matches!(
            load_config(&temp.0.join("engine.json")),
            Err(SandboxError::ConfigAbsent)
        ));
    }

    #[test]
    fn source_order_and_comparison() {
        assert_eq!(Source::choose(true, true), Source::Captured);
        assert_eq!(Source::choose(false, true), Source::Live);
        assert_eq!(Source::choose(false, false), Source::Reproduced);
        let settings = |session: &str, deny: &str| {
            format!(r#"{{"filesystem":{{"allowWrite":["{session}/home"],"denyRead":["{deny}"]}}}}"#)
        };
        let same = |a: &str, b: &str| {
            same_settings(a, Path::new("/s/a"), b, Path::new("/probe/b")).unwrap()
        };
        assert!(same(&settings("/s/a", "x"), &settings("/probe/b", "x")));
        assert!(!same(&settings("/s/a", "x"), &settings("/probe/b", "y")));
    }
}
