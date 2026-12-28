//! The workflow format of Workcell, a subset of Serverless Workflow
//! (docs/adr/0008-workflow-format-serverless-workflow-subset.md).
//!
//! This crate holds the typed model ([`model`]), the strict parser ([`parse_workflow`]), the
//! `${ }` expressions ([`expr`]), the static checks ([`validate()`]) and the step paths
//! ([`path`]). [`check_workflow`] reports a problem with its place in the text and a
//! [`TaskAddress`]. [`edit`] changes the YAML text and keeps the rest of it byte for byte. It has
//! no runtime dependencies and builds for `wasm32-unknown-unknown`, so the engine and the planned
//! editor share it. See docs/adr/0030-workcell-workflow-crate.md.

mod address;
mod diagnostic;
pub mod edit;
pub mod error;
pub mod expr;
pub mod model;
mod parse;
pub mod path;
mod source;
pub mod validate;

pub use address::{AddressStep, TaskAddress, TaskAddressError, TaskList};
pub use diagnostic::{Diagnostic, Problem, check_workflow, parse_workflow_located};
pub use error::WorkflowError;
pub use model::{
    AgentSession, Catch, Document, Duration, DurationError, DurationParts, FlowDirective, ForTask,
    HttpCall, HttpMethod, HttpOutput, Listen, NonSuccess, NonZeroExit, OnResume, PermissionAction,
    PermissionKind, ResultFormat, Retry, RunShell, SandboxProfile, SemVer, SwitchCase, Task,
    TaskKind, TryTask, Workflow,
};
pub use parse::parse_workflow;
pub use source::{NodePath, Position, Segment, Span};
pub use validate::{ValidateError, validate};
