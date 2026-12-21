//! The engine: runs a workflow to an outcome and records it in the event log. See
//! docs/adr/0007-own-minimal-workflow-engine.md.

use std::collections::BTreeMap;
use std::future::Future;
use std::ops::Range;
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Value, json};
use thiserror::Error;

use crate::event_log::{Event, EventKind, EventLog, EventLogError, NewEvent};
use crate::executor::{
    EmitFuture, EventSink, StepError, StepEvents, StepEventsError, StepExecutor, StepRequest,
};
use crate::expr::{self, Site};
use crate::model::{AgentSession, FlowDirective, SwitchCase, Task, TaskKind, Workflow};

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

/// An in-process engine that runs tasks through a [`StepExecutor`].
///
/// It walks the task tree at run time, one task at a time, and executes agent steps, `set` and
/// `switch` tasks and nested `do` lists, with `if` and `then`. See
/// docs/adr/0027-conditional-control-flow.md. Every other construct is rejected with
/// [`EngineError::NotExecutableYet`] before anything is written.
///
/// There is no guard against two concurrent `run` calls for the same run id here. The caller must
/// not make them; [`crate::RunRegistry`] is the guard for the control plane.
#[derive(Debug)]
pub struct LocalEngine<X> {
    log: EventLog,
    executor: X,
}

impl<X: StepExecutor> LocalEngine<X> {
    /// Create an engine that records to `log` and runs steps with `executor`.
    pub fn new(log: EventLog, executor: X) -> Self {
        Self { log, executor }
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

    /// Tell the executor the run has completed.
    async fn clean_up(&self, run_id: &str) {
        // Best effort: the run is already complete in the log, so a clean-up failure must not
        // fail it, and the engine has no logging. The next call for this run tries again.
        let _ = self.executor.run_finished(run_id).await;
    }
}

impl<X: StepExecutor> Engine for LocalEngine<X> {
    fn preflight(&self, workflow: &Workflow) -> Result<(), EngineError> {
        validate(&workflow.tasks, "/do")?;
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

        let mut scope = Scope {
            workflow: json!({ "id": run_id, "input": input }),
            task: Value::Null,
            context: Value::Null,
            input: Value::Null,
            output: Value::Null,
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
    /// The `do` task that owns the list. Its `then` applies when the list is finished.
    owner: Option<&'a Task>,
}

/// What a visited task asks the walk to do next.
enum Next<'a> {
    /// The task is done (or passed over): apply this flow directive.
    Directive(FlowDirective),
    /// Enter the task list of a `do` task.
    Descend(&'a [Task]),
    /// The run failed; this is its outcome.
    Failed(RunOutcome),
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
        }];
        while let Some(top) = stack.last_mut() {
            let index = top.next;
            let list = top.tasks;
            let Some(task) = list.get(index) else {
                // The list is finished: the owning `do`'s own `then` applies now.
                let Some(done) = stack.pop() else { break };
                if let Some(owner) = done.owner {
                    let at = stack
                        .last()
                        .map_or(0, |parent| parent.next.saturating_sub(1));
                    let directive = owner.then.clone().unwrap_or(FlowDirective::Continue);
                    self.apply_directive(cx, &mut stack, &directive, at).await?;
                }
                continue;
            };
            let path = task_path(&top.path, index, task);
            top.next = index + 1;
            match self.visit(cx, task, &path).await? {
                Next::Failed(outcome) => return Ok(Some(outcome)),
                Next::Descend(inner) => stack.push(Frame {
                    tasks: inner,
                    path: nested_list_path(&path),
                    next: 0,
                    owner: Some(task),
                }),
                Next::Directive(directive) => {
                    self.apply_directive(cx, &mut stack, &directive, index)
                        .await?;
                }
            }
        }
        Ok(None)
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
        match &task.kind {
            TaskKind::AgentSession(call) => self.agent_step(cx, task, path, call).await,
            TaskKind::Set(value) => self.set_step(cx, task, path, value).await,
            TaskKind::Switch(cases) => self.switch_step(cx, task, path, cases).await,
            TaskKind::Do(inner) => Ok(Next::Descend(inner)),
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
                self.append(step_event(
                    cx.run_id,
                    path,
                    attempt,
                    EventKind::StepStarted,
                    json!({ "if": condition }),
                ))
                .await?;
                let failure = StepError::failed(message);
                Ok(Some(
                    self.abort_step(cx.run_id, path, attempt, failure).await?,
                ))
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
                return self.abort_run(cx.run_id, path, message).await;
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
                    .abort_step(cx.run_id, path, attempt, StepError::failed(message))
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
                Err(failure) => return self.abort_step(cx.run_id, path, attempt, failure).await,
            };
            if let Some(failed) = self.store_result(cx, path, attempt, &done.output).await? {
                return Ok(failed);
            }
            done.output
        };
        self.flow_after(cx, task, path, &output).await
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
                    return self.abort_run(cx.run_id, path, message).await;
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
                        .abort_step(cx.run_id, path, attempt, StepError::failed(message))
                        .await;
                }
            };
            if let Some(failed) = self.store_result(cx, path, attempt, &output).await? {
                return Ok(failed);
            }
            output
        };
        self.flow_after(cx, task, path, &output).await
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
                    .abort_step(cx.run_id, path, attempt, StepError::failed(message))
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
            return Ok(Some(
                self.abort_step(cx.run_id, path, attempt, failure).await?,
            ));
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

    /// After a step: `output.as`, then `export.as`, then the task's own `then`.
    async fn flow_after<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &Task,
        path: &str,
        output: &Value,
    ) -> Result<Next<'a>, EngineError> {
        match cx
            .scope
            .output_flow(task.output_as.as_ref(), task.export_as.as_ref(), output)
        {
            Ok((next, context)) => {
                cx.flowing = next;
                if let Some(context) = context {
                    cx.scope.context = context;
                }
                let directive = task.then.clone().unwrap_or(FlowDirective::Continue);
                Ok(Next::Directive(directive))
            }
            Err(message) => {
                let message = format!("{path}: {message}");
                self.abort_run(cx.run_id, path, message).await
            }
        }
    }

    /// [`Self::fail_step`] as the walk's answer.
    async fn abort_step<'a>(
        &self,
        run_id: &str,
        path: &str,
        attempt: u32,
        failure: StepError,
    ) -> Result<Next<'a>, EngineError> {
        Ok(Next::Failed(
            self.fail_step(run_id, path, attempt, failure).await?,
        ))
    }

    /// [`Self::fail_run`] at a step, as the walk's answer.
    async fn abort_run<'a>(
        &self,
        run_id: &str,
        path: &str,
        message: String,
    ) -> Result<Next<'a>, EngineError> {
        Ok(Next::Failed(
            self.fail_run(run_id, Some(path), message).await?,
        ))
    }

    /// Log a failed step and the failed run, and report the outcome.
    async fn fail_step(
        &self,
        run_id: &str,
        path: &str,
        attempt: u32,
        failure: StepError,
    ) -> Result<RunOutcome, EngineError> {
        let StepError { kind, message } = failure;
        self.append(step_event(
            run_id,
            path,
            attempt,
            EventKind::StepFailed,
            json!({ "kind": kind, "message": message }),
        ))
        .await?;
        self.fail_run(run_id, Some(path), message).await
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

/// The path of the top-level task list. A step's identity is its path, see [`task_path`].
const ROOT_LIST: &str = "/do";

/// The identity of the task at `index` of the list at `list_path`. The one place a step's path is
/// built, so a later per-pass component for loops has one home.
fn task_path(list_path: &str, index: usize, task: &Task) -> String {
    format!("{list_path}/{index}/{}", task.name)
}

/// The list path of the tasks inside the `do` task at `path`.
fn nested_list_path(path: &str) -> String {
    format!("{path}/do")
}

/// The next attempt number of a step that runs now.
fn next_attempt(cx: &mut RunCtx<'_>, path: &str) -> u32 {
    let attempt = cx.state.attempts.get(path).copied().unwrap_or(0) + 1;
    cx.state.attempts.insert(path.to_owned(), attempt);
    attempt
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
}

impl Scope {
    /// The variables that exist at `site`, with their values.
    fn vars(&self, site: Site) -> Vec<(&'static str, Value)> {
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
            .collect()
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

/// Reject, anywhere in the tree, what this slice cannot execute: unsupported constructs, data flow
/// on containers and switches, and a `then` that does not jump forward.
fn validate(tasks: &[Task], list_path: &str) -> Result<(), EngineError> {
    for (index, task) in tasks.iter().enumerate() {
        let path = task_path(list_path, index, task);
        let unsupported = |construct: String| EngineError::NotExecutableYet {
            path: path.clone(),
            construct,
        };
        if let Some(FlowDirective::Task(target)) = &task.then {
            check_target(tasks, index, target, &path)?;
        }
        let has_data_flow =
            task.input_from.is_some() || task.output_as.is_some() || task.export_as.is_some();
        let flow_refused = || {
            unsupported("`input`, `output` or `export` on a container or switch task".to_owned())
        };
        let construct = match &task.kind {
            TaskKind::AgentSession(_) | TaskKind::Set(_) => continue,
            TaskKind::Do(inner) => {
                if has_data_flow {
                    return Err(flow_refused());
                }
                validate(inner, &nested_list_path(&path))?;
                continue;
            }
            TaskKind::Switch(cases) => {
                if has_data_flow {
                    return Err(flow_refused());
                }
                for case in cases {
                    if let FlowDirective::Task(target) = &case.then {
                        check_target(tasks, index, target, &path)?;
                    }
                }
                continue;
            }
            TaskKind::Fork(_) => "fork",
            TaskKind::For(_) => "for",
            TaskKind::Listen(_) => "listen",
            TaskKind::Wait(_) => "wait",
            TaskKind::Try(_) => "try",
        };
        return Err(unsupported(format!("`{construct}`")));
    }
    Ok(())
}

/// A jump from the task at `index` must land on a later task of the same list.
fn check_target(tasks: &[Task], index: usize, target: &str, path: &str) -> Result<(), EngineError> {
    let later = tasks
        .iter()
        .position(|task| task.name == target)
        .is_some_and(|at| at > index);
    if later {
        Ok(())
    } else {
        Err(EngineError::BackwardJump {
            path: path.to_owned(),
            target: target.to_owned(),
        })
    }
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
        let yaml = format!("{HEAD}{}  - w:\n      wait: PT1S\n", agent("one"));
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
        assert_eq!(events[2].payload["kind"], json!("failed"));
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
    async fn data_flow_keys_on_a_do_task_are_refused() {
        let w = parse_workflow(&format!(
            "{HEAD}  - group:\n      do:\n        - one:\n            call: \
             agent-session:1.0.0@default\n            with: {{ agent: a, prompt: p, cwd: /work }}\n\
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
