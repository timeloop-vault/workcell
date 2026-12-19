//! The ACP step executor: launches a harness as a child process and drives it over ACP
//! (docs/adr/0010-drive-harnesses-over-acp.md), answering permission requests from the policy in
//! [`crate::policy`] (docs/adr/0013-harness-permission-policy.md).

mod agents;
mod approver;
mod error;
mod executor;
mod harness;
mod process;
mod turn;

pub use agents::{AgentDefinition, AgentTable};
pub use approver::{Approval, ApprovalFuture, ApprovalRequest, Approver};
pub use error::AcpError;
pub use executor::{AcpExecutor, DEFAULT_ASK_TIMEOUT};
pub use harness::{
    CLAUDE_EXECUTABLE_ENV, ClaudeCode, Harness, LaunchSpec, OPENCODE_ASK_ALL, OPENCODE_CONFIG_ENV,
    Opencode,
};
pub use process::BASE_ENV;
pub use turn::{
    Answer, Attach, Capabilities, DeniedRequest, ResumePlan, Selection, ToolTracker, TurnOutcome,
    TurnRecord, UnaskedCall, attach_order, classify_turn, kind_name, permission_kind, resume_plan,
    select_option, stop_reason_name,
};
