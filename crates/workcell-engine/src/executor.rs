//! The step executor: how the engine runs one agent step. See
//! docs/adr/0010-drive-harnesses-over-acp.md.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::event_log::{Event, EventKind, EventLogError};
use crate::model::{AgentSession, Workflow};

/// Everything an executor needs to run one agent step attempt.
#[derive(Debug, Clone, PartialEq)]
pub struct StepRequest {
    /// The run this step belongs to.
    pub run_id: String,
    /// The step path, such as `/do/0/build`.
    pub step_path: String,
    /// The task name.
    pub name: String,
    /// 1-based attempt number. Above 1 when an earlier attempt failed or was interrupted.
    pub attempt: u32,
    /// The `call: agent-session` definition.
    pub call: AgentSession,
    /// The input the run was started with.
    pub run_input: Value,
    /// Output of each already completed step, keyed by step path.
    pub prior_outputs: BTreeMap<String, Value>,
    /// Every logged event for this run and step path from before this attempt's `step_started`,
    /// in order. An executor reads a stored session id from them.
    pub prior_events: Vec<Event>,
    /// Where the executor records ACP activity for this attempt.
    pub events: StepEvents,
}

/// What a successful step produced.
#[derive(Debug, Clone, PartialEq)]
pub struct StepOutput {
    /// The step's output, recorded in the event log.
    pub output: Value,
}

/// Why a step attempt failed, in a form a workflow can act on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepErrorKind {
    /// An ordinary failure.
    #[default]
    Failed,
    /// The permission policy ended the step (ADR-0013).
    PermissionDenied,
    /// The step was cancelled.
    Cancelled,
    /// A `for` loop with a `while` condition ran out of items while the condition was still true.
    LoopCapReached,
    /// An expression in the workflow failed to evaluate.
    Expression,
    /// A command or HTTP step ran longer than its time limit.
    TimedOut,
    /// The engine stopped while a write of an HTTP step was in flight, so its outcome is unknown
    /// (ADR-0040, section 6).
    Interrupted,
}

/// A step attempt failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct StepError {
    /// What kind of failure it was.
    pub kind: StepErrorKind,
    /// What went wrong.
    pub message: String,
}

impl StepError {
    /// An ordinary failure.
    pub fn failed(message: impl Into<String>) -> Self {
        Self::with_kind(StepErrorKind::Failed, message)
    }

    /// A step ended by the permission policy.
    pub fn permission_denied(message: impl Into<String>) -> Self {
        Self::with_kind(StepErrorKind::PermissionDenied, message)
    }

    /// A cancelled step.
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::with_kind(StepErrorKind::Cancelled, message)
    }

    /// A `for` loop ended with its `while` still true. The engine writes it; no `try` catches it.
    pub fn loop_cap_reached(message: impl Into<String>) -> Self {
        Self::with_kind(StepErrorKind::LoopCapReached, message)
    }

    /// An expression of the workflow could not be evaluated. The engine writes it.
    pub fn expression(message: impl Into<String>) -> Self {
        Self::with_kind(StepErrorKind::Expression, message)
    }

    /// A command or HTTP step ended at its time limit.
    pub fn timed_out(message: impl Into<String>) -> Self {
        Self::with_kind(StepErrorKind::TimedOut, message)
    }

    /// A write was in flight when the engine stopped. The engine writes it.
    pub fn interrupted(message: impl Into<String>) -> Self {
        Self::with_kind(StepErrorKind::Interrupted, message)
    }

    fn with_kind(kind: StepErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// Why emitting a step event failed.
#[derive(Debug, Error)]
pub enum StepEventsError {
    /// The kind is written by the engine itself, not by an executor.
    #[error("`{}` events are written by the engine; executors may not emit them", .0.as_str())]
    EngineOwnedKind(EventKind),

    /// The event log failed.
    #[error(transparent)]
    EventLog(#[from] EventLogError),

    /// A blocking event log call did not finish.
    #[error("event log task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
}

/// The boxed future an [`EventSink`] returns.
pub type EmitFuture = Pin<Box<dyn Future<Output = Result<(), StepEventsError>> + Send>>;

/// Where a [`StepEvents`] sends events. The engine implements it over the event log.
pub trait EventSink: Send + Sync {
    /// Record one event for the step attempt this sink is scoped to.
    fn emit(&self, kind: EventKind, payload: Value) -> EmitFuture;
}

/// A step-scoped handle for recording ACP activity. Cloning is cheap.
///
/// Only the ACP kinds ([`EventKind::is_acp_activity`]) may be emitted.
#[derive(Clone)]
pub struct StepEvents {
    sink: Arc<dyn EventSink>,
}

impl StepEvents {
    /// Wrap a sink.
    pub fn new(sink: Arc<dyn EventSink>) -> Self {
        Self { sink }
    }

    /// A handle that drops every event. For tests and executors that do not log.
    #[must_use]
    pub fn discard() -> Self {
        Self::new(Arc::new(Discard))
    }

    /// A handle that keeps events in memory, with the recorder to read them back.
    #[must_use]
    pub fn recorder() -> (Self, EventRecorder) {
        let recorder = EventRecorder::default();
        (Self::new(Arc::new(recorder.clone())), recorder)
    }

    /// Record one event. Safe to call from async code.
    ///
    /// # Errors
    ///
    /// Returns [`StepEventsError::EngineOwnedKind`] when `kind` is not an ACP activity kind, or
    /// the sink fails to record the event.
    pub async fn emit(&self, kind: EventKind, payload: Value) -> Result<(), StepEventsError> {
        if !kind.is_acp_activity() {
            return Err(StepEventsError::EngineOwnedKind(kind));
        }
        self.sink.emit(kind, payload).await
    }
}

impl fmt::Debug for StepEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StepEvents").finish_non_exhaustive()
    }
}

/// Two handles are equal when they share one sink.
impl PartialEq for StepEvents {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.sink, &other.sink)
    }
}

struct Discard;

impl EventSink for Discard {
    fn emit(&self, _kind: EventKind, _payload: Value) -> EmitFuture {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// Reads back what a recorder-backed [`StepEvents`] received.
#[derive(Debug, Clone, Default)]
pub struct EventRecorder {
    events: Arc<Mutex<Vec<(EventKind, Value)>>>,
}

impl EventRecorder {
    /// The events received so far, in order.
    #[must_use]
    pub fn events(&self) -> Vec<(EventKind, Value)> {
        self.lock().clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(EventKind, Value)>> {
        // A poisoned lock only means another test thread panicked; the data is still valid.
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl EventSink for EventRecorder {
    fn emit(&self, kind: EventKind, payload: Value) -> EmitFuture {
        self.lock().push((kind, payload));
        Box::pin(std::future::ready(Ok(())))
    }
}

/// Runs one agent step. Steps may be run again after a crash or a failure, so an executor must
/// tolerate re-runs of the same step path.
pub trait StepExecutor: Send + Sync {
    /// Check a workflow before the run starts, for example that every agent it names exists.
    /// The engine calls this after its own validation and before anything is logged.
    ///
    /// # Errors
    ///
    /// Returns a [`StepError`] when the executor cannot run the workflow.
    fn validate(&self, workflow: &Workflow) -> Result<(), StepError> {
        let _ = workflow;
        Ok(())
    }

    /// Execute one attempt of a step.
    fn execute(
        &self,
        request: StepRequest,
    ) -> impl Future<Output = Result<StepOutput, StepError>> + Send;

    /// Clean up what the executor kept for run `run_id`. The engine calls this once a run has
    /// completed, and again whenever it finds the run already completed, so it must be safe to
    /// call more than once. It is not called when a run fails: a failed run may be run again.
    /// The engine drops an error, because a clean-up failure must not fail a completed run.
    /// The default does nothing.
    fn run_finished(&self, run_id: &str) -> impl Future<Output = Result<(), StepError>> + Send {
        let _ = run_id;
        async { Ok(()) }
    }
}
