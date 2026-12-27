//! Pod mode's unit: the one pod of the bed, and the steps that make it (O6, E7).

use std::io::Write;
use std::path::Path;

use crate::container::PROGRAM;
use crate::kube::{self, POD};
use crate::manifest::{self, ManifestError};
use crate::runner::{Cmd, RunError, Runner, Stdin};
use crate::settings::Settings;
use crate::teardown::say;

/// Why the pod cannot be made.
#[derive(Debug, thiserror::Error)]
pub enum PodError {
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error(transparent)]
    Run(#[from] RunError),
    #[error("pod {POD} is not Ready")]
    NotReady,
}

/// The command that runs the unit's program in the pod. Its arguments follow.
#[must_use]
pub fn exec() -> Cmd {
    kube::kubectl(["exec", "-i", POD, "--", PROGRAM])
}

/// Creates the pod from the manifest of `repo` and waits until it is Ready. If it does not get
/// there, the end of `describe pod` goes to `out`.
///
/// # Errors
///
/// The manifest cannot be had, the pod cannot be created or is not Ready, or a stop signal
/// interrupted a command.
pub fn create(
    repo: &Path,
    settings: &Settings,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> Result<(), PodError> {
    let manifest = manifest::read(repo, settings)?;
    // `create`, never `apply`: a pod that appeared meanwhile is never overwritten.
    let create = kube::kubectl(["create", "-f", "-"]);
    runner.check(&create.stdin(Stdin::new(manifest)))?;
    let pod = format!("pod/{POD}");
    let wait = kube::kubectl(["wait", "--for=condition=Ready", &pod, "--timeout=300s"]);
    match runner.check(&wait) {
        Ok(_) => {
            say(out, format_args!("pod {POD} is Ready"));
            Ok(())
        }
        Err(RunError::Failed { .. }) => {
            kube::describe_tail(&["pod", POD], 30, runner, out)?;
            Err(PodError::NotReady)
        }
        Err(e) => Err(e.into()),
    }
}
