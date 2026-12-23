//! The engine: runs a workflow to an outcome and records it in the event log. See
//! docs/adr/0007-own-minimal-workflow-engine.md.

use std::collections::BTreeMap;
use std::future::Future;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Value, json};
use thiserror::Error;
use workcell_workflow::path::{
    ROOT_LIST, catch_list_path, for_pass_path, nested_list_path, task_path, try_attempt_path,
};
use workcell_workflow::{ValidateError, validate};

use crate::acp::SessionError;
use crate::acp::session::provision_workspace;
use crate::command::{CommandRequest, CommandRunner, is_reserved_env_name};
use crate::config::SandboxConfig;
use crate::event_log::{Event, EventKind, EventLog, EventLogError, NewEvent};
use crate::executor::{
    EmitFuture, EventSink, StepError, StepErrorKind, StepEvents, StepEventsError, StepExecutor,
    StepRequest,
};
use crate::expr::{self, Site};
use crate::model::{
    AgentSession, Duration, DurationError, FlowDirective, ForTask, RunShell, SandboxProfile,
    SwitchCase, Task, TaskKind, TryTask, Workflow,
};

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
    /// A step failed. Running again with the same run id retries it.
    Failed {
        /// The path of the failed step.
        step_path: String,
        /// The executor's failure message.
        message: String,
    },
}

/// Why the engine could not drive a run. A failed step is a [`RunOutcome::Failed`], not an error.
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

    /// A command step's `timeout.after` that cannot be turned into a time span.
    #[error("{path}: `timeout.after` duration: {source}")]
    BadRunTimeout {
        /// Path of the `run` task.
        path: String,
        /// Why the duration cannot be used.
        source: DurationError,
    },

    /// A command step's `timeout.after` of zero.
    #[error("{path}: `timeout.after` must be greater than zero")]
    ZeroRunTimeout {
        /// Path of the `run` task.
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

/// Check every `run` task in the tree before anything is written: there is a workspace to run it
/// in, its `environment` sets no reserved name, and a `forge-git` profile has a git route and a
/// sandbox. `validate` already refused `fork`. `commands` is `None` without a workspace.
fn check_command_steps(
    tasks: &[Task],
    list_path: &str,
    commands: Option<&CommandRunner>,
) -> Result<(), EngineError> {
    let check = |tasks, list_path: &str| check_command_steps(tasks, list_path, commands);
    for (index, task) in tasks.iter().enumerate() {
        let path = task_path(list_path, index, task);
        match &task.kind {
            TaskKind::Run(run) => {
                let Some(runner) = commands else {
                    return Err(EngineError::NoWorkspace { path });
                };
                match run.profile {
                    SandboxProfile::Workspace => {}
                    SandboxProfile::ForgeGit => {
                        if matches!(runner.environment().sandbox, SandboxConfig::None {}) {
                            return Err(EngineError::ForgeGitWithoutSandbox { path });
                        }
                        if !runner.has_git_route() {
                            return Err(EngineError::NoGitRoute { path });
                        }
                    }
                }
                if let Some(name) = run.environment.keys().find(|n| is_reserved_env_name(n)) {
                    return Err(EngineError::ReservedEnvName {
                        path,
                        name: name.clone(),
                    });
                }
            }
            TaskKind::Do(inner) => check(inner, &nested_list_path(&path))?,
            TaskKind::For(spec) => check(&spec.tasks, &for_pass_path(&path, 0))?,
            TaskKind::Try(spec) => {
                check(&spec.tasks, &try_attempt_path(&path, 0))?;
                if let Some(tasks) = &spec.catch.tasks {
                    check(tasks, &catch_list_path(&path))?;
                }
            }
            _ => {}
        }
    }
    Ok(())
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

    /// Drive the run until it reaches an outcome. Calling again with the same `run_id` resumes
    /// the run: completed steps are not run again.
    fn run(
        &self,
        run_id: &str,
        workflow: &Workflow,
        input: Value,
    ) -> impl Future<Output = Result<RunOutcome, EngineError>> + Send;
}

/// An in-process engine that runs agent steps through a [`StepExecutor`] and command steps through
/// a [`CommandRunner`].
///
/// It walks the task tree at run time, one task at a time, and executes agent steps, command steps,
/// `set` and `switch` and `wait` tasks and nested `do` lists (with their data flow), with `if` and
/// `then`. See
/// docs/adr/0027-conditional-control-flow.md. Every other construct is rejected with
/// [`EngineError::NotExecutableYet`] before anything is written.
///
/// There is no guard against two concurrent `run` calls for the same run id here. The caller must
/// not make them; [`crate::RunRegistry`] is the guard for the control plane.
#[derive(Debug)]
pub struct LocalEngine<X> {
    log: EventLog,
    executor: X,
    commands: Option<Commands>,
}

/// What command steps need: the runner, and the directory their commands run in.
#[derive(Debug)]
struct Commands {
    runner: CommandRunner,
    workspace: PathBuf,
}

impl<X: StepExecutor> LocalEngine<X> {
    /// Create an engine that records to `log` and runs agent steps with `executor`. It refuses
    /// command steps until [`Self::with_commands`] gives it a workspace.
    pub fn new(log: EventLog, executor: X) -> Self {
        Self {
            log,
            executor,
            commands: None,
        }
    }

    /// Run command steps with `runner` in `workspace`, an absolute path. A run creates the
    /// directory before its first step when it is missing.
    #[must_use]
    pub fn with_commands(mut self, runner: CommandRunner, workspace: PathBuf) -> Self {
        self.commands = Some(Commands { runner, workspace });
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
        self.executor
            .validate(workflow)
            .map_err(EngineError::ExecutorRejected)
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
                let payload = json!({ "workflow": workflow_json, "input": input });
                self.append(run_event(run_id, EventKind::RunStarted, payload))
                    .await?;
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
        let payload = json!({ "output": last_output });
        self.append(run_event(run_id, EventKind::RunCompleted, payload))
            .await?;
        self.clean_up(run_id).await;
        Ok(RunOutcome::Completed {
            output: last_output,
        })
    }
}

/// What the walk carries from one task to the next.
struct RunCtx<'r> {
    run_id: &'r str,
    /// The run input (`$workflow.input`).
    input: &'r Value,
    /// The events of earlier calls for this run.
    logged: &'r [Event],
    /// What the log said when the call began, kept up to date as the walk writes.
    state: RunState,
    scope: Scope,
    /// The raw input of the next task: the transformed output of the one before.
    flowing: Value,
}

/// One task list the walk is inside.
struct Frame<'a> {
    tasks: &'a [Task],
    /// The identity prefix of the list's tasks, see [`task_path`].
    path: String,
    /// The index of the next task to visit.
    next: usize,
    /// The container task that owns the list. Its `output.as`, `export.as` and `then` apply when
    /// the list is finished, see [`LocalEngine::finish_container`].
    owner: Option<Container<'a>>,
    /// Set when the list is one pass of a `for` loop: what to do when the pass is over.
    pass_of: Option<LoopState<'a>>,
    /// Set when the list is an attempt of a `try` body, or its `catch.do` list.
    try_of: Option<TryState<'a>>,
}

/// A `try` task while one of its lists runs: the guarded body (attempt `attempt`) or `catch.do`.
/// A failure that reaches [`LocalEngine::settle`] unwinds the stack to the nearest body frame.
struct TryState<'a> {
    /// The `try` task, its path and its transformed input (the input of every attempt and of
    /// `catch.do`).
    container: Container<'a>,
    spec: &'a TryTask,
    /// The number of the running attempt, 0 for the first try.
    attempt: u32,
    /// True while the list on the frame is `catch.do`; a failure there is not caught by this try.
    in_catch: bool,
    /// The loop variables in scope when the try began, restored when an attempt is abandoned.
    saved: Vec<(String, Value)>,
}

/// A failed step on its way out of the walk: caught by a `try`, or ending the run.
struct Failure {
    /// The path of the failed step.
    path: String,
    kind: StepErrorKind,
    message: String,
}

/// A failure a `try` caught, as `error_caught` records it.
#[derive(Clone)]
pub(crate) struct CaughtFailure {
    /// What the `try` did: run the body again, or run `catch.do`.
    pub(crate) action: CatchAction,
    /// The `$error` object.
    pub(crate) error: Value,
    /// The path of the `try` that caught it.
    pub(crate) try_path: String,
}

/// What a `try` did with a caught failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CatchAction {
    Retry,
    Catch,
}

impl CatchAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::Catch => "catch",
        }
    }
}

/// A `for` loop between its passes. The walk keeps it on the frame of the running pass; when the
/// pass is over, [`LocalEngine::advance_loop`] starts the next one or ends the loop.
struct LoopState<'a> {
    /// The `for` task, its path and its transformed input.
    container: Container<'a>,
    spec: &'a ForTask,
    /// The items of `for.in`, read once at loop entry.
    items: Vec<Value>,
    /// The index of the next item, that is the number of the next pass.
    next: usize,
    /// The loop variables in scope before the loop began, restored when it ends.
    saved: Vec<(String, Value)>,
}

/// A container task (`do`, or `for`) whose list the walk is inside.
struct Container<'a> {
    task: &'a Task,
    /// The container's own step path.
    path: String,
    /// The container's transformed input (`input.from` applied): what its first inner task
    /// receives, and `$input` when its `output.as` and `export.as` run.
    input: Value,
}

/// What a visited task asks the walk to do next.
enum Next<'a> {
    /// The task is done (or passed over): apply this flow directive.
    Directive(FlowDirective),
    /// Enter the task list of a container. `input` is the container's transformed input, which is
    /// already the raw input of the first inner task.
    Descend { tasks: &'a [Task], input: Value },
    /// Enter a `for` loop: start its first pass, or end it at once.
    Loop(LoopState<'a>),
    /// Enter a `try` task: run its body as attempt 0.
    Try(TryState<'a>),
    /// A step failed. The nearest enclosing `try` may catch it; without one the run fails.
    Failed(Failure),
    /// A failure that nothing may catch: loop cap reached. The run fails.
    Fatal(Failure),
}

impl<X: StepExecutor> LocalEngine<X> {
    /// Walk the task tree depth first, one task at a time. Returns the outcome when the run failed,
    /// and `None` when the walk finished (a list ran out, or `then: exit` or `then: end`).
    async fn walk(
        &self,
        cx: &mut RunCtx<'_>,
        tasks: &[Task],
    ) -> Result<Option<RunOutcome>, EngineError> {
        let mut stack = vec![Frame {
            tasks,
            path: ROOT_LIST.to_owned(),
            next: 0,
            owner: None,
            pass_of: None,
            try_of: None,
        }];
        while let Some(top) = stack.last_mut() {
            let index = top.next;
            let list = top.tasks;
            let Some(task) = list.get(index) else {
                // The list is finished: the owning container's data flow and `then` apply now.
                let Some(done) = stack.pop() else { break };
                if let Some(state) = done.pass_of {
                    // A pass is over: the next pass starts, or the loop ends.
                    let next = self.advance_loop(cx, &mut stack, state).await?;
                    if let Some(outcome) = self.settle(cx, &mut stack, next).await? {
                        return Ok(Some(outcome));
                    }
                } else if let Some(owner) = done.owner.or_else(|| {
                    // A guarded list or `catch.do` ran out: the try is done, and the variables
                    // `catch.do` saw (`$error`) are gone.
                    done.try_of.map(|state| {
                        cx.scope.loop_vars.clone_from(&state.saved);
                        state.container
                    })
                }) {
                    let directive = match self.finish_container(cx, &owner).await? {
                        Ok(directive) => directive,
                        Err(failure) => {
                            if let Some(outcome) =
                                self.settle(cx, &mut stack, Next::Failed(failure)).await?
                            {
                                return Ok(Some(outcome));
                            }
                            continue;
                        }
                    };
                    let at = stack
                        .last()
                        .map_or(0, |parent| parent.next.saturating_sub(1));
                    self.apply_directive(cx, &mut stack, &directive, at).await?;
                }
                continue;
            };
            let path = task_path(&top.path, index, task);
            top.next = index + 1;
            match self.visit(cx, task, &path).await? {
                Next::Descend { tasks, input } => stack.push(Frame {
                    tasks,
                    path: nested_list_path(&path),
                    next: 0,
                    owner: Some(Container { task, path, input }),
                    pass_of: None,
                    try_of: None,
                }),
                Next::Try(state) => stack.push(Frame {
                    tasks: &state.spec.tasks,
                    path: try_attempt_path(&state.container.path, 0),
                    next: 0,
                    owner: None,
                    pass_of: None,
                    try_of: Some(state),
                }),
                Next::Directive(directive) => {
                    self.apply_directive(cx, &mut stack, &directive, index)
                        .await?;
                }
                other => {
                    if let Some(outcome) = self.settle(cx, &mut stack, other).await? {
                        return Ok(Some(outcome));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Act on what a loop step answered: start a loop, apply a directive of the loop's own, or
    /// give up. Returns the outcome when the run failed. This is where a failed step leaves the
    /// walk: the nearest `try` catches it, see [`Self::catch`]; [`Next::Fatal`] is never caught.
    async fn settle<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        stack: &mut Vec<Frame<'a>>,
        next: Next<'a>,
    ) -> Result<Option<RunOutcome>, EngineError> {
        let mut next = next;
        loop {
            match next {
                Next::Fatal(failure) => return Ok(Some(self.end_run(cx, failure).await?)),
                Next::Failed(failure) => return self.catch(cx, stack, failure).await,
                Next::Loop(state) => next = self.advance_loop(cx, stack, state).await?,
                Next::Directive(directive) => {
                    // The loop task sits just before the next task of the list on top.
                    let at = stack
                        .last()
                        .map_or(0, |parent| parent.next.saturating_sub(1));
                    self.apply_directive(cx, stack, &directive, at).await?;
                    return Ok(None);
                }
                Next::Descend { .. } | Next::Try(_) => {
                    return Err(EngineError::NotExecutableYet {
                        path: "/".to_owned(),
                        construct: "a container that is not a loop".to_owned(),
                    });
                }
            }
        }
    }

    /// A step failed. The nearest `try` that is running its guarded list catches it (a failure in
    /// `catch.do` goes to an outer `try`): the stack is unwound to that list, the loop variables
    /// are restored to what they were at `try` entry, and then the guarded list runs again as the
    /// next attempt, or `catch.do` runs with `$error` bound. `$context` is left as it is. Without
    /// such a `try`, or when it has neither a retry left nor a `catch.do`, the run fails.
    /// Returns the outcome when the run failed.
    async fn catch(
        &self,
        cx: &mut RunCtx<'_>,
        stack: &mut Vec<Frame<'_>>,
        failure: Failure,
    ) -> Result<Option<RunOutcome>, EngineError> {
        // A replayed failure goes to the `try` that recorded it, on its own path.
        let recorded = cx.state.caught.get(&failure.path).cloned();
        let recorded_at = recorded.as_ref().and_then(|recorded| {
            stack.iter().rposition(|frame| {
                open_try(frame).is_some_and(|s| s.container.path == recorded.try_path)
            })
        });
        let chosen = match (recorded_at, &recorded) {
            (Some(at), Some(recorded)) => Some((at, recorded.action)),
            _ => nearest_catching_try(stack),
        };
        let Some((at, action)) = chosen else {
            return Ok(Some(self.end_run(cx, failure).await?));
        };
        let Some(state) = stack[at].try_of.as_ref() else {
            return Ok(Some(self.end_run(cx, failure).await?));
        };
        let recorded = recorded.filter(|_| recorded_at.is_some());
        let try_path = state.container.path.clone();
        let attempt = state.attempt;
        let error = match recorded {
            // A replayed failure: the log has the record already.
            Some(recorded) => recorded.error,
            None => {
                self.record_caught(cx, &try_path, attempt, &failure, action)
                    .await?
            }
        };

        // Unwind: the frames above the guarded list go, and the guarded list itself.
        stack.truncate(at + 1);
        let Some(Frame {
            try_of: Some(mut state),
            ..
        }) = stack.pop()
        else {
            return Ok(Some(self.end_run(cx, failure).await?));
        };
        cx.scope.loop_vars.clone_from(&state.saved);
        cx.flowing.clone_from(&state.container.input);
        let spec = state.spec;
        match action {
            CatchAction::Retry => {
                if let Some(delay) = spec.catch.retry.as_ref().and_then(|r| r.delay.as_ref()) {
                    let next_list = format!("{}/", try_attempt_path(&try_path, attempt + 1));
                    let begun = cx
                        .state
                        .steps
                        .iter()
                        .any(|s| s.path.starts_with(&next_list));
                    if !begun {
                        let sleep = std::time::Duration::try_from(delay).map_err(|source| {
                            EngineError::BadRetryDelay {
                                path: try_path.clone(),
                                source,
                            }
                        })?;
                        tokio::time::sleep(sleep).await;
                    }
                }
                state.attempt += 1;
                stack.push(Frame {
                    tasks: &spec.tasks,
                    path: try_attempt_path(&try_path, state.attempt),
                    next: 0,
                    owner: None,
                    pass_of: None,
                    try_of: Some(state),
                });
            }
            CatchAction::Catch => {
                let Some(tasks) = spec.catch.tasks.as_deref() else {
                    return Ok(Some(self.end_run(cx, failure).await?));
                };
                state.in_catch = true;
                cx.scope.bind_loop("error", error);
                stack.push(Frame {
                    tasks,
                    path: catch_list_path(&try_path),
                    next: 0,
                    owner: None,
                    pass_of: None,
                    try_of: Some(state),
                });
            }
        }
        Ok(None)
    }

    /// Write `error_caught` on the `try` path for a failure caught in attempt `attempt`, remember
    /// it, and return the `$error` object.
    async fn record_caught(
        &self,
        cx: &mut RunCtx<'_>,
        try_path: &str,
        attempt: u32,
        failure: &Failure,
        action: CatchAction,
    ) -> Result<Value, EngineError> {
        let error = error_object(failure);
        let payload = json!({
            "step_path": failure.path,
            "error": error,
            "action": action.as_str(),
        });
        self.append(step_event(
            cx.run_id,
            try_path,
            attempt,
            EventKind::ErrorCaught,
            payload,
        ))
        .await?;
        cx.state.caught.insert(
            failure.path.clone(),
            CaughtFailure {
                action,
                error: error.clone(),
                try_path: try_path.to_owned(),
            },
        );
        Ok(error)
    }

    /// Log the failed run for `failure` and report the outcome.
    async fn end_run(&self, cx: &RunCtx<'_>, failure: Failure) -> Result<RunOutcome, EngineError> {
        self.fail_run(cx.run_id, Some(&failure.path), failure.message)
            .await
    }

    /// Apply the flow directive of the task at `index` in the list on top of the stack. The walk
    /// has already moved that list on to `index + 1`.
    async fn apply_directive(
        &self,
        cx: &mut RunCtx<'_>,
        stack: &mut Vec<Frame<'_>>,
        directive: &FlowDirective,
        index: usize,
    ) -> Result<(), EngineError> {
        match directive {
            FlowDirective::Continue => {}
            FlowDirective::Task(target) => {
                let Some(top) = stack.last_mut() else {
                    return Ok(());
                };
                let (tasks, list_path) = (top.tasks, top.path.clone());
                // `validate` guarantees a later target, so this cannot fail on a validated run.
                let Some(to) = tasks
                    .iter()
                    .position(|t| t.name == *target)
                    .filter(|&to| to > index)
                else {
                    return Err(EngineError::NotExecutableYet {
                        path: list_path,
                        construct: format!("`then: {target}`, which is not a later task"),
                    });
                };
                self.pass_over(cx, tasks, &list_path, index + 1..to, SkipReason::Jumped)
                    .await?;
                top.next = to;
            }
            FlowDirective::Exit => {
                let Some(top) = stack.last_mut() else {
                    return Ok(());
                };
                let (tasks, list_path) = (top.tasks, top.path.clone());
                let range = top.next..tasks.len();
                self.pass_over(cx, tasks, &list_path, range, SkipReason::Exited)
                    .await?;
                top.next = tasks.len();
            }
            FlowDirective::End => {
                for frame in stack.iter().rev() {
                    let range = frame.next..frame.tasks.len();
                    self.pass_over(cx, frame.tasks, &frame.path, range, SkipReason::Ended)
                        .await?;
                }
                stack.clear();
            }
        }
        Ok(())
    }

    /// Record the tasks in `range` of a list as skipped, except those that have a record already.
    /// A rerun after a crash fills in the missing ones and writes no duplicates.
    async fn pass_over(
        &self,
        cx: &mut RunCtx<'_>,
        tasks: &[Task],
        list_path: &str,
        range: Range<usize>,
        reason: SkipReason,
    ) -> Result<(), EngineError> {
        for index in range {
            let Some(task) = tasks.get(index) else { break };
            let path = task_path(list_path, index, task);
            if !cx.state.skipped.contains_key(&path) {
                self.skip(cx, &path, reason).await?;
            }
        }
        Ok(())
    }

    /// Write a `step_skipped` event. A skip is not an attempt.
    async fn skip(
        &self,
        cx: &mut RunCtx<'_>,
        path: &str,
        reason: SkipReason,
    ) -> Result<(), EngineError> {
        let payload = json!({ "reason": reason.as_str() });
        self.append(step_event(
            cx.run_id,
            path,
            0,
            EventKind::StepSkipped,
            payload,
        ))
        .await?;
        cx.state.skipped.insert(path.to_owned(), reason);
        Ok(())
    }

    /// Visit one task: replay a recorded skip or result, evaluate its `if`, or run it.
    async fn visit<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
    ) -> Result<Next<'a>, EngineError> {
        cx.scope.task = json!({ "name": task.name, "reference": path });
        if cx.state.skipped.get(path) == Some(&SkipReason::Condition) {
            return Ok(Next::Directive(FlowDirective::Continue));
        }
        if let Some(next) = self.check_condition(cx, task, path).await? {
            return Ok(next);
        }
        let leaf = matches!(
            task.kind,
            TaskKind::AgentSession(_)
                | TaskKind::Run(_)
                | TaskKind::Set(_)
                | TaskKind::Switch(_)
                | TaskKind::Wait(_)
        );
        if leaf
            && !cx.state.completed.contains_key(path)
            && let Some(caught) = cx.state.caught.get(path)
        {
            // A `try` caught this step's failure in an earlier call. Raise it again; the step
            // does not run a second time.
            let message = caught.error["detail"].as_str().unwrap_or_default();
            return Ok(Next::Failed(Failure {
                path: path.to_owned(),
                kind: StepErrorKind::Failed,
                message: message.to_owned(),
            }));
        }
        match &task.kind {
            TaskKind::AgentSession(call) => self.agent_step(cx, task, path, call).await,
            TaskKind::Set(value) => self.set_step(cx, task, path, value).await,
            TaskKind::Switch(cases) => self.switch_step(cx, task, path, cases).await,
            TaskKind::Do(inner) => self.enter_container(cx, task, path, inner).await,
            TaskKind::For(spec) => self.enter_loop(cx, task, path, spec).await,
            TaskKind::Wait(duration) => self.wait_step(cx, task, path, duration).await,
            TaskKind::Try(spec) => self.enter_try(cx, task, path, spec).await,
            TaskKind::Run(run) => self.command_step(cx, task, path, run).await,
            // `validate` rejected every other kind before the run started.
            _ => Err(EngineError::NotExecutableYet {
                path: path.to_owned(),
                construct: "this kind of task".to_owned(),
            }),
        }
    }

    /// Evaluate the task's `if`, unless the task has a recorded result. `None` means run the task.
    async fn check_condition<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &Task,
        path: &str,
    ) -> Result<Option<Next<'a>>, EngineError> {
        let Some(condition) = &task.condition else {
            return Ok(None);
        };
        if cx.state.completed.contains_key(path) {
            return Ok(None);
        }
        let vars = cx.scope.vars(Site::Condition);
        match expr::evaluate_condition(condition, &cx.flowing, &vars) {
            Ok(true) => Ok(None),
            Ok(false) => {
                self.skip(cx, path, SkipReason::Condition).await?;
                Ok(Some(Next::Directive(FlowDirective::Continue)))
            }
            Err(error) => {
                // The task never ran, but a broken `if` is listed as a failed step.
                let message = format!("{path}: `if` {error}");
                let attempt = next_attempt(cx, path);
                if !cx.state.caught.contains_key(path) {
                    self.append(step_event(
                        cx.run_id,
                        path,
                        attempt,
                        EventKind::StepStarted,
                        json!({ "if": condition }),
                    ))
                    .await?;
                }
                let failure = StepError::expression(message);
                Ok(Some(self.abort_step(cx, path, attempt, failure).await?))
            }
        }
    }

    /// Run (or replay) an agent step.
    async fn agent_step<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        call: &AgentSession,
    ) -> Result<Next<'a>, EngineError> {
        let replayed = cx.state.completed.get(path).cloned();
        let attempt = if replayed.is_some() {
            0
        } else {
            next_attempt(cx, path)
        };

        // The task's input: `input.from` over the raw input.
        let mut resolved = call.clone();
        let prepared = task_input(cx, task).and_then(|value| {
            cx.scope.input = value;
            resolved.prompt =
                resolve_text("with.prompt", &call.prompt, &cx.scope.input, &cx.scope)?;
            resolved.cwd = resolve_text("with.cwd", &call.cwd, &cx.scope.input, &cx.scope)?;
            Ok(())
        });

        let output = if let Some(output) = replayed {
            if let Err(message) = prepared {
                let message = format!("{path}: {message}");
                return Ok(abort_run(path, message));
            }
            output
        } else {
            // Only earlier runs of this call can have logged events for this step.
            let prior_events: Vec<Event> = cx
                .logged
                .iter()
                .filter(|e| e.step_path.as_deref() == Some(path))
                .cloned()
                .collect();
            // A failed preparation logs the call as written.
            let logged_call = if prepared.is_ok() { &resolved } else { call };
            self.append(step_event(
                cx.run_id,
                path,
                attempt,
                EventKind::StepStarted,
                serde_json::to_value(logged_call)?,
            ))
            .await?;
            if let Err(message) = prepared {
                return self
                    .abort_step(cx, path, attempt, StepError::expression(message))
                    .await;
            }
            let request = StepRequest {
                run_id: cx.run_id.to_owned(),
                step_path: path.to_owned(),
                name: task.name.clone(),
                attempt,
                call: resolved,
                run_input: cx.input.clone(),
                prior_outputs: cx.state.completed.clone(),
                prior_events,
                events: StepEvents::new(Arc::new(LogSink {
                    log: self.log.clone(),
                    run_id: cx.run_id.to_owned(),
                    step_path: path.to_owned(),
                    attempt,
                })),
            };
            let done = match self.executor.execute(request).await {
                Ok(done) => done,
                Err(failure) => return self.abort_step(cx, path, attempt, failure).await,
            };
            if let Some(failed) = self.store_result(cx, path, attempt, &done.output).await? {
                return Ok(failed);
            }
            done.output
        };
        Ok(flow_after(cx, task, path, &output))
    }

    /// Run (or replay) a command step. A step that started and has no result runs again, like any
    /// other step.
    async fn command_step<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        run: &RunShell,
    ) -> Result<Next<'a>, EngineError> {
        let replayed = cx.state.completed.get(path).cloned();
        let attempt = if replayed.is_some() {
            0
        } else {
            next_attempt(cx, path)
        };
        let transformed = task_input(cx, task);

        let output = if let Some(output) = replayed {
            match transformed {
                Ok(input) => cx.scope.input = input,
                Err(message) => {
                    let message = format!("{path}: {message}");
                    return Ok(abort_run(path, message));
                }
            }
            output
        } else {
            // `preflight` refused a command step without a workspace.
            let Some(commands) = &self.commands else {
                return Err(EngineError::NoWorkspace {
                    path: path.to_owned(),
                });
            };
            // `validate` converted this duration before the run started.
            let timeout = run
                .timeout
                .as_ref()
                .map(std::time::Duration::try_from)
                .transpose()
                .map_err(|source| EngineError::BadRunTimeout {
                    path: path.to_owned(),
                    source,
                })?;
            let prepared = transformed.and_then(|input| {
                cx.scope.input = input;
                resolve_command(run, &cx.scope)
            });
            // A failed preparation logs the step as written.
            let logged_run = prepared.as_ref().unwrap_or(run);
            self.append(step_event(
                cx.run_id,
                path,
                attempt,
                EventKind::StepStarted,
                serde_json::to_value(logged_run)?,
            ))
            .await?;
            let resolved = match prepared {
                Ok(resolved) => resolved,
                Err(message) => {
                    return self
                        .abort_step(cx, path, attempt, StepError::expression(message))
                        .await;
                }
            };
            let request = CommandRequest {
                run_id: cx.run_id.to_owned(),
                workspace: commands.workspace.clone(),
                command: resolved.command,
                arguments: resolved.arguments,
                environment: resolved.environment,
                timeout,
                non_zero_exit: resolved.non_zero_exit,
                profile: resolved.profile,
            };
            let output = match commands.runner.run(&request).await {
                Ok(output) => output,
                Err(failure) => return self.abort_step(cx, path, attempt, failure).await,
            };
            if let Some(failed) = self.store_result(cx, path, attempt, &output).await? {
                return Ok(failed);
            }
            output
        };
        Ok(flow_after(cx, task, path, &output))
    }

    /// Enter a container task: apply its `input.from` to the raw input. The result is the raw
    /// input of its first inner task and its own `$input`. Nothing is recorded on success; a
    /// broken expression fails a step on the container's path, as a broken `if` does.
    async fn enter_container<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        tasks: &'a [Task],
    ) -> Result<Next<'a>, EngineError> {
        match task_input(cx, task) {
            Ok(input) => {
                cx.flowing.clone_from(&input);
                Ok(Next::Descend { tasks, input })
            }
            Err(message) => Ok(Next::Failed(
                self.fail_container(cx, path, "input.from", &message)
                    .await?,
            )),
        }
    }

    /// Finish a container whose task list is done (it ran out, or `then: exit` left it): its
    /// `output.as` shapes the output of the last inner task that ran, or its own input when none
    /// ran, its `export.as` updates `$context`, and then its own `then` is the answer. Nothing is
    /// recorded on success. `Err` is the failure of a broken expression.
    async fn finish_container(
        &self,
        cx: &mut RunCtx<'_>,
        container: &Container<'_>,
    ) -> Result<Result<FlowDirective, Failure>, EngineError> {
        cx.scope.task = json!({ "name": container.task.name, "reference": container.path });
        cx.scope.input.clone_from(&container.input);
        // The data that flows out of the list: the last inner output, or the container's input
        // when nothing ran, because the walk set `flowing` to that input on entry.
        let raw_output = cx.flowing.clone();
        match apply_flow(cx, container.task, &raw_output) {
            Ok(directive) => Ok(Ok(directive)),
            Err(message) => Ok(Err(self
                .fail_container(cx, &container.path, "output.as or export.as", &message)
                .await?)),
        }
    }

    /// Fail a container on its own path: a started step and a failed one.
    async fn fail_container(
        &self,
        cx: &mut RunCtx<'_>,
        path: &str,
        what: &str,
        message: &str,
    ) -> Result<Failure, EngineError> {
        let failure = StepError::expression(format!("{path}: {message}"));
        self.fail_with(cx, path, json!({ "do": what }), failure)
            .await
    }

    /// Fail a container on its own path with the given started payload and failure. A failure a
    /// `try` caught in an earlier call has its events in the log already and writes none.
    async fn fail_with(
        &self,
        cx: &mut RunCtx<'_>,
        path: &str,
        started: Value,
        failure: StepError,
    ) -> Result<Failure, EngineError> {
        let attempt = next_attempt(cx, path);
        if !cx.state.caught.contains_key(path) {
            self.append(step_event(
                cx.run_id,
                path,
                attempt,
                EventKind::StepStarted,
                started,
            ))
            .await?;
        }
        self.fail_step(cx, path, attempt, failure).await
    }

    /// Enter a `try` task: apply its `input.from`, which is the input of every attempt and of
    /// `catch.do`, and hand the guarded list to the walk as attempt 0. Nothing is recorded on
    /// success; a broken `input.from` fails a step on the `try`'s path.
    async fn enter_try<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        spec: &'a TryTask,
    ) -> Result<Next<'a>, EngineError> {
        match task_input(cx, task) {
            Ok(input) => {
                cx.flowing.clone_from(&input);
                Ok(Next::Try(TryState {
                    container: Container {
                        task,
                        path: path.to_owned(),
                        input,
                    },
                    spec,
                    attempt: 0,
                    in_catch: false,
                    saved: cx.scope.loop_vars.clone(),
                }))
            }
            Err(message) => Ok(Next::Failed(
                self.fail_container(cx, path, "input.from", &message)
                    .await?,
            )),
        }
    }

    /// Enter a `for` task: apply its `input.from`, read `for.in` once, and hand the loop to the
    /// walk. Nothing is recorded on success; a broken `input.from` or `for.in` (or one that is not
    /// an array) fails a step on the loop's path.
    async fn enter_loop<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        spec: &'a ForTask,
    ) -> Result<Next<'a>, EngineError> {
        let input = match task_input(cx, task) {
            Ok(input) => input,
            Err(message) => {
                return Ok(Next::Failed(
                    self.fail_container(cx, path, "input.from", &message)
                        .await?,
                ));
            }
        };
        cx.flowing.clone_from(&input);
        let items = {
            let vars = cx.scope.vars(Site::TaskInput);
            expr::evaluate_whole(&spec.in_, &cx.flowing, &vars)
        };
        let items = match items {
            Ok(Value::Array(items)) => items,
            Ok(_) => {
                return self
                    .fail_loop(cx, path, spec, "`for.in` must yield an array")
                    .await;
            }
            Err(error) => {
                let message = format!("expression in `for.in`: {error}");
                return self.fail_loop(cx, path, spec, &message).await;
            }
        };
        Ok(Next::Loop(LoopState {
            container: Container {
                task,
                path: path.to_owned(),
                input,
            },
            spec,
            items,
            next: 0,
            saved: cx.scope.loop_vars.clone(),
        }))
    }

    /// Start the next pass of a loop, or end the loop. `state.next` is the number of the next pass
    /// and the index of its item. Before every pass, and once more when the items ran out, the
    /// loop's `while` is evaluated with the loop variables bound to that item (or the last one).
    async fn advance_loop<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        stack: &mut Vec<Frame<'a>>,
        mut state: LoopState<'a>,
    ) -> Result<Next<'a>, EngineError> {
        let at = state.next;
        let ran_out = at >= state.items.len();
        // The last pass's item stays bound for the final `while` check.
        let bound = if ran_out { at.checked_sub(1) } else { Some(at) };
        if let Some(bound) = bound {
            cx.scope.loop_vars.clone_from(&state.saved);
            cx.scope
                .bind_loop(&state.spec.each, state.items[bound].clone());
            cx.scope.bind_loop(state.spec.at_name(), Value::from(bound));
        }
        let path = state.container.path.clone();
        cx.scope.task = json!({ "name": state.container.task.name, "reference": path });
        let truthy = match &state.spec.while_ {
            // Without `while` the pass runs, and the end of the items ends the loop.
            None => !ran_out,
            // An empty list never reaches the check: nothing is bound and nothing ran.
            Some(_) if bound.is_none() => false,
            Some(condition) => {
                let vars = cx.scope.vars(Site::LoopWhile);
                match expr::evaluate_condition(condition, &cx.flowing, &vars) {
                    Ok(value) => value,
                    Err(error) => {
                        let message = format!("{path}: `while` {error}");
                        return self.fail_loop(cx, &path, state.spec, &message).await;
                    }
                }
            }
        };
        if truthy && ran_out {
            // The list ran out while `while` still holds: the loop cap.
            let message =
                format!("loop cap reached: {path} ran {at} passes and `while` is still true");
            let failure = StepError::loop_cap_reached(message);
            let started = json!({ "for": for_payload(state.spec) });
            let outcome = self.fail_with(cx, &path, started, failure).await?;
            return Ok(Next::Fatal(outcome));
        }
        if truthy {
            state.next = at + 1;
            let list = Frame {
                tasks: &state.spec.tasks,
                path: for_pass_path(&path, at),
                next: 0,
                owner: None,
                pass_of: Some(state),
                try_of: None,
            };
            stack.push(list);
            return Ok(Next::Directive(FlowDirective::Continue));
        }
        // The loop ends normally: its variables are gone, and its own data flow applies.
        cx.scope.loop_vars = state.saved;
        match self.finish_container(cx, &state.container).await? {
            Ok(directive) => Ok(Next::Directive(directive)),
            Err(outcome) => Ok(Next::Failed(outcome)),
        }
    }

    /// Fail a `for` task on its own path (a broken `in` or `while`), leaving no loop variables.
    async fn fail_loop<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        path: &str,
        spec: &ForTask,
        message: &str,
    ) -> Result<Next<'a>, EngineError> {
        let failure = StepError::expression(if message.starts_with(path) {
            message.to_owned()
        } else {
            format!("{path}: {message}")
        });
        let started = json!({ "for": for_payload(spec) });
        Ok(Next::Failed(
            self.fail_with(cx, path, started, failure).await?,
        ))
    }

    /// Run (or replay) a `wait` task. It sleeps for its duration and passes its input through.
    /// A completed wait is replayed without sleeping; an unfinished one starts over.
    async fn wait_step<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        duration: &Duration,
    ) -> Result<Next<'a>, EngineError> {
        let replayed = cx.state.completed.get(path).cloned();
        let attempt = if replayed.is_some() {
            0
        } else {
            next_attempt(cx, path)
        };
        let transformed = task_input(cx, task);

        let output = if let Some(output) = replayed {
            match transformed {
                Ok(input) => cx.scope.input = input,
                Err(message) => {
                    let message = format!("{path}: {message}");
                    return Ok(abort_run(path, message));
                }
            }
            output
        } else {
            // `validate` converted this duration before the run started.
            let sleep = std::time::Duration::try_from(duration).map_err(|source| {
                EngineError::BadWaitDuration {
                    path: path.to_owned(),
                    source,
                }
            })?;
            self.append(step_event(
                cx.run_id,
                path,
                attempt,
                EventKind::StepStarted,
                json!({ "wait": duration_as_written(duration) }),
            ))
            .await?;
            let input = match transformed {
                Ok(input) => input,
                Err(message) => {
                    return self
                        .abort_step(cx, path, attempt, StepError::expression(message))
                        .await;
                }
            };
            cx.scope.input.clone_from(&input);
            tokio::time::sleep(sleep).await;
            if let Some(failed) = self.store_result(cx, path, attempt, &input).await? {
                return Ok(failed);
            }
            input
        };
        Ok(flow_after(cx, task, path, &output))
    }

    /// Run (or replay) a `set` task. Its evaluated value is its raw output.
    async fn set_step<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        value: &Value,
    ) -> Result<Next<'a>, EngineError> {
        let replayed = cx.state.completed.get(path).cloned();
        let attempt = if replayed.is_some() {
            0
        } else {
            next_attempt(cx, path)
        };
        let transformed = task_input(cx, task);

        let output = if let Some(output) = replayed {
            match transformed {
                Ok(input) => cx.scope.input = input,
                Err(message) => {
                    let message = format!("{path}: {message}");
                    return Ok(abort_run(path, message));
                }
            }
            output
        } else {
            self.append(step_event(
                cx.run_id,
                path,
                attempt,
                EventKind::StepStarted,
                json!({ "set": value }),
            ))
            .await?;
            let evaluated = transformed.and_then(|input| {
                cx.scope.input = input;
                resolve_field(
                    "set",
                    value,
                    &cx.scope.input,
                    Site::TaskDefinition,
                    &cx.scope,
                )
            });
            let output = match evaluated {
                Ok(output) => output,
                Err(message) => {
                    return self
                        .abort_step(cx, path, attempt, StepError::expression(message))
                        .await;
                }
            };
            if let Some(failed) = self.store_result(cx, path, attempt, &output).await? {
                return Ok(failed);
            }
            output
        };
        Ok(flow_after(cx, task, path, &output))
    }

    /// Run (or replay) a `switch` task. It records its decision and changes no data.
    async fn switch_step<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        cases: &[SwitchCase],
    ) -> Result<Next<'a>, EngineError> {
        if let Some(recorded) = cx.state.completed.get(path) {
            return Ok(Next::Directive(replayed_directive(
                task, cases, path, recorded,
            )?));
        }
        let attempt = next_attempt(cx, path);
        self.append(step_event(
            cx.run_id,
            path,
            attempt,
            EventKind::StepStarted,
            json!({ "switch": serde_json::to_value(cases)? }),
        ))
        .await?;
        let chosen = match pick_case(cx, cases) {
            Ok(chosen) => chosen,
            Err(message) => {
                return self
                    .abort_step(cx, path, attempt, StepError::expression(message))
                    .await;
            }
        };
        let directive = chosen
            .map(|case| case.then.clone())
            .or_else(|| task.then.clone())
            .unwrap_or(FlowDirective::Continue);
        let decision = json!({
            "case": chosen.map(|case| case.name.as_str()),
            "then": directive_text(&directive),
        });
        if let Some(failed) = self.store_result(cx, path, attempt, &decision).await? {
            return Ok(failed);
        }
        Ok(Next::Directive(directive))
    }

    /// Check the size of a step result and record it as the step's output. Returns the failure
    /// when the result is too large.
    async fn store_result<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        path: &str,
        attempt: u32,
        output: &Value,
    ) -> Result<Option<Next<'a>>, EngineError> {
        let size = serde_json::to_vec(output)?.len();
        if size > MAX_STEP_RESULT_BYTES {
            let message = format!(
                "the step result is {size} bytes, over the limit of {MAX_STEP_RESULT_BYTES} bytes"
            );
            let failure = StepError::failed(message);
            return Ok(Some(self.abort_step(cx, path, attempt, failure).await?));
        }
        self.append(step_event(
            cx.run_id,
            path,
            attempt,
            EventKind::StepCompleted,
            json!({ "output": output }),
        ))
        .await?;
        cx.state.completed.insert(path.to_owned(), output.clone());
        Ok(None)
    }

    /// [`Self::fail_step`] as the walk's answer.
    async fn abort_step<'a>(
        &self,
        cx: &RunCtx<'_>,
        path: &str,
        attempt: u32,
        failure: StepError,
    ) -> Result<Next<'a>, EngineError> {
        Ok(Next::Failed(
            self.fail_step(cx, path, attempt, failure).await?,
        ))
    }

    /// Log a failed step. The run is not failed yet: a `try` may catch the failure, see
    /// [`Self::catch`]. A failure a `try` caught in an earlier call is in the log already.
    async fn fail_step(
        &self,
        cx: &RunCtx<'_>,
        path: &str,
        attempt: u32,
        failure: StepError,
    ) -> Result<Failure, EngineError> {
        let StepError { kind, message } = failure;
        if !cx.state.caught.contains_key(path) {
            self.append(step_event(
                cx.run_id,
                path,
                attempt,
                EventKind::StepFailed,
                json!({ "kind": kind, "message": message }),
            ))
            .await?;
        }
        Ok(Failure {
            path: path.to_owned(),
            kind,
            message,
        })
    }

    /// Log a failed run. `path` is the step that caused it, if a step did; otherwise the failure is
    /// the workflow's own (its `input.from` or `output.as`) and the outcome reports the path `/`.
    async fn fail_run(
        &self,
        run_id: &str,
        path: Option<&str>,
        message: String,
    ) -> Result<RunOutcome, EngineError> {
        let payload = match path {
            Some(path) => json!({ "step_path": path, "message": message }),
            None => json!({ "message": message }),
        };
        self.append(run_event(run_id, EventKind::RunFailed, payload))
            .await?;
        Ok(RunOutcome::Failed {
            step_path: path.unwrap_or("/").to_owned(),
            message,
        })
    }
}

/// After a step: `output.as`, then `export.as`, then the task's own `then`.
fn flow_after<'a>(cx: &mut RunCtx<'_>, task: &Task, path: &str, output: &Value) -> Next<'a> {
    match apply_flow(cx, task, output) {
        Ok(directive) => Next::Directive(directive),
        Err(message) => abort_run(path, format!("{path}: {message}")),
    }
}

/// A failure at a step that has no failed step event: its output was recorded and a later
/// `output.as` or `export.as` broke. The walk's answer; the run is not failed yet, because a
/// `try` may catch it.
fn abort_run<'a>(path: &str, message: String) -> Next<'a> {
    Next::Failed(Failure {
        path: path.to_owned(),
        kind: StepErrorKind::Expression,
        message,
    })
}

/// The `try` a frame runs the guarded list of, unless it runs `catch.do`: a failure in `catch.do`
/// is not caught by the same `try`.
fn open_try<'f, 'a>(frame: &'f Frame<'a>) -> Option<&'f TryState<'a>> {
    frame.try_of.as_ref().filter(|state| !state.in_catch)
}

/// The nearest `try` with a retry left or a `catch.do`, with what it does. A `try` with neither
/// does not catch, and the failure passes to the next `try` further out.
fn nearest_catching_try(stack: &[Frame<'_>]) -> Option<(usize, CatchAction)> {
    stack.iter().enumerate().rev().find_map(|(at, frame)| {
        let state = open_try(frame)?;
        let catch = &state.spec.catch;
        let retries_left = catch
            .retry
            .as_ref()
            .is_some_and(|retry| u64::from(state.attempt) < retry.attempts);
        if retries_left {
            Some((at, CatchAction::Retry))
        } else if catch.tasks.is_some() {
            Some((at, CatchAction::Catch))
        } else {
            None
        }
    })
}

/// The `$error` object of a failure: a Serverless Workflow error with a standard type URI where the
/// engine can tell the failure apart, and the failed step as the instance.
fn error_object(failure: &Failure) -> Value {
    let (kind, title) = match failure.kind {
        StepErrorKind::PermissionDenied => ("authorization", "Authorization Error"),
        StepErrorKind::Expression => ("expression", "Expression Error"),
        StepErrorKind::TimedOut => ("timeout", "Timeout Error"),
        StepErrorKind::Failed | StepErrorKind::Cancelled | StepErrorKind::LoopCapReached => {
            ("runtime", "Runtime Error")
        }
    };
    json!({
        "type": format!("https://serverlessworkflow.io/spec/1.0.0/errors/{kind}"),
        "title": title,
        "detail": failure.message,
        "instance": failure.path,
    })
}

/// What a `for` step records when it starts: its `for` mapping and its `while`, as written.
fn for_payload(spec: &ForTask) -> Value {
    let mut payload = json!({ "each": spec.each, "in": spec.in_, "at": spec.at_name() });
    if let (Some(text), Some(map)) = (&spec.while_, payload.as_object_mut()) {
        map.insert("while".to_owned(), Value::String(text.clone()));
    }
    payload
}

/// The next attempt number of a step that runs now.
fn next_attempt(cx: &mut RunCtx<'_>, path: &str) -> u32 {
    let attempt = cx.state.attempts.get(path).copied().unwrap_or(0) + 1;
    cx.state.attempts.insert(path.to_owned(), attempt);
    attempt
}

/// A `wait` duration as the workflow wrote it: the ISO 8601 text, or an object of the set parts.
fn duration_as_written(duration: &Duration) -> Value {
    match duration {
        Duration::Iso8601(text) => Value::String(text.clone()),
        Duration::Parts(parts) => {
            let named = [
                ("days", parts.days),
                ("hours", parts.hours),
                ("minutes", parts.minutes),
                ("seconds", parts.seconds),
                ("milliseconds", parts.milliseconds),
            ];
            let set = named
                .into_iter()
                .filter_map(|(name, count)| count.map(|count| (name.to_owned(), json!(count))));
            Value::Object(set.collect())
        }
    }
}

/// Apply the task's `output.as` and `export.as` to its raw output: the transformed output becomes
/// the raw input of the next task, `$context` is replaced when the task exports, and the answer is
/// the task's own `then`. Used by leaf tasks and by finished containers alike.
fn apply_flow(
    cx: &mut RunCtx<'_>,
    task: &Task,
    raw_output: &Value,
) -> Result<FlowDirective, String> {
    let (next, context) =
        cx.scope
            .output_flow(task.output_as.as_ref(), task.export_as.as_ref(), raw_output)?;
    cx.flowing = next;
    if let Some(context) = context {
        cx.scope.context = context;
    }
    Ok(task.then.clone().unwrap_or(FlowDirective::Continue))
}

/// The task's input: `input.from` over the raw input.
fn task_input(cx: &RunCtx<'_>, task: &Task) -> Result<Value, String> {
    match &task.input_from {
        None => Ok(cx.flowing.clone()),
        Some(spec) => resolve_field("input.from", spec, &cx.flowing, Site::TaskInput, &cx.scope),
    }
}

/// The first `switch` case whose `when` is true, else the case without a `when`, else none.
fn pick_case<'c>(
    cx: &RunCtx<'_>,
    cases: &'c [SwitchCase],
) -> Result<Option<&'c SwitchCase>, String> {
    let vars = cx.scope.vars(Site::Condition);
    for case in cases {
        let Some(when) = &case.when else { continue };
        match expr::evaluate_condition(when, &cx.flowing, &vars) {
            Ok(true) => return Ok(Some(case)),
            Ok(false) => {}
            Err(error) => return Err(format!("case `{}`: `when` {error}", case.name)),
        }
    }
    Ok(cases.iter().find(|case| case.when.is_none()))
}

/// The directive of a `switch` decision read from its recorded result.
fn replayed_directive(
    task: &Task,
    cases: &[SwitchCase],
    path: &str,
    recorded: &Value,
) -> Result<FlowDirective, EngineError> {
    let unknown = |case: String| EngineError::UnknownSwitchCase {
        path: path.to_owned(),
        case,
    };
    let case = match recorded.get("case") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => Some(
            cases
                .iter()
                .find(|case| case.name == *name)
                .ok_or_else(|| unknown(name.clone()))?,
        ),
        Some(other) => return Err(unknown(other.to_string())),
    };
    Ok(case
        .map(|case| case.then.clone())
        .or_else(|| task.then.clone())
        .unwrap_or(FlowDirective::Continue))
}

/// A flow directive as the text the decision of a `switch` records.
fn directive_text(directive: &FlowDirective) -> String {
    match directive {
        FlowDirective::Continue => "continue".to_owned(),
        FlowDirective::Exit => "exit".to_owned(),
        FlowDirective::End => "end".to_owned(),
        FlowDirective::Task(name) => name.clone(),
    }
}

/// The largest step result the engine accepts, as the length of its JSON text. A larger one fails
/// the step. Results are stored in the event log and read again on every resume and status call.
pub const MAX_STEP_RESULT_BYTES: usize = 1_048_576;

/// The values the runtime variables stand for at the current point of a run.
struct Scope {
    /// `$workflow`: `{ id, input }`.
    workflow: Value,
    /// `$task`: `{ name, reference }`.
    task: Value,
    /// `$context`.
    context: Value,
    /// `$input`: the current task's transformed input.
    input: Value,
    /// `$output`: the current task's transformed output.
    output: Value,
    /// The loop variables in scope, each name with its leading `$`. An inner loop's variable of
    /// the same name replaces the outer one until the inner loop ends.
    loop_vars: Vec<(String, Value)>,
}

impl Scope {
    /// The variables that exist at `site`, with their values.
    fn vars(&self, site: Site) -> Vec<(&str, Value)> {
        let loops = self.loop_vars.iter().map(|(n, v)| (n.as_str(), v.clone()));
        site.vars()
            .iter()
            .map(|name| {
                let value = match *name {
                    "$workflow" => &self.workflow,
                    "$task" => &self.task,
                    "$context" => &self.context,
                    "$input" => &self.input,
                    "$output" => &self.output,
                    _ => &Value::Null,
                };
                (*name, value.clone())
            })
            .chain(loops)
            .collect()
    }

    /// Bind a loop variable, hiding an outer one of the same name.
    fn bind_loop(&mut self, name: &str, value: Value) {
        let name = format!("${name}");
        self.loop_vars.retain(|(known, _)| *known != name);
        self.loop_vars.push((name, value));
    }

    /// Apply a step's `output.as` and `export.as` to its raw output. Returns the transformed
    /// output (the next task's raw input) and the new `$context`, when the step exports. Leaves
    /// `$output` set for the caller.
    fn output_flow(
        &mut self,
        output_as: Option<&Value>,
        export_as: Option<&Value>,
        raw_output: &Value,
    ) -> Result<(Value, Option<Value>), String> {
        let transformed = match output_as {
            None => raw_output.clone(),
            Some(spec) => resolve_field("output.as", spec, raw_output, Site::TaskOutput, self)?,
        };
        self.output = transformed.clone();
        let context = match export_as {
            None => None,
            Some(spec) => Some(resolve_field(
                "export.as",
                spec,
                &transformed,
                Site::TaskExport,
                self,
            )?),
        };
        Ok((transformed, context))
    }
}

/// Resolve a `from` or `as` value, naming the field in the error.
fn resolve_field(
    field: &str,
    spec: &Value,
    dot: &Value,
    site: Site,
    scope: &Scope,
) -> Result<Value, String> {
    expr::resolve_value(spec, dot, &scope.vars(site))
        .map_err(|e| format!("expression in `{field}`: {e}"))
}

/// Resolve a `with` field that must be a string.
fn resolve_text(field: &str, text: &str, dot: &Value, scope: &Scope) -> Result<String, String> {
    let spec = Value::String(text.to_owned());
    match resolve_field(field, &spec, dot, Site::TaskDefinition, scope)? {
        Value::String(s) => Ok(s),
        _ => Err(format!("expression in `{field}` must yield a string")),
    }
}

/// A command step with every argument and environment value evaluated.
fn resolve_command(run: &RunShell, scope: &Scope) -> Result<RunShell, String> {
    let mut resolved = run.clone();
    for (index, argument) in resolved.arguments.iter_mut().enumerate() {
        let field = format!("run.shell.arguments[{index}]");
        *argument = resolve_scalar(&field, argument, &scope.input, scope)?;
    }
    for (name, value) in &mut resolved.environment {
        let field = format!("run.shell.environment.{name}");
        *value = resolve_scalar(&field, value, &scope.input, scope)?;
    }
    Ok(resolved)
}

/// Resolve a value a command receives as text: a string as it is, a number or a boolean as its
/// JSON text.
fn resolve_scalar(field: &str, text: &str, dot: &Value, scope: &Scope) -> Result<String, String> {
    let spec = Value::String(text.to_owned());
    match resolve_field(field, &spec, dot, Site::TaskDefinition, scope)? {
        Value::String(s) => Ok(s),
        value @ (Value::Number(_) | Value::Bool(_)) => Ok(value.to_string()),
        Value::Null | Value::Array(_) | Value::Object(_) => Err(format!(
            "expression in `{field}` must yield a string, a number or a boolean"
        )),
    }
}

/// Appends executor events to the log under one step attempt.
struct LogSink {
    log: EventLog,
    run_id: String,
    step_path: String,
    attempt: u32,
}

impl EventSink for LogSink {
    fn emit(&self, kind: EventKind, payload: Value) -> EmitFuture {
        let log = self.log.clone();
        let event = step_event(&self.run_id, &self.step_path, self.attempt, kind, payload);
        Box::pin(async move {
            // EventLog is blocking rusqlite, so keep it off the async threads.
            tokio::task::spawn_blocking(move || log.append(&event)).await??;
            Ok::<(), StepEventsError>(())
        })
    }
}

fn run_event(run_id: &str, kind: EventKind, payload: Value) -> NewEvent {
    NewEvent {
        run_id: run_id.to_owned(),
        step_path: None,
        attempt: None,
        kind,
        payload,
    }
}

fn step_event(run_id: &str, path: &str, attempt: u32, kind: EventKind, payload: Value) -> NewEvent {
    NewEvent {
        run_id: run_id.to_owned(),
        step_path: Some(path.to_owned()),
        attempt: Some(attempt),
        kind,
        payload,
    }
}

/// What is derived from a run's events. The engine resumes from it and the status view reports it.
#[derive(Default)]
pub(crate) struct RunState {
    /// The stored workflow and input, once `run_started` is logged.
    pub(crate) started: Option<(Value, Value)>,
    /// The recorded output when the last run-level event is `run_completed`.
    pub(crate) finished: Option<Value>,
    /// Output of each completed step, by step path.
    pub(crate) completed: BTreeMap<String, Value>,
    /// Why each skipped step was passed over, by step path.
    pub(crate) skipped: BTreeMap<String, SkipReason>,
    /// Number of `step_started` events per step path.
    pub(crate) attempts: BTreeMap<String, u32>,
    /// The failures a `try` caught, by the path of the failed step. A rerun raises them again
    /// instead of running the step.
    pub(crate) caught: BTreeMap<String, CaughtFailure>,
    /// The workflow name stored in `run_started`, when there is one.
    pub(crate) workflow_name: Option<String>,
    /// When `run_started` was logged.
    pub(crate) started_at: Option<String>,
    /// When the last run-level event was logged, if it is `run_completed` or `run_failed`.
    pub(crate) ended_at: Option<String>,
    /// The step path (if any) and message of the last run-level event when it is `run_failed`.
    /// A later `step_started` (a re-run) clears it.
    pub(crate) failure: Option<(Option<String>, String)>,
    /// Every step seen, in order of first appearance.
    pub(crate) steps: Vec<StepTrace>,
}

/// What the events say about one step.
pub(crate) struct StepTrace {
    pub(crate) path: String,
    /// State after the latest step event.
    pub(crate) phase: StepOutcome,
    pub(crate) attempts: u32,
    /// The message of the latest `step_failed`, kept while the step is failed.
    pub(crate) error: Option<String>,
    /// Why the step was passed over, while the step is skipped.
    pub(crate) skip_reason: Option<SkipReason>,
}

/// The latest step event for a step.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepOutcome {
    Started,
    Completed,
    Failed,
    Skipped,
}

/// Why a step was passed over without running. Stored as `snake_case` text in the `reason` field
/// of `step_skipped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// The task's `if` condition was false.
    Condition,
    /// A `then` jump went past the step.
    Jumped,
    /// A `then: exit` left the task list.
    Exited,
    /// A `then: end` ended the workflow.
    Ended,
}

impl SkipReason {
    /// The text stored in the `reason` payload field.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Condition => "condition",
            Self::Jumped => "jumped",
            Self::Exited => "exited",
            Self::Ended => "ended",
        }
    }

    /// Parse the stored text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "condition" => Self::Condition,
            "jumped" => Self::Jumped,
            "exited" => Self::Exited,
            "ended" => Self::Ended,
            _ => return None,
        })
    }
}

fn message_of(event: &Event) -> String {
    event
        .payload
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn field(event: &Event, name: &'static str) -> Result<Value, EngineError> {
    event
        .payload
        .get(name)
        .cloned()
        .ok_or(EngineError::CorruptLog {
            seq: event.seq,
            kind: event.kind,
            field: name,
        })
}

/// The `reason` of a `step_skipped` event; a missing or unknown one is a corrupt log.
fn skip_reason_of(event: &Event) -> Result<SkipReason, EngineError> {
    field(event, "reason")?
        .as_str()
        .and_then(SkipReason::parse)
        .ok_or(EngineError::CorruptLog {
            seq: event.seq,
            kind: event.kind,
            field: "reason",
        })
}

/// The failed step path and the record of an `error_caught` event.
fn caught_failure(event: &Event) -> Result<(String, CaughtFailure), EngineError> {
    let corrupt = |field| EngineError::CorruptLog {
        seq: event.seq,
        kind: event.kind,
        field,
    };
    let failed = field(event, "step_path")?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| corrupt("step_path"))?;
    let action = match field(event, "action")?.as_str() {
        Some("retry") => CatchAction::Retry,
        Some("catch") => CatchAction::Catch,
        _ => return Err(corrupt("action")),
    };
    let error = field(event, "error")?;
    let try_path = event
        .step_path
        .clone()
        .ok_or_else(|| corrupt("step_path"))?;
    Ok((
        failed,
        CaughtFailure {
            action,
            error,
            try_path,
        },
    ))
}

pub(crate) fn fold(events: &[Event]) -> Result<RunState, EngineError> {
    let mut state = RunState::default();
    for event in events {
        match event.kind {
            EventKind::RunStarted => {
                let workflow = field(event, "workflow")?;
                state.workflow_name = workflow
                    .pointer("/document/name")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                state.started = Some((workflow, field(event, "input")?));
                state.started_at = Some(event.at.clone());
                state.finished = None;
                state.failure = None;
                state.ended_at = None;
            }
            EventKind::RunCompleted => {
                state.finished = Some(field(event, "output")?);
                state.failure = None;
                state.ended_at = Some(event.at.clone());
            }
            EventKind::RunFailed => {
                state.finished = None;
                let step_path = event
                    .payload
                    .get("step_path")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                state.failure = Some((step_path, message_of(event)));
                state.ended_at = Some(event.at.clone());
            }
            EventKind::StepStarted
            | EventKind::StepCompleted
            | EventKind::StepFailed
            | EventKind::StepSkipped => {
                // The log refuses step events without a path, so a missing one means a foreign
                // writer; treat it as corrupt rather than guess.
                let path = event.step_path.clone().ok_or(EngineError::CorruptLog {
                    seq: event.seq,
                    kind: event.kind,
                    field: "step_path",
                })?;
                let index = if let Some(index) = state.steps.iter().position(|s| s.path == path) {
                    index
                } else {
                    state.steps.push(StepTrace {
                        path: path.clone(),
                        phase: StepOutcome::Started,
                        attempts: 0,
                        error: None,
                        skip_reason: None,
                    });
                    state.steps.len() - 1
                };
                let trace = &mut state.steps[index];
                match event.kind {
                    EventKind::StepStarted => {
                        trace.phase = StepOutcome::Started;
                        trace.attempts += 1;
                        trace.error = None;
                        trace.skip_reason = None;
                        // A re-run after a failure has begun.
                        state.failure = None;
                        state.ended_at = None;
                        *state.attempts.entry(path).or_insert(0) += 1;
                    }
                    EventKind::StepCompleted => {
                        trace.phase = StepOutcome::Completed;
                        trace.error = None;
                        trace.skip_reason = None;
                        state.completed.insert(path, field(event, "output")?);
                    }
                    EventKind::StepSkipped => {
                        let reason = skip_reason_of(event)?;
                        trace.phase = StepOutcome::Skipped;
                        trace.error = None;
                        trace.skip_reason = Some(reason);
                        state.skipped.insert(path, reason);
                        // A skip is progress, like a start: a re-run has moved on.
                        state.failure = None;
                        state.ended_at = None;
                    }
                    _ => {
                        trace.phase = StepOutcome::Failed;
                        trace.error = Some(message_of(event));
                        trace.skip_reason = None;
                    }
                }
            }
            EventKind::ErrorCaught => {
                // Keyed on the `try` path, which has no step of its own, so it adds no step.
                let (failed, caught) = caught_failure(event)?;
                state.caught.insert(failed, caught);
            }
            // ACP activity is audit data; it does not change run or step state.
            EventKind::SessionStarted
            | EventKind::PromptSent
            | EventKind::PermissionDecided
            | EventKind::ToolCallUnasked
            | EventKind::TurnEnded => {}
        }
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Mutex;

    use super::*;
    use crate::executor::{StepError, StepOutput};
    use crate::parse_workflow;

    /// Records every request; fails the listed `(path, attempt)` pairs.
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<(String, u32)>>,
        fail: Mutex<BTreeSet<(String, u32)>>,
        /// The run ids `run_finished` was called with.
        finished: Mutex<Vec<String>>,
        /// Make `run_finished` return an error.
        finish_fails: std::sync::atomic::AtomicBool,
        /// Scripted output per task name; others output `"out:<name>"`.
        outputs: Mutex<BTreeMap<String, Value>>,
        /// Every request received.
        requests: Mutex<Vec<StepRequest>>,
    }

    impl StepExecutor for &Fake {
        // The trait method is async; this fake has nothing to await.
        #[allow(clippy::unused_async_trait_impl)]
        async fn run_finished(&self, run_id: &str) -> Result<(), StepError> {
            self.finished.lock().unwrap().push(run_id.to_owned());
            if self.finish_fails.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(StepError::failed("clean-up failed"));
            }
            Ok(())
        }

        // The trait method is async; this fake has nothing to await.
        #[allow(clippy::unused_async_trait_impl)]
        async fn execute(&self, request: StepRequest) -> Result<StepOutput, StepError> {
            let key = (request.step_path.clone(), request.attempt);
            self.calls.lock().unwrap().push(key.clone());
            self.requests.lock().unwrap().push(request.clone());
            if self.fail.lock().unwrap().contains(&key) {
                return Err(StepError::failed("boom"));
            }
            let scripted = self.outputs.lock().unwrap().get(&request.name).cloned();
            Ok(StepOutput {
                output: scripted.unwrap_or_else(|| json!(format!("out:{}", request.name))),
            })
        }
    }

    const HEAD: &str =
        "document:\n  dsl: 1.0.0\n  namespace: e\n  name: n\n  version: \"1\"\ndo:\n";

    fn agent(name: &str) -> String {
        format!(
            "  - {name}:\n      call: agent-session:1.0.0@default\n      with: {{ agent: a, prompt: p, cwd: /work }}\n"
        )
    }

    fn two_steps() -> Workflow {
        parse_workflow(&format!("{HEAD}{}{}", agent("one"), agent("two"))).unwrap()
    }

    fn logged(seq: u64, path: Option<&str>, kind: EventKind, payload: Value) -> Event {
        Event {
            seq,
            run_id: "r".to_owned(),
            step_path: path.map(str::to_owned),
            attempt: path.map(|_| 0),
            kind,
            payload,
            at: format!("t{seq}"),
        }
    }

    fn run_started(seq: u64) -> Event {
        let payload = json!({ "workflow": { "document": { "name": "n" } }, "input": {} });
        logged(seq, None, EventKind::RunStarted, payload)
    }

    #[test]
    fn a_validate_error_keeps_its_text_as_an_engine_error() {
        let errors = || {
            let path = || "/do/0/a".to_owned();
            [
                ValidateError::NotExecutableYet {
                    path: path(),
                    construct: "`fork`".to_owned(),
                },
                ValidateError::BackwardJump {
                    path: path(),
                    target: "b".to_owned(),
                },
                ValidateError::BadWaitDuration {
                    path: path(),
                    source: DurationError::Overflow,
                },
                ValidateError::BadRetryDelay {
                    path: path(),
                    source: DurationError::Overflow,
                },
                ValidateError::BadRunTimeout {
                    path: path(),
                    source: DurationError::Overflow,
                },
                ValidateError::ZeroRunTimeout { path: path() },
            ]
        };
        for (expected, error) in errors().into_iter().zip(errors()) {
            assert_eq!(EngineError::from(error).to_string(), expected.to_string());
        }
    }

    /// Workflows with one command step, `run`, at each kind of nesting, and the step's path.
    fn with_command_step(run: &str) -> [(String, &'static str); 5] {
        [
            (format!("  - a: {{ {run} }}\n"), "/do/0/a"),
            (
                format!("  - g: {{ do: [ {{ a: {{ {run} }} }} ] }}\n"),
                "/do/0/g/do/0/a",
            ),
            (
                format!(
                    "  - f: {{ for: {{ each: i, in: '${{ [1] }}' }}, do: [ {{ a: {{ {run} }} }} ] }}\n"
                ),
                "/do/0/f/for/0/do/0/a",
            ),
            (
                format!(
                    "  - t: {{ try: [ {{ a: {{ {run} }} }} ], catch: {{ retry: {{ limit: {{ attempt: {{ count: 1 }} }} }} }} }}\n"
                ),
                "/do/0/t/try/0/do/0/a",
            ),
            (
                format!(
                    "  - t: {{ try: [ {{ s: {{ set: {{ x: 1 }} }} }} ], catch: {{ do: [ {{ a: {{ {run} }} }} ] }} }}\n"
                ),
                "/do/0/t/catch/do/0/a",
            ),
        ]
    }

    /// Run `tasks` (a `do` list) and expect a refusal that writes nothing and runs nothing.
    async fn refusal(tasks: &str, workspace: Option<PathBuf>) -> String {
        let workflow = parse_workflow(&format!("{HEAD}{}{tasks}", agent("first"))).unwrap();
        let log = EventLog::open_in_memory().unwrap();
        let fake = Fake::default();
        let mut engine = LocalEngine::new(log.clone(), &fake);
        if let Some(workspace) = workspace {
            let environment = crate::HarnessEnvironment {
                sessions_root: workspace.join("sessions"),
                sandbox: crate::SandboxConfig::None {},
                harness_user: None,
            };
            let runner = CommandRunner::new(environment, std::time::Duration::from_secs(1));
            engine = engine.with_commands(runner, workspace);
        }
        let err = engine.run("r", &workflow, json!({})).await.unwrap_err();
        assert_eq!(log.events("r").unwrap(), Vec::<Event>::new());
        assert!(fake.calls.lock().unwrap().is_empty());
        err.to_string()
    }

    /// An engine over `fake` with `workspace` and no sandbox.
    fn engine_in<'a>(fake: &'a Fake, workspace: &std::path::Path) -> LocalEngine<&'a Fake> {
        let environment = crate::HarnessEnvironment {
            sessions_root: workspace.join("sessions"),
            sandbox: crate::SandboxConfig::None {},
            harness_user: None,
        };
        let runner = CommandRunner::new(environment, std::time::Duration::from_secs(1));
        LocalEngine::new(EventLog::open_in_memory().unwrap(), fake)
            .with_commands(runner, workspace.to_path_buf())
    }

    #[tokio::test]
    async fn the_workspace_is_prepared_before_an_agent_step() {
        let dir = std::env::temp_dir().join(format!("workcell-engine-ws-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let workspace = dir.join("work");
        let workflow = parse_workflow(&format!("{HEAD}{}", agent("first"))).unwrap();
        let fake = Fake::default();

        let engine = engine_in(&fake, &workspace);
        engine.run("r1", &workflow, json!({})).await.unwrap();
        assert!(workspace.is_dir());

        std::fs::remove_dir_all(&workspace).unwrap();
        std::fs::write(&workspace, "x").unwrap();
        let calls = fake.calls.lock().unwrap().len();
        let err = engine.run("r2", &workflow, json!({})).await.unwrap_err();
        assert!(matches!(err, EngineError::Workspace(_)), "{err}");
        assert!(
            err.to_string()
                .starts_with("cannot prepare the workspace: "),
            "{err}"
        );
        assert_eq!(fake.calls.lock().unwrap().len(), calls);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_command_step_anywhere_needs_a_workspace() {
        for (tasks, path) in with_command_step("run: { shell: { command: 'true' } }") {
            // The agent step before it moves every path one up.
            let path = path.replacen("/do/0", "/do/1", 1);
            assert_eq!(
                refusal(&tasks, None).await,
                format!(
                    "{path}: a `run` task needs a `workspace` in the engine config, and none is \
                     configured"
                )
            );
        }
    }

    #[tokio::test]
    async fn a_command_step_anywhere_cannot_set_a_reserved_variable() {
        let run =
            "run: { shell: { command: 'true', environment: { OK: a, GIT_CONFIG_COUNT: '9' } } }";
        for (tasks, path) in with_command_step(run) {
            let path = path.replacen("/do/0", "/do/1", 1);
            assert_eq!(
                refusal(&tasks, Some(std::env::temp_dir())).await,
                format!(
                    "{path}: `run.shell.environment` sets `GIT_CONFIG_COUNT`, which is reserved"
                )
            );
        }
    }

    /// A `run` task body that asks for the git route.
    const FORGE_STEP: &str =
        "run: { shell: { command: 'true' } }, metadata: { profile: forge-git }";

    fn srt_sandbox() -> crate::SandboxConfig {
        crate::SandboxConfig::Srt {
            // Never started: these runs are refused, or never reach a command step.
            command: "no-such-srt".to_owned(),
            weaker_nested: false,
            allowed_domains: Vec::new(),
            deny_read: Vec::new(),
            model_loopback_port: None,
        }
    }

    fn git_route() -> crate::GitRouteConfig {
        crate::GitRouteConfig {
            host: "git-route.workcell.internal".to_owned(),
            port: 4101,
        }
    }

    /// A directory of one test's own; nothing is in it until a run provisions it.
    fn unique_dir(test: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        std::env::temp_dir().join(format!(
            "workcell-engine-forge-{test}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    }

    fn forge_engine<'a>(
        fake: &'a Fake,
        log: &EventLog,
        dir: &std::path::Path,
        sandbox: crate::SandboxConfig,
        route: Option<crate::GitRouteConfig>,
    ) -> LocalEngine<&'a Fake> {
        let environment = crate::HarnessEnvironment {
            sessions_root: dir.join("sessions"),
            sandbox,
            harness_user: None,
        };
        let runner = CommandRunner::new(environment, std::time::Duration::from_hours(24))
            .with_git_route(route);
        LocalEngine::new(log.clone(), fake).with_commands(runner, dir.join("work"))
    }

    /// The error of a run of an agent step and then `tasks`, which must write and run nothing.
    async fn forge_refusal(
        tasks: &str,
        sandbox: crate::SandboxConfig,
        route: Option<crate::GitRouteConfig>,
    ) -> EngineError {
        let workflow = parse_workflow(&format!("{HEAD}{}{tasks}", agent("first"))).unwrap();
        let dir = unique_dir("refusal");
        let log = EventLog::open_in_memory().unwrap();
        let fake = Fake::default();
        let engine = forge_engine(&fake, &log, &dir, sandbox, route);
        let err = engine.run("r", &workflow, json!({})).await.unwrap_err();
        assert_eq!(log.events("r").unwrap(), Vec::<Event>::new());
        assert!(fake.calls.lock().unwrap().is_empty());
        // Not even the workspace was made.
        assert!(!dir.exists());
        err
    }

    #[tokio::test]
    async fn a_forge_git_step_anywhere_needs_a_git_route() {
        for (tasks, path) in with_command_step(FORGE_STEP) {
            let path = path.replacen("/do/0", "/do/1", 1);
            let err = forge_refusal(&tasks, srt_sandbox(), None).await;
            assert!(
                matches!(&err, EngineError::NoGitRoute { path: at } if *at == path),
                "{path}: {err}"
            );
            assert!(err.to_string().starts_with(&format!("{path}: ")), "{err}");
        }
    }

    #[tokio::test]
    async fn a_forge_git_step_anywhere_needs_the_sandbox_route_or_not() {
        for route in [Some(git_route()), None] {
            for (tasks, path) in with_command_step(FORGE_STEP) {
                let path = path.replacen("/do/0", "/do/1", 1);
                let sandbox = crate::SandboxConfig::None {};
                let err = forge_refusal(&tasks, sandbox, route.clone()).await;
                assert!(
                    matches!(&err, EngineError::ForgeGitWithoutSandbox { path: at } if *at == path),
                    "{path}, {route:?}: {err}"
                );
            }
        }
    }

    #[test]
    fn preflight_asks_for_a_git_route_only_for_forge_git_steps() {
        let fake = Fake::default();
        let log = EventLog::open_in_memory().unwrap();
        let dir = unique_dir("preflight");
        let parse = |step: &str| parse_workflow(&format!("{HEAD}  - a: {{ {step} }}\n")).unwrap();
        let workspace = parse("run: { shell: { command: 'true' } }");
        let forge = parse(FORGE_STEP);
        let without = forge_engine(&fake, &log, &dir, srt_sandbox(), None);
        without.preflight(&workspace).unwrap();
        let with = forge_engine(&fake, &log, &dir, srt_sandbox(), Some(git_route()));
        with.preflight(&forge).unwrap();
    }

    /// The log of a run, started by an engine with a git route, that was interrupted in the step
    /// before its `forge-git` step; and the workflow.
    async fn interrupted_before_forge_git(dir: &std::path::Path) -> (Workflow, EventLog) {
        let workflow = parse_workflow(&format!(
            "{HEAD}{}{}  - fetch: {{ {FORGE_STEP} }}\n",
            agent("first"),
            agent("second")
        ))
        .unwrap();
        let full = EventLog::open_in_memory().unwrap();
        let fake = Fake::default();
        fake.fail
            .lock()
            .unwrap()
            .insert(("/do/1/second".to_owned(), 1));
        let engine = forge_engine(&fake, &full, dir, srt_sandbox(), Some(git_route()));
        engine.run("r", &workflow, json!({})).await.unwrap();

        // Without the failure of the second step: its attempt is still open.
        let events = full.events("r").unwrap();
        let open = events
            .iter()
            .position(|e| e.kind == EventKind::StepFailed)
            .unwrap();
        let log = EventLog::open_in_memory().unwrap();
        for event in &events[..open] {
            log.append(&NewEvent {
                run_id: event.run_id.clone(),
                step_path: event.step_path.clone(),
                attempt: event.attempt,
                kind: event.kind,
                payload: event.payload.clone(),
            })
            .unwrap();
        }
        (workflow, log)
    }

    #[tokio::test]
    async fn a_run_resumed_without_the_git_route_is_refused_and_runs_nothing() {
        let dir = unique_dir("resume");
        let (workflow, log) = interrupted_before_forge_git(&dir).await;
        let before = log.events("r").unwrap();
        let fake = Fake::default();
        let engine = forge_engine(&fake, &log, &dir, srt_sandbox(), None);

        let err = engine.run("r", &workflow, json!({})).await.unwrap_err();
        assert!(
            matches!(&err, EngineError::NoGitRoute { path } if path == "/do/2/fetch"),
            "{err}"
        );
        assert_eq!(log.events("r").unwrap(), before);
        assert!(fake.calls.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_registry_fails_a_run_it_cannot_resume_without_the_git_route() {
        let dir = unique_dir("registry");
        let (workflow, log) = interrupted_before_forge_git(&dir).await;
        let before = log.events("r").unwrap();
        // The registry needs a `'static` executor.
        let fake: &'static Fake = Box::leak(Box::default());
        let engine = forge_engine(fake, &log, &dir, srt_sandbox(), None);
        let registry = crate::RunRegistry::new(std::sync::Arc::new(engine), log.clone());

        registry
            .resume_interrupted(|_| Some(workflow.clone()))
            .await
            .unwrap();
        registry.wait("r").await;

        let status = registry.status("r").await.unwrap().unwrap();
        assert_eq!(status.state, crate::RunPhase::Failed);
        let message = status.error.unwrap().message;
        assert!(
            message.starts_with("/do/2/fetch: ") && message.contains("`git_route`"),
            "{message}"
        );
        // Only the failure was added.
        let after = log.events("r").unwrap();
        assert_eq!(after[..before.len()], before[..]);
        assert_eq!(after.len(), before.len() + 1);
        assert_eq!(after[before.len()].kind, EventKind::RunFailed);
        assert!(fake.calls.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fold_records_a_skipped_step_without_an_attempt() {
        let events = [
            run_started(1),
            logged(
                2,
                Some("/do/0/a"),
                EventKind::StepSkipped,
                json!({"reason": "jumped"}),
            ),
        ];
        let state = fold(&events).unwrap();
        assert_eq!(state.steps.len(), 1);
        let trace = &state.steps[0];
        assert!(trace.phase == StepOutcome::Skipped);
        assert_eq!(trace.attempts, 0);
        assert_eq!(trace.skip_reason, Some(SkipReason::Jumped));
        assert_eq!(trace.error, None);
        assert_eq!(state.skipped["/do/0/a"], SkipReason::Jumped);
        assert!(state.attempts.is_empty());
        assert!(state.completed.is_empty());
    }

    #[test]
    fn fold_rejects_a_missing_or_unknown_skip_reason() {
        for payload in [json!({}), json!({"reason": "bored"}), json!({"reason": 3})] {
            let events = [
                run_started(1),
                logged(2, Some("/do/0/a"), EventKind::StepSkipped, payload),
            ];
            assert!(matches!(
                fold(&events),
                Err(EngineError::CorruptLog {
                    seq: 2,
                    kind: EventKind::StepSkipped,
                    field: "reason"
                })
            ));
        }
    }

    #[test]
    fn fold_finishes_a_run_with_a_skipped_step() {
        let events = [
            run_started(1),
            logged(
                2,
                Some("/do/0/a"),
                EventKind::StepSkipped,
                json!({"reason": "condition"}),
            ),
            logged(3, None, EventKind::RunCompleted, json!({"output": "done"})),
        ];
        let state = fold(&events).unwrap();
        assert_eq!(state.finished, Some(json!("done")));
        assert_eq!(state.ended_at.as_deref(), Some("t3"));
        assert!(state.failure.is_none());
    }

    #[test]
    fn fold_treats_a_skip_after_a_failure_as_progress() {
        let events = [
            run_started(1),
            logged(
                2,
                None,
                EventKind::RunFailed,
                json!({"message": "x", "step_path": "/do/0/a"}),
            ),
            logged(
                3,
                Some("/do/1/b"),
                EventKind::StepSkipped,
                json!({"reason": "condition"}),
            ),
        ];
        let state = fold(&events).unwrap();
        assert!(state.failure.is_none());
        assert!(state.ended_at.is_none());
    }

    fn kinds(log: &EventLog) -> Vec<EventKind> {
        log.events("r").unwrap().iter().map(|e| e.kind).collect()
    }

    #[tokio::test]
    async fn two_steps_complete_and_are_logged() {
        use EventKind::*;
        let log = EventLog::open_in_memory().unwrap();
        let fake = Fake::default();
        let engine = LocalEngine::new(log.clone(), &fake);
        let outcome = engine.run("r", &two_steps(), json!({})).await.unwrap();
        assert_eq!(
            outcome,
            RunOutcome::Completed {
                output: json!("out:two")
            }
        );
        assert_eq!(
            kinds(&log),
            [
                RunStarted,
                StepStarted,
                StepCompleted,
                StepStarted,
                StepCompleted,
                RunCompleted
            ]
        );
    }

    #[tokio::test]
    async fn unexecutable_construct_is_rejected_without_writing() {
        let yaml = format!(
            "{HEAD}{}  - w:\n      listen:\n        to:\n          one:\n            with:\n              \
             type: example.com.approval\n",
            agent("one")
        );
        let workflow = parse_workflow(&yaml).unwrap();
        let log = EventLog::open_in_memory().unwrap();
        let fake = Fake::default();
        let engine = LocalEngine::new(log.clone(), &fake);
        let err = engine.run("r", &workflow, json!({})).await.unwrap_err();
        assert!(
            matches!(&err, EngineError::NotExecutableYet { path, .. } if path == "/do/1/w"),
            "{err:?}"
        );
        assert_eq!(log.events("r").unwrap(), Vec::<Event>::new());
        assert!(fake.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn failing_step_yields_failed_outcome() {
        let log = EventLog::open_in_memory().unwrap();
        let fake = Fake::default();
        fake.fail
            .lock()
            .unwrap()
            .insert(("/do/1/two".to_owned(), 1));
        let engine = LocalEngine::new(log.clone(), &fake);
        let outcome = engine.run("r", &two_steps(), json!({})).await.unwrap();
        assert_eq!(
            outcome,
            RunOutcome::Failed {
                step_path: "/do/1/two".to_owned(),
                message: "boom".to_owned()
            }
        );
        let kinds = kinds(&log);
        assert_eq!(
            &kinds[kinds.len() - 2..],
            [EventKind::StepFailed, EventKind::RunFailed]
        );
    }

    #[tokio::test]
    async fn rerun_skips_completed_step_and_retries_failed_one() {
        let log = EventLog::open_in_memory().unwrap();
        let fake = Fake::default();
        fake.fail
            .lock()
            .unwrap()
            .insert(("/do/1/two".to_owned(), 1));
        let engine = LocalEngine::new(log.clone(), &fake);
        let workflow = two_steps();
        engine.run("r", &workflow, json!({})).await.unwrap();
        fake.calls.lock().unwrap().clear();

        let outcome = engine.run("r", &workflow, json!({})).await.unwrap();
        assert_eq!(
            outcome,
            RunOutcome::Completed {
                output: json!("out:two")
            }
        );
        assert_eq!(*fake.calls.lock().unwrap(), [("/do/1/two".to_owned(), 2)]);
    }

    #[tokio::test]
    async fn run_finished_is_called_once_per_completed_call_and_never_for_a_failure() {
        let log = EventLog::open_in_memory().unwrap();
        let fake = Fake::default();
        fake.fail
            .lock()
            .unwrap()
            .insert(("/do/1/two".to_owned(), 1));
        let engine = LocalEngine::new(log.clone(), &fake);
        let workflow = two_steps();
        engine.run("r", &workflow, json!({})).await.unwrap();
        assert!(fake.finished.lock().unwrap().is_empty());

        // The retry completes the run.
        engine.run("r", &workflow, json!({})).await.unwrap();
        assert_eq!(*fake.finished.lock().unwrap(), ["r"]);

        // A repeat call finds the run completed and cleans up again, without running a step.
        fake.calls.lock().unwrap().clear();
        engine.run("r", &workflow, json!({})).await.unwrap();
        assert_eq!(*fake.finished.lock().unwrap(), ["r", "r"]);
        assert!(fake.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_run_finished_error_leaves_the_run_completed() {
        let log = EventLog::open_in_memory().unwrap();
        let fake = Fake::default();
        fake.finish_fails
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let engine = LocalEngine::new(log.clone(), &fake);
        let workflow = two_steps();
        let expected = RunOutcome::Completed {
            output: json!("out:two"),
        };
        assert_eq!(
            engine.run("r", &workflow, json!({})).await.unwrap(),
            expected
        );
        assert_eq!(
            engine.run("r", &workflow, json!({})).await.unwrap(),
            expected
        );
        assert_eq!(fake.finished.lock().unwrap().len(), 2);
        assert_eq!(kinds(&log).last(), Some(&EventKind::RunCompleted));
    }

    // ---- data flow ----

    /// An agent step with a flow-style prompt and `extra` lines at the task's own body indent.
    fn flow_step(name: &str, prompt: &str, extra: &str) -> String {
        format!(
            "  - {name}:\n      call: agent-session:1.0.0@default\n      with: {{ agent: a, \
             prompt: {prompt}, cwd: /work }}\n{extra}"
        )
    }

    /// A workflow with `top` lines before `do:` and `tail` lines after the steps.
    fn flow_workflow(top: &str, steps: &[String], tail: &str) -> Workflow {
        let head = "document:\n  dsl: 1.0.0\n  namespace: e\n  name: n\n  version: \"1\"\n";
        parse_workflow(&format!("{head}{top}do:\n{}{tail}", steps.concat())).unwrap()
    }

    fn prompts(fake: &Fake) -> Vec<String> {
        let requests = fake.requests.lock().unwrap();
        requests.iter().map(|r| r.call.prompt.clone()).collect()
    }

    fn script(fake: &Fake, name: &str, output: Value) {
        fake.outputs.lock().unwrap().insert(name.to_owned(), output);
    }

    async fn run_with(fake: &Fake, log: &EventLog, w: &Workflow, input: Value) -> RunOutcome {
        LocalEngine::new(log.clone(), fake)
            .run("r", w, input)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_next_task_sees_the_previous_output_by_default() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        script(&fake, "one", json!({ "n": 1 }));
        let w = flow_workflow(
            "",
            &[
                flow_step("one", "p", ""),
                flow_step("two", r#"'${ "got \(.n)" }'"#, ""),
            ],
            "",
        );
        run_with(&fake, &log, &w, json!(null)).await;
        assert_eq!(prompts(&fake), ["p", "got 1"]);
    }

    #[tokio::test]
    async fn input_from_works_for_the_workflow_and_for_a_task() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let w = flow_workflow(
            "input:\n  from: '${ { ask: $workflow.input.q } }'\n",
            &[
                flow_step("one", r#"'${ "ask=\(.ask)" }'"#, ""),
                flow_step(
                    "two",
                    r#"'${ "x=\(.x) raw=\($workflow.input.q)" }'"#,
                    "      input:\n        from: '${ { x: $context.ask } }'\n",
                ),
            ],
            "",
        );
        run_with(&fake, &log, &w, json!({ "q": "a" })).await;
        assert_eq!(prompts(&fake), ["ask=a", "x=a raw=a"]);
    }

    #[tokio::test]
    async fn a_prompt_reads_the_context_after_an_export() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        script(&fake, "one", json!({ "v": 7 }));
        let w = flow_workflow(
            "",
            &[
                flow_step(
                    "one",
                    "p",
                    "      export:\n        as: '${ $context + { k: .v } }'\n",
                ),
                flow_step(
                    "two",
                    r#"'${ "k=\($context.k) q=\($workflow.input.q) id=\($workflow.id)" }'"#,
                    "",
                ),
            ],
            "",
        );
        run_with(&fake, &log, &w, json!({ "q": "z" })).await;
        assert_eq!(prompts(&fake), ["p", "k=7 q=z id=r"]);
    }

    #[tokio::test]
    async fn output_as_changes_what_the_next_task_sees() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        script(&fake, "one", json!({ "a": 1, "b": 2 }));
        let w = flow_workflow(
            "",
            &[
                flow_step("one", "p", "      output:\n        as: '${ .b }'\n"),
                flow_step("two", r#"'${ "b=\(.)" }'"#, ""),
            ],
            "",
        );
        run_with(&fake, &log, &w, json!(null)).await;
        assert_eq!(prompts(&fake)[1], "b=2");
    }

    #[tokio::test]
    async fn workflow_output_as_shapes_the_run_output() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let w = flow_workflow(
            "",
            &[flow_step("one", "p", ""), flow_step("two", "p", "")],
            "output:\n  as: '${ { r: ., c: $context } }'\n",
        );
        let outcome = run_with(&fake, &log, &w, json!({ "i": 1 })).await;
        assert_eq!(
            outcome,
            RunOutcome::Completed {
                output: json!({ "r": "out:two", "c": { "i": 1 } })
            }
        );
    }

    #[tokio::test]
    async fn task_variables_name_the_step() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let w = flow_workflow(
            "",
            &[flow_step(
                "one",
                r#"'${ $task.name + "@" + $task.reference }'"#,
                "",
            )],
            "",
        );
        run_with(&fake, &log, &w, json!(null)).await;
        assert_eq!(prompts(&fake), ["one@/do/0/one"]);
    }

    #[tokio::test]
    async fn replay_rebuilds_the_context_without_running_the_step_again() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        script(&fake, "one", json!({ "v": "kept" }));
        fake.fail
            .lock()
            .unwrap()
            .insert(("/do/1/two".to_owned(), 1));
        let w = flow_workflow(
            "",
            &[
                flow_step(
                    "one",
                    "p",
                    "      export:\n        as: '${ $context + { k: .v } }'\n",
                ),
                flow_step("two", r#"'${ "k=\($context.k)" }'"#, ""),
            ],
            "",
        );
        let first = run_with(&fake, &log, &w, json!({})).await;
        assert!(matches!(first, RunOutcome::Failed { .. }));
        fake.requests.lock().unwrap().clear();

        let second = run_with(&fake, &log, &w, json!({})).await;
        assert!(matches!(second, RunOutcome::Completed { .. }));
        let requests = fake.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].step_path, "/do/1/two");
        assert_eq!(requests[0].call.prompt, "k=kept");
    }

    #[tokio::test]
    async fn a_prompt_expression_error_fails_the_step_and_names_the_field() {
        use EventKind::*;
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let written = r#"'${ error("bad") }'"#;
        let w = flow_workflow("", &[flow_step("one", written, "")], "");
        let outcome = run_with(&fake, &log, &w, json!(null)).await;
        let RunOutcome::Failed { step_path, message } = outcome else {
            panic!("expected a failed run");
        };
        assert_eq!(step_path, "/do/0/one");
        assert!(message.contains("`with.prompt`"), "{message}");
        assert!(fake.requests.lock().unwrap().is_empty());
        assert_eq!(
            kinds(&log),
            [RunStarted, StepStarted, StepFailed, RunFailed]
        );
        let events = log.events("r").unwrap();
        // The call is logged as written.
        assert_eq!(events[1].payload["prompt"], json!(r#"${ error("bad") }"#));
        assert_eq!(events[2].payload["kind"], json!("expression"));
    }

    #[tokio::test]
    async fn a_prompt_that_is_not_a_string_fails_the_step() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let w = flow_workflow("", &[flow_step("one", "'${ 5 }'", "")], "");
        let RunOutcome::Failed { message, .. } = run_with(&fake, &log, &w, json!(null)).await
        else {
            panic!("expected a failed run");
        };
        assert!(message.contains("must yield a string"), "{message}");
        assert!(fake.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_export_error_fails_the_run_after_the_step_completed() {
        use EventKind::*;
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let w = flow_workflow(
            "",
            &[flow_step(
                "one",
                "p",
                "      export:\n        as: '${ error(\"nope\") }'\n",
            )],
            "",
        );
        let RunOutcome::Failed { step_path, message } =
            run_with(&fake, &log, &w, json!(null)).await
        else {
            panic!("expected a failed run");
        };
        assert_eq!(step_path, "/do/0/one");
        assert!(message.contains("/do/0/one"), "{message}");
        assert!(message.contains("`export.as`"), "{message}");
        assert_eq!(
            kinds(&log),
            [RunStarted, StepStarted, StepCompleted, RunFailed]
        );
    }

    #[tokio::test]
    async fn a_workflow_input_error_fails_the_run_before_any_step() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let w = flow_workflow(
            "input:\n  from: '${ error(\"no ask\") }'\n",
            &[flow_step("one", "p", "")],
            "",
        );
        let RunOutcome::Failed { step_path, message } =
            run_with(&fake, &log, &w, json!(null)).await
        else {
            panic!("expected a failed run");
        };
        assert_eq!(step_path, "/");
        assert!(message.contains("`input.from`"), "{message}");
        assert!(fake.requests.lock().unwrap().is_empty());
        assert_eq!(kinds(&log), [EventKind::RunStarted, EventKind::RunFailed]);
    }

    #[tokio::test]
    async fn an_oversize_result_fails_the_step_and_is_not_stored() {
        use EventKind::*;
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        script(&fake, "one", json!("x".repeat(MAX_STEP_RESULT_BYTES)));
        let w = flow_workflow("", &[flow_step("one", "p", "")], "");
        let RunOutcome::Failed { message, .. } = run_with(&fake, &log, &w, json!(null)).await
        else {
            panic!("expected a failed run");
        };
        assert!(message.contains("1048578 bytes"), "{message}");
        assert!(message.contains("limit of 1048576"), "{message}");
        assert_eq!(
            kinds(&log),
            [RunStarted, StepStarted, StepFailed, RunFailed]
        );
    }

    #[tokio::test]
    async fn rerunning_a_completed_run_returns_the_same_output_without_steps() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let w = flow_workflow(
            "",
            &[flow_step("one", "p", "")],
            "output:\n  as: '${ { r: . } }'\n",
        );
        let first = run_with(&fake, &log, &w, json!(null)).await;
        let calls = fake.calls.lock().unwrap().len();
        assert_eq!(calls, 1);
        let second = run_with(&fake, &log, &w, json!(null)).await;
        assert_eq!(first, second);
        assert_eq!(
            second,
            RunOutcome::Completed {
                output: json!({ "r": "out:one" })
            }
        );
        assert_eq!(fake.calls.lock().unwrap().len(), calls);
    }

    #[tokio::test]
    async fn a_failed_export_fails_again_on_rerun_without_running_the_step() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let w = flow_workflow(
            "",
            &[flow_step(
                "one",
                "p",
                "      export:\n        as: '${ error(\"nope\") }'\n",
            )],
            "",
        );
        let first = run_with(&fake, &log, &w, json!(null)).await;
        assert!(matches!(first, RunOutcome::Failed { .. }), "{first:?}");
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
        let second = run_with(&fake, &log, &w, json!(null)).await;
        assert_eq!(first, second);
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn then_exit_ends_the_run_with_the_first_steps_output() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        script(&fake, "one", json!({ "a": 1 }));
        let w = flow_workflow(
            "",
            &[
                flow_step(
                    "one",
                    "p",
                    "      output:\n        as: '${ .a }'\n      then: exit\n",
                ),
                flow_step("two", "p", ""),
            ],
            "output:\n  as: '${ { out: . } }'\n",
        );
        let outcome = run_with(&fake, &log, &w, json!(null)).await;
        assert_eq!(
            outcome,
            RunOutcome::Completed {
                output: json!({ "out": 1 })
            }
        );
        assert_eq!(prompts(&fake).len(), 1);
    }

    #[tokio::test]
    async fn data_flow_keys_on_a_switch_task_are_refused() {
        let w = parse_workflow(&format!(
            "{HEAD}  - group:\n      switch:\n        - c:\n            then: continue\n\
             \x20     export:\n        as: '${{ . }}'\n"
        ))
        .unwrap();
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let err = LocalEngine::new(log.clone(), &fake)
            .run("r", &w, json!(null))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, EngineError::NotExecutableYet { path, .. } if path == "/do/0/group"),
            "{err:?}"
        );
        assert_eq!(log.events("r").unwrap(), Vec::<Event>::new());
    }

    // ---- control flow ----

    fn skips(log: &EventLog) -> Vec<(String, String)> {
        log.events("r")
            .unwrap()
            .iter()
            .filter(|e| e.kind == EventKind::StepSkipped)
            .map(|e| {
                (
                    e.step_path.clone().unwrap(),
                    e.payload["reason"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn a_false_if_skips_the_task_and_the_run_goes_on() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let w = flow_workflow(
            "",
            &[
                flow_step("one", "p", ""),
                flow_step("two", "p", "      if: '${ false }'\n"),
                flow_step("three", "p", ""),
            ],
            "",
        );
        let outcome = run_with(&fake, &log, &w, json!(null)).await;
        assert_eq!(
            outcome,
            RunOutcome::Completed {
                output: json!("out:three")
            }
        );
        let calls: Vec<String> = fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.0.clone())
            .collect();
        assert_eq!(calls, ["/do/0/one", "/do/2/three"]);
        assert_eq!(
            skips(&log),
            [("/do/1/two".to_owned(), "condition".to_owned())]
        );
    }

    #[tokio::test]
    async fn a_switch_case_jumps_forward_and_lists_the_tasks_it_passed_over() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let route = "  - route:\n      switch:\n        - hit:\n            when: '${ true }'\n            then: three\n";
        let w = flow_workflow(
            "",
            &[
                flow_step("one", "p", ""),
                route.to_owned(),
                flow_step("two", "p", ""),
                flow_step("three", "p", ""),
            ],
            "",
        );
        run_with(&fake, &log, &w, json!(null)).await;
        let calls: Vec<String> = fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.0.clone())
            .collect();
        assert_eq!(calls, ["/do/0/one", "/do/3/three"]);
        assert_eq!(skips(&log), [("/do/2/two".to_owned(), "jumped".to_owned())]);
        let state = fold(&log.events("r").unwrap()).unwrap();
        assert_eq!(
            state.completed["/do/1/route"],
            json!({ "case": "hit", "then": "three" })
        );
    }

    #[tokio::test]
    async fn a_set_task_exports_its_value_to_the_context() {
        let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
        let build = "  - build:\n      set:\n        mode: quick\n      export:\n        as: '${ $context + . }'\n";
        let w = flow_workflow(
            "",
            &[
                build.to_owned(),
                flow_step("two", r#"'${ "mode=\($context.mode)" }'"#, ""),
            ],
            "",
        );
        run_with(&fake, &log, &w, json!({})).await;
        assert_eq!(prompts(&fake), ["mode=quick"]);
        let state = fold(&log.events("r").unwrap()).unwrap();
        assert_eq!(state.completed["/do/0/build"], json!({ "mode": "quick" }));
    }
}
