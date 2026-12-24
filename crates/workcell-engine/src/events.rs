//! What is derived from the event log. This module owns replay; the log itself is in
//! [`crate::event_log`].

mod replay;

pub use replay::SkipReason;
pub(crate) use replay::{CatchAction, CaughtFailure, RunState, StepOutcome, fold};
