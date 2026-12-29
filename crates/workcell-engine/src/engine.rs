//! The engine: runs a workflow to an outcome and records it in the event log. See
//! docs/adr/0007-own-minimal-workflow-engine.md.

mod containers;
mod error;
mod failure;
mod http_step;
mod preflight;
mod scope;
mod steps;
mod walk;

pub use error::EngineError;
use preflight::check_command_steps;
use scope::{Scope, resolve_field};
pub use steps::MAX_STEP_RESULT_BYTES;
use walk::RunCtx;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use workcell_workflow::path::ROOT_LIST;
use workcell_workflow::validate;

use crate::command::CommandRunner;
use crate::config::{EndpointTrust, HttpRoutes};
use crate::event_log::{Event, EventLog, NewEvent};
pub use crate::events::SkipReason;
use crate::events::{EventPayload, RunCompleted, RunStarted, fold, used_endpoints};
use crate::executor::StepExecutor;
use crate::expr::Site;
use crate::http::check_http_calls;
use crate::launch::workspace::provision_workspace;
use crate::model::Workflow;

/// How a run ended. A `Waiting` variant for human approval comes in a later slice.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum RunOutcome {
    /// Every step finished, or a task ended the run early with `then: exit` or `then: end`.
    Completed {
        /// The workflow's `output.as` (default identity) applied to the last task's transformed
        /// output. A workflow always has at least one task.
        output: Value,
    },
    /// A step failed. Running again with the same run id retries it, except an HTTP write whose
    /// outcome is unknown, which fails again without being sent (ADR-0040, section 6).
    Failed {
        /// The path of the failed step.
        step_path: String,
        /// The executor's failure message.
        message: String,
    },
}

/// The thin engine interface of ADR-0007.
pub trait Engine: Send + Sync {
    /// The checks `run` makes before it writes anything: constructs the engine cannot execute and
    /// workflows the step executor rejects. Writes nothing. [`Engine::run`] calls it first, so a
    /// caller can use it to refuse a workflow before it admits a run.
    ///
    /// # Errors
    ///
    /// Returns an [`EngineError`] when the workflow uses a construct the engine cannot execute or
    /// the step executor rejects it.
    fn preflight(&self, workflow: &Workflow) -> Result<(), EngineError>;

    /// The trust class, as configured now, of each named endpoint the workflow uses. An endpoint
    /// without a class, such as `forge`, is left out. Writes nothing.
    ///
    /// # Errors
    ///
    /// Returns an [`EngineError`] when the workflow cannot be encoded.
    fn endpoint_trust(
        &self,
        workflow: &Workflow,
    ) -> Result<BTreeMap<String, EndpointTrust>, EngineError>;

    /// Drive the run until it reaches an outcome. Calling again with the same `run_id` resumes
    /// the run: completed steps are not run again.
    fn run(
        &self,
        run_id: &str,
        workflow: &Workflow,
        input: Value,
    ) -> impl Future<Output = Result<RunOutcome, EngineError>> + Send;
}

/// An in-process engine that runs agent steps through a [`StepExecutor`], command steps through
/// a [`CommandRunner`] and HTTP steps with [`crate::http::send`].
///
/// It walks the task tree at run time, one task at a time, and executes agent steps, command steps,
/// HTTP steps, `set` and `switch` and `wait` tasks and nested `do` lists (with their data flow),
/// with `if` and `then`. See docs/adr/0027-conditional-control-flow.md. Every other construct is
/// rejected with [`EngineError::NotExecutableYet`] before anything is written.
///
/// There is no guard against two concurrent `run` calls for the same run id here. The caller must
/// not make them; [`crate::RunRegistry`] is the guard for the control plane.
#[derive(Debug)]
pub struct LocalEngine<X> {
    log: EventLog,
    executor: X,
    commands: Option<Commands>,
    http: Option<Http>,
}

/// What command steps need: the runner, and the directory their commands run in.
#[derive(Debug)]
struct Commands {
    runner: CommandRunner,
    workspace: PathBuf,
}

/// What HTTP steps need: the routes by endpoint name, and the time limit of a step that names
/// none.
#[derive(Debug)]
struct Http {
    routes: HttpRoutes,
    default_timeout: Duration,
}

impl<X: StepExecutor> LocalEngine<X> {
    /// Create an engine that records to `log` and runs agent steps with `executor`. It refuses
    /// command steps until [`Self::with_commands`] gives it a workspace, and HTTP steps until
    /// [`Self::with_http`] gives it routes.
    pub fn new(log: EventLog, executor: X) -> Self {
        Self {
            log,
            executor,
            commands: None,
            http: None,
        }
    }

    /// Run command steps with `runner` in `workspace`, an absolute path. A run creates the
    /// directory before its first step when it is missing.
    #[must_use]
    pub fn with_commands(mut self, runner: CommandRunner, workspace: PathBuf) -> Self {
        self.commands = Some(Commands { runner, workspace });
        self
    }

    /// Run HTTP steps against `routes`, by endpoint name. A step without `timeout.after` has
    /// `default_timeout`.
    #[must_use]
    pub fn with_http(mut self, routes: HttpRoutes, default_timeout: Duration) -> Self {
        self.http = Some(Http {
            routes,
            default_timeout,
        });
        self
    }

    async fn load(&self, run_id: &str) -> Result<Vec<Event>, EngineError> {
        let log = self.log.clone();
        let run_id = run_id.to_owned();
        Ok(tokio::task::spawn_blocking(move || log.events(&run_id)).await??)
    }

    async fn append(&self, event: NewEvent) -> Result<(), EngineError> {
        let log = self.log.clone();
        tokio::task::spawn_blocking(move || log.append(&event)).await??;
        Ok(())
    }

    /// The configured class of each named endpoint of a workflow in its stored form.
    fn configured_trust(&self, workflow: &Value) -> BTreeMap<String, EndpointTrust> {
        used_endpoints(workflow)
            .into_iter()
            .filter_map(|name| {
                let trust = self.http.as_ref()?.routes.trust(name)?;
                Some((name.to_owned(), trust))
            })
            .collect()
    }

    /// Create the workspace, when there is one, unless it exists.
    fn provision(&self) -> Result<(), EngineError> {
        let Some(commands) = &self.commands else {
            return Ok(());
        };
        let user = commands.runner.environment().harness_user;
        provision_workspace(&commands.workspace, user).map_err(EngineError::Workspace)
    }

    /// Tell the executor the run has completed.
    async fn clean_up(&self, run_id: &str) {
        // Best effort: the run is already complete in the log, so a clean-up failure must not
        // fail it, and the engine has no logging. The next call for this run tries again.
        let _ = self.executor.run_finished(run_id).await;
    }
}

impl<X: StepExecutor> Engine for LocalEngine<X> {
    fn preflight(&self, workflow: &Workflow) -> Result<(), EngineError> {
        validate(workflow)?;
        let commands = self.commands.as_ref().map(|commands| &commands.runner);
        check_command_steps(&workflow.tasks, ROOT_LIST, commands)?;
        let no_routes = HttpRoutes::default();
        let routes = self.http.as_ref().map_or(&no_routes, |http| &http.routes);
        check_http_calls(&workflow.tasks, ROOT_LIST, routes)?;
        self.executor
            .validate(workflow)
            .map_err(EngineError::ExecutorRejected)
    }

    fn endpoint_trust(
        &self,
        workflow: &Workflow,
    ) -> Result<BTreeMap<String, EndpointTrust>, EngineError> {
        Ok(self.configured_trust(&serde_json::to_value(workflow)?))
    }

    async fn run(
        &self,
        run_id: &str,
        workflow: &Workflow,
        input: Value,
    ) -> Result<RunOutcome, EngineError> {
        self.preflight(workflow)?;

        let workflow_json = serde_json::to_value(workflow)?;
        let logged = self.load(run_id).await?;
        let mut state = fold(&logged)?;
        match &state.started {
            None => {
                let endpoints = self.configured_trust(&workflow_json);
                let payload = RunStarted {
                    workflow: Some(workflow_json),
                    input: Some(input.clone()),
                    endpoints,
                };
                self.append(run_event(run_id, &payload)?).await?;
            }
            Some((stored_workflow, stored_input)) => {
                if *stored_workflow != workflow_json {
                    return Err(EngineError::WorkflowChanged {
                        run_id: run_id.to_owned(),
                    });
                }
                if *stored_input != input {
                    return Err(EngineError::InputChanged {
                        run_id: run_id.to_owned(),
                    });
                }
            }
        }
        if let Some(output) = state.finished.take() {
            // A crash between the log write and the clean-up is repaired here.
            self.clean_up(run_id).await;
            return Ok(RunOutcome::Completed { output });
        }
        self.provision()?;

        let mut scope = Scope {
            workflow: json!({ "id": run_id, "input": input }),
            task: Value::Null,
            context: Value::Null,
            input: Value::Null,
            output: Value::Null,
            loop_vars: Vec::new(),
        };
        // The raw input of the next task: the transformed output of the one before.
        let mut flowing = input.clone();
        if let Some(spec) = &workflow.input_from {
            match resolve_field("input.from", spec, &input, Site::WorkflowInput, &scope) {
                Ok(value) => flowing = value,
                Err(message) => return self.fail_run(run_id, None, message).await,
            }
        }
        scope.context = flowing.clone();

        let mut cx = RunCtx {
            run_id,
            input: &input,
            logged: &logged,
            state,
            scope,
            flowing,
        };
        if let Some(failed) = self.walk(&mut cx, &workflow.tasks).await? {
            return Ok(failed);
        }
        let RunCtx { scope, flowing, .. } = cx;

        let last_output = match &workflow.output_as {
            None => flowing,
            Some(spec) => {
                match resolve_field("output.as", spec, &flowing, Site::WorkflowOutput, &scope) {
                    Ok(value) => value,
                    Err(message) => {
                        let message = format!("workflow {message}");
                        return self.fail_run(run_id, None, message).await;
                    }
                }
            }
        };
        let payload = RunCompleted {
            output: Some(last_output.clone()),
        };
        self.append(run_event(run_id, &payload)?).await?;
        self.clean_up(run_id).await;
        Ok(RunOutcome::Completed {
            output: last_output,
        })
    }
}

fn run_event<P: EventPayload>(run_id: &str, payload: &P) -> Result<NewEvent, serde_json::Error> {
    Ok(NewEvent {
        run_id: run_id.to_owned(),
        step_path: None,
        attempt: None,
        kind: P::KIND,
        payload: payload.encode()?,
    })
}

fn step_event<P: EventPayload>(
    run_id: &str,
    path: &str,
    attempt: u32,
    payload: &P,
) -> Result<NewEvent, serde_json::Error> {
    Ok(NewEvent {
        run_id: run_id.to_owned(),
        step_path: Some(path.to_owned()),
        attempt: Some(attempt),
        kind: P::KIND,
        payload: payload.encode()?,
    })
}

#[cfg(test)]
mod tests;
