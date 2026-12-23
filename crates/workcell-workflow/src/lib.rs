//! The workflow format of Workcell, a subset of Serverless Workflow
//! (docs/adr/0008-workflow-format-serverless-workflow-subset.md).
//!
//! This crate holds the typed model ([`model`]), the strict parser ([`parse_workflow`]), the
//! `${ }` expressions ([`expr`]), the static checks ([`validate()`]) and the step paths
//! ([`path`]). It has no runtime dependencies and builds for `wasm32-unknown-unknown`, so the
//! engine and the planned editor share it. See docs/adr/0030-workcell-workflow-crate.md.

pub mod error;
pub mod expr;
pub mod model;
mod parse;
pub mod path;
pub mod validate;

pub use error::WorkflowError;
pub use model::{
    AgentSession, Catch, Document, Duration, DurationError, DurationParts, FlowDirective, ForTask,
    Listen, NonZeroExit, PermissionAction, PermissionKind, ResultFormat, Retry, RunShell, SemVer,
    SwitchCase, Task, TaskKind, TryTask, Workflow,
};
pub use parse::parse_workflow;
pub use validate::{ValidateError, validate};
