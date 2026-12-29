//! The `call: http` step: at most one request per attempt, and no write sent again unprompted
//! (docs/adr/0040-http-step.md, sections 5 and 6).

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::failure::{Failure, StepFailure, abort_run};
use super::scope::{Scope, resolve_field};
use super::steps::{flow_after, oversized};
use super::walk::{Next, RunCtx, next_attempt, task_input};
use super::{EngineError, LocalEngine, step_event};
use crate::events::{HttpStarted, RunState, StepStarted};
use crate::executor::{StepError, StepExecutor};
use crate::expr::Site;
use crate::http::{
    HttpCheckError, HttpRequest, HttpResponse, Outcome, RequestError, SendError, no_route, send,
};
use crate::model::{HttpCall, HttpMethod, HttpOutput, NonSuccess, OnResume, Task, TaskKind};

const INTERRUPTED: &str = "the engine stopped while the call was in flight; its outcome is unknown \
                           and it is not sent again";

/// Whether the step is a write that must not be sent again: the log, as it was read, has it in
/// flight or failed with an unknown outcome.
pub(super) fn held(state: &RunState, task: &Task, path: &str) -> bool {
    let TaskKind::Http(call) = &task.kind else {
        return false;
    };
    is_write(call)
        && call.on_resume == OnResume::Hold
        && (state.unknown.contains_key(path) || state.in_flight.contains(path))
}

fn is_write(call: &HttpCall) -> bool {
    call.method != HttpMethod::Get
}

impl<X: StepExecutor> LocalEngine<X> {
    /// Run (or replay) an HTTP step.
    pub(super) async fn http_step<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        call: &HttpCall,
    ) -> Result<Next<'a>, EngineError> {
        if let Some(output) = cx.state.completed.get(path).cloned() {
            match task_input(cx, task) {
                Ok(input) => cx.scope.input = input,
                Err(message) => {
                    let message = format!("{path}: {message}");
                    return Ok(abort_run(path, message));
                }
            }
            return Ok(flow_after(cx, task, path, &output));
        }
        // Before any evaluation, so an evaluation error cannot hide an unknown outcome.
        if held(&cx.state, task, path) {
            return self.held_step(cx, path).await;
        }

        // `preflight` refused an HTTP step without a route.
        let Some(http) = &self.http else {
            return Err(EngineError::HttpRefused(HttpCheckError {
                path: path.to_owned(),
                source: no_route(&call.endpoint),
            }));
        };
        // `validate` converted this duration before the run started.
        let timeout = call
            .timeout
            .as_ref()
            .map(std::time::Duration::try_from)
            .transpose()
            .map_err(|source| EngineError::BadRunTimeout {
                path: path.to_owned(),
                source,
            })?
            .unwrap_or(http.default_timeout);
        let attempt = next_attempt(cx, path);
        let prepared = task_input(cx, task)
            .map_err(StepError::expression)
            .and_then(|input| {
                cx.scope.input = input;
                let mut resolved = resolve_call(call, &cx.scope)?;
                let request =
                    HttpRequest::new(&resolved, &http.routes).map_err(|error| refused(&error))?;
                request.path().clone_into(&mut resolved.path);
                Ok((resolved, request))
            });
        // A failed preparation logs the step as written.
        let logged = prepared.as_ref().map_or(call, |(resolved, _)| resolved);
        let started = StepStarted::Http(HttpStarted {
            call: logged,
            trust: http.routes.trust(&call.endpoint),
        });
        self.append(step_event(cx.run_id, path, attempt, &started)?)
            .await?;
        let request = match prepared {
            Ok((_, request)) => request,
            Err(failure) => return self.abort_step(cx, path, attempt, failure).await,
        };

        // The only send. `step_started` is in the log, so a stop from here on is seen on resume.
        let answer = send(&request, timeout).await;
        let (output, status) = match judge(call, answer) {
            Ok(result) => result,
            Err(failure) => return self.abort_step(cx, path, attempt, failure).await,
        };
        if let Some(error) = oversized(&output)? {
            let answered_error = (!(200..300).contains(&status)).then_some(status);
            let failure = StepFailure {
                error,
                status: answered_error,
                unknown: answered_error.is_none() && is_write(call),
            };
            return self.abort_step(cx, path, attempt, failure).await;
        }
        self.record_result(cx, path, attempt, &output).await?;
        Ok(flow_after(cx, task, path, &output))
    }

    /// The failure of a held write. One already recorded is raised again with no new event. One
    /// still in flight is recorded on the attempt that started it.
    async fn held_step<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        path: &str,
    ) -> Result<Next<'a>, EngineError> {
        if let Some(recorded) = cx.state.unknown.get(path) {
            return Ok(Next::Failed(Failure {
                path: path.to_owned(),
                kind: recorded.kind,
                message: recorded.message.clone(),
                status: recorded.status,
            }));
        }
        let attempt = cx.state.attempts.get(path).copied().unwrap_or_default();
        let failure = StepFailure {
            error: StepError::interrupted(INTERRUPTED),
            status: None,
            unknown: true,
        };
        self.abort_step(cx, path, attempt, failure).await
    }
}

/// The output and status of an answer that is a result, or how the step failed.
fn judge(
    call: &HttpCall,
    answer: Result<HttpResponse, SendError>,
) -> Result<(Value, u16), StepFailure> {
    let response = answer.map_err(|error| send_failure(call, &error))?;
    let status = response.status;
    if !response.is_success() && call.non_success == NonSuccess::Fail {
        let mut message = format!("the call was answered with status {status}");
        if let Some(excerpt) = response.error_excerpt().filter(|text| !text.is_empty()) {
            message = format!("{message}: {excerpt}");
        }
        return Err(StepFailure {
            error: StepError::failed(message),
            status: Some(status),
            unknown: false,
        });
    }
    let output = match call.output {
        HttpOutput::Content => response.body,
        HttpOutput::Response => json!({
            "status": status,
            "headers": response.headers,
            "body": response.body,
        }),
    };
    Ok((output, status))
}

/// How a call without a response failed.
fn send_failure(call: &HttpCall, error: &SendError) -> StepFailure {
    let message = match error {
        SendError::Connect { source, .. } => format!("{error}: {source}"),
        _ => error.to_string(),
    };
    let (status, unknown) = match error.outcome() {
        Outcome::NotSent => (None, false),
        Outcome::Unknown => (None, is_write(call)),
        Outcome::Answered(status) => (Some(status), false),
    };
    // An answered error status wins over a body that did not arrive in time.
    let error = if status.is_none() && error.is_timeout() {
        StepError::timed_out(message)
    } else {
        StepError::failed(message)
    };
    StepFailure {
        error,
        status,
        unknown,
    }
}

/// A request that could not be built: a value of the wrong type is the expression's fault.
fn refused(error: &RequestError) -> StepError {
    match error {
        RequestError::PathValue { .. } | RequestError::QueryValue { .. } => {
            StepError::expression(error.to_string())
        }
        RequestError::Refused(_)
        | RequestError::Operation(_)
        | RequestError::BodyTooLarge { .. } => StepError::failed(error.to_string()),
    }
}

/// The call with every expression of `metadata.path`, `with.query` and `with.body` evaluated.
fn resolve_call(call: &HttpCall, scope: &Scope) -> Result<HttpCall, StepError> {
    let mut resolved = call.clone();
    resolved.path_values = resolve_values("metadata.path", &call.path_values, scope)?;
    resolved.query = resolve_values("with.query", &call.query, scope)?;
    if let Some(body) = &mut resolved.body {
        resolve_body("with.body", body, scope)?;
    }
    Ok(resolved)
}

fn resolve_values(
    field: &str,
    values: &BTreeMap<String, Value>,
    scope: &Scope,
) -> Result<BTreeMap<String, Value>, StepError> {
    values
        .iter()
        .map(|(name, value)| {
            let value = evaluate(&format!("{field}.{name}"), value, scope)?;
            Ok((name.clone(), value))
        })
        .collect()
}

fn evaluate(field: &str, value: &Value, scope: &Scope) -> Result<Value, StepError> {
    resolve_field(field, value, &scope.input, Site::TaskDefinition, scope)
        .map_err(StepError::expression)
}

/// Evaluate the body in place. Its objects and arrays are the workflow's own, so an expression
/// may give only a plain value or an array of them: data fills a field and never adds one.
fn resolve_body(field: &str, value: &mut Value, scope: &Scope) -> Result<(), StepError> {
    match value {
        Value::Object(map) => map
            .iter_mut()
            .try_for_each(|(key, item)| resolve_body(&format!("{field}.{key}"), item, scope)),
        Value::Array(items) => items
            .iter_mut()
            .enumerate()
            .try_for_each(|(index, item)| resolve_body(&format!("{field}[{index}]"), item, scope)),
        Value::String(_) => {
            let evaluated = evaluate(field, value, scope)?;
            let plain = |value: &Value| !value.is_array() && !value.is_object();
            let allowed = match &evaluated {
                Value::Array(items) => items.iter().all(plain),
                other => plain(other),
            };
            if !allowed {
                return Err(StepError::expression(format!(
                    "expression in `{field}` must yield a string, a number, a boolean, null or \
                     an array of those"
                )));
            }
            *value = evaluated;
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}
