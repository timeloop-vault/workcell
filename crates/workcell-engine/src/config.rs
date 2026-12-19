//! The engine config file: which agents exist, how each harness is launched and each agent's
//! permission ceiling (docs/adr/0004-generic-config-and-generator.md leaves the format open;
//! docs/adr/0013-harness-permission-policy.md defines the ceiling;
//! docs/adr/0016-workcell-config-and-generator.md records this file).
//!
//! The file is JSON. The generator in `workcell-config` writes it and the engine loads it with
//! [`EngineConfig::from_json`]. Every field is required and unknown fields are refused. Secrets
//! never appear here; `env_fixed` values must not be secret.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::acp::{
    AgentDefinition, AgentTable, ClaudeCode, LaunchSpec, OPENCODE_CONFIG_ENV, Opencode,
};
use crate::model::{PermissionAction, PermissionKind};

/// The only engine config version this engine reads.
pub const ENGINE_CONFIG_VERSION: u32 = 1;

/// The harness an agent runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessKind {
    /// Claude Code through the `claude-agent-acp` adapter.
    ClaudeCode,
    /// opencode in `acp` mode.
    Opencode,
}

/// One agent: its launch and its permission ceiling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    /// The harness that runs this agent.
    pub harness: HarnessKind,
    /// The command to run.
    pub command: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Names of variables copied from the engine's own environment.
    pub env_passthrough: Vec<String>,
    /// Fixed, non-secret environment pairs.
    pub env_fixed: BTreeMap<String, String>,
    /// The permission ceiling. A kind not listed is denied.
    pub permissions: BTreeMap<PermissionKind, PermissionAction>,
}

/// The whole engine config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineConfig {
    /// The file format version; must be [`ENGINE_CONFIG_VERSION`].
    pub version: u32,
    /// Agent name to its config.
    pub agents: BTreeMap<String, AgentConfig>,
}

/// Why an engine config could not be loaded or written.
#[derive(Debug, Error)]
pub enum EngineConfigError {
    /// The text is not valid JSON of the right shape (includes unknown fields and values).
    #[error("engine config is not valid: {0}")]
    Json(#[from] serde_json::Error),

    /// The file declares a version this engine does not read.
    #[error("engine config version {found} is not supported (expected {ENGINE_CONFIG_VERSION})")]
    UnsupportedVersion {
        /// The version found in the file.
        found: u32,
    },

    /// An opencode agent has no ask-everything config (missing, or not a JSON object), so it
    /// would not ask. The value is never printed.
    #[error(
        "agent `{agent}` runs opencode but `{OPENCODE_CONFIG_ENV}` in env_fixed is missing or not a JSON object"
    )]
    OpencodeWithoutAskConfig {
        /// The agent name.
        agent: String,
    },
}

impl EngineConfig {
    /// Parse and validate an engine config.
    pub fn from_json(text: &str) -> Result<Self, EngineConfigError> {
        let config: Self = serde_json::from_str(text)?;
        if config.version != ENGINE_CONFIG_VERSION {
            return Err(EngineConfigError::UnsupportedVersion {
                found: config.version,
            });
        }
        for (name, agent) in &config.agents {
            let has_ask_config = agent.env_fixed.get(OPENCODE_CONFIG_ENV).is_some_and(|v| {
                matches!(
                    serde_json::from_str::<serde_json::Value>(v),
                    Ok(serde_json::Value::Object(_))
                )
            });
            if agent.harness == HarnessKind::Opencode && !has_ask_config {
                return Err(EngineConfigError::OpencodeWithoutAskConfig {
                    agent: name.clone(),
                });
            }
        }
        Ok(config)
    }

    /// Pretty JSON with one trailing newline. The output is deterministic.
    pub fn to_json(&self) -> Result<String, EngineConfigError> {
        let mut text = serde_json::to_string_pretty(self)?;
        text.push('\n');
        Ok(text)
    }

    /// Build the agent table the ACP executor runs: each agent's launch spec wrapped in its
    /// harness, with the permissions as the ceiling.
    pub fn agent_table(&self) -> AgentTable {
        self.agents
            .iter()
            .map(|(name, agent)| {
                let launch = LaunchSpec {
                    command: agent.command.clone(),
                    args: agent.args.clone(),
                    env_passthrough: agent.env_passthrough.clone(),
                    env_fixed: agent.env_fixed.clone(),
                };
                let definition = match agent.harness {
                    HarnessKind::ClaudeCode => {
                        AgentDefinition::new(Arc::new(ClaudeCode::with_launch(launch)))
                    }
                    HarnessKind::Opencode => {
                        AgentDefinition::new(Arc::new(Opencode::with_launch(launch)))
                    }
                };
                let definition = AgentDefinition {
                    permissions: agent.permissions.clone(),
                    ..definition
                };
                (name.clone(), definition)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
  "version": 1,
  "agents": {
    "coder": {
      "harness": "claude-code",
      "command": "claude-agent-acp",
      "args": [],
      "env_passthrough": ["CLAUDE_CODE_EXECUTABLE", "EXAMPLE_FLAG"],
      "env_fixed": {},
      "permissions": {"edit": "ask", "execute": "ask", "read": "allow", "search": "allow"}
    },
    "reviewer": {
      "harness": "opencode",
      "command": "opencode",
      "args": ["acp"],
      "env_passthrough": [],
      "env_fixed": {
        "OPENCODE_CONFIG_CONTENT": "{\"permissions\":[{\"action\":\"*\",\"resource\":\"*\",\"effect\":\"ask\"}]}"
      },
      "permissions": {"read": "allow", "search": "allow"}
    }
  }
}"#;

    fn sample_value() -> serde_json::Value {
        serde_json::from_str(SAMPLE).unwrap()
    }

    fn load(value: &serde_json::Value) -> Result<EngineConfig, EngineConfigError> {
        EngineConfig::from_json(&value.to_string())
    }

    #[test]
    fn round_trips() {
        let config = EngineConfig::from_json(SAMPLE).unwrap();
        let text = config.to_json().unwrap();
        assert!(text.ends_with("}\n") && !text.ends_with("\n\n"));
        assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
        assert_eq!(config.to_json().unwrap(), text);
    }

    #[test]
    fn agent_table_has_launch_specs_and_ceilings() {
        let table = EngineConfig::from_json(SAMPLE).unwrap().agent_table();
        let coder = &table["coder"];
        assert_eq!(coder.harness.name(), "claude-code");
        let spec = coder.harness.launch();
        assert_eq!(spec.command, "claude-agent-acp");
        assert!(spec.args.is_empty());
        assert_eq!(
            spec.env_passthrough,
            ["CLAUDE_CODE_EXECUTABLE", "EXAMPLE_FLAG"]
        );
        assert!(spec.env_fixed.is_empty());
        assert_eq!(coder.permissions.len(), 4);
        assert_eq!(
            coder.permissions[&PermissionKind::Edit],
            PermissionAction::Ask
        );
        assert_eq!(
            coder.permissions[&PermissionKind::Read],
            PermissionAction::Allow
        );

        let reviewer = &table["reviewer"];
        assert_eq!(reviewer.harness.name(), "opencode");
        let spec = reviewer.harness.launch();
        assert_eq!(spec.command, "opencode");
        assert_eq!(spec.args, ["acp"]);
        assert!(spec.env_passthrough.is_empty());
        assert!(spec.env_fixed[OPENCODE_CONFIG_ENV].contains("\"effect\":\"ask\""));
        assert_eq!(reviewer.permissions.len(), 2);
        assert!(!reviewer.permissions.contains_key(&PermissionKind::Edit));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let mut v = sample_value();
        v["extra"] = 1.into();
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        let mut v = sample_value();
        v["agents"]["coder"]["extra"] = 1.into();
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    }

    #[test]
    fn unknown_harness_kind_and_action_are_rejected() {
        let mut v = sample_value();
        v["agents"]["coder"]["harness"] = "other".into();
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        let mut v = sample_value();
        v["agents"]["coder"]["permissions"]["bogus"] = "allow".into();
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        let mut v = sample_value();
        v["agents"]["coder"]["permissions"]["read"] = "maybe".into();
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    }

    #[test]
    fn other_versions_are_rejected() {
        let mut v = sample_value();
        v["version"] = 2.into();
        assert!(matches!(
            load(&v),
            Err(EngineConfigError::UnsupportedVersion { found: 2 })
        ));
    }

    #[test]
    fn opencode_without_the_ask_config_is_rejected() {
        let mut v = sample_value();
        v["agents"]["reviewer"]["env_fixed"] = serde_json::json!({});
        let err = load(&v).unwrap_err();
        assert!(matches!(
            &err,
            EngineConfigError::OpencodeWithoutAskConfig { agent } if agent == "reviewer"
        ));
        assert!(!err.to_string().contains("effect"));
    }

    #[test]
    fn opencode_with_a_bad_ask_config_is_rejected_without_printing_it() {
        for bad in ["", "not json sk-test-not-a-real-key", "[]", "\"x\"", "null"] {
            let mut v = sample_value();
            v["agents"]["reviewer"]["env_fixed"][OPENCODE_CONFIG_ENV] = bad.into();
            let err = load(&v).unwrap_err();
            assert!(
                matches!(
                    &err,
                    EngineConfigError::OpencodeWithoutAskConfig { agent } if agent == "reviewer"
                ),
                "{bad}"
            );
            assert!(!err.to_string().contains("sk-test"), "{bad}");
        }
    }

    #[test]
    fn a_missing_field_is_rejected() {
        let mut v = sample_value();
        v["agents"]["coder"].as_object_mut().unwrap().remove("args");
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        let mut v = sample_value();
        v.as_object_mut().unwrap().remove("agents");
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    }
}
