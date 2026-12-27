//! The commands of pod mode, each a [`Part`](crate::teardown::Part) over [`Ctx`]. All that is
//! external goes through the [`Runner`].

use std::io::Write;

use crate::Claim;
use crate::commands::Ctx;
use crate::container;
use crate::image_run::generate;
use crate::import;
use crate::kube::{self, Object, POD};
use crate::manifest;
use crate::pod;
use crate::runner::Runner;
use crate::seccomp;
use crate::secrets::Token;
use crate::settings::Mode;
use crate::shared::{
    RECORD, SECCOMP_FILE, acquire_profile, build_gated, check_unit, clear_record, down_failed,
    ended, forget_completed, heading, make_stage, other_names, preflight_host, purge_notes,
    read_token, remove_builder, remove_image, remove_records, remove_stage, remove_work,
    require_root, step, text, work_and_builder,
};
use crate::teardown::{All, Outcome, Step, or_clean_up, run_part, say, tear_down};
use crate::token_copy;

const POD_STEP: &str = "pod";
const STAGE_STEP: &str = "stage dir";

/// `up`. From the token step on, a failure or a stop removes the record. The Secret and the pod
/// are left for `down`.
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
    ctx.settings.check_run_settings().map_err(text)?;
    let owners = ctx.owners()?;
    // Read and dropped: a missing or bad key file is refused before anything is made.
    Token::read(&ctx.settings, &owners).map_err(text)?;
    heading(out, "preflight");
    preflight(ctx, runner, out)?;
    let (work, builder) = work_and_builder(ctx, runner, out)?;
    acquire_profile(ctx, runner, out)?;
    heading(out, "seccomp profile");
    seccomp::install(&ctx.host, &ctx.repo.join(SECCOMP_FILE), out).map_err(text)?;
    let image = build_gated(ctx, &builder, &work, runner, out)?;
    heading(out, "import");
    import::import_image(&ctx.settings.image, &work, runner, out).map_err(text)?;
    heading(out, "generate and stage");
    let settings = &ctx.settings;
    let tree = generate(settings, &owners, &image, &ctx.repo, &work, runner).map_err(text)?;
    remove_old_pod(runner, out)?;
    make_stage(ctx, &work, &image, &tree, runner)?;
    ctx.built = Some(image);
    Ok(())
}

/// R8 and R10: what `up` needs of the host and the cluster, before it makes anything.
fn preflight(ctx: &Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> Result<(), String> {
    preflight_host(ctx, runner)?;
    manifest::read(&ctx.repo, &ctx.settings).map_err(text)?;
    kube::wait_node_ready(runner, out).map_err(text)?;
    for object in [Object::Pod, Object::Secret] {
        match kube::claim(object, runner) {
            Claim::Absent | Claim::Ours(_) => {}
            Claim::Foreign(why) => return Err(format!("{why}; it is left alone")),
            Claim::Unknown(why) => return Err(why),
        }
    }
    Ok(())
}

/// E7: the old pod goes before its stage dir is replaced. A foreign pod that appeared since the
/// preflight stops `up` too.
fn remove_old_pod(runner: &mut dyn Runner, out: &mut dyn Write) -> Result<(), String> {
    match kube::remove(Object::Pod, runner) {
        Outcome::Done(what) => say(out, what),
        Outcome::Nothing(_) => {}
        Outcome::LeftAlone(why) | Outcome::Failed(why) => return Err(why),
        Outcome::Skipped(need) => return Err(format!("the old pod was skipped: needs {need}")),
    }
    Ok(())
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
    heading(out, "secret");
    kube::create_secret(&token, &work, runner).map_err(text)?;
    say(out, format_args!("token state: {}", token.state.as_str()));

    heading(out, "pod");
    pod::create(&ctx.repo, settings, runner, out).map_err(text)?;
    heading(out, "start");
    container::start(pod::exec(), settings, &owners, runner).map_err(text)?;
    heading(out, "egress");
    container::wait_egress(pod::exec(), settings, &owners, seconds, runner, out).map_err(text)?;
    work.mark_completed(settings.mode, &settings.image, &image.id)
        .map_err(text)?;
    say(out, format_args!("up: done (pod {POD})"));
    Ok(())
}

/// The cleanup of a failed `up`.
fn undo_up(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    tear_down(&[step(RECORD, clear_record)], ctx, runner, out).code()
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
    ctx.settings.check_run_settings().map_err(text)?;
    // Read and dropped: a bad key file is refused before the stage dir is changed. Claude mode's
    // check never opens its token file.
    if ctx.settings.mode == Mode::Opencode {
        Token::read(&ctx.settings, &ctx.owners()?).map_err(text)?;
    }
    match kube::claim(Object::Pod, runner) {
        Claim::Ours(_) => {}
        Claim::Absent => return Err(format!("pod {POD} does not exist; run up")),
        Claim::Foreign(why) | Claim::Unknown(why) => return Err(why),
    }
    check_unit(ctx, POD, pod::exec(), runner, out)
}

/// `down` (D1-D4).
pub fn down(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    ctx.pod = Claim::Absent;
    ctx.keep_work = false;
    if let Err(why) = require_root(ctx) {
        return ended(Err(why), out);
    }
    heading(out, "down");
    // A teardown of its own, so that a stop signal cannot cut the lookup short.
    tear_down(&[step("pod lookup", look_up)], ctx, runner, out);
    ctx.unsure = matches!(ctx.pod, Claim::Unknown(_));
    if ctx.unsure {
        // Nothing at all is changed, unlike container mode (D4).
        say(
            out,
            format_args!("WARNING: cannot tell whether pod {POD} is there; nothing was changed"),
        );
        return 1;
    }
    // A pod that may still run keeps what it uses (D3).
    let after_pod = |name, act| Step {
        name,
        needs: &[POD_STEP],
        act,
    };
    let steps = [
        step(RECORD, clear_record),
        step(POD_STEP, remove_pod),
        step("Secret", |_, runner| kube::remove(Object::Secret, runner)),
        after_pod(STAGE_STEP, remove_stage),
        after_pod("token state", clear_token_state),
        after_pod("AppArmor profile", |ctx, runner| {
            ctx.apparmor().release(runner)
        }),
    ];
    let report = tear_down(&steps, ctx, runner, out);
    let bad = |wanted| {
        report.outcomes.iter().any(|(name, outcome)| {
            *name == wanted && matches!(outcome, Outcome::Failed(_) | Outcome::Skipped(_))
        })
    };
    if bad(POD_STEP) {
        let name = &ctx.settings.aa_name;
        say(
            out,
            format_args!(
                "the pod may still run; the stage dir, the token state and the AppArmor profile \
                 {name} stay"
            ),
        );
    }
    // A pod that stays skips the stage dir, so this covers both.
    ctx.keep_work = bad(STAGE_STEP) && !matches!(ctx.work(), Claim::Absent);
    report.code()
}

fn look_up(ctx: &mut Ctx, runner: &mut dyn Runner) -> Outcome {
    ctx.pod = kube::claim(Object::Pod, runner);
    // A stop signal takes one command, so the second lookup gets its answer.
    if matches!(ctx.pod, Claim::Unknown(_)) {
        ctx.pod = kube::claim(Object::Pod, runner);
    }
    match &ctx.pod {
        Claim::Unknown(why) => Outcome::Failed(why.clone()),
        _ => Outcome::Done("asked k3s".to_owned()),
    }
}

/// Stops the processes of our pod and removes it.
fn remove_pod(ctx: &mut Ctx, runner: &mut dyn Runner) -> Outcome {
    let mut note = String::new();
    if matches!(ctx.pod, Claim::Ours(_))
        && let Err(e) = runner.check(&pod::exec().args(["stop"]))
    {
        note = format!(" (stop failed, removed anyway: {e})");
    }
    match kube::remove(Object::Pod, runner) {
        Outcome::Done(what) => Outcome::Done(what + &note),
        Outcome::Failed(why) => Outcome::Failed(why + &note),
        other => other,
    }
}

fn clear_token_state(ctx: &mut Ctx, _: &mut dyn Runner) -> Outcome {
    match ctx.work() {
        Claim::Ours(work) => match token_copy::clear_state(&work) {
            Ok(()) => Outcome::Done("cleared".to_owned()),
            Err(e) => Outcome::Failed(e.to_string()),
        },
        Claim::Absent => Outcome::Nothing("no work dir".to_owned()),
        Claim::Foreign(why) => Outcome::LeftAlone(why),
        Claim::Unknown(why) => Outcome::Failed(why),
    }
}

/// `purge` (D6-D9): `down`, then what the bed made to last.
pub fn purge(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    if let Err(why) = require_root(ctx) {
        return ended(Err(why), out);
    }
    let down_code = down(ctx, runner, out);
    if ctx.unsure {
        say(out, "WARNING: purge stops here; nothing was removed");
        return 1;
    }
    if down_code != 0 {
        down_failed(out);
    }
    heading(out, "purge");
    let steps = [
        step("k3s image", remove_k3s_image),
        step("image", remove_image),
        step("builder", remove_builder),
        // Its records are beside the file, so a failure here does not keep the work dir.
        step("seccomp file", |ctx, runner| {
            seccomp::remove(&ctx.host, runner)
        }),
        step("other AppArmor names", other_names),
        step("AppArmor records", remove_records),
        Step {
            name: "work dir",
            needs: &["k3s image", "image", "builder", "other AppArmor names"],
            act: |ctx: &mut Ctx, _| {
                if ctx.keep_work {
                    // With the pod there its token state must stay (D3); with the stage dir
                    // there the `staging` record is its proof (D7).
                    Outcome::Failed("kept: the pod or the stage dir was not removed".to_owned())
                } else {
                    remove_work(ctx.work())
                }
            },
        },
    ];
    let report = tear_down(&steps, ctx, runner, out);
    let skipped = matches!(report.outcomes.last(), Some((_, Outcome::Skipped(_))));
    purge_notes(ctx, skipped || ctx.keep_work, out);
    u8::from(down_code != 0 || report.code() != 0)
}

fn remove_k3s_image(ctx: &mut Ctx, runner: &mut dyn Runner) -> Outcome {
    match ctx.work() {
        Claim::Ours(work) => import::remove_imported(&work, runner),
        Claim::Absent => Outcome::Nothing("no work dir".to_owned()),
        Claim::Foreign(why) => Outcome::LeftAlone(why),
        Claim::Unknown(why) => Outcome::Failed(why),
    }
}

/// `all`: `up`, `check`, and `down` in any case (E3).
pub fn all(ctx: &mut Ctx, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    let parts = All {
        up,
        probe: None,
        check,
        down,
    };
    parts.run(ctx, runner, out)
}
