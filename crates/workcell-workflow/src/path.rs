//! Step paths: the identity of a task in a run.
//!
//! The event log stores these strings, and a resumed run looks its steps up by them. Changing what
//! any function here produces breaks existing logs.

use crate::model::Task;

/// The path of the top-level task list. A step's identity is its path, see [`task_path`].
pub const ROOT_LIST: &str = "/do";

/// The identity of the task at `index` of the list at `list_path`.
#[must_use]
pub fn task_path(list_path: &str, index: usize, task: &Task) -> String {
    format!("{list_path}/{index}/{}", task.name)
}

/// The list path of attempt `attempt` (0-based) of the guarded list of the `try` task at `path`.
#[must_use]
pub fn try_attempt_path(path: &str, attempt: u32) -> String {
    format!("{path}/try/{attempt}/do")
}

/// The list path of the `catch.do` tasks of the `try` task at `path`.
#[must_use]
pub fn catch_list_path(path: &str) -> String {
    format!("{path}/catch/do")
}

/// The list path of pass `pass` (0-based) of the `for` task at `path`.
#[must_use]
pub fn for_pass_path(path: &str, pass: usize) -> String {
    format!("{path}/for/{pass}/do")
}

/// The list path of the tasks inside the `do` task at `path`.
#[must_use]
pub fn nested_list_path(path: &str) -> String {
    format!("{path}/do")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_workflow;

    #[test]
    fn step_paths_have_exactly_these_strings() {
        let workflow = parse_workflow(
            "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\n\
             do:\n  - build:\n      set: { a: 1 }\n",
        )
        .unwrap();
        assert_eq!(ROOT_LIST, "/do");
        assert_eq!(task_path(ROOT_LIST, 2, &workflow.tasks[0]), "/do/2/build");
        assert_eq!(try_attempt_path("/do/0/t", 1), "/do/0/t/try/1/do");
        assert_eq!(catch_list_path("/do/0/t"), "/do/0/t/catch/do");
        assert_eq!(for_pass_path("/do/0/f", 3), "/do/0/f/for/3/do");
        assert_eq!(nested_list_path("/do/0/group"), "/do/0/group/do");
    }
}
