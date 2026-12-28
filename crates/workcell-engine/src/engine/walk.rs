//! The walk of the task tree: visiting one task at a time and applying its flow directive.

use std::ops::Range;

use serde_json::{Value, json};
use workcell_workflow::path::{ROOT_LIST, nested_list_path, task_path, try_attempt_path};

use super::containers::{Container, LoopState, TryState};
use super::failure::Failure;
use super::http_step::held;
use super::scope::{Scope, resolve_field};
use super::{EngineError, LocalEngine, RunOutcome, step_event};
use crate::event_log::Event;
use crate::events::{ErrorObject, RunState, SkipReason, StepSkipped, StepStarted, read};
use crate::executor::{StepError, StepErrorKind, StepExecutor};
use crate::expr::{self, Site};
use crate::model::{FlowDirective, Task, TaskKind};

/// What the walk carries from one task to the next.
pub(super) struct RunCtx<'r> {
    pub(super) run_id: &'r str,
    /// The run input (`$workflow.input`).
    pub(super) input: &'r Value,
    /// The events of earlier calls for this run.
    pub(super) logged: &'r [Event],
    /// What the log said when the call began, kept up to date as the walk writes.
    pub(super) state: RunState,
    pub(super) scope: Scope,
    /// The raw input of the next task: the transformed output of the one before.
    pub(super) flowing: Value,
}

/// One task list the walk is inside.
pub(super) struct Frame<'a> {
    pub(super) tasks: &'a [Task],
    /// The identity prefix of the list's tasks, see [`task_path`].
    pub(super) path: String,
    /// The index of the next task to visit.
    pub(super) next: usize,
    /// The container task that owns the list. Its `output.as`, `export.as` and `then` apply when
    /// the list is finished, see [`LocalEngine::finish_container`].
    pub(super) owner: Option<Container<'a>>,
    /// Set when the list is one pass of a `for` loop: what to do when the pass is over.
    pub(super) pass_of: Option<LoopState<'a>>,
    /// Set when the list is an attempt of a `try` body, or its `catch.do` list.
    pub(super) try_of: Option<TryState<'a>>,
}

/// What a visited task asks the walk to do next.
pub(super) enum Next<'a> {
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
    pub(super) async fn walk(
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
                | TaskKind::Http(_)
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
                status: error.status,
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
            TaskKind::Http(call) => self.http_step(cx, task, path, call).await,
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
        // A held write is not evaluated again, so a broken `if` cannot hide it.
        if cx.state.completed.contains_key(path) || held(&cx.state, task, path) {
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
}

/// The next attempt number of a step that runs now.
pub(super) fn next_attempt(cx: &mut RunCtx<'_>, path: &str) -> u32 {
    let attempt = cx.state.attempts.get(path).copied().unwrap_or(0) + 1;
    cx.state.attempts.insert(path.to_owned(), attempt);
    attempt
}

/// Apply the task's `output.as` and `export.as` to its raw output: the transformed output becomes
/// the raw input of the next task, `$context` is replaced when the task exports, and the answer is
/// the task's own `then`. Used by leaf tasks and by finished containers alike.
pub(super) fn apply_flow(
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
pub(super) fn task_input(cx: &RunCtx<'_>, task: &Task) -> Result<Value, String> {
    match &task.input_from {
        None => Ok(cx.flowing.clone()),
        Some(spec) => resolve_field("input.from", spec, &cx.flowing, Site::TaskInput, &cx.scope),
    }
}
