//! The agent table: which harness each named agent runs and its permission ceiling
//! (docs/adr/0013-harness-permission-policy.md, Decision 3). It also builds that table from the
//! engine config ([`EngineConfig::agent_table`]).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use super::harness::{ClaudeCode, Harness, Opencode};
use crate::config::{EngineConfig, HarnessKind};
use crate::launch::spec::LaunchSpec;
use crate::model::{PermissionAction, PermissionKind};

/// One agent definition.
#[derive(Clone)]
pub struct AgentDefinition {
    /// The harness that runs this agent.
    pub harness: Arc<dyn Harness>,
    /// The permission ceiling. A kind it does not list is denied.
    pub permissions: BTreeMap<PermissionKind, PermissionAction>,
}

impl AgentDefinition {
    /// An agent with an empty ceiling, which denies everything.
    pub fn new(harness: Arc<dyn Harness>) -> Self {
        Self {
            harness,
            permissions: BTreeMap::new(),
        }
    }

    /// Set the ceiling for one kind.
    #[must_use]
    pub fn permission(mut self, kind: PermissionKind, action: PermissionAction) -> Self {
        self.permissions.insert(kind, action);
        self
    }
}

impl fmt::Debug for AgentDefinition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentDefinition")
            .field("harness", &self.harness.name())
            .field("permissions", &self.permissions)
            .finish()
    }
}

/// Agent name to definition.
pub type AgentTable = BTreeMap<String, AgentDefinition>;

impl EngineConfig {
    /// Build the agent table the ACP executor runs: each agent's launch spec wrapped in its
    /// harness, with the permissions as the ceiling.
    #[must_use]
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
