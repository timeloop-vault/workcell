//! The steps that do work or make a decision: agent, command, `wait`, `set` and `switch`.

use std::sync::Arc;

use serde_json::{Value, json};

use super::failure::abort_run;
use super::scope::{resolve_command, resolve_field, resolve_text};
use super::walk::{Next, RunCtx, apply_flow, next_attempt, task_input};
use super::{EngineError, LocalEngine, step_event};
use crate::command::CommandRequest;
use crate::event_log::{Event, EventKind, EventLog, NewEvent};
use crate::events::{StepCompleted, StepStarted, SwitchDecision, read};
use crate::executor::{
    EmitFuture, EventSink, StepError, StepEvents, StepEventsError, StepExecutor, StepRequest,
};
use crate::expr::{self, Site};
use crate::model::{AgentSession, Duration, FlowDirective, RunShell, SwitchCase, Task};

impl<X: StepExecutor> LocalEngine<X> {
    /// Run (or replay) an agent step.
    pub(super) async fn agent_step<'a>(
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
    pub(super) async fn command_step<'a>(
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
    pub(super) async fn wait_step<'a>(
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
    pub(super) async fn set_step<'a>(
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
    pub(super) async fn switch_step<'a>(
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
        if let Some(failure) = oversized(output)? {
            return Ok(Some(self.abort_step(cx, path, attempt, failure).await?));
        }
        self.record_result(cx, path, attempt, output).await?;
        Ok(None)
    }

    /// Record a step's output, whose size [`oversized`] has passed.
    pub(super) async fn record_result(
        &self,
        cx: &mut RunCtx<'_>,
        path: &str,
        attempt: u32,
        output: &Value,
    ) -> Result<(), EngineError> {
        let payload = StepCompleted {
            output: Some(output.clone()),
        };
        self.append(step_event(cx.run_id, path, attempt, &payload)?)
            .await?;
        cx.state.completed.insert(path.to_owned(), output.clone());
        Ok(())
    }
}

/// The failure of a step result that is too large to record.
pub(super) fn oversized(output: &Value) -> Result<Option<StepError>, serde_json::Error> {
    let size = serde_json::to_vec(output)?.len();
    Ok((size > MAX_STEP_RESULT_BYTES).then(|| {
        StepError::failed(format!(
            "the step result is {size} bytes, over the limit of {MAX_STEP_RESULT_BYTES} bytes"
        ))
    }))
}

/// After a step: `output.as`, then `export.as`, then the task's own `then`.
pub(super) fn flow_after<'a>(
    cx: &mut RunCtx<'_>,
    task: &Task,
    path: &str,
    output: &Value,
) -> Next<'a> {
    match apply_flow(cx, task, output) {
        Ok(directive) => Next::Directive(directive),
        Err(message) => abort_run(path, format!("{path}: {message}")),
    }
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
