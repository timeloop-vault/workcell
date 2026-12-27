//! The ACP step executor: launches a harness as a child process and drives it over ACP
//! (docs/adr/0010-drive-harnesses-over-acp.md), answering permission requests from the policy in
//! [`crate::policy`] (docs/adr/0013-harness-permission-policy.md).

mod agents;
mod approver;
mod env_rules;
mod error;
mod executor;
mod guard;
mod harness;
mod turn;

pub use crate::config::HarnessEnvironment;
pub use crate::launch::command::{AGENT_CWD_WRAPPER, agent_launch, wrap_command};
pub use crate::launch::env::{SESSION_BASE_ENV, owned_env, session_env};
pub use crate::launch::error::{NameKind, SessionError};
pub use crate::launch::remove::remove_run;
pub use crate::launch::session::{SRT_SETTINGS_FILE, SessionDir};
pub use crate::launch::spec::{LaunchSpec, SessionFile};
pub use crate::launch::srt::{agent_srt_settings_json, srt_settings_json};
pub use agents::{AgentDefinition, AgentTable};
pub use approver::{Approval, ApprovalFuture, ApprovalRequest, Approver};
pub use env_rules::{
    CREDENTIAL_NAMES, CREDENTIAL_SUFFIXES, ENGINE_OWNED_NAMES, PLACEHOLDER_CREDENTIAL, PROXY_NAMES,
    is_credential_name, is_engine_owned_name, is_proxy_name,
};
pub use error::AcpError;
pub use executor::{AcpExecutor, DEFAULT_ASK_TIMEOUT};
pub use harness::{
    CLAUDE_ASK_ALL_JSON, CLAUDE_CONFIG_DIR_ENV, CLAUDE_EXECUTABLE_ENV, ClaudeCode, Harness,
    OPENCODE_CONFIG_ENV, Opencode,
};
pub use turn::{
    Answer, Attach, Capabilities, DeniedRequest, ResumePlan, Selection, ToolTracker, TurnOutcome,
    TurnRecord, UnaskedCall, attach_order, classify_turn, kind_name, permission_kind, resume_plan,
    select_option, stop_reason_name,
};
