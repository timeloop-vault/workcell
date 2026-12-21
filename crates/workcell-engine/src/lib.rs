//! The in-process workflow engine. See docs/adr/0007-own-minimal-workflow-engine.md.
//!
//! This crate holds the typed workflow model ([`model`]) and a strict parser and validator
//! ([`parse_workflow`]) for the Workcell subset of Serverless Workflow
//! (docs/adr/0008-workflow-format-serverless-workflow-subset.md). It also holds the append-only
//! SQLite [`EventLog`], the thin [`Engine`] trait with its in-process [`LocalEngine`], and the
//! [`StepExecutor`] trait that runs one agent step. The engine runs `do` lists of agent steps
//! and resumes a run from the log; the other constructs parse but are not executable yet
//! (docs/adr/0014-workflow-engine-skeleton.md).

pub mod acp;
pub mod config;
pub mod engine;
pub mod error;
pub mod event_log;
pub mod executor;
pub mod expr;
pub mod model;
mod parse;
pub mod policy;
pub mod registry;
pub mod status;

pub use config::{
    AgentConfig, ENGINE_CONFIG_VERSION, EngineConfig, EngineConfigError, GatewayConfig,
    HarnessEnvironment, HarnessKind, HarnessUser, SandboxConfig,
};
pub use engine::{Engine, EngineError, LocalEngine, RunOutcome, SkipReason};
pub use error::WorkflowError;
pub use event_log::{Event, EventKind, EventLog, EventLogError, NewEvent};
pub use executor::{
    EventRecorder, EventSink, StepError, StepErrorKind, StepEvents, StepEventsError, StepExecutor,
    StepOutput, StepRequest,
};
pub use model::{
    AgentSession, Catch, Document, Duration, DurationError, DurationParts, FlowDirective, ForTask,
    Listen, PermissionAction, PermissionKind, ResultFormat, Retry, SemVer, SwitchCase, Task,
    TaskKind, TryTask, Workflow,
};
pub use parse::parse_workflow;
pub use policy::{Decision, PolicyError, SetBy, check_narrowing, effective};
pub use registry::{ResumeFailure, ResumeReport, RunRegistry, StartError};
pub use status::{RunFailure, RunPhase, RunStatus, StepPhase, StepStatus};
