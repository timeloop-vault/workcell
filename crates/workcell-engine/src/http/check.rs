//! What a `call: http` task may ask for, given the engine config.

use thiserror::Error;
use workcell_workflow::path::{
    catch_list_path, for_pass_path, nested_list_path, task_path, try_attempt_path,
};

use crate::config::{FORGE, ForgeApiConfig, ForgeMethod, ForgeOperation, HttpRoutes};
use crate::model::{HttpCall, HttpMethod, Task, TaskKind};

/// The header a workflow may set without the operator listing it.
const ACCEPT: &str = "accept";

/// Why a call is not allowed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CallRefused {
    /// The name is neither `forge` nor a configured endpoint.
    #[error("unknown endpoint name `{name}`")]
    UnknownEndpoint {
        /// The name the workflow used.
        name: String,
    },

    /// The engine config has no forge API route.
    #[error("endpoint `forge` needs `forge_api` in the engine config")]
    NoForgeApi,

    /// No listed operation has this method and path template.
    #[error("`{method} {path}` is not a listed operation of endpoint `{endpoint}`")]
    UnlistedOperation {
        /// The call's endpoint name.
        endpoint: String,
        /// The call's method.
        method: ForgeMethod,
        /// The call's path template.
        path: String,
    },

    /// A header that is neither `accept` nor listed. The value is left out.
    #[error("header `{name}` is not allowed for endpoint `{endpoint}`")]
    UnlistedHeader {
        /// The call's endpoint name.
        endpoint: String,
        /// The header's name.
        name: String,
    },
}

/// Why the endpoint `name` has no route.
pub(crate) fn no_route(name: &str) -> CallRefused {
    if name == FORGE {
        CallRefused::NoForgeApi
    } else {
        CallRefused::UnknownEndpoint {
            name: name.to_owned(),
        }
    }
}

/// A `call: http` task that a run must not start with.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{path}: {source}")]
pub struct HttpCheckError {
    /// Path of the `call: http` task.
    pub path: String,
    /// Why the call is not allowed.
    pub source: CallRefused,
}

/// Check every `call: http` task in the tree, before a run writes anything. `validate` already
/// refused `fork`.
///
/// # Errors
///
/// Returns an [`HttpCheckError`] for the first call that is not allowed.
pub fn check_http_calls(
    tasks: &[Task],
    list_path: &str,
    routes: &HttpRoutes,
) -> Result<(), HttpCheckError> {
    let check = |tasks, list_path: &str| check_http_calls(tasks, list_path, routes);
    for (index, task) in tasks.iter().enumerate() {
        let path = task_path(list_path, index, task);
        match &task.kind {
            TaskKind::Http(call) => {
                if let Err(source) = check_call(call, routes) {
                    return Err(HttpCheckError { path, source });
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

/// The rules of one call: the only place they live. Returns the route and the operation it uses.
pub(super) fn check_call<'a>(
    call: &HttpCall,
    routes: &'a HttpRoutes,
) -> Result<(&'a ForgeApiConfig, &'a ForgeOperation), CallRefused> {
    let api = routes
        .route(&call.endpoint)
        .ok_or_else(|| no_route(&call.endpoint))?;
    let method = match call.method {
        HttpMethod::Get => ForgeMethod::Get,
        HttpMethod::Post => ForgeMethod::Post,
        HttpMethod::Patch => ForgeMethod::Patch,
        HttpMethod::Put => ForgeMethod::Put,
        HttpMethod::Delete => ForgeMethod::Delete,
    };
    // Templates are compared as strings, so placeholder names count.
    let operation = api
        .operations
        .iter()
        .find(|o| o.method == method && o.path == call.path)
        .ok_or_else(|| CallRefused::UnlistedOperation {
            endpoint: call.endpoint.clone(),
            method,
            path: call.path.clone(),
        })?;
    // The operator's header names are not checked again here: ADR-0040 gives that to the
    // generator.
    let allowed = |name: &str| {
        name.eq_ignore_ascii_case(ACCEPT)
            || api.headers.iter().any(|h| h.eq_ignore_ascii_case(name))
    };
    if let Some(name) = call.headers.keys().find(|name| !allowed(name)) {
        return Err(CallRefused::UnlistedHeader {
            endpoint: call.endpoint.clone(),
            name: name.clone(),
        });
    }
    Ok((api, operation))
}

#[cfg(test)]
mod tests;
