//! Why the engine could not drive a run.

use thiserror::Error;
use workcell_workflow::ValidateError;

use crate::event_log::{EventKind, EventLogError};
use crate::executor::StepError;
use crate::http::HttpCheckError;
use crate::launch::error::SessionError;
use crate::model::DurationError;

/// Why the engine could not drive a run. A failed step is a [`RunOutcome::Failed`], not an error.
///
/// [`RunOutcome::Failed`]: super::RunOutcome::Failed
#[derive(Debug, Error)]
pub enum EngineError {
    /// The event log failed.
    #[error(transparent)]
    EventLog(#[from] EventLogError),

    /// The workflow uses a construct this engine slice cannot execute yet.
    #[error("{path}: {construct} is not executable yet")]
    NotExecutableYet {
        /// Path of the offending task.
        path: String,
        /// The construct, such as `wait` or `for`.
        construct: String,
    },

    /// A `then` names a task at or before the task that jumps. Only a later task in the same list
    /// can be a target.
    #[error(
        "{path}: `then: {target}` jumps backward; only a later task in the same list can be a target"
    )]
    BackwardJump {
        /// Path of the task whose `then` (or whose switch case `then`) jumps.
        path: String,
        /// The named target.
        target: String,
    },

    /// A `wait` duration that cannot be turned into a time span the engine can sleep for.
    #[error("{path}: `wait` duration: {source}")]
    BadWaitDuration {
        /// Path of the `wait` task.
        path: String,
        /// Why the duration cannot be used.
        source: DurationError,
    },

    /// A command or HTTP step's `timeout.after` that cannot be turned into a time span.
    #[error("{path}: `timeout.after` duration: {source}")]
    BadRunTimeout {
        /// Path of the `run` or `call: http` task.
        path: String,
        /// Why the duration cannot be used.
        source: DurationError,
    },

    /// A command or HTTP step's `timeout.after` of zero.
    #[error("{path}: `timeout.after` must be greater than zero")]
    ZeroRunTimeout {
        /// Path of the `run` or `call: http` task.
        path: String,
    },

    /// A `catch.retry.delay` that cannot be turned into a time span the engine can sleep for.
    #[error("{path}: `catch.retry.delay`: {source}")]
    BadRetryDelay {
        /// Path of the `try` task.
        path: String,
        /// Why the duration cannot be used.
        source: DurationError,
    },

    /// A switch step recorded a case the workflow does not have.
    #[error(
        "corrupt event log: switch `{path}` recorded the case `{case}`, which the workflow lacks"
    )]
    UnknownSwitchCase {
        /// Path of the switch step.
        path: String,
        /// The recorded case, as text.
        case: String,
    },

    /// A command step, and the engine has no workspace to run it in.
    #[error(
        "{path}: a `run` task needs a `workspace` in the engine config, and none is configured"
    )]
    NoWorkspace {
        /// Path of the `run` task.
        path: String,
    },

    /// A `forge-git` command step, and the engine config has no `git_route`.
    #[error(
        "{path}: a `run` task with profile `forge-git` needs a `git_route` in the engine config, \
         and none is configured"
    )]
    NoGitRoute {
        /// Path of the `run` task.
        path: String,
    },

    /// A `forge-git` command step, and the engine config has no sandbox: the command could reach
    /// every loopback port.
    #[error(
        "{path}: a `run` task with profile `forge-git` needs the srt sandbox, and the engine \
         config has sandbox kind `none`"
    )]
    ForgeGitWithoutSandbox {
        /// Path of the `run` task.
        path: String,
    },

    /// The configured workspace cannot be created or is not a directory.
    #[error("cannot prepare the workspace: {0}")]
    Workspace(#[source] SessionError),

    /// A command step's `environment` sets a variable the engine reserves.
    #[error("{path}: `run.shell.environment` sets `{name}`, which is reserved")]
    ReservedEnvName {
        /// Path of the `run` task.
        path: String,
        /// The variable name.
        name: String,
    },

    /// A `call: http` task the engine config does not allow.
    #[error(transparent)]
    HttpRefused(#[from] HttpCheckError),

    /// The step executor rejected the workflow before the run started.
    #[error("the step executor rejected the workflow: {0}")]
    ExecutorRejected(StepError),

    /// The run exists but was started with a different workflow.
    #[error("run `{run_id}` was started with a different workflow")]
    WorkflowChanged {
        /// The run id.
        run_id: String,
    },

    /// The run exists but was started with a different input.
    #[error("run `{run_id}` was started with a different input")]
    InputChanged {
        /// The run id.
        run_id: String,
    },

    /// A logged event lacks a field the engine wrote.
    #[error("corrupt event log: {kind} event {seq} has no `{field}` in its payload", kind = .kind.as_str())]
    CorruptLog {
        /// Position of the event in the log.
        seq: u64,
        /// The kind of the event.
        kind: EventKind,
        /// The missing payload field.
        field: &'static str,
    },

    /// A blocking event log call did not finish.
    #[error("event log task failed: {0}")]
    Join(#[from] tokio::task::JoinError),

    /// A value could not be encoded as JSON.
    #[error("serialization failed: {0}")]
    Serialize(#[from] serde_json::Error),
}

impl From<ValidateError> for EngineError {
    fn from(error: ValidateError) -> Self {
        match error {
            ValidateError::NotExecutableYet { path, construct } => {
                Self::NotExecutableYet { path, construct }
            }
            ValidateError::BackwardJump { path, target } => Self::BackwardJump { path, target },
            ValidateError::BadWaitDuration { path, source } => {
                Self::BadWaitDuration { path, source }
            }
            ValidateError::BadRetryDelay { path, source } => Self::BadRetryDelay { path, source },
            ValidateError::BadRunTimeout { path, source } => Self::BadRunTimeout { path, source },
            ValidateError::ZeroRunTimeout { path } => Self::ZeroRunTimeout { path },
        }
    }
}
