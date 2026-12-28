//! Failed steps and runs: how a failure is logged, and how a `try` catches it.

use serde_json::Value;
use workcell_workflow::path::{catch_list_path, try_attempt_path};

use super::containers::TryState;
use super::walk::{Frame, Next, RunCtx};
use super::{EngineError, LocalEngine, RunOutcome, run_event, step_event};
use crate::events::{CatchAction, CaughtFailure, ErrorCaught, ErrorObject, RunFailed, StepFailed};
use crate::executor::{StepError, StepErrorKind, StepExecutor};

/// A failed step on its way out of the walk: caught by a `try`, or ending the run.
pub(super) struct Failure {
    /// The path of the failed step.
    pub(super) path: String,
    pub(super) kind: StepErrorKind,
    pub(super) message: String,
    /// The status an HTTP step was answered with.
    pub(super) status: Option<u16>,
}

/// A failed step attempt as it is logged: the error, and what only an HTTP step records.
pub(super) struct StepFailure {
    pub(super) error: StepError,
    pub(super) status: Option<u16>,
    /// Whether a write may or may not have been carried out.
    pub(super) unknown: bool,
}

impl From<StepError> for StepFailure {
    fn from(error: StepError) -> Self {
        Self {
            error,
            status: None,
            unknown: false,
        }
    }
}

impl<X: StepExecutor> LocalEngine<X> {
    /// A step failed. The nearest `try` that is running its guarded list catches it (a failure in
    /// `catch.do` goes to an outer `try`): the stack is unwound to that list, the loop variables
    /// are restored to what they were at `try` entry, and then the guarded list runs again as the
    /// next attempt, or `catch.do` runs with `$error` bound. `$context` is left as it is. Without
    /// such a `try`, or when it has neither a retry left nor a `catch.do`, the run fails.
    /// Returns the outcome when the run failed.
    pub(super) async fn catch(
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
    pub(super) async fn end_run(
        &self,
        cx: &RunCtx<'_>,
        failure: Failure,
    ) -> Result<RunOutcome, EngineError> {
        self.fail_run(cx.run_id, Some(&failure.path), failure.message)
            .await
    }

    /// [`Self::fail_step`] as the walk's answer.
    pub(super) async fn abort_step<'a>(
        &self,
        cx: &RunCtx<'_>,
        path: &str,
        attempt: u32,
        failure: impl Into<StepFailure>,
    ) -> Result<Next<'a>, EngineError> {
        Ok(Next::Failed(
            self.fail_step(cx, path, attempt, failure).await?,
        ))
    }

    /// Log a failed step. The run is not failed yet: a `try` may catch the failure, see
    /// [`Self::catch`]. A failure a `try` caught in an earlier call is in the log already.
    pub(super) async fn fail_step(
        &self,
        cx: &RunCtx<'_>,
        path: &str,
        attempt: u32,
        failure: impl Into<StepFailure>,
    ) -> Result<Failure, EngineError> {
        let StepFailure {
            error: StepError { kind, message },
            status,
            unknown,
        } = failure.into();
        if !cx.state.caught.contains_key(path) {
            let payload = StepFailed {
                kind: Some(kind),
                message: Some(message.clone()),
                status,
                outcome: StepFailed::outcome_of(unknown),
            };
            self.append(step_event(cx.run_id, path, attempt, &payload)?)
                .await?;
        }
        Ok(Failure {
            path: path.to_owned(),
            kind,
            message,
            status,
        })
    }

    /// Log a failed run. `path` is the step that caused it, if a step did; otherwise the failure is
    /// the workflow's own (its `input.from` or `output.as`) and the outcome reports the path `/`.
    pub(super) async fn fail_run(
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

/// A failure at a step that has no failed step event: its output was recorded and a later
/// `output.as` or `export.as` broke. The walk's answer; the run is not failed yet, because a
/// `try` may catch it.
pub(super) fn abort_run<'a>(path: &str, message: String) -> Next<'a> {
    Next::Failed(Failure {
        path: path.to_owned(),
        kind: StepErrorKind::Expression,
        message,
        status: None,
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
    // `interrupted` is Workcell's own type, not one of the standard ones (ADR-0040, section 6).
    let (kind, title) = match failure.kind {
        StepErrorKind::PermissionDenied => ("authorization", "Authorization Error"),
        StepErrorKind::Expression => ("expression", "Expression Error"),
        StepErrorKind::TimedOut => ("timeout", "Timeout Error"),
        StepErrorKind::Interrupted => ("interrupted", "Interrupted Error"),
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
        status: failure.status,
    }
}
