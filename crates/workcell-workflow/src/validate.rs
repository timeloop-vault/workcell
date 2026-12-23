//! Static checks on a parsed workflow: what the engine cannot execute yet, and jumps and durations
//! that can never work. Checks that need engine configuration stay in the engine.

use thiserror::Error;

use crate::model::{Duration, DurationError, FlowDirective, Task, TaskKind, Workflow};
use crate::path::{
    ROOT_LIST, catch_list_path, for_pass_path, nested_list_path, task_path, try_attempt_path,
};

/// Why a parsed workflow cannot be run.
#[derive(Debug, Error)]
pub enum ValidateError {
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

    /// A `timeout.after` that cannot be turned into a time span the engine can wait for.
    #[error("{path}: `timeout.after` duration: {source}")]
    BadRunTimeout {
        /// Path of the `run` task.
        path: String,
        /// Why the duration cannot be used.
        source: DurationError,
    },

    /// A `timeout.after` of zero, which no command could meet.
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
}

/// Check the whole task tree of `workflow`.
///
/// # Errors
///
/// Returns the first [`ValidateError`] found, walking the tasks in document order.
pub fn validate(workflow: &Workflow) -> Result<(), ValidateError> {
    validate_list(&workflow.tasks, ROOT_LIST)
}

/// Reject, anywhere in the tree, what this slice cannot execute: unsupported constructs, data flow
/// on switches, a `wait` duration that cannot be slept, a `run` timeout that cannot be used, and a
/// `then` that does not jump forward.
fn validate_list(tasks: &[Task], list_path: &str) -> Result<(), ValidateError> {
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
                validate_list(inner, &nested_list_path(&path))?;
                continue;
            }
            TaskKind::For(spec) => {
                validate_list(&spec.tasks, &for_pass_path(&path, 0))?;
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
                validate_list(&spec.tasks, &try_attempt_path(&path, 0))?;
                if let Some(tasks) = &spec.catch.tasks {
                    validate_list(tasks, &catch_list_path(&path))?;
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
            TaskKind::Run(spec) => {
                if let Some(after) = &spec.timeout {
                    check_timeout(after, &path)?;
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

/// A command step's time limit must convert, and must leave the command some time.
fn check_timeout(after: &Duration, path: &str) -> Result<(), ValidateError> {
    let limit =
        std::time::Duration::try_from(after).map_err(|source| ValidateError::BadRunTimeout {
            path: path.to_owned(),
            source,
        })?;
    if limit.is_zero() {
        return Err(ValidateError::ZeroRunTimeout {
            path: path.to_owned(),
        });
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_workflow;

    fn check(tasks: &str) -> Result<(), ValidateError> {
        let yaml = format!(
            "document: {{ dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }}\ndo:\n{tasks}"
        );
        validate(&parse_workflow(&yaml).unwrap())
    }

    fn message(tasks: &str) -> String {
        check(tasks).unwrap_err().to_string()
    }

    #[test]
    fn a_workflow_the_engine_can_run_is_accepted() {
        check(
            "
  - a: { set: { x: 1 }, then: c }
  - b: { wait: PT1S }
  - c:
      for: { each: item, in: '${ [1] }' }
      do:
        - t:
            try:
              - s: { set: { y: 2 } }
            catch:
              retry: { limit: { attempt: { count: 1 } }, delay: PT1S }
              do:
                - r: { set: { z: 3 } }
",
        )
        .unwrap();
    }

    #[test]
    fn a_run_task_is_executable_with_and_without_a_timeout() {
        check(
            "
  - a: { run: { shell: { command: 'true' } } }
  - b: { run: { shell: { command: 'true' } }, timeout: { after: PT0.001S } }
",
        )
        .unwrap();
    }

    #[test]
    fn a_zero_run_timeout_is_refused() {
        for after in ["PT0S", "{ seconds: 0 }"] {
            let err = check(&format!(
                "  - a: {{ run: {{ shell: {{ command: x }} }}, timeout: {{ after: {after} }} }}\n"
            ))
            .unwrap_err();
            assert!(
                matches!(&err, ValidateError::ZeroRunTimeout { path } if path == "/do/0/a"),
                "{err:?}"
            );
        }
    }

    #[test]
    fn a_run_timeout_that_overflows_is_named_with_its_path() {
        let text = message(
            "
  - group:
      do:
        - t:
            run: { shell: { command: x } }
            timeout: { after: { days: 18446744073709551615 } }
",
        );
        assert!(
            text.starts_with("/do/0/group/do/0/t: `timeout.after` duration: "),
            "{text}"
        );
    }

    #[test]
    fn an_unsupported_construct_in_a_for_is_named_with_its_path() {
        let err = check(
            "
  - loop:
      for: { each: item, in: '${ [1] }' }
      do:
        - both:
            fork:
              branches:
                - a: { set: { x: 1 } }
",
        )
        .unwrap_err();
        assert!(matches!(
            &err,
            ValidateError::NotExecutableYet { path, construct }
                if path == "/do/0/loop/for/0/do/0/both" && construct == "`fork`"
        ));
    }

    #[test]
    fn a_backward_jump_in_a_try_is_named_with_its_path() {
        let err = check(
            "
  - guard:
      try:
        - first: { set: { x: 1 } }
        - second: { set: { x: 2 }, then: first }
      catch: { do: [ { r: { set: { z: 3 } } } ] }
",
        )
        .unwrap_err();
        assert!(matches!(
            &err,
            ValidateError::BackwardJump { path, target }
                if path == "/do/0/guard/try/0/do/1/second" && target == "first"
        ));
    }

    #[test]
    fn a_bad_wait_duration_in_a_catch_is_named_with_its_path() {
        let text = message(
            "
  - guard:
      try:
        - s: { set: { x: 1 } }
      catch:
        do:
          - pause: { wait: { days: 18446744073709551615 } }
",
        );
        assert!(
            text.starts_with("/do/0/guard/catch/do/0/pause: `wait` duration: "),
            "{text}"
        );
    }

    #[test]
    fn a_bad_retry_delay_in_a_nested_do_is_named_with_its_path() {
        let text = message(
            "
  - group:
      do:
        - guard:
            try:
              - s: { set: { x: 1 } }
            catch:
              retry: { limit: { attempt: { count: 1 } }, delay: { days: 18446744073709551615 } }
",
        );
        assert!(
            text.starts_with("/do/0/group/do/0/guard: `catch.retry.delay`: "),
            "{text}"
        );
    }
}
