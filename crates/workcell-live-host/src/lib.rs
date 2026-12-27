//! The host side of the live end-to-end bed (ADR-0039, `docs/live-bed-host-program.md`).
//!
//! It runs as root on the Docker host and holds no check logic: `workcell-live-checks` in the unit
//! judges every check. It only runs on Linux; elsewhere this library is empty.
#![cfg(unix)]

pub mod apparmor;
pub mod archive;
pub mod check_run;
pub mod commands;
pub mod container;
pub mod docker;
mod files;
pub mod image_run;
pub mod import;
pub mod kube;
pub mod manifest;
pub mod paths;
pub mod pod;
pub mod pod_commands;
pub mod runner;
pub mod seccomp;
pub mod secrets;
pub mod settings;
mod shared;
pub mod signal;
pub mod stage;
pub mod system;
pub mod teardown;
pub mod token_copy;
pub mod work;

/// A claim on a thing on the host has four answers. Only `Ours` allows deleting, replacing or
/// unloading it, and there is no force setting. The strings say why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim<T> {
    /// It is not there: nothing to do.
    Absent,
    /// The proof holds.
    Ours(T),
    /// It is there and no record or label proves it ours. It is left alone, the output says so,
    /// and that alone fails no command.
    Foreign(String),
    /// The tool gave no answer. It is left alone, the records are kept and the exit code is not
    /// zero.
    Unknown(String),
}
