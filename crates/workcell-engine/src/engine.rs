//! The engine: runs a workflow to an outcome and records it in the event log. See
//! docs/adr/0007-own-minimal-workflow-engine.md.

mod error;
mod preflight;
mod scope;

pub use error::EngineError;
use preflight::check_command_steps;
use scope::{Scope, resolve_command, resolve_field, resolve_text};

use std::future::Future;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use workcell_workflow::path::{
    ROOT_LIST, catch_list_path, for_pass_path, nested_list_path, task_path, try_attempt_path,
};
use workcell_workflow::validate;

use crate::acp::session::provision_workspace;
use crate::command::{CommandRequest, CommandRunner};
use crate::event_log::{Event, EventKind, EventLog, NewEvent};
pub use crate::events::SkipReason;
use crate::events::{
    CatchAction, CaughtFailure, ErrorCaught, ErrorObject, EventPayload, ForStarted, RunCompleted,
    RunFailed, RunStarted, RunState, StepCompleted, StepFailed, StepSkipped, StepStarted,
    SwitchDecision, fold, read,
};
use crate::executor::{
    EmitFuture, EventSink, StepError, StepErrorKind, StepEvents, StepEventsError, StepExecutor,
    StepRequest,
};
use crate::expr::{self, Site};
use crate::model::{
    AgentSession, Duration, FlowDirective, ForTask, RunShell, SwitchCase, Task, TaskKind, TryTask,
    Workflow,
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
        let error = serde_json::to_value(error_object(failure))?;
        let payload = ErrorCaught {
            step_path: Some(failure.path.clone()),
            error: Some(error.clone()),
            action: Some(action),
        };
        self.append(step_event(cx.run_id, try_path, attempt, &payload)?)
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
        let started = StepStarted::Container { what };
        self.fail_with(cx, path, started, failure).await
    }

    /// Fail a container on its own path with the given started payload and failure. A failure a
    /// `try` caught in an earlier call has its events in the log already and writes none.
    async fn fail_with(
        &self,
        cx: &mut RunCtx<'_>,
        path: &str,
        started: StepStarted<'_>,
        failure: StepError,
    ) -> Result<Failure, EngineError> {
        let attempt = next_attempt(cx, path);
        if !cx.state.caught.contains_key(path) {
            self.append(step_event(cx.run_id, path, attempt, &started)?)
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
            let started = StepStarted::Loop {
                for_: ForStarted::from(state.spec),
            };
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
        let started = StepStarted::Loop {
            for_: ForStarted::from(spec),
        };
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
            let payload = StepFailed {
                kind: Some(kind),
                message: Some(message.clone()),
            };
            self.append(step_event(cx.run_id, path, attempt, &payload)?)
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
        let payload = RunFailed {
            step_path: path.map(str::to_owned),
            message: Some(message.clone()),
        };
        self.append(run_event(run_id, &payload)?).await?;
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
fn error_object(failure: &Failure) -> ErrorObject {
    let (kind, title) = match failure.kind {
        StepErrorKind::PermissionDenied => ("authorization", "Authorization Error"),
        StepErrorKind::Expression => ("expression", "Expression Error"),
        StepErrorKind::TimedOut => ("timeout", "Timeout Error"),
        StepErrorKind::Failed | StepErrorKind::Cancelled | StepErrorKind::LoopCapReached => {
            ("runtime", "Runtime Error")
        }
    };
    ErrorObject {
        type_: Some(format!(
            "https://serverlessworkflow.io/spec/1.0.0/errors/{kind}"
        )),
        title: Some(title.to_owned()),
        detail: Some(failure.message.clone()),
        instance: Some(failure.path.clone()),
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
