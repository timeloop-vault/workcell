//! Container mode's unit: the one container of the bed (O5, R10, E6), and the steps that the
//! unit's program takes in it (S3).

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use crate::Claim;
use crate::docker::{Image, LABEL_KEY, label_value};
use crate::runner::{Cmd, RunError, Runner};
use crate::secrets::{Owners, SecretError, Step};
use crate::settings::{Settings, SystemPaths};
use crate::teardown::say;

/// The name of the container.
pub const NAME: &str = "wce2e-container";

/// The unit's program, as the stage dir holds it, in both modes.
pub(crate) const PROGRAM: &str = "/stage/bin/workcell-live-checks";

/// The program as the image holds it, for the probe.
const IMAGE_PROGRAM: &str = "/opt/workcell/bin/workcell-live-checks";

/// The writable directories of the container. Their roots belong to root: the unit's `start` opens
/// and tightens them. `exec`, as the binaries are copied into the state dir.
const TMPFS: [&str; 5] = [
    "/var/lib/wce2e/sessions",
    "/var/lib/wce2e/db",
    "/var/lib/wce2e/state",
    "/var/lib/wce2e/probe",
    "/work",
];
const TMPFS_OPTIONS: &str = "rw,exec,nosuid,nodev,uid=0,gid=0,mode=0755";

/// The proof that the container is ours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    pub id: String,
    pub running: bool,
}

/// Why the container cannot be had or a step in it failed. No variant holds stdin.
#[derive(Debug, thiserror::Error)]
pub enum ContainerError {
    #[error("{0}; it is left alone")]
    Refused(String),
    #[error(transparent)]
    Run(#[from] RunError),
    #[error(transparent)]
    Secret(#[from] SecretError),
    #[error("container {NAME} is not running")]
    NotRunning,
}

/// Whose is the container? Changes nothing. The list tells "not there" from "cannot tell", which a
/// failing `inspect` does not.
#[must_use]
pub fn claim(runner: &mut dyn Runner) -> Claim<Container> {
    let unknown =
        |e: RunError| Claim::Unknown(format!("cannot ask docker about container {NAME}: {e}"));
    let list = Cmd::new("docker")
        .args(["ps", "-a", "--format", "{{.Names}}"])
        .capture();
    match runner.check(&list) {
        Ok(names) if !String::from_utf8_lossy(&names).lines().any(|n| n == NAME) => {
            return Claim::Absent;
        }
        Ok(_) => {}
        Err(e) => return unknown(e),
    }
    let format =
        format!("{{{{.Id}}}} {{{{.State.Running}}}} {{{{index .Config.Labels \"{LABEL_KEY}\"}}}}");
    let inspect = Cmd::new("docker")
        .args(["inspect", "--type", "container", "-f", &format, NAME])
        .capture();
    let text = match runner.check(&inspect) {
        Ok(text) => String::from_utf8_lossy(&text).into_owned(),
        Err(e) => return unknown(e),
    };
    let mut words = text.trim_end_matches('\n').splitn(3, ' ');
    let (id, running) = (words.next().unwrap_or_default(), words.next());
    let (false, Some(running)) = (id.is_empty(), running) else {
        return Claim::Unknown(format!("docker gave no id or state for container {NAME}"));
    };
    if words.next() == Some(label_value(crate::settings::Bed::Container)) {
        Claim::Ours(Container {
            id: id.to_owned(),
            running: running == "true",
        })
    } else {
        Claim::Foreign(format!("a container named {NAME} was not made by this bed"))
    }
}

/// The strict flags of the container (ADR-0012 as amended by ADR-0022).
///
/// Recorded, accepted risk of this mode: there is no user namespace, so uid 0 with `SETUID` and
/// `SETGID` is real host root until the unit's program drops to its uids (ADR-0022).
fn strict(settings: &Settings, variant: SystemPaths, seccomp: &Path) -> Vec<OsString> {
    let mut seccomp_opt = OsString::from("seccomp=");
    seccomp_opt.push(seccomp);
    let mut flags: Vec<OsString> = ["--user", "0:0", "--cap-drop", "ALL"]
        .into_iter()
        .chain(["--cap-add", "SETUID", "--cap-add", "SETGID"])
        .chain(["--security-opt", "no-new-privileges", "--security-opt"])
        .map(OsString::from)
        .collect();
    flags.push(format!("apparmor={}", settings.aa_name).into());
    flags.extend(["--security-opt".into(), seccomp_opt]);
    for host in ["model-proxy", "git-route", "forge"] {
        flags.push("--add-host".into());
        flags.push(format!("{host}.workcell.internal:127.0.0.1").into());
    }
    flags.push("--label".into());
    flags.push(format!("{LABEL_KEY}={}", label_value(settings.bed)).into());
    if variant == SystemPaths::Unconfined {
        flags.extend(["--security-opt", "systempaths=unconfined"].map(OsString::from));
    }
    flags
}

/// What [`run`] starts the container with.
pub struct Inputs<'a> {
    pub settings: &'a Settings,
    pub image: &'a Image,
    pub seccomp: &'a Path,
    /// The directory of the token copy.
    pub token: &'a Path,
}

/// Starts the container, in the place of one of ours.
///
/// # Errors
///
/// A container of that name is not ours or that cannot be told, docker fails, or the container
/// does not run afterwards.
pub fn run(
    inputs: &Inputs<'_>,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> Result<(), ContainerError> {
    let Inputs {
        settings,
        image,
        seccomp,
        token,
    } = *inputs;
    match claim(runner) {
        Claim::Absent => {}
        Claim::Ours(old) => {
            let remove = Cmd::new("docker").args(["rm", "-f", &old.id]).capture();
            runner.check(&remove)?;
        }
        Claim::Foreign(why) | Claim::Unknown(why) => return Err(ContainerError::Refused(why)),
    }
    let mount = |from: &Path, to: &str| {
        let mut volume = OsString::from(from);
        volume.push(format!(":{to}:ro"));
        [OsString::from("-v"), volume]
    };
    // `--init`: without a reaping process 1 the killed processes stay zombies. The log driver is
    // docker's own, as the logs are read below.
    let mut cmd = Cmd::new("docker")
        .args(["run", "-d", "--name", NAME, "--init"])
        .args(strict(settings, settings.systempaths, seccomp))
        .args(mount(&settings.stage, "/stage"))
        .args(mount(token, "/run/secrets/wce2e"));
    for dir in TMPFS {
        cmd = cmd.args(["--tmpfs".to_owned(), format!("{dir}:{TMPFS_OPTIONS}")]);
    }
    runner.check(&cmd.args([&image.id]).capture())?;
    match claim(runner) {
        Claim::Ours(Container { running: true, .. }) => {
            say(out, format_args!("container {NAME} is running"));
            return Ok(());
        }
        Claim::Ours(_) => {
            // The failure below is the news, not one of this command.
            let _ = runner.run(&Cmd::new("docker").args(["logs", "--tail", "20", NAME]));
        }
        Claim::Absent => {}
        Claim::Foreign(why) | Claim::Unknown(why) => return Err(ContainerError::Refused(why)),
    }
    Err(ContainerError::NotRunning)
}

/// The command that runs the unit's program in the container. Its arguments follow.
#[must_use]
pub fn exec() -> Cmd {
    Cmd::new("docker").args(["exec", "-i", NAME, PROGRAM])
}

/// Starts the processes of the unit through `exec`.
///
/// # Errors
///
/// There is no stdin for the step, or the step fails.
pub fn start(
    exec: Cmd,
    settings: &Settings,
    owners: &Owners,
    runner: &mut dyn Runner,
) -> Result<(), ContainerError> {
    let stdin = Step::Start.stdin(settings, owners)?;
    let cmd = exec.args(["start", "--mode", settings.mode.as_str()]);
    runner.check(&cmd.stdin(stdin))?;
    Ok(())
}

/// Waits through `exec` for the unit to reach the model server. 0 seconds skips the wait.
///
/// # Errors
///
/// There is no stdin for the step, or the step fails.
pub fn wait_egress(
    exec: Cmd,
    settings: &Settings,
    owners: &Owners,
    seconds: u64,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> Result<(), ContainerError> {
    if seconds == 0 {
        say(out, "egress wait skipped (WORKCELL_E2E_EGRESS_WAIT=0)");
        return Ok(());
    }
    let stdin = Step::Egress.stdin(settings, owners)?;
    let cmd = exec
        .args(["egress", "--mode", settings.mode.as_str()])
        .args(["--limit".to_owned(), seconds.to_string()]);
    runner.check(&cmd.stdin(stdin))?;
    Ok(())
}

/// Runs the isolation probe in a container of its own, under the strict flags with `variant`.
///
/// # Errors
///
/// The probe cannot be run or fails.
pub fn probe(
    settings: &Settings,
    image: &Image,
    variant: SystemPaths,
    seccomp: &Path,
    runner: &mut dyn Runner,
) -> Result<(), RunError> {
    let word = match variant {
        SystemPaths::Unconfined => "unconfined",
        SystemPaths::Masked => "masked",
    };
    // The probe asks what the harness uid can do, so the later `--user` wins.
    let cmd = Cmd::new("docker")
        .args(["run", "--rm", "--init", "--log-driver", "none"])
        .args(strict(settings, variant, seccomp))
        .args(["--user", "1000:1000", "--entrypoint", IMAGE_PROGRAM])
        .args([&image.id])
        .args(["isolation-probe", "--systempaths", word]);
    runner.check(&cmd)?;
    Ok(())
}
