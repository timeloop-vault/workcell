//! The payloads of the events the engine writes (the ACP executor's are in `acp`): one type per
//! event kind, used by the writer and by the reader. The stored JSON is part of the log format, so
//! a field's name and value may not change.
//!
//! A field that is read back is an `Option` read leniently: a missing or malformed one is `None`,
//! unknown keys are ignored, and the reader decides what it cannot do without. The exception is
//! `turn_ended`: a stored turn record that does not read in full is an error.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::endpoints::lenient_classes;
use super::log::EventKind;
use super::replay::{CatchAction, SkipReason};
use crate::config::EndpointTrust;
use crate::executor::StepErrorKind;
use crate::model::{AgentSession, ForTask, HttpCall, RunShell, SwitchCase};

mod acp;

pub(crate) use acp::{
    AskOutcome, PermissionDecided, PromptSent, SessionRef, SessionStarted, ToolCallUnasked,
};

/// The payload of one event kind.
pub(crate) trait EventPayload: Serialize {
    /// The kind of the events that carry this payload.
    const KIND: EventKind;

    /// The stored form. The stored keys are in the order the fields are declared in (this build
    /// keeps the order of a [`Value`] map), so do not reorder fields.
    fn encode(&self) -> Result<Value, serde_json::Error> {
        serde_json::to_value(self)
    }
}

/// Read a stored payload. One that is not a JSON object reads as having no fields; without that
/// check an array would be read as the fields in order.
pub(crate) fn read<T: DeserializeOwned + Default>(payload: &Value) -> T {
    if !payload.is_object() {
        return T::default();
    }
    // Every field is lenient, so an object always reads.
    T::deserialize(payload).unwrap_or_default()
}

/// A field of the wrong type is `None`. For a [`Value`] field, `null` is `Some(Value::Null)`.
fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(T::deserialize(value).ok())
}

/// [`lenient`] for an enum stored as text: serde would also accept `{"name": null}` for it.
fn lenient_text<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(value
        .is_string()
        .then(|| T::deserialize(value).ok())
        .flatten())
}

/// `run_started`.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct RunStarted {
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) workflow: Option<Value>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) input: Option<Value>,
    /// The trust class of each named endpoint the workflow uses, as configured when the run
    /// started. Left out when there is none.
    #[serde(
        default,
        deserialize_with = "lenient_classes",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub(crate) endpoints: BTreeMap<String, EndpointTrust>,
}

impl EventPayload for RunStarted {
    const KIND: EventKind = EventKind::RunStarted;
}

/// `run_rerun`.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct RunRerun {
    /// Which rerun of the run this is, 1 for the first.
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) number: Option<u32>,
    /// The trust class of each named endpoint the workflow uses, as configured at the rerun.
    /// Left out when there is none.
    #[serde(
        default,
        deserialize_with = "lenient_classes",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub(crate) endpoints: BTreeMap<String, EndpointTrust>,
}

impl EventPayload for RunRerun {
    const KIND: EventKind = EventKind::RunRerun;
}

/// `run_completed`.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct RunCompleted {
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) output: Option<Value>,
}

impl EventPayload for RunCompleted {
    const KIND: EventKind = EventKind::RunCompleted;
}

/// `run_failed`.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct RunFailed {
    /// The step that caused the failure. Left out when the failure is the workflow's own.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) step_path: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) message: Option<String>,
}

impl EventPayload for RunFailed {
    const KIND: EventKind = EventKind::RunFailed;
}

/// `step_started`: what the step was about to do. Only an HTTP call's `endpoint` and `trust` are
/// read back.
#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum StepStarted<'a> {
    AgentSession(&'a AgentSession),
    Command(&'a RunShell),
    Http(HttpStarted<'a>),
    /// A broken `if`.
    Condition {
        #[serde(rename = "if")]
        condition: &'a str,
    },
    /// A broken expression of a container, named by the field it is in.
    Container {
        #[serde(rename = "do")]
        what: &'a str,
    },
    Loop {
        #[serde(rename = "for")]
        for_: ForStarted<'a>,
    },
    Wait {
        wait: Value,
    },
    Set {
        set: &'a Value,
    },
    Switch {
        switch: &'a [SwitchCase],
    },
}

impl EventPayload for StepStarted<'_> {
    const KIND: EventKind = EventKind::StepStarted;
}

/// An HTTP call, and the trust class of its endpoint when the call is made.
#[derive(Serialize)]
pub(crate) struct HttpStarted<'a> {
    #[serde(flatten)]
    pub(crate) call: &'a HttpCall,
    /// Left out for `forge`, which has no class.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) trust: Option<EndpointTrust>,
}

/// A `for` mapping and its `while`, as written.
#[derive(Serialize)]
pub(crate) struct ForStarted<'a> {
    each: &'a str,
    #[serde(rename = "in")]
    in_: &'a str,
    at: &'a str,
    #[serde(rename = "while", skip_serializing_if = "Option::is_none")]
    while_: Option<&'a str>,
}

impl<'a> From<&'a ForTask> for ForStarted<'a> {
    fn from(spec: &'a ForTask) -> Self {
        Self {
            each: &spec.each,
            in_: &spec.in_,
            at: spec.at_name(),
            while_: spec.while_.as_deref(),
        }
    }
}

/// `step_completed`.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct StepCompleted {
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) output: Option<Value>,
}

impl EventPayload for StepCompleted {
    const KIND: EventKind = EventKind::StepCompleted;
}

/// `step_failed`.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct StepFailed {
    #[serde(default, deserialize_with = "lenient_text")]
    pub(crate) kind: Option<StepErrorKind>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) message: Option<String>,
    /// The status an HTTP step was answered with. Left out when there is none.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) status: Option<u16>,
    /// Set when a write may or may not have been carried out. Left out otherwise.
    #[serde(
        default,
        deserialize_with = "lenient_text",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) outcome: Option<FailedOutcome>,
}

/// What is known about the effect of a failed step, when that needs recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailedOutcome {
    /// A write may or may not have been carried out.
    Unknown,
}

impl StepFailed {
    /// The `outcome` of a failure whose effect is `unknown`, or is not.
    pub(crate) fn outcome_of(unknown: bool) -> Option<FailedOutcome> {
        unknown.then_some(FailedOutcome::Unknown)
    }
}

impl EventPayload for StepFailed {
    const KIND: EventKind = EventKind::StepFailed;
}

/// `step_skipped`.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct StepSkipped {
    #[serde(default, deserialize_with = "lenient_text")]
    pub(crate) reason: Option<SkipReason>,
}

impl EventPayload for StepSkipped {
    const KIND: EventKind = EventKind::StepSkipped;
}

/// `error_caught`.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct ErrorCaught {
    /// The path of the step that failed. The event's own path is the `try`.
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) step_path: Option<String>,
    /// The `$error` object, kept as stored. See [`ErrorObject`].
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) error: Option<Value>,
    #[serde(default, deserialize_with = "lenient_text")]
    pub(crate) action: Option<CatchAction>,
}

impl EventPayload for ErrorCaught {
    const KIND: EventKind = EventKind::ErrorCaught;
}

/// The `$error` object of a caught failure.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct ErrorObject {
    #[serde(rename = "type", default, deserialize_with = "lenient")]
    pub(crate) type_: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) title: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) detail: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) instance: Option<String>,
    /// The status of an HTTP step's answer. Left out when there is none.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) status: Option<u16>,
}

/// The recorded result of a `switch` step.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct SwitchDecision {
    /// The name of the matched case, `null` when none matched. Any JSON reads, so that the reader
    /// can refuse what is not a name.
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) case: Option<Value>,
    /// The flow directive taken.
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) then: Option<String>,
}

#[cfg(test)]
mod tests;
