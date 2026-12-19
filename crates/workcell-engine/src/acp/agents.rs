//! The agent table: which harness each named agent runs and its permission ceiling
//! (docs/adr/0013-harness-permission-policy.md, Decision 3).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use super::harness::Harness;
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
