//! The engine: runs a workflow to an outcome and records it in the event log. See
//! docs/adr/0007-own-minimal-workflow-engine.md.

mod containers;
mod error;
mod failure;
mod preflight;
mod scope;

use containers::{Container, LoopState, TryState};
pub use error::EngineError;
use failure::{Failure, abort_run};
use preflight::check_command_steps;
use scope::{Scope, resolve_command, resolve_field, resolve_text};

use std::future::Future;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use workcell_workflow::path::{ROOT_LIST, nested_list_path, task_path, try_attempt_path};
use workcell_workflow::validate;

use crate::acp::session::provision_workspace;
use crate::command::{CommandRequest, CommandRunner};
use crate::event_log::{Event, EventKind, EventLog, NewEvent};
pub use crate::events::SkipReason;
use crate::events::{
    ErrorObject, EventPayload, RunCompleted, RunStarted, RunState, StepCompleted, StepSkipped,
    StepStarted, SwitchDecision, fold, read,
};
use crate::executor::{
    EmitFuture, EventSink, StepError, StepErrorKind, StepEvents, StepEventsError, StepExecutor,
    StepRequest,
};
use crate::expr::{self, Site};
use crate::model::{
    AgentSession, Duration, FlowDirective, RunShell, SwitchCase, Task, TaskKind, Workflow,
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
                let payload = RunStarted {
                    workflow: Some(workflow_json),
                    input: Some(input.clone()),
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
        let payload = StepSkipped {
            reason: Some(reason),
        };
        self.append(step_event(cx.run_id, path, 0, &payload)?)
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
            let error: ErrorObject = read(&caught.error);
            return Ok(Next::Failed(Failure {
                path: path.to_owned(),
                kind: StepErrorKind::Failed,
                message: error.detail.unwrap_or_default(),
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
                    let started = StepStarted::Condition { condition };
                    self.append(step_event(cx.run_id, path, attempt, &started)?)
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
            let started = StepStarted::AgentSession(logged_call);
            self.append(step_event(cx.run_id, path, attempt, &started)?)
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
            let started = StepStarted::Command(logged_run);
            self.append(step_event(cx.run_id, path, attempt, &started)?)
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
            let started = StepStarted::Wait {
                wait: duration_as_written(duration),
            };
            self.append(step_event(cx.run_id, path, attempt, &started)?)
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
            let started = StepStarted::Set { set: value };
            self.append(step_event(cx.run_id, path, attempt, &started)?)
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
        let started = StepStarted::Switch { switch: cases };
        self.append(step_event(cx.run_id, path, attempt, &started)?)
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
        let decision = serde_json::to_value(SwitchDecision {
            case: chosen.map(|case| Value::String(case.name.clone())),
            then: Some(directive_text(&directive)),
        })?;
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
        let payload = StepCompleted {
            output: Some(output.clone()),
        };
        self.append(step_event(cx.run_id, path, attempt, &payload)?)
            .await?;
        cx.state.completed.insert(path.to_owned(), output.clone());
        Ok(None)
    }
}

/// After a step: `output.as`, then `export.as`, then the task's own `then`.
fn flow_after<'a>(cx: &mut RunCtx<'_>, task: &Task, path: &str, output: &Value) -> Next<'a> {
    match apply_flow(cx, task, output) {
        Ok(directive) => Next::Directive(directive),
        Err(message) => abort_run(path, format!("{path}: {message}")),
    }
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
    let case = match read::<SwitchDecision>(recorded).case {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => Some(
            cases
                .iter()
                .find(|case| case.name == name)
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
        let event = NewEvent {
            run_id: self.run_id.clone(),
            step_path: Some(self.step_path.clone()),
            attempt: Some(self.attempt),
            kind,
            payload,
        };
        Box::pin(async move {
            // EventLog is blocking rusqlite, so keep it off the async threads.
            tokio::task::spawn_blocking(move || log.append(&event)).await??;
            Ok::<(), StepEventsError>(())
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
