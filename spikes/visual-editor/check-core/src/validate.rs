//! The static checks the engine makes in `preflight`, before any step runs.
//!
//! COPIED from `crates/workcell-engine/src/engine.rs` (`validate` at line 2051, `check_target` at
//! line 2119, and the path helpers `task_path` at 1449, `nested_list_path` at 1541,
//! `for_pass_path` at 1527, `try_attempt_path` at 1473 and `catch_list_path` at 1504). The
//! function bodies are verbatim. The only change: the original returns `EngineError`, which also
//! holds event-log, executor and tokio variants. Here `ValidateError` holds the four variants the
//! function can produce, with the same messages.

use thiserror::Error;

use crate::model::{DurationError, FlowDirective, Task, TaskKind};

/// The four `EngineError` variants (`engine.rs:50-95`) that `validate` can return.
#[derive(Debug, Error)]
pub enum ValidateError {
    /// The workflow uses a construct this engine slice cannot execute yet.
    #[error("{path}: {construct} is not executable yet")]
    NotExecutableYet { path: String, construct: String },
    /// A `then` names a task at or before the task that jumps.
    #[error(
        "{path}: `then: {target}` jumps backward; only a later task in the same list can be a target"
    )]
    BackwardJump { path: String, target: String },
    /// A `wait` duration that cannot be turned into a time span the engine can sleep for.
    #[error("{path}: `wait` duration: {source}")]
    BadWaitDuration { path: String, source: DurationError },
    /// A `catch.retry.delay` that cannot be turned into a time span.
    #[error("{path}: `catch.retry.delay`: {source}")]
    BadRetryDelay { path: String, source: DurationError },
}

impl ValidateError {
    /// The document path the error points at.
    #[must_use]
    pub fn path(&self) -> &str {
        match self {
            Self::NotExecutableYet { path, .. }
            | Self::BackwardJump { path, .. }
            | Self::BadWaitDuration { path, .. }
            | Self::BadRetryDelay { path, .. } => path,
        }
    }
}

fn task_path(list_path: &str, index: usize, task: &Task) -> String {
    format!("{list_path}/{index}/{}", task.name)
}

fn nested_list_path(path: &str) -> String {
    format!("{path}/do")
}

fn try_attempt_path(path: &str, attempt: u32) -> String {
    format!("{path}/try/{attempt}/do")
}

fn catch_list_path(path: &str) -> String {
    format!("{path}/catch/do")
}

fn for_pass_path(path: &str, pass: usize) -> String {
    format!("{path}/for/{pass}/do")
}

/// Reject, anywhere in the tree, what this slice cannot execute: unsupported constructs, data flow
/// on switches, a `wait` duration that cannot be slept, and a `then` that does not jump forward.
pub fn validate(tasks: &[Task], list_path: &str) -> Result<(), ValidateError> {
    for (index, task) in tasks.iter().enumerate() {
        let path = task_path(list_path, index, task);
        let unsupported = |construct: String| ValidateError::NotExecutableYet {
            path: path.clone(),
            construct,
        };
        if let Some(FlowDirective::Task(target)) = &task.then {
            check_target(tasks, index, target, &path)?;
        }
        let has_data_flow =
            task.input_from.is_some() || task.output_as.is_some() || task.export_as.is_some();
        let construct = match &task.kind {
            TaskKind::AgentSession(_) | TaskKind::Set(_) => continue,
            TaskKind::Do(inner) => {
                validate(inner, &nested_list_path(&path))?;
                continue;
            }
            TaskKind::For(spec) => {
                validate(&spec.tasks, &for_pass_path(&path, 0))?;
                continue;
            }
            TaskKind::Wait(duration) => {
                std::time::Duration::try_from(duration).map_err(|source| {
                    ValidateError::BadWaitDuration {
                        path: path.clone(),
                        source,
                    }
                })?;
                continue;
            }
            TaskKind::Switch(cases) => {
                if has_data_flow {
                    return Err(unsupported(
                        "`input`, `output` or `export` on a switch task".to_owned(),
                    ));
                }
                for case in cases {
                    if let FlowDirective::Task(target) = &case.then {
                        check_target(tasks, index, target, &path)?;
                    }
                }
                continue;
            }
            TaskKind::Try(spec) => {
                validate(&spec.tasks, &try_attempt_path(&path, 0))?;
                if let Some(tasks) = &spec.catch.tasks {
                    validate(tasks, &catch_list_path(&path))?;
                }
                if let Some(delay) = spec.catch.retry.as_ref().and_then(|r| r.delay.as_ref()) {
                    std::time::Duration::try_from(delay).map_err(|source| {
                        ValidateError::BadRetryDelay {
                            path: path.clone(),
                            source,
                        }
                    })?;
                }
                continue;
            }
            TaskKind::Fork(_) => "fork",
            TaskKind::Listen(_) => "listen",
        };
        return Err(unsupported(format!("`{construct}`")));
    }
    Ok(())
}

/// A jump from the task at `index` must land on a later task of the same list.
fn check_target(
    tasks: &[Task],
    index: usize,
    target: &str,
    path: &str,
) -> Result<(), ValidateError> {
    let later = tasks
        .iter()
        .position(|task| task.name == target)
        .is_some_and(|at| at > index);
    if later {
        Ok(())
    } else {
        Err(ValidateError::BackwardJump {
            path: path.to_owned(),
            target: target.to_owned(),
        })
    }
}
