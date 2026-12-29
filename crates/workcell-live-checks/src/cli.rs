//! The command line, parsed by hand.
//!
//! ```text
//! workcell-live-checks run --bed container|pod --mode claude|opencode --token-state <word>
//!     --measured-versions <file> --image <name> [--model <id>] [--c7-g-workflow <name>]
//!     [--unit <name>] [--started <text>] [--saved-as <path>]
//! workcell-live-checks check <n> --bed <bed> --mode <mode> [--model <id>] [--run-id <id>]
//!     [--c7-g-workflow <name>] [--token-state <word>]
//! workcell-live-checks bwrap-gate --measured-versions <file> --image <name>
//! workcell-live-checks start --mode <mode> [--restart]
//! workcell-live-checks stop
//! workcell-live-checks stop-check [--saved-as <path>]
//! workcell-live-checks egress --mode <mode> --limit <seconds>
//! workcell-live-checks render-config --model <id>
//! workcell-live-checks isolation-probe --systempaths unconfined|masked
//! ```
//!
//! `run` refuses while another `run` is going in the unit. `stop-check`, which reads no stdin, ends
//! that one and what it started; with `--saved-as` only the run that was told that path.
//!
//! `run`, `start` and `egress` read stdin to its end, one `name=value` line each: in opencode mode
//! `upstream=<url>` and `key=<API key>` (`egress` needs no key), and an optional
//! `control-url=<https url>` for check 8, which is never an argument because the host may be
//! private. A caller with nothing to say passes an empty stdin. `render-config` reads the same
//! lines up to a line `---`, and the template after it. `check` reads the lines its check needs,
//! with `key-pattern=<bracketed pattern>` in place of the key: no check gets the key.

use std::io::{self, Read as _};

use crate::checks::{self, CheckContext};
use crate::forge;
use crate::gate::{bwrap_version, check_bwrap};
use crate::redact::Redactor;
use crate::run::RunSettings;
use crate::secrets::Secrets;
use crate::settings::{Bed, CheckSettings, Mode};
use crate::setup::isolation::{self, Systempaths};
use crate::setup::render::{plain_model, render};
use crate::setup::{egress, forge as forge_setup, start, stop};
#[cfg(unix)]
use crate::{check_record, procs::Procs, setup::stop_check, setup::stop_check::serve};

/// A setup step refused the run.
const REFUSED: u8 = 1;
/// The command line asked for something that does not exist.
const USAGE: u8 = 2;

const DEFAULT_G_WORKFLOW: &str = "slow";

struct Failure {
    code: u8,
    message: String,
}

fn usage(message: impl Into<String>) -> Failure {
    Failure {
        code: USAGE,
        message: message.into(),
    }
}

fn refused(message: &(impl ToString + ?Sized)) -> Failure {
    Failure {
        code: REFUSED,
        message: message.to_string(),
    }
}

/// An argument as an error may name it. Only flag names are echoed, so that a value passed by
/// mistake (a secret, say) is not printed, `--flag=value` included.
fn named(argument: &str) -> &str {
    if argument.starts_with("--") {
        argument.split_once('=').map_or(argument, |(flag, _)| flag)
    } else {
        "(not a flag)"
    }
}

/// `--name value` pairs.
struct Flags<'a>(Vec<(&'a str, &'a str)>);

impl<'a> Flags<'a> {
    fn parse(args: &'a [String], known: &[&str]) -> Result<Self, Failure> {
        let mut flags: Vec<(&str, &str)> = Vec::new();
        for pair in args.chunks(2) {
            let [name, value] = pair else {
                return Err(usage(format!("{} has no value", named(&pair[0]))));
            };
            if !known.contains(&name.as_str()) || flags.iter().any(|(n, _)| n == name) {
                return Err(usage(format!(
                    "unknown or repeated argument {}",
                    named(name)
                )));
            }
            flags.push((name, value));
        }
        Ok(Self(flags))
    }

    fn get(&self, name: &str) -> Option<&'a str> {
        self.0.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
    }

    fn require(&self, name: &str) -> Result<&'a str, Failure> {
        self.get(name)
            .ok_or_else(|| usage(format!("{name} is missing")))
    }

    fn owned(&self, name: &str) -> Option<String> {
        self.get(name).map(str::to_owned)
    }

    fn bed_and_mode(&self) -> Result<(Bed, Mode), Failure> {
        let bed = Bed::parse(self.require("--bed")?)
            .ok_or_else(|| usage("--bed must be container or pod"))?;
        let mode = Mode::parse(self.require("--mode")?)
            .ok_or_else(|| usage("--mode must be claude or opencode"))?;
        if bed == Bed::Container && mode == Mode::Opencode {
            return Err(usage("the container bed has no opencode mode"));
        }
        Ok((bed, mode))
    }
}

/// The workflow name of check 7: not empty, and only `a-z`, `0-9`, `_` and `-`.
fn g_workflow(flags: &Flags<'_>) -> Result<String, Failure> {
    let name = flags.get("--c7-g-workflow").unwrap_or(DEFAULT_G_WORKFLOW);
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-';
    if name.is_empty() || !name.chars().all(plain) {
        return Err(refused(
            "--c7-g-workflow must be of lower-case letters, digits, _ and - only",
        ));
    }
    Ok(name.to_owned())
}

fn run_settings(args: &[String]) -> Result<(RunSettings, &str, &str), Failure> {
    let flags = Flags::parse(
        args,
        &[
            "--bed",
            "--mode",
            "--token-state",
            "--measured-versions",
            "--image",
            "--model",
            "--c7-g-workflow",
            "--unit",
            "--started",
            "--saved-as",
        ],
    )?;
    let (bed, mode) = flags.bed_and_mode()?;
    let model = match mode {
        Mode::Claude => None,
        Mode::Opencode => Some(
            flags
                .owned("--model")
                .filter(|m| plain_model(m))
                .ok_or_else(|| {
                    refused(
                        "opencode mode needs --model, of letters, digits and . _ : / % + ~ - only",
                    )
                })?,
        ),
    };
    let settings = RunSettings {
        bed,
        mode,
        token_state: flags.require("--token-state")?.to_owned(),
        model,
        c7_g_workflow: g_workflow(&flags)?,
        unit: flags.get("--unit").unwrap_or(bed.unit_name()).to_owned(),
        started: flags.owned("--started"),
        saved_as: flags.owned("--saved-as"),
    };
    Ok((
        settings,
        flags.require("--measured-versions")?,
        flags.require("--image")?,
    ))
}

fn gate(measured_file: &str, image: &str) -> Result<String, Failure> {
    let measured = std::fs::read_to_string(measured_file)
        .map_err(|e| refused(&format!("cannot read the measured versions: {e}")))?;
    check_bwrap(&bwrap_version(), &measured, image).map_err(|e| refused(&e))
}

fn read_stdin() -> Result<String, Failure> {
    let mut bytes = Vec::new();
    io::stdin()
        .read_to_end(&mut bytes)
        // The error of a bad read can quote nothing of the input.
        .map_err(|e| refused(&format!("cannot read stdin: {e}")))?;
    // Bytes that are not text are then refused by the check of the value that holds them.
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// What `run` takes from its stdin. In claude mode only the control URL counts.
fn run_secrets(mode: Mode, text: &str) -> Result<Secrets, Failure> {
    let secrets = Secrets::from_caller(text).map_err(|e| refused(&e))?;
    match mode {
        Mode::Claude => Ok(Secrets {
            control_url: secrets.control_url,
            ..Secrets::default()
        }),
        Mode::Opencode => {
            secrets.require_both().map_err(|e| refused(&e))?;
            Ok(secrets)
        }
    }
}

fn mode_of(flags: &Flags<'_>) -> Result<Mode, Failure> {
    Mode::parse(flags.require("--mode")?).ok_or_else(|| usage("--mode must be claude or opencode"))
}

/// The mode and whether `--restart`, the one flag without a value, is there.
fn start_arguments(args: &[String]) -> Result<(Mode, bool), Failure> {
    let rest: Vec<String> = args.iter().filter(|a| *a != "--restart").cloned().collect();
    let restart = match args.len() - rest.len() {
        0 => false,
        1 => true,
        _ => return Err(usage("repeated argument --restart")),
    };
    let mode = mode_of(&Flags::parse(&rest, &["--mode"])?)?;
    Ok((mode, restart))
}

/// What `start` takes from its stdin, to redact with.
fn start_secrets(mode: Mode, text: &str) -> Result<Secrets, Failure> {
    let secrets = Secrets::from_caller(text).map_err(|e| refused(&e))?;
    if mode == Mode::Opencode {
        secrets.require_both().map_err(|e| refused(&e))?;
    }
    Ok(secrets)
}

fn start_serve(args: &[String]) -> Result<u8, Failure> {
    let (mode, restart) = start_arguments(args)?;
    let secrets = start_secrets(mode, &read_stdin()?)?;
    let redactor = Redactor::new(&secrets).map_err(|e| refused(&e))?;
    Ok(start::run(
        mode,
        restart,
        &redactor,
        &mut io::stdout().lock(),
    ))
}

fn stop_arguments(args: &[String]) -> Result<(), Failure> {
    Flags::parse(args, &[]).map(|_| ())
}

fn stop_serve(args: &[String]) -> Result<u8, Failure> {
    stop_arguments(args)?;
    Ok(stop::run(&mut io::stdout().lock()))
}

/// The `--saved-as` of `stop-check`.
#[cfg(unix)]
fn stop_check_arguments(args: &[String]) -> Result<Option<&str>, Failure> {
    Ok(Flags::parse(args, &["--saved-as"])?.get("--saved-as"))
}

#[cfg(unix)]
fn signal_process(args: &[String]) -> Result<u8, Failure> {
    stop_check::signal_command(args)
        .map(|sent| u8::from(!sent))
        .ok_or_else(|| usage("signal-process needs a pid, a start time and stop or kill"))
}

/// `stop-check` and its hidden parts.
#[cfg(unix)]
fn check_stop(command: &str, args: &[String]) -> Option<Result<u8, Failure>> {
    Some(match command {
        "stop-check" => {
            stop_check_arguments(args).map(|_| stop_check::run(args, &mut io::stdout().lock()))
        }
        stop_check::INNER => stop_check_arguments(args).map(stop_check::inner),
        stop_check::SIGNAL => signal_process(args),
        _ => return None,
    })
}

/// Records this run in the unit, or refuses because of another.
#[cfg(unix)]
fn claim(settings: &RunSettings) -> Result<check_record::Claim, Failure> {
    check_record::lead_session()
        .map_err(|e| refused(&format!("cannot lead a session (use `setsid -w`): {e}")))?;
    check_record::claim(
        std::path::Path::new(check_record::PATH),
        &Procs::default(),
        settings.mode.word(),
        settings.started.as_deref().unwrap_or("at an unknown time"),
        settings.saved_as.as_deref(),
    )
    .map_err(|e| refused(&e.message(settings.bed, &settings.unit)))
}

fn egress_arguments(args: &[String]) -> Result<(Mode, u64), Failure> {
    let flags = Flags::parse(args, &["--mode", "--limit"])?;
    let mode = mode_of(&flags)?;
    let limit = flags.require("--limit")?;
    let seconds = limit
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| limit.parse().ok())
        .flatten()
        .ok_or_else(|| usage("--limit must be a number of seconds"))?;
    Ok((mode, seconds))
}

fn wait_egress(args: &[String]) -> Result<u8, Failure> {
    let (mode, limit) = egress_arguments(args)?;
    let secrets = Secrets::from_caller(&read_stdin()?).map_err(|e| refused(&e))?;
    let redactor = Redactor::new(&secrets).map_err(|e| refused(&e))?;
    let (url, label) = egress::target(mode, &secrets).map_err(|e| refused(&e))?;
    Ok(egress::run(
        limit,
        &url,
        &label,
        &redactor,
        &mut io::stdout().lock(),
    ))
}

/// The model of `render-config`.
fn render_arguments(args: &[String]) -> Result<&str, Failure> {
    Flags::parse(args, &["--model"])?.require("--model")
}

fn render_config(args: &[String]) -> Result<u8, Failure> {
    let model = render_arguments(args)?;
    let mut input = String::new();
    io::stdin()
        .read_to_string(&mut input)
        .map_err(|e| refused(&format!("cannot read stdin: {e}")))?;
    print!("{}", render(&input, model).map_err(|e| refused(&e))?);
    Ok(0)
}

fn systempaths(args: &[String]) -> Result<Systempaths, Failure> {
    let flags = Flags::parse(args, &["--systempaths"])?;
    Systempaths::parse(flags.require("--systempaths")?)
        .ok_or_else(|| usage("--systempaths must be unconfined or masked"))
}

/// The hidden parts of the setup commands.
fn hidden_setup(command: &str, args: &[String]) -> Option<Result<u8, Failure>> {
    let done = |result: io::Result<()>| result.map(|()| 0).map_err(|e| refused(&e));
    Some(match command {
        start::INNER => start_arguments(args).map(|(mode, restart)| start::inner(mode, restart)),
        start::MKDIR => done(start::mkdir(args)),
        start::TOKEN => done(start::token(args)),
        start::SERVE_LOG => Err(refused(&start::serve_log(args))),
        stop::INNER => Ok(stop::inner()),
        #[cfg(unix)]
        serve::RUNS_GOING => Ok(serve::runs_going_inner()),
        forge_setup::STOP_INNER => Ok(forge_setup::stop_inner()),
        isolation::INNER => systempaths(args).map(isolation::inner),
        isolation::PROC => isolation::proc_line(std::path::Path::new("/proc"))
            .map(|line| {
                println!("{line}");
                0
            })
            .map_err(|e| refused(&e)),
        _ => return None,
    })
}

fn run(args: &[String]) -> Result<u8, Failure> {
    let (settings, measured, image) = run_settings(args)?;
    // Before stdin, so that a `stop-check` that comes at once finds the record.
    #[cfg(unix)]
    let claim = claim(&settings)?;
    #[cfg(unix)]
    let result = claimed_run(&settings, measured, image, &claim);
    #[cfg(not(unix))]
    let result = claimed_run(&settings, measured, image);
    #[cfg(unix)]
    claim
        .clear()
        .map_err(|e| refused(&format!("cannot clear the record of the check run: {e}")))?;
    result
}

fn claimed_run(
    settings: &RunSettings,
    measured: &str,
    image: &str,
    #[cfg(unix)] claim: &check_record::Claim,
) -> Result<u8, Failure> {
    let secrets = run_secrets(settings.mode, &read_stdin()?)?;
    let redactor = Redactor::new(&secrets).map_err(|e| refused(&e))?;
    let bwrap = gate(measured, image)?;
    // What serve runs now was going before the checks, and `stop-check` leaves it alone.
    #[cfg(unix)]
    claim
        .note(&serve::runs_going().map_err(|e| refused(&e))?)
        .map_err(|e| refused(&format!("cannot write the record of the check run: {e}")))?;
    start(settings, &secrets, &redactor, &bwrap)
}

#[cfg(unix)]
fn start(
    settings: &RunSettings,
    secrets: &Secrets,
    redactor: &Redactor,
    bwrap: &str,
) -> Result<u8, Failure> {
    let mut children = crate::exec::Processes::new().map_err(|e| refused(&e))?;
    Ok(crate::run::run(
        settings,
        secrets,
        redactor,
        bwrap,
        &mut children,
        &mut io::stdout().lock(),
    ))
}

#[cfg(not(unix))]
fn start(_: &RunSettings, _: &Secrets, _: &Redactor, _: &str) -> Result<u8, Failure> {
    Err(refused("the checks run inside the unit, which is Linux"))
}

fn check(args: &[String]) -> Result<u8, Failure> {
    let (number, rest) = args
        .split_first()
        .ok_or_else(|| usage("check needs a number"))?;
    let flags = Flags::parse(
        rest,
        &[
            "--bed",
            "--mode",
            "--model",
            "--run-id",
            "--c7-g-workflow",
            "--token-state",
        ],
    )?;
    let (bed, mode) = flags.bed_and_mode()?;
    let settings = CheckSettings {
        bed,
        mode,
        model: flags.owned("--model"),
        run_id: flags.owned("--run-id"),
        c7_g_workflow: g_workflow(&flags)?,
        token_state: flags.owned("--token-state").unwrap_or_default(),
    };
    let secrets = Secrets::parse(&read_stdin()?).map_err(|e| refused(&e))?;
    let mut out = io::stdout();
    let verdict = number
        .parse()
        .ok()
        .and_then(|n| checks::body(n, &mut CheckContext::new(&settings, &secrets, &mut out)))
        .ok_or_else(|| usage("check needs a number from 1 to 12"))?;
    println!("{}", verdict.result_line());
    Ok(verdict.status.exit_code())
}

/// The measured versions file and the image of `bwrap-gate`.
fn gate_arguments(args: &[String]) -> Result<(&str, &str), Failure> {
    let flags = Flags::parse(args, &["--measured-versions", "--image"])?;
    Ok((
        flags.require("--measured-versions")?,
        flags.require("--image")?,
    ))
}

fn bwrap_gate(args: &[String]) -> Result<u8, Failure> {
    let (measured, image) = gate_arguments(args)?;
    let line = gate(measured, image)?;
    println!("{line}");
    Ok(0)
}

#[cfg(unix)]
fn kill_group(args: &[String]) -> Result<u8, Failure> {
    let group = args
        .first()
        .and_then(|a| a.parse().ok())
        .ok_or_else(|| usage("kill-group needs a process group"))?;
    Ok(u8::from(!crate::exec::kill_group(group)))
}

fn dispatch(args: &[String]) -> Result<u8, Failure> {
    let (command, rest) = args.split_first().ok_or_else(|| {
        usage(
            "usage: workcell-live-checks \
             run|check|bwrap-gate|start|stop|stop-check|egress|render-config|isolation-probe ...",
        )
    })?;
    if let Some(done) = hidden_setup(command, rest) {
        return done;
    }
    #[cfg(unix)]
    if let Some(done) = check_stop(command, rest) {
        return done;
    }
    match command.as_str() {
        "run" => run(rest),
        "start" => start_serve(rest),
        "stop" => stop_serve(rest),
        "egress" => wait_egress(rest),
        "render-config" => render_config(rest),
        "isolation-probe" => Ok(isolation::run(systempaths(rest)?, &mut io::stdout().lock())),
        "check" => check(rest),
        "bwrap-gate" => bwrap_gate(rest),
        // Hidden: the bed's git forge, and what `start` and `stop` do to it under its uid.
        forge::SERVE => forge::serve(rest).map(|()| 0).map_err(|e| refused(&e)),
        forge::INIT => forge::init(rest).map(|()| 0).map_err(|e| refused(&e)),
        forge::CLEAN => forge::clean(rest).map(|()| 0).map_err(|e| refused(&e)),
        // Hidden: parts of check 3 the program runs under another uid or inside srt.
        checks::c3::PROBE => checks::c3::probe_main(rest).map_err(usage),
        checks::c3::SETTINGS => checks::c3::settings_main(rest).map_err(usage),
        // Hidden: what `run` removes before its first check.
        checks::CLEAR_LEFTOVERS => Ok(checks::clear_leftovers()),
        // Hidden: a part of check 6 under another uid.
        checks::c6::PROBE => Ok(checks::c6::probe(rest)),
        // Hidden: what check 7 reads under another uid.
        checks::c7::helper::NAME => Ok(checks::c7::helper::main(rest)),
        // Hidden: probes the program runs under another uid.
        checks::C2_HELPER => Ok(checks::c2_helper(rest)),
        checks::c7::fixed::PROBE => Ok(checks::c7::fixed::probe_command(rest)),
        #[cfg(unix)]
        crate::exec::KILL_GROUP => kill_group(rest),
        #[cfg(unix)]
        checks::C8_PROBE => {
            print!("{}", checks::c8_probe(rest).map_err(|e| refused(&e))?);
            Ok(0)
        }
        #[cfg(unix)]
        checks::C10_PROBE => {
            println!("{}", checks::c10_probe(rest).map_err(|e| refused(&e))?);
            Ok(0)
        }
        #[cfg(unix)]
        checks::C9_PROBE => {
            println!("{}", checks::c9_probe(rest).map_err(|e| refused(&e))?);
            Ok(0)
        }
        _ => Err(usage("unknown subcommand")),
    }
}

/// Runs the program and returns its exit code.
#[must_use]
pub fn main(args: &[String]) -> u8 {
    dispatch(args).unwrap_or_else(|failure| {
        eprintln!("workcell-live-checks: {}", failure.message);
        failure.code
    })
}

// Against the arguments and stdin that `workcell-live-host` writes, which is unix only.
#[cfg(all(test, unix))]
mod contract;

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    fn code(line: &str) -> u8 {
        run_settings(&args(line)).err().map_or(0, |f| f.code)
    }

    const REST: &str = "--token-state real --measured-versions f --image i";

    #[test]
    fn container_bed_refuses_opencode() {
        let line = format!("--bed container --mode opencode --model m {REST}");
        assert_eq!(code(&line), USAGE);
        let mut full = args("run");
        full.extend(args(&line));
        assert_eq!(main(&full), USAGE);
    }

    #[test]
    fn run_arguments() {
        assert_eq!(code(&format!("--bed container --mode claude {REST}")), 0);
        assert_eq!(
            code(&format!("--bed pod --mode opencode --model a/b:1 {REST}")),
            0
        );
        assert_eq!(code(&format!("--bed pod --mode opencode {REST}")), REFUSED);
        assert_eq!(
            code(&format!("--bed pod --mode opencode --model a@b {REST}")),
            REFUSED
        );
        assert_eq!(code(&format!("--bed vm --mode claude {REST}")), USAGE);
        assert_eq!(code(&format!("--bed pod --mode other {REST}")), USAGE);
        assert_eq!(
            code(&format!("--bed pod --bed pod --mode claude {REST}")),
            USAGE
        );
        assert_eq!(
            code(&format!("--bed pod --mode claude --key x {REST}")),
            USAGE
        );
        assert_eq!(code("--bed pod --mode claude"), USAGE);
        assert_eq!(code("--bed"), USAGE);
    }

    #[test]
    fn the_g_workflow_is_a_plain_name() {
        let with = |name: &str| {
            let mut line = args(&format!("--bed pod --mode claude {REST}"));
            line.extend(["--c7-g-workflow".to_owned(), name.to_owned()]);
            run_settings(&line).err().map_or(0, |f| f.code)
        };
        for good in ["slow", "a_b-2"] {
            assert_eq!(with(good), 0, "{good}");
        }
        for bad in ["", "Slow", "a b", "../x", "a.yaml"] {
            assert_eq!(with(bad), REFUSED, "{bad}");
        }
    }

    #[test]
    fn the_control_url_is_a_stdin_line_and_not_a_flag() {
        for mode in [Mode::Claude, Mode::Opencode] {
            let text = "upstream=http://models.example.com/v1\nkey=k\n\
                        control-url=https://control.test\n";
            let secrets = run_secrets(mode, text).ok().unwrap();
            assert_eq!(secrets.control_url.as_deref(), Some("https://control.test"));
            assert_eq!(secrets.upstream.is_some(), mode == Mode::Opencode);
        }
        assert!(run_secrets(Mode::Claude, "").is_ok());
        let failure = run_secrets(Mode::Claude, "control-url=https://u@hidden.test")
            .err()
            .unwrap();
        assert_eq!(failure.code, REFUSED);
        assert!(!failure.message.contains("hidden"));

        for flag in [
            "--control-url https://hidden.test",
            "--control-url=https://hidden.test",
        ] {
            let line = args(&format!("--bed pod --mode claude {REST} {flag}"));
            let failure = run_settings(&line).err().unwrap();
            assert_eq!(failure.code, USAGE);
            assert!(!failure.message.contains("hidden"), "{}", failure.message);
        }
    }

    #[test]
    fn a_usage_error_echoes_no_value() {
        assert_eq!(named("--key=sk-test-not-a-real-key"), "--key");
        assert_eq!(named("--bed"), "--bed");
        assert_eq!(named("sk-test-not-a-real-key"), "(not a flag)");
        for line in ["--key=hidden", "--key=hidden x"] {
            let failure = Flags::parse(&args(line), &["--bed"]).err().unwrap();
            assert!(failure.message.contains("--key"));
            assert!(!failure.message.contains("hidden"), "{}", failure.message);
        }
    }

    #[test]
    fn setup_command_arguments() {
        let code = |line: &str| main(&args(line));
        for line in [
            "start",
            "start --mode other",
            "start --mode claude --restart --restart",
            "start --mode claude --now x",
            "stop now",
            "stop-check now",
            "stop-check --saved-as",
            "egress --mode claude",
            "egress --mode claude --limit -1",
            "egress --mode claude --limit +1",
            "egress --mode claude --limit x",
            "egress --limit 1",
            "render-config",
            "render-config --model",
            "isolation-probe",
            "isolation-probe --systempaths open",
        ] {
            assert_eq!(code(line), USAGE, "{line}");
        }
        assert_eq!(
            start_arguments(&args("--restart --mode claude")).ok(),
            Some((Mode::Claude, true))
        );
        assert_eq!(
            egress_arguments(&args("--mode opencode --limit 0")).ok(),
            Some((Mode::Opencode, 0))
        );
        assert!(start_secrets(Mode::Claude, "").is_ok());
        for text in ["", "key=k", "upstream=http://m.example.com/v1"] {
            let failure = start_secrets(Mode::Opencode, text).err().unwrap();
            assert_eq!(failure.code, REFUSED, "{text}");
        }
    }

    #[test]
    fn check_arguments_round_trip() {
        let settings = CheckSettings {
            bed: Bed::Pod,
            mode: Mode::Opencode,
            model: Some("m".into()),
            run_id: Some("r-1".into()),
            c7_g_workflow: "slow".into(),
            token_state: "real".into(),
        };
        let built = crate::run::check_args(3, &settings);
        let flags = Flags::parse(
            &built[1..],
            &[
                "--bed",
                "--mode",
                "--model",
                "--run-id",
                "--c7-g-workflow",
                "--token-state",
            ],
        )
        .ok()
        .unwrap();
        assert_eq!(built[0], "3");
        assert_eq!(flags.get("--run-id"), Some("r-1"));
        assert_eq!(flags.bed_and_mode().ok(), Some((Bed::Pod, Mode::Opencode)));
    }
}
