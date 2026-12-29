//! The event log and what is derived from it: [`log`] owns the log, `replay` folds a run's events
//! into its state. Outside this crate the log is [`crate::event_log`].

mod endpoints;
pub mod log;
mod payload;
mod replay;

pub(crate) use endpoints::used_endpoints;
pub use payload::FailedOutcome;
pub(crate) use payload::{
    AskOutcome, ErrorCaught, ErrorObject, EventPayload, ForStarted, HttpStarted, PermissionDecided,
    PromptSent, RunCompleted, RunFailed, RunRerun, RunStarted, SessionRef, SessionStarted,
    StepCompleted, StepFailed, StepSkipped, StepStarted, SwitchDecision, ToolCallUnasked, read,
};
pub use replay::SkipReason;
pub(crate) use replay::{CatchAction, CaughtFailure, RunState, StepOutcome, fold};
