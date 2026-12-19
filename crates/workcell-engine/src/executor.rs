//! The step executor: how the engine runs one agent step. See
//! docs/adr/0010-drive-harnesses-over-acp.md.

use std::collections::BTreeMap;
use std::future::Future;

use serde_json::Value;
use thiserror::Error;

use crate::model::AgentSession;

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
}

/// What a successful step produced.
#[derive(Debug, Clone, PartialEq)]
pub struct StepOutput {
    /// The step's output, recorded in the event log.
    pub output: Value,
}

/// A step attempt failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct StepError {
    /// What went wrong.
    pub message: String,
}

/// Runs one agent step. Steps may be run again after a crash or a failure, so an executor must
/// tolerate re-runs of the same step path.
pub trait StepExecutor: Send + Sync {
    /// Execute one attempt of a step.
    fn execute(
        &self,
        request: StepRequest,
    ) -> impl Future<Output = Result<StepOutput, StepError>> + Send;
}
