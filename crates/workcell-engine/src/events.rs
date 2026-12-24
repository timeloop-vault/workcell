//! The event log and what is derived from it: [`log`] owns the log, `replay` folds a run's events
//! into its state. Outside this crate the log is [`crate::event_log`].

pub mod log;
mod replay;

pub use replay::SkipReason;
pub(crate) use replay::{CatchAction, CaughtFailure, RunState, StepOutcome, fold};
