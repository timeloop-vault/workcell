//! The in-process workflow engine. See docs/adr/0007-own-minimal-workflow-engine.md.
//!
//! The typed workflow model ([`model`]), the strict parser ([`parse_workflow`]), the expressions
//! ([`expr`]) and the static checks live in the `workcell-workflow` crate
//! (docs/adr/0030-workcell-workflow-crate.md) and are re-exported here. This crate holds the
//! append-only SQLite [`EventLog`], the thin [`Engine`] trait with its in-process [`LocalEngine`],
//! the [`StepExecutor`] trait that runs one agent step, and the [`command::CommandRunner`] that
//! runs one command step (`run: shell`) in its own sandbox, in the configured workspace. The
//! engine runs `do` lists of agent and command steps and resumes a run from the log; some
//! constructs parse but are not executable yet (docs/adr/0014-workflow-engine-skeleton.md).

pub mod acp;
pub mod command;
pub mod config;
pub mod engine;
mod events;
pub mod executor;
pub mod http;
mod launch;
pub mod policy;
pub mod registry;
pub mod status;

pub use config::{
    AgentConfig, ENGINE_CONFIG_VERSION, EndpointConfig, EndpointConfigError, EndpointTrust,
    EngineConfig, EngineConfigError, ForgeApiConfig, ForgeApiError, ForgeMethod, ForgeOperation,
    GatewayConfig, GitRouteConfig, HarnessEnvironment, HarnessKind, HarnessUser, HttpRoutes,
    NonUtf8DenyPath, ParamKind, PathSegment, SandboxConfig, check_base_path, check_operations,
    is_bare_or_absolute_command, is_loopback_entry, paths_overlap,
};
pub use engine::{Engine, EngineError, LocalEngine, RunOutcome, SkipReason};
pub use events::log as event_log;
pub use events::log::{Event, EventKind, EventLog, EventLogError, NewEvent};
pub use executor::{
    EventRecorder, EventSink, StepError, StepErrorKind, StepEvents, StepEventsError, StepExecutor,
    StepOutput, StepRequest,
};
pub use git_guard::{GitGuardError, GuardPlan};
pub use launch::command::harness_user_command;
pub use launch::git_guard;
pub use policy::{Decision, PolicyError, SetBy, check_narrowing, effective};
pub use registry::{
    NotFailedReason, RerunError, ResumeFailure, ResumeReport, RunRegistry, StartError,
};
pub use status::{
    EndpointStatus, FailedOutcome, RunFailure, RunPhase, RunStatus, StepPhase, StepStatus,
};
pub use workcell_workflow::{
    AgentSession, Catch, Diagnostic, Document, Duration, DurationError, DurationParts,
    FlowDirective, ForTask, Listen, PermissionAction, PermissionKind, Position, Problem,
    ResultFormat, Retry, SandboxProfile, SemVer, Span, SwitchCase, Task, TaskAddress, TaskKind,
    TryTask, ValidateError, Workflow, WorkflowError, parse_workflow, parse_workflow_located,
};
pub use workcell_workflow::{error, expr, model};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fields_of_a_diagnostic_can_be_named() {
        let diagnostic = parse_workflow_located("do: 1").unwrap_err();
        let _: (Option<Span>, Option<TaskAddress>) = (diagnostic.span, diagnostic.address);
        let _: Option<Position> = diagnostic.span.map(|span| span.start);
        let _: fn(ValidateError) -> Problem = Problem::Static;
    }
}
