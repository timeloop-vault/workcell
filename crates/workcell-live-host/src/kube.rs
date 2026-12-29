//! The k3s cluster of this host, and the bed's pod and Secret in it (R9, O6, S5).
//!
//! An object is ours by its label.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::Claim;
use crate::docker::{LABEL_KEY, label_value};
use crate::runner::{Cmd, RunError, Runner, Stdin};
use crate::secrets::{CI_START, FORGE_API, FORGE_BASIC, Token};
use crate::settings::Bed;
use crate::teardown::{Outcome, say};
use crate::token_copy::STATE;
use crate::work::WorkDir;

/// The name of the bed's pod.
pub const POD: &str = "wce2e";

/// The name of the bed's Secret.
pub const SECRET: &str = "wce2e-model-token";

/// A command for the k3s of this host: the only place that builds a cluster command. The flags
/// beat `KUBECONFIG`, the file's current context and its namespace (R9). Without the file the
/// command fails; it does not fall back to another cluster.
#[must_use]
pub fn kubectl(args: impl IntoIterator<Item = impl Into<OsString>>) -> Cmd {
    Cmd::new("k3s")
        .args([
            "kubectl",
            "--kubeconfig=/etc/rancher/k3s/k3s.yaml",
            "--context=default",
            "--namespace=default",
        ])
        .args(args)
}

/// An object of the bed in the cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Object {
    Pod,
    Secret,
}

impl Object {
    #[must_use]
    pub fn kind(self) -> &'static str {
        match self {
            Self::Pod => "pod",
            Self::Secret => "secret",
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Pod => POD,
            Self::Secret => SECRET,
        }
    }
}

/// The proof that an object is ours. Only this module can make one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owned {
    object: Object,
}

/// Why the cluster or an object in it cannot be had.
#[derive(Debug, thiserror::Error)]
pub enum KubeError {
    #[error("{0}")]
    Foreign(String),
    #[error("{0}")]
    Unknown(String),
    #[error(transparent)]
    Run(#[from] RunError),
    #[error("cannot use {}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("node is not Ready")]
    NotReady,
}

/// The stdout of a captured command that exits with 0.
fn read(runner: &mut dyn Runner, cmd: &Cmd) -> Result<String, RunError> {
    let stdout = runner.check(cmd)?;
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

/// Whether any pod of the cluster names `profile` as its seccomp profile.
///
/// # Errors
///
/// The cluster cannot be asked.
pub fn seccomp_in_use(profile: &str, runner: &mut dyn Runner) -> Result<bool, RunError> {
    let format = "jsonpath={..localhostProfile}";
    let get = kubectl(["get", "pods", "--all-namespaces", "-o", format]).capture();
    let used = read(runner, &get)?;
    Ok(used.split_whitespace().any(|word| word == profile))
}

/// Whose is `object`? Changes nothing.
#[must_use]
pub fn claim(object: Object, runner: &mut dyn Runner) -> Claim<Owned> {
    let (kind, name) = (object.kind(), object.name());
    let key = LABEL_KEY.replace('.', "\\.");
    let format = format!("jsonpath={{.metadata.uid}} {{.metadata.labels.{key}}}");
    let get = kubectl(["get", kind, name, "--ignore-not-found", "-o", &format]).capture();
    let text = match read(runner, &get) {
        Ok(text) => text,
        Err(e) => {
            return Claim::Unknown(format!("cannot ask the cluster about {kind} {name}: {e}"));
        }
    };
    if text.is_empty() {
        return Claim::Absent;
    }
    match text.split_once(' ') {
        Some((uid, label)) if !uid.is_empty() => {
            if label == label_value(Bed::Pod) {
                Claim::Ours(Owned { object })
            } else {
                Claim::Foreign(format!(
                    "a {kind} named {name} exists and was not made by this bed"
                ))
            }
        }
        _ => Claim::Unknown(format!("the cluster gave no uid for {kind} {name}")),
    }
}

fn delete(owned: &Owned, runner: &mut dyn Runner) -> Result<(), RunError> {
    let (kind, name) = (owned.object.kind(), owned.object.name());
    let cmd = kubectl(["delete", kind, name, "--ignore-not-found", "--wait=true"]);
    runner.check(&cmd.capture())?;
    Ok(())
}

/// Removes `object` if it is ours.
pub fn remove(object: Object, runner: &mut dyn Runner) -> Outcome {
    let (kind, name) = (object.kind(), object.name());
    match claim(object, runner) {
        Claim::Absent => Outcome::Nothing(format!("no {kind} {name}")),
        Claim::Foreign(why) => Outcome::LeftAlone(why),
        Claim::Unknown(why) => Outcome::Failed(why),
        Claim::Ours(owned) => match delete(&owned, runner) {
            Ok(()) => Outcome::Done(format!("removed {kind} {name}")),
            Err(e) => Outcome::Failed(format!("could not remove {kind} {name}: {e}")),
        },
    }
}

/// Makes the Secret anew from `token`. It is created with its labels in one request, so there is
/// never a Secret of ours without them. The token state is recorded first (E5).
///
/// # Errors
///
/// The Secret is not ours or that cannot be told, the old one cannot be removed, the record cannot
/// be written, or the Secret cannot be created.
pub fn create_secret(
    token: &Token,
    work: &WorkDir,
    runner: &mut dyn Runner,
) -> Result<(), KubeError> {
    match claim(Object::Secret, runner) {
        Claim::Absent => {}
        Claim::Ours(owned) => delete(&owned, runner)?,
        Claim::Foreign(why) => return Err(KubeError::Foreign(why)),
        Claim::Unknown(why) => return Err(KubeError::Unknown(why)),
    }
    let state = token.state.as_str();
    let path = work.path().join(STATE);
    fs::write(&path, format!("{state}\n")).map_err(|source| KubeError::Io { path, source })?;
    // Every value put in is a constant or base64, so none needs escaping.
    let manifest = Stdin::new(format!(
        r#"{{"apiVersion":"v1","kind":"Secret","metadata":{{"name":"{SECRET}","labels":{{"{LABEL_KEY}":"{label}","workcell-e2e/token":"{state}"}}}},"type":"Opaque","data":{{"token":"{token}","forge-basic":"{forge}","forge-api":"{api}","ci-start":"{ci}"}}}}"#,
        label = label_value(Bed::Pod),
        token = STANDARD.encode(token.secret.expose()),
        // Base64 of its own already, and the gateway wants it so: the file must hold it as it is.
        forge = STANDARD.encode(FORGE_BASIC),
        // The file must hold the constant as it is, so it is encoded once more too.
        api = STANDARD.encode(FORGE_API),
        ci = STANDARD.encode(CI_START),
    ));
    // `create`, never `apply`: that would copy the value into an annotation. So would a saved
    // config, which the user's kubectl preferences can turn on.
    let create = kubectl(["create", "--save-config=false", "-f", "-"]);
    runner.check(&create.stdin(manifest).capture())?;
    Ok(())
}

/// Shows the last `count` lines of `describe` of `what`. A failure other than a stop is ignored,
/// as the caller has its own.
pub(crate) fn describe_tail(
    what: &[&str],
    count: usize,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> Result<(), RunError> {
    match read(runner, &kubectl(["describe"]).args(what).capture()) {
        Ok(text) => {
            let lines: Vec<&str> = text.lines().collect();
            for line in &lines[lines.len().saturating_sub(count)..] {
                say(out, line);
            }
        }
        Err(e @ RunError::Interrupted(_)) => return Err(e),
        Err(_) => {}
    }
    Ok(())
}

/// Waits until every node is Ready. If one does not get there, the end of `describe nodes` goes
/// to `out`.
///
/// # Errors
///
/// A node is not Ready, the command cannot be run, or a stop signal interrupted it.
pub fn wait_node_ready(runner: &mut dyn Runner, out: &mut dyn Write) -> Result<(), KubeError> {
    let wait = kubectl([
        "wait",
        "--for=condition=Ready",
        "node",
        "--all",
        "--timeout=180s",
    ]);
    match runner.check(&wait) {
        Ok(_) => return Ok(()),
        Err(RunError::Failed { .. }) => {}
        Err(e) => return Err(e.into()),
    }
    describe_tail(&["nodes"], 40, runner, out)?;
    Err(KubeError::NotReady)
}
