//! The harness abstraction (docs/adr/0010-drive-harnesses-over-acp.md): how to launch one
//! harness and how to read the end of its turn. A harness writes no config files.

use std::collections::BTreeMap;

use super::turn::{DeniedRequest, TurnOutcome, classify_turn};

/// The environment variable opencode reads its config from.
pub const OPENCODE_CONFIG_ENV: &str = "OPENCODE_CONFIG_CONTENT";

/// The opencode config that makes every tool call ask the ACP client
/// (docs/adr/0013-harness-permission-policy.md, Decision 2).
pub const OPENCODE_ASK_ALL: &str =
    r#"{"permissions":[{"action":"*","resource":"*","effect":"ask"}]}"#;

/// The environment variable that tells the Claude Code adapter which Claude Code to run.
pub const CLAUDE_EXECUTABLE_ENV: &str = "CLAUDE_CODE_EXECUTABLE";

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

    /// Classify a finished turn. The default suits a harness whose stop reasons follow ACP;
    /// override it for one whose deny effect differs.
    fn classify_turn(&self, stop_reason: &str, denied: &[DeniedRequest]) -> TurnOutcome {
        classify_turn(stop_reason, denied)
    }
}

/// Claude Code through the `claude-agent-acp` adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeCode {
    command: String,
    args: Vec<String>,
}

impl ClaudeCode {
    /// The adapter binary installed in the image.
    pub fn new() -> Self {
        Self::with_command("claude-agent-acp", Vec::<String>::new())
    }

    /// Launch another command instead.
    pub fn with_command<I, S>(command: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            command: command.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }
}

impl Default for ClaudeCode {
    fn default() -> Self {
        Self::new()
    }
}

impl Harness for ClaudeCode {
    fn name(&self) -> &str {
        "claude-code"
    }

    fn launch(&self) -> LaunchSpec {
        LaunchSpec::new(&self.command)
            .args(self.args.clone())
            .pass_through(CLAUDE_EXECUTABLE_ENV)
    }
}

/// opencode in `acp` mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opencode {
    command: String,
    args: Vec<String>,
}

impl Opencode {
    /// `opencode acp`.
    pub fn new() -> Self {
        Self::with_command("opencode", ["acp"])
    }

    /// Launch another command instead.
    pub fn with_command<I, S>(command: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            command: command.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }
}

impl Default for Opencode {
    fn default() -> Self {
        Self::new()
    }
}

impl Harness for Opencode {
    fn name(&self) -> &str {
        "opencode"
    }

    fn launch(&self) -> LaunchSpec {
        LaunchSpec::new(&self.command)
            .args(self.args.clone())
            .fixed(OPENCODE_CONFIG_ENV, OPENCODE_ASK_ALL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_code_launch_spec() {
        let spec = ClaudeCode::new().launch();
        assert_eq!(spec.command, "claude-agent-acp");
        assert!(spec.args.is_empty());
        assert_eq!(spec.env_passthrough, [CLAUDE_EXECUTABLE_ENV]);
        assert!(spec.env_fixed.is_empty());
        assert_eq!(ClaudeCode::new().name(), "claude-code");
    }

    #[test]
    fn opencode_launch_spec_has_the_ask_everything_config() {
        let spec = Opencode::new().launch();
        assert_eq!(spec.command, "opencode");
        assert_eq!(spec.args, ["acp"]);
        assert!(spec.env_passthrough.is_empty());
        assert_eq!(
            spec.env_fixed.get(OPENCODE_CONFIG_ENV).map(String::as_str),
            Some(r#"{"permissions":[{"action":"*","resource":"*","effect":"ask"}]}"#)
        );
        // The fixed value is valid JSON with one ask-all rule.
        let json: serde_json::Value = serde_json::from_str(OPENCODE_ASK_ALL).unwrap();
        assert_eq!(json["permissions"][0]["effect"], "ask");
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
        assert!(spec.args.is_empty());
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
