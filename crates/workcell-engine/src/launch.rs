//! Starts harnesses and command steps in their sandbox.
//!
//! - `access`: file and directory access that does not follow a link a harness may have planted.
//! - `command`: the srt wrapping, `agent_launch` and the privilege drop.
//! - `env`: the builders of the child's environment.
//! - `error`: the session error type, the name checks and the path helpers.
//! - `git_guard`: protects `.git` before an agent step.
//! - `process`: the child process, its process group and how it is stopped.
//! - `profile`: the sandbox profiles and the hosts each may reach.
//! - `remove`: `remove_run` and `remove_run_as`.
//! - `session`: the session directory, `SessionDir`.
//! - `spec`: `LaunchSpec` and `SessionFile`.
//! - `srt`: the text of the srt settings.
//! - `workspace`: provisioning of the workspace directory.
//!
//! [`crate::acp`] keeps the protocol and re-exports the public names, except `git_guard` and
//! `harness_user_command`, which the crate root re-exports.

pub(crate) mod access;
pub(crate) mod command;
pub(crate) mod env;
pub(crate) mod error;
pub mod git_guard;
pub(crate) mod process;
pub(crate) mod profile;
pub(crate) mod remove;
pub(crate) mod session;
pub(crate) mod spec;
pub(crate) mod srt;
#[cfg(test)]
mod testing;
pub(crate) mod workspace;
