//! The checks on command steps before a run writes anything.

use workcell_workflow::path::{
    catch_list_path, for_pass_path, nested_list_path, task_path, try_attempt_path,
};

use super::EngineError;
use crate::command::{CommandRunner, is_reserved_env_name};
use crate::config::SandboxConfig;
use crate::model::{SandboxProfile, Task, TaskKind};

/// Check every `run` task in the tree before anything is written: there is a workspace to run it
/// in, its `environment` sets no reserved name, and a `forge-git` profile has a git route and a
/// sandbox. `validate` already refused `fork`. `commands` is `None` without a workspace.
pub(super) fn check_command_steps(
    tasks: &[Task],
    list_path: &str,
    commands: Option<&CommandRunner>,
) -> Result<(), EngineError> {
    let check = |tasks, list_path: &str| check_command_steps(tasks, list_path, commands);
    for (index, task) in tasks.iter().enumerate() {
        let path = task_path(list_path, index, task);
        match &task.kind {
            TaskKind::Run(run) => {
                let Some(runner) = commands else {
                    return Err(EngineError::NoWorkspace { path });
                };
                match run.profile {
                    SandboxProfile::Workspace => {}
                    SandboxProfile::ForgeGit => {
                        if matches!(runner.environment().sandbox, SandboxConfig::None {}) {
                            return Err(EngineError::ForgeGitWithoutSandbox { path });
                        }
                        if !runner.has_git_route() {
                            return Err(EngineError::NoGitRoute { path });
                        }
                    }
                }
                if let Some(name) = run.environment.keys().find(|n| is_reserved_env_name(n)) {
                    return Err(EngineError::ReservedEnvName {
                        path,
                        name: name.clone(),
                    });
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
