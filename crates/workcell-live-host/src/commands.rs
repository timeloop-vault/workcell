//! The commands of container mode, each a [`Part`](crate::teardown::Part) over [`Ctx`], and the
//! context that those of pod mode use too. All that is external goes through the [`Runner`].

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::Claim;
use crate::apparmor::AppArmor;
use crate::container::{self, Container, NAME};
use crate::docker::{self, Image};
use crate::image_run::generate;
use crate::kube;
use crate::paths::Host;
use crate::runner::{Cmd, RunError, Runner};
use crate::secrets::Owners;
use crate::settings::{Settings, SystemPaths};
use crate::shared::{
    RECORD, SECCOMP_FILE, acquire_profile, build_gated, check_unit, clear_record, completed,
    down_failed, ended, forget_completed, heading, make_stage, other_names, preflight_host,
    purge_notes, read_token, remove_builder, remove_image, remove_records, remove_stage,
    remove_work, require_root, step, text, work_and_builder,
};
use crate::stage::{self, Chown};
use crate::teardown::{All, Outcome, Step, or_clean_up, run_part, say, tear_down};
use crate::token_copy;
use crate::work::{WorkDir, WorkError};

/// Reads an environment variable.
pub type Env = Box<dyn Fn(&str) -> Option<OsString>>;

/// What the commands need. A test passes its own host, environment, owner change and clock.
pub struct Ctx {
    pub host: Host,
    pub settings: Settings,
    pub repo: PathBuf,
    /// Read for the owners of the secret file only, and only by the commands that need them.
    pub env: Env,
    pub chown: Box<Chown<'static>>,
    pub now: fn() -> SystemTime,
    pub nonce: fn() -> io::Result<String>,
    /// The image that this `up` built.
    pub(crate) built: Option<Image>,
    /// What the running `down` found, once.
    container: Claim<Container>,
    /// The last `down` could not tell whether the unit is there, so `purge` stops (D4).
    pub(crate) unsure: bool,
    /// What the running `down` of pod mode found, once.
    pub(crate) pod: Claim<kube::Owned>,
    /// That `down` left a pod or a stage dir, so `purge` keeps the work dir.
    pub(crate) keep_work: bool,
}

impl Ctx {
    /// The context of this host.
    #[must_use]
    pub fn new(host: Host, settings: Settings, repo: PathBuf) -> Self {
        Self {
            host,
            settings,
            repo,
            env: Box::new(|name| std::env::var_os(name)),
            chown: Box::new(stage::chown),
            now: SystemTime::now,
            nonce: docker::nonce,
            built: None,
            container: Claim::Absent,
            unsure: false,
            pod: Claim::Absent,
            keep_work: false,
        }
    }

    pub(crate) fn work(&self) -> Claim<WorkDir> {
        WorkDir::claim(&self.host, self.settings.bed, &self.settings.work)
    }

    pub(crate) fn our_work(&self) -> Result<WorkDir, String> {
        match self.work() {
            Claim::Ours(work) => Ok(work),
            Claim::Absent => Err(text(WorkError::NotCompleted(self.settings.work.clone()))),
            Claim::Foreign(why) | Claim::Unknown(why) => Err(why),
        }
    }

    pub(crate) fn owners(&self) -> Result<Owners, String> {
        Owners::new(&self.host, &self.env).map_err(text)
    }

    pub(crate) fn apparmor(&self) -> AppArmor<'_> {
        AppArmor::new(&self.host, self.settings.bed, &self.settings.aa_name)
    }
}

/// `up`. From the token step on, a failure or a stop removes the token copy and the record (E1).
pub fn up(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    let code = run_part(prepare, ctx, runner, out);
    if code != 0 {
        return code;
    }
    or_clean_up(bring_up, undo_up, ctx, runner, out)
}

/// All of `up` before the token step.
fn prepare(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    let result = try_prepare(ctx, runner, out);
    ended(result, out)
}

fn try_prepare(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> Result<(), String> {
    ctx.built = None;
    // Before the work dir is claimed: its claim would tell another user something else.
    require_root(ctx)?;
    forget_completed(ctx)?;
    ctx.settings.egress_wait().map_err(text)?;
    heading(out, "preflight");
    preflight(ctx, runner)?;
    let owners = ctx.owners()?;
    let (work, builder) = work_and_builder(ctx, runner, out)?;
    acquire_profile(ctx, runner, out)?;
    let image = build_gated(ctx, &builder, &work, runner, out)?;
    heading(out, "generate and stage");
    let settings = &ctx.settings;
    let tree = generate(settings, &owners, &image, &ctx.repo, &work, runner).map_err(text)?;
    make_stage(ctx, &work, &image, &tree, runner)?;
    ctx.built = Some(image);
    Ok(())
}

/// R8 and R10: what `up` needs of the host, before it makes anything.
fn preflight(ctx: &Ctx, runner: &mut dyn Runner) -> Result<(), String> {
    preflight_host(ctx, runner)?;
    match container::claim(runner) {
        Claim::Absent | Claim::Ours(_) => Ok(()),
        Claim::Foreign(why) => Err(format!("{why}; it is left alone")),
        Claim::Unknown(why) => Err(why),
    }
}

/// The token step and all after it.
fn bring_up(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    let result = try_bring_up(ctx, runner, out);
    ended(result, out)
}

fn try_bring_up(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> Result<(), String> {
    let owners = ctx.owners()?;
    let work = ctx.our_work()?;
    let image = ctx.built.clone().ok_or("no image was built")?;
    let settings = &ctx.settings;
    let seconds = settings.egress_wait().map_err(text)?;

    let token = read_token(settings, &owners, out)?;
    let copy = token_copy::make(&work, &token, &mut *ctx.chown).map_err(text)?;
    say(out, format_args!("token state: {}", token.state.as_str()));

    heading(out, "container");
    let inputs = container::Inputs {
        settings,
        image: &image,
        seccomp: &ctx.repo.join(SECCOMP_FILE),
        token: &copy,
    };
    container::run(&inputs, runner, out).map_err(text)?;
    heading(out, "start");
    container::start(container::exec(), settings, &owners, runner).map_err(text)?;
    heading(out, "egress");
    container::wait_egress(container::exec(), settings, &owners, seconds, runner, out)
        .map_err(text)?;
    work.mark_completed(settings.mode, &settings.image, &image.id)
        .map_err(text)?;
    say(out, format_args!("up: done (container {NAME})"));
    Ok(())
}

/// The cleanup of a failed `up`: both steps are tried. The container is left.
fn undo_up(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    let steps = [step("token copy", remove_token), step(RECORD, clear_record)];
    tear_down(&steps, ctx, runner, out).code()
}

/// `check`: the exit code is that of the checks.
pub fn check(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    match try_check(ctx, runner, out) {
        Ok(code) => code,
        Err(why) => ended(Err(why), out),
    }
}

fn try_check(ctx: &Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> Result<u8, String> {
    require_root(ctx)?;
    match container::claim(runner) {
        Claim::Ours(Container { running: true, .. }) => {}
        Claim::Ours(_) => return Err(format!("container {NAME} is not running; run up")),
        Claim::Absent => return Err(format!("container {NAME} does not exist; run up")),
        Claim::Foreign(why) | Claim::Unknown(why) => return Err(why),
    }
    check_unit(ctx, NAME, container::exec(), runner, out)
}

/// `probe`: needs a completed `up` and makes nothing (E6). A probe that fails is only reported.
pub fn probe(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    let result = try_probe(ctx, runner, out);
    ended(result, out)
}

fn try_probe(ctx: &Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> Result<(), String> {
    require_root(ctx)?;
    let (_, image) = completed(ctx, runner)?;
    let settings = &ctx.settings;
    // A load that the bed does not own will do: `AA_REPLACE` loads without owning.
    match ctx.apparmor().claim() {
        Claim::Ours(_) | Claim::Foreign(_) => {}
        Claim::Absent => return Err(format!("{} is not loaded; run up", settings.aa_name)),
        Claim::Unknown(why) => return Err(why),
    }
    let seccomp = ctx.repo.join(SECCOMP_FILE);
    for (variant, word) in [
        (SystemPaths::Masked, "masked"),
        (SystemPaths::Unconfined, "unconfined"),
    ] {
        heading(out, &format!("probe: strict flags, systempaths {word}"));
        let since = (ctx.now)()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        match container::probe(settings, &image, variant, &seccomp, runner) {
            Ok(()) => {}
            Err(e @ RunError::Interrupted(_)) => return Err(text(e)),
            Err(e) => say(
                out,
                format_args!("the probe of the {word} variant failed: {e}"),
            ),
        }
        audit_since(since, runner, out).map_err(text)?;
    }
    Ok(())
}

/// Prints the last kernel audit lines since `since`. Only an interrupt is an error.
fn audit_since(since: u64, runner: &mut dyn Runner, out: &mut dyn Write) -> Result<(), RunError> {
    say(out, "kernel audit lines since that run (read-only):");
    let journal = Cmd::new("journalctl")
        .args(["-k", "--no-pager", "--since"])
        .args([format!("@{since}")])
        .capture();
    let mut log = runner.check(&journal);
    if !matches!(log, Ok(_) | Err(RunError::Interrupted(_))) {
        say(
            out,
            "journalctl failed: the dmesg lines are from the whole boot, not only since that run",
        );
        log = runner.check(&Cmd::new("dmesg").capture());
    }
    let log = match log {
        Ok(log) => log,
        Err(e @ RunError::Interrupted(_)) => return Err(e),
        Err(e) => {
            say(out, format_args!("    cannot read them: {e}"));
            return Ok(());
        }
    };
    let log = String::from_utf8_lossy(&log);
    let wanted: Vec<_> = log.lines().filter(|line| is_audit_line(line)).collect();
    for line in &wanted[wanted.len().saturating_sub(4)..] {
        let shown: String = line
            .chars()
            .take(400)
            .map(|c| if c.is_control() { '?' } else { c })
            .collect();
        say(out, format_args!("    {shown}"));
    }
    Ok(())
}

/// An `AppArmor` denial or a seccomp event.
fn is_audit_line(line: &str) -> bool {
    line.contains("apparmor=\"DENIED\"")
        || line.contains("type=1326")
        || line
            .split_once("audit")
            .is_some_and(|(_, rest)| rest.contains("seccomp"))
}

const CONTAINER: &str = "container";

/// `down` (D1-D4).
pub fn down(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    if let Err(why) = require_root(ctx) {
        return ended(Err(why), out);
    }
    heading(out, "down");
    // A teardown of its own, so that a stop signal cannot cut the lookup short.
    tear_down(&[step("container lookup", look_up)], ctx, runner, out);
    ctx.unsure = matches!(ctx.container, Claim::Unknown(_));
    if ctx.unsure {
        say(
            out,
            format_args!("WARNING: cannot tell whether container {NAME} is there"),
        );
        // The token does not wait for docker (D4).
        tear_down(&[step("token copy", remove_token)], ctx, runner, out);
        let (stage, name) = (ctx.settings.stage.display(), &ctx.settings.aa_name);
        say(
            out,
            format_args!(
                "left: container {NAME} (if it exists), stage dir {stage}, AppArmor profile {name}"
            ),
        );
        return 1;
    }
    let steps = [
        step(RECORD, clear_record),
        step(CONTAINER, remove_container),
        step("token copy", remove_token),
        step("stage dir", remove_stage),
        Step {
            name: "AppArmor profile",
            // A container that may still run keeps the profile (D3).
            needs: &[CONTAINER],
            act: |ctx: &mut Ctx, runner| ctx.apparmor().release(runner),
        },
    ];
    tear_down(&steps, ctx, runner, out).code()
}

fn look_up(ctx: &mut Ctx, runner: &mut dyn Runner) -> Outcome {
    ctx.container = container::claim(runner);
    // A stop signal takes one command, so the second lookup gets its answer.
    if matches!(ctx.container, Claim::Unknown(_)) {
        ctx.container = container::claim(runner);
    }
    match &ctx.container {
        Claim::Unknown(why) => Outcome::Failed(why.clone()),
        _ => Outcome::Done("asked docker".to_owned()),
    }
}

/// Stops the processes and removes the container that `down` claimed.
fn remove_container(ctx: &mut Ctx, runner: &mut dyn Runner) -> Outcome {
    let ours = match &ctx.container {
        Claim::Ours(ours) => ours,
        Claim::Absent => return Outcome::Nothing(format!("no container {NAME}")),
        Claim::Foreign(why) => return Outcome::LeftAlone(why.clone()),
        Claim::Unknown(why) => return Outcome::Failed(why.clone()),
    };
    let mut note = String::new();
    if ours.running
        && let Err(e) = runner.check(&container::exec().args(["stop"]))
    {
        note = format!(" (stop failed, removed anyway: {e})");
    }
    let remove = Cmd::new("docker").args(["rm", "-f", &ours.id]).capture();
    match runner.check(&remove) {
        Ok(_) => Outcome::Done(format!("removed {NAME}{note}")),
        Err(e) => Outcome::Failed(format!("could not remove container {NAME}: {e}{note}")),
    }
}

fn remove_token(ctx: &mut Ctx, _: &mut dyn Runner) -> Outcome {
    token_copy::remove(&ctx.work(), &ctx.settings.work)
}

/// `purge` (D6-D9): `down`, then what the bed made to last.
pub fn purge(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    if let Err(why) = require_root(ctx) {
        return ended(Err(why), out);
    }
    let down_code = down(ctx, runner, out);
    if ctx.unsure {
        say(out, "WARNING: purge stops here; nothing more was removed");
        return 1;
    }
    if down_code != 0 {
        down_failed(out);
    }
    heading(out, "purge");
    let steps = [
        step("image", remove_image),
        step("builder", remove_builder),
        step("other AppArmor names", other_names),
        step("AppArmor records", remove_records),
        Step {
            name: "work dir",
            needs: &["image", "builder", "other AppArmor names"],
            act: |ctx: &mut Ctx, _| remove_work(ctx.work()),
        },
    ];
    let report = tear_down(&steps, ctx, runner, out);
    let skipped = matches!(report.outcomes.last(), Some((_, Outcome::Skipped(_))));
    purge_notes(ctx, skipped, out);
    u8::from(down_code != 0 || report.code() != 0)
}

/// `all`: `up`, the probe, `check`, and `down` in any case (E3).
pub fn all(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    let parts = All {
        up,
        probe: Some(probe),
        check,
        down,
    };
    parts.run(ctx, runner, out)
}
