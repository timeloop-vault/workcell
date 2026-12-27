//! The payloads of the events the ACP executor writes. `turn_ended` is [`TurnRecord`] itself.
//! None of them holds a tool call's raw input.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use super::{EventPayload, lenient};
use crate::acp::{Answer, Attach, Capabilities, TurnRecord};
use crate::event_log::EventKind;
use crate::model::PermissionAction;
use crate::policy::SetBy;

/// The session an event belongs to. The one definition of the `session_id` key.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct SessionRef {
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) session_id: Option<String>,
}

/// `session_started`.
///
/// Security: it takes the *names* of environment variables only, never the environment map or a
/// value, so that no value can reach the log.
#[derive(Serialize)]
pub(crate) struct SessionStarted<'a> {
    pub(crate) harness: &'a str,
    pub(crate) command: &'a str,
    pub(crate) args: &'a [String],
    pub(crate) env_passthrough: &'a [String],
    /// Names only.
    pub(crate) env_fixed: Vec<&'a str>,
    /// Names only.
    pub(crate) env_base: &'a [String],
    pub(crate) sandbox: &'a str,
    pub(crate) cwd: Cow<'a, str>,
    #[serde(flatten)]
    pub(crate) session: SessionRef,
    pub(crate) capabilities: Capabilities,
    pub(crate) attach: Attach,
    pub(crate) attach_failed: &'a [&'a str],
}

impl EventPayload for SessionStarted<'_> {
    const KIND: EventKind = EventKind::SessionStarted;
}

/// `prompt_sent`.
#[derive(Serialize)]
pub(crate) struct PromptSent<'a> {
    #[serde(flatten)]
    pub(crate) session: SessionRef,
    pub(crate) prompt: &'a str,
}

impl EventPayload for PromptSent<'_> {
    const KIND: EventKind = EventKind::PromptSent;
}

impl EventPayload for TurnRecord {
    const KIND: EventKind = EventKind::TurnEnded;
}

/// `tool_call_unasked`.
#[derive(Serialize)]
pub(crate) struct ToolCallUnasked<'a> {
    pub(crate) tool_call_id: &'a str,
    pub(crate) kind: Option<&'a str>,
    pub(crate) title: &'a str,
}

impl EventPayload for ToolCallUnasked<'_> {
    const KIND: EventKind = EventKind::ToolCallUnasked;
}

/// `permission_decided`: what the policy and the approver decided about one request.
#[derive(Serialize)]
pub(crate) struct PermissionDecided<'a> {
    pub(crate) tool_call_id: &'a str,
    pub(crate) kind: Option<&'a str>,
    pub(crate) title: &'a str,
    pub(crate) action: PermissionAction,
    pub(crate) set_by: SetBy,
    pub(crate) answer: Answer,
    /// Present for `ask` only. Its keys are left out otherwise.
    #[serde(flatten)]
    pub(crate) ask: Option<AskOutcome<'a>>,
}

impl EventPayload for PermissionDecided<'_> {
    const KIND: EventKind = EventKind::PermissionDecided;
}

/// How an `ask` went.
#[derive(Serialize)]
pub(crate) struct AskOutcome<'a> {
    /// `null` when no approver answered.
    pub(crate) approver: Option<&'a str>,
    pub(crate) waited_ms: u64,
    pub(crate) timed_out: bool,
}

#[cfg(test)]
mod tests;
