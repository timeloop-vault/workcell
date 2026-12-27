//! What the commands of both modes do in the same way. The bed comes from the settings.

use std::fmt::Display;
use std::fs;
use std::io::Write;

use rustix::process::geteuid;

use crate::Claim;
use crate::archive::Tree;
use crate::check_run::{CheckRun, check_run};
use crate::commands::Ctx;
use crate::docker::{self, Builder, Image, claim_image};
use crate::image_run::bwrap_gate;
use crate::runner::{Cmd, Runner};
use crate::secrets::{Owners, Token, TokenState};
use crate::settings::Settings;
use crate::stage::{self, Stage};
use crate::teardown::{Outcome, Step, say};
use crate::work::WorkDir;

const PROFILE_FILE: &str = "spikes/sandbox-in-pod/apparmor/workcell-srt";
pub(crate) const SECCOMP_FILE: &str = "spikes/sandbox-in-pod/seccomp/spike-bwrap.json";
/// The other files of the repo that `up` needs.
const REPO_FILES: [&str; 2] = [
    "scripts/live-e2e/Dockerfile",
    "scripts/live-e2e/measured-versions",
];

/// The name of the step that clears the record of a completed `up`.
pub(crate) const RECORD: &str = "completed record";

pub(crate) fn text(error: impl Display) -> String {
    error.to_string()
}

pub(crate) fn heading(out: &mut dyn Write, what: &str) {
    say(out, format_args!("\n== {what}"));
}

pub(crate) fn require_root(ctx: &Ctx) -> Result<(), String> {
    if geteuid().as_raw() == ctx.host.root_uid {
        Ok(())
    } else {
        Err("run as root on the Docker host".to_owned())
    }
}

/// The exit code of a command, after the line that says why it failed.
pub(crate) fn ended(result: Result<(), String>, out: &mut dyn Write) -> u8 {
    match result {
        Ok(()) => 0,
        Err(why) => {
            say(out, format_args!("workcell-live-host: {why}"));
            1
        }
    }
}

pub(crate) fn step(name: &'static str, act: fn(&mut Ctx, &mut dyn Runner) -> Outcome) -> Step<Ctx> {
    Step {
        name,
        needs: &[],
        act,
    }
}

/// The first act of `up`, so that no later refusal or failure leaves the record of an earlier one
/// (R1, E2).
pub(crate) fn forget_completed(ctx: &Ctx) -> Result<(), String> {
    match ctx.work() {
        Claim::Ours(work) => work.clear_completed().map_err(text),
        Claim::Unknown(why) => Err(why),
        Claim::Absent | Claim::Foreign(_) => Ok(()),
    }
}

/// R8: the tools and repo files that `up` needs in both modes.
pub(crate) fn preflight_host(ctx: &Ctx, runner: &mut dyn Runner) -> Result<(), String> {
    for (program, args) in [
        ("docker", &["info"][..]),
        ("docker", &["buildx", "version"]),
        ("apparmor_parser", &["--version"]),
    ] {
        let cmd = Cmd::new(program).args(args).capture();
        runner.check(&cmd).map_err(text)?;
    }
    fs::read(&ctx.host.aa_profiles)
        .map_err(|e| format!("AppArmor is not enabled on this host: {e}"))?;
    for name in [PROFILE_FILE, SECCOMP_FILE].iter().chain(&REPO_FILES) {
        let file = ctx.repo.join(name);
        if !file.is_file() {
            return Err(format!("missing {}", file.display()));
        }
    }
    Ok(())
}

/// Makes or takes the work dir, and the builder in it.
pub(crate) fn work_and_builder(
    ctx: &Ctx,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> Result<(WorkDir, Builder), String> {
    let settings = &ctx.settings;
    let work = WorkDir::prepare(&ctx.host, settings.bed, &settings.work).map_err(text)?;
    say(out, format_args!("work dir {}", work.path().display()));
    let nonce = (ctx.nonce)().map_err(text)?;
    let builder =
        docker::ensure_builder(settings.bed, &work, &nonce, runner).map_err(|e| text(&e))?;
    Ok((work, builder))
}

pub(crate) fn acquire_profile(
    ctx: &Ctx,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> Result<(), String> {
    heading(out, "apparmor profile");
    let profile = ctx.repo.join(PROFILE_FILE);
    ctx.apparmor()
        .acquire(&profile, ctx.settings.aa_replace, runner, out)
        .map_err(text)
}

/// The image, built and passed by the bubblewrap gate.
pub(crate) fn build_gated(
    ctx: &Ctx,
    builder: &Builder,
    work: &WorkDir,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> Result<Image, String> {
    heading(out, "image");
    let settings = &ctx.settings;
    let image = docker::build_image(builder, settings, &ctx.repo, work, runner).map_err(text)?;
    bwrap_gate(settings, &image, &ctx.repo, work, runner).map_err(text)?;
    Ok(image)
}

pub(crate) fn make_stage(
    ctx: &mut Ctx,
    work: &WorkDir,
    image: &Image,
    tree: &Tree,
    runner: &mut dyn Runner,
) -> Result<(), String> {
    let inputs = stage::Inputs {
        host: &ctx.host,
        settings: &ctx.settings,
        work,
        image,
        repo: &ctx.repo,
        tree,
    };
    Stage::make(&inputs, runner, &mut *ctx.chown).map_err(text)?;
    Ok(())
}

/// The token step of `up`: reads the token and warns about a placeholder.
pub(crate) fn read_token(
    settings: &Settings,
    owners: &Owners,
    out: &mut dyn Write,
) -> Result<Token, String> {
    heading(out, "token");
    let token = Token::read(settings, owners).map_err(text)?;
    if token.state == TokenState::Placeholder {
        let file = settings.token_file.display();
        say(
            out,
            format_args!("WARNING: no token file at {file}; using a placeholder value."),
        );
        say(
            out,
            "WARNING: token-dependent checks will be reported as \"not run\".",
        );
    }
    Ok(token)
}

/// The record of the `up` that made the running unit, and the image it completed with.
pub(crate) fn completed(ctx: &Ctx, runner: &mut dyn Runner) -> Result<(WorkDir, Image), String> {
    let settings = &ctx.settings;
    let work = ctx.our_work()?;
    let done = work
        .require_completed(settings.mode, &settings.image)
        .map_err(text)?;
    let image = match claim_image(settings.bed, &settings.image, runner) {
        Claim::Ours(image) => image,
        Claim::Absent => return Err(format!("no image {}; run up", settings.image)),
        Claim::Foreign(why) | Claim::Unknown(why) => return Err(why),
    };
    done.require_id(&image.id).map_err(text)?;
    Ok((work, image))
}

/// All of `check` after the unit is claimed.
pub(crate) fn check_unit(
    ctx: &Ctx,
    unit: &str,
    exec: fn() -> Cmd,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> Result<u8, String> {
    let (work, _) = completed(ctx, runner)?;
    let owners = ctx.owners()?;
    let settings = &ctx.settings;
    match Stage::claim(&ctx.host, settings, &ctx.work()) {
        Claim::Ours(stage) => stage.restage(&ctx.repo).map_err(text)?,
        Claim::Absent => {
            let stage = settings.stage.display();
            return Err(format!("no stage dir at {stage}; run up"));
        }
        Claim::Foreign(why) | Claim::Unknown(why) => return Err(why),
    }
    let inputs = CheckRun {
        settings,
        owners: &owners,
        work: &work,
        unit,
        exec,
    };
    Ok(check_run(inputs, (ctx.now)(), runner, out))
}

pub(crate) fn clear_record(ctx: &mut Ctx, _: &mut dyn Runner) -> Outcome {
    match ctx.work() {
        Claim::Ours(work) => match work.clear_completed() {
            Ok(()) => Outcome::Done("cleared".to_owned()),
            Err(e) => Outcome::Failed(e.to_string()),
        },
        Claim::Absent => Outcome::Nothing("no work dir".to_owned()),
        Claim::Foreign(why) => Outcome::LeftAlone(why),
        Claim::Unknown(why) => Outcome::Failed(why),
    }
}

pub(crate) fn remove_stage(ctx: &mut Ctx, _: &mut dyn Runner) -> Outcome {
    stage::remove(&ctx.host, &ctx.settings, &ctx.work())
}

pub(crate) fn remove_image(ctx: &mut Ctx, runner: &mut dyn Runner) -> Outcome {
    docker::remove_image(ctx.settings.bed, &ctx.settings.image, runner)
}

pub(crate) fn remove_builder(ctx: &mut Ctx, runner: &mut dyn Runner) -> Outcome {
    docker::remove_builder(ctx.settings.bed, &ctx.work(), runner)
}

pub(crate) fn other_names(ctx: &mut Ctx, _: &mut dyn Runner) -> Outcome {
    ctx.apparmor().other_names()
}

pub(crate) fn remove_records(ctx: &mut Ctx, _: &mut dyn Runner) -> Outcome {
    ctx.apparmor().remove_records()
}

pub(crate) fn remove_work(work: Claim<WorkDir>) -> Outcome {
    let work = match work {
        Claim::Ours(work) => work,
        Claim::Absent => return Outcome::Nothing("no work dir".to_owned()),
        Claim::Foreign(why) => return Outcome::LeftAlone(why),
        Claim::Unknown(why) => return Outcome::Failed(why),
    };
    let shown = work.path().display().to_string();
    match work.remove() {
        Ok(()) => Outcome::Done(format!("removed {shown}")),
        Err(e) => Outcome::Failed(e.to_string()),
    }
}

/// What `purge` says about a `down` that failed.
pub(crate) fn down_failed(out: &mut dyn Write) {
    say(
        out,
        "WARNING: down failed; purge goes on and exits non-zero",
    );
}

/// The last lines of `purge`.
pub(crate) fn purge_notes(ctx: &Ctx, work_kept: bool, out: &mut dyn Write) {
    if work_kept {
        let work = ctx.settings.work.display();
        say(
            out,
            format_args!("work dir {work} kept: it holds the records, so purge can be run again"),
        );
    }
    say(
        out,
        "May remain in Docker: the BuildKit image the builder ran from (moby/buildkit), which \
         others may use. No base image of the host was removed and no machine-wide prune was run.",
    );
}
