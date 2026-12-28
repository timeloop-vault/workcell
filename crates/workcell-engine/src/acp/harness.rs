//! The harness abstraction (docs/adr/0010-drive-harnesses-over-acp.md): how to launch one
//! harness and how to read the end of its turn. A harness writes no files itself: it declares the
//! files it needs ([`Harness::session_files`]) and the engine places them in the session home.
//! The launch spec of each harness comes from the engine config ([`crate::config`]); the `new`
//! constructors give plain defaults.

use std::collections::BTreeMap;
use std::path::Path;

use super::turn::{DeniedRequest, TurnOutcome, classify_turn};
use crate::launch::env::owned_path_env;
use crate::launch::error::SessionError;
use crate::launch::session::SessionDir;
use crate::launch::spec::{LaunchSpec, SessionFile};

/// The environment variable that tells the Claude Code adapter which Claude Code to run.
pub const CLAUDE_EXECUTABLE_ENV: &str = "CLAUDE_CODE_EXECUTABLE";

/// The environment variable that points Claude Code at its config directory.
pub const CLAUDE_CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";

/// The Claude Code settings that make every tool call ask, compact JSON. From
/// docs/adr/0013-harness-permission-policy.md; the same for every agent, workflow and step.
pub const CLAUDE_ASK_ALL_JSON: &str = r#"{"permissions":{"ask":["*"],"defaultMode":"default"}}"#;

/// One harness the engine can drive over ACP.
pub trait Harness: Send + Sync {
    /// A short name for the event log, such as `claude-code`.
    fn name(&self) -> &str;

    /// How to launch it.
    fn launch(&self) -> LaunchSpec;

    /// Files the engine places in the session home before the harness starts. The default is
    /// none.
    fn session_files(&self) -> Vec<SessionFile> {
        Vec::new()
    }

    /// Engine-owned variables this harness needs, given its session home. They are set last, so
    /// config cannot override them. The default is none.
    fn session_env(&self, _home: &Path) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    /// Classify a finished turn. The default suits a harness whose stop reasons follow ACP;
    /// override it for one whose deny effect differs.
    fn classify_turn(&self, stop_reason: &str, denied: &[DeniedRequest]) -> TurnOutcome {
        classify_turn(stop_reason, denied)
    }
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

/// Claude Code through the `claude-agent-acp` adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeCode {
    launch: LaunchSpec,
}

impl ClaudeCode {
    /// The adapter binary installed in the image.
    #[must_use]
    pub fn new() -> Self {
        Self::with_command("claude-agent-acp", Vec::<String>::new())
    }

    /// Launch another command instead.
    pub fn with_command<I, S>(command: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::with_launch(
            LaunchSpec::new(command)
                .args(args)
                .pass_through(CLAUDE_EXECUTABLE_ENV),
        )
    }

    /// Launch with exactly this spec.
    #[must_use]
    pub fn with_launch(launch: LaunchSpec) -> Self {
        Self { launch }
    }
}

impl Default for ClaudeCode {
    fn default() -> Self {
        Self::new()
    }
}

impl Harness for ClaudeCode {
    fn name(&self) -> &'static str {
        "claude-code"
    }

    fn launch(&self) -> LaunchSpec {
        self.launch.clone()
    }

    fn session_files(&self) -> Vec<SessionFile> {
        // Pretty-printed, as the generator writes the reference copy. Neither expect can fail:
        // the constant is valid JSON (a test parses it) and a Value always serialises.
        let value: serde_json::Value = serde_json::from_str(CLAUDE_ASK_ALL_JSON)
            .expect("CLAUDE_ASK_ALL_JSON is a constant, valid JSON document");
        let mut contents =
            serde_json::to_string_pretty(&value).expect("a serde_json::Value always serialises");
        contents.push('\n');
        vec![SessionFile {
            path: ".claude/settings.json".to_owned(),
            contents,
        }]
    }

    fn session_env(&self, home: &Path) -> BTreeMap<String, String> {
        // A home that is not valid UTF-8 cannot be an environment value we can check; the lossy
        // form is only reached then, and [`owned_env`] refuses such a home before this runs.
        BTreeMap::from([(
            CLAUDE_CONFIG_DIR_ENV.to_owned(),
            home.join(".claude").to_string_lossy().into_owned(),
        )])
    }
}

/// opencode in `acp` mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opencode {
    launch: LaunchSpec,
}

impl Opencode {
    /// `opencode acp`.
    ///
    /// Warning: this sets no ask-everything config. The caller must supply
    /// `OPENCODE_CONFIG_CONTENT` in the launch environment (as `EngineConfig::agent_table` does
    /// from a generated engine config), or opencode will not ask for permission.
    #[must_use]
    pub fn new() -> Self {
        Self::with_command("opencode", ["acp"])
    }

    /// Launch another command instead.
    ///
    /// Warning: this sets no ask-everything config. The caller must supply
    /// `OPENCODE_CONFIG_CONTENT` in the launch environment (as `EngineConfig::agent_table` does
    /// from a generated engine config), or opencode will not ask for permission.
    pub fn with_command<I, S>(command: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::with_launch(LaunchSpec::new(command).args(args))
    }

    /// Launch with exactly this spec.
    ///
    /// Warning: the spec must carry `OPENCODE_CONFIG_CONTENT` in `env_fixed` (as
    /// `EngineConfig::agent_table` supplies from a generated engine config), or opencode will not
    /// ask for permission.
    #[must_use]
    pub fn with_launch(launch: LaunchSpec) -> Self {
        Self { launch }
    }
}

impl Default for Opencode {
    fn default() -> Self {
        Self::new()
    }
}

impl Harness for Opencode {
    fn name(&self) -> &'static str {
        "opencode"
    }

    fn launch(&self) -> LaunchSpec {
        self.launch.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::env_rules::OPENCODE_CONFIG_ENV;

    #[test]
    fn claude_code_launch_spec() {
        let spec = ClaudeCode::new().launch();
        assert_eq!(spec.command, "claude-agent-acp");
        assert_eq!(spec.args, Vec::<String>::new());
        assert_eq!(spec.env_passthrough, [CLAUDE_EXECUTABLE_ENV]);
        assert!(spec.env_fixed.is_empty());
        assert_eq!(ClaudeCode::new().name(), "claude-code");
    }

    #[test]
    fn claude_code_declares_the_ask_everything_settings_file() {
        let files = ClaudeCode::new().session_files();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, ".claude/settings.json");
        assert_eq!(
            files[0].contents,
            "{\n  \"permissions\": {\n    \"ask\": [\n      \"*\"\n    ],\n    \"defaultMode\": \"default\"\n  }\n}\n"
        );
        let value: serde_json::Value = serde_json::from_str(&files[0].contents).unwrap();
        let compact: serde_json::Value = serde_json::from_str(CLAUDE_ASK_ALL_JSON).unwrap();
        assert_eq!(value, compact);
    }

    #[test]
    fn session_env_names_the_claude_config_dir_only_for_claude_code() {
        let home = Path::new("h");
        let env = ClaudeCode::new().session_env(home);
        assert_eq!(
            env.get(CLAUDE_CONFIG_DIR_ENV).map(String::as_str),
            Some(home.join(".claude").to_str().unwrap())
        );
        assert_eq!(env.len(), 1);
        assert!(Opencode::new().session_env(home).is_empty());
    }

    #[test]
    fn opencode_declares_no_session_files() {
        assert_eq!(Opencode::new().session_files(), Vec::<SessionFile>::new());
    }

    #[test]
    fn opencode_default_launch_spec_has_no_environment() {
        let spec = Opencode::new().launch();
        assert_eq!(spec.command, "opencode");
        assert_eq!(spec.args, ["acp"]);
        assert_eq!(spec.env_passthrough, Vec::<String>::new());
        assert!(spec.env_fixed.is_empty());
        assert_eq!(Opencode::new().name(), "opencode");
    }

    #[test]
    fn with_launch_uses_the_spec_verbatim() {
        let spec = LaunchSpec::new("x")
            .args(["a"])
            .pass_through("P")
            .fixed(OPENCODE_CONFIG_ENV, "v");
        assert_eq!(Opencode::with_launch(spec.clone()).launch(), spec);
        assert_eq!(ClaudeCode::with_launch(spec.clone()).launch(), spec);
    }

    #[test]
    fn commands_can_be_overridden() {
        let spec = ClaudeCode::with_command("fake-agent", ["--flag"]).launch();
        assert_eq!(
            (spec.command.as_str(), spec.args),
            ("fake-agent", vec!["--flag".to_owned()])
        );
        let spec = Opencode::with_command("other", Vec::<String>::new()).launch();
        assert_eq!(spec.command, "other");
        assert_eq!(spec.args, Vec::<String>::new());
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
