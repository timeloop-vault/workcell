//! The harness abstraction (docs/adr/0010-drive-harnesses-over-acp.md): how to launch one
//! harness and how to read the end of its turn. A harness writes no files itself: it declares the
//! files it needs ([`Harness::session_files`]) and the engine places them in the session home.
//! The launch spec of each harness comes from the engine config ([`crate::config`]); the `new`
//! constructors give plain defaults.

use std::collections::BTreeMap;
use std::path::Path;

use super::turn::{DeniedRequest, TurnOutcome, classify_turn};

/// The environment variable opencode reads its config from.
pub const OPENCODE_CONFIG_ENV: &str = "OPENCODE_CONFIG_CONTENT";

/// The environment variable that tells the Claude Code adapter which Claude Code to run.
pub const CLAUDE_EXECUTABLE_ENV: &str = "CLAUDE_CODE_EXECUTABLE";

/// The environment variable that points Claude Code at its config directory.
pub const CLAUDE_CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";

/// The Claude Code settings that make every tool call ask, compact JSON. From
/// docs/adr/0013-harness-permission-policy.md; the same for every agent, workflow and step.
pub const CLAUDE_ASK_ALL_JSON: &str = r#"{"permissions":{"ask":["*"],"defaultMode":"default"}}"#;

/// A file a harness needs in its session home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFile {
    /// Path relative to the session home, with forward slashes.
    pub path: String,
    /// The content to write.
    pub contents: String,
}

/// How to start a harness as a child process speaking ACP on stdio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    /// The command to run.
    pub command: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Names of variables copied from the engine's own environment. Only names are ever logged.
    pub env_passthrough: Vec<String>,
    /// Fixed environment pairs. The values must not be secret.
    pub env_fixed: BTreeMap<String, String>,
}

impl LaunchSpec {
    /// A spec that runs `command` with no arguments and no environment.
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            args: Vec::new(),
            env_passthrough: Vec::new(),
            env_fixed: BTreeMap::new(),
        }
    }

    /// Set the arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Pass the named variable through from the engine's environment.
    #[must_use]
    pub fn pass_through(mut self, name: impl Into<String>) -> Self {
        self.env_passthrough.push(name.into());
        self
    }

    /// Set a fixed, non-secret variable.
    #[must_use]
    pub fn fixed(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_fixed.insert(name.into(), value.into());
        self
    }

    /// The environment the child gets: each passed-through variable that `lookup` finds, then
    /// the fixed pairs, which win on a clash.
    pub fn resolve_env(&self, lookup: impl Fn(&str) -> Option<String>) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = self
            .env_passthrough
            .iter()
            .filter_map(|name| lookup(name).map(|value| (name.clone(), value)))
            .collect();
        env.extend(self.env_fixed.clone());
        env
    }

    /// Every variable name this spec sets or passes, sorted. Never values.
    #[must_use]
    pub fn env_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .env_passthrough
            .iter()
            .chain(self.env_fixed.keys())
            .cloned()
            .collect();
        names.sort();
        names.dedup();
        names
    }
}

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
        // form is only reached then, and `session.rs` refuses such a home before this runs.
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
    fn resolve_env_copies_only_found_variables_and_fixed_wins() {
        let spec = LaunchSpec::new("x")
            .pass_through("FOUND")
            .pass_through("MISSING")
            .pass_through("CLASH")
            .fixed("CLASH", "fixed")
            .fixed("LITERAL", "lit");
        let env = spec.resolve_env(|name| match name {
            "FOUND" => Some("one".to_owned()),
            "CLASH" => Some("passed".to_owned()),
            _ => None,
        });
        let expected: BTreeMap<String, String> =
            [("FOUND", "one"), ("CLASH", "fixed"), ("LITERAL", "lit")]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
        assert_eq!(env, expected);
    }

    #[test]
    fn env_names_are_sorted_and_have_no_values() {
        let spec = LaunchSpec::new("x")
            .pass_through("B")
            .fixed("A", "secret-looking-value")
            .fixed("B", "other");
        assert_eq!(spec.env_names(), ["A", "B"]);
    }
}
