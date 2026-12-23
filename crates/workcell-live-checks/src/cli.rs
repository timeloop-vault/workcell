//! The command line, parsed by hand.
//!
//! ```text
//! workcell-live-checks run --bed container|pod --mode claude|opencode --token-state <word>
//!     --measured-versions <file> --image <name> [--model <id>] [--c7-g-workflow <name>]
//!     [--unit <name>] [--started <text>] [--saved-as <path>]
//! workcell-live-checks check <n> --bed <bed> --mode <mode> [--model <id>] [--run-id <id>]
//!     [--c7-g-workflow <name>]
//! workcell-live-checks bwrap-gate --measured-versions <file> --image <name>
//! ```
//!
//! In opencode mode `run` reads the secrets from stdin, one per line: `upstream=<url>` and
//! `key-pattern=<bracketed pattern>`. `check` reads the ones its check needs the same way.

use std::io::{self, Read as _};

use crate::checks::{self, CheckContext};
use crate::gate::{bwrap_version, check_bwrap};
use crate::redact::Redactor;
use crate::run::RunSettings;
use crate::secrets::Secrets;
use crate::settings::{Bed, CheckSettings, Mode};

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
/// mistake (a secret, say) is not printed.
fn named(argument: &str) -> &str {
    if argument.starts_with("--") {
        argument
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

/// The characters `plain_value` of `run.sh` allows in a model id, without `@`.
fn plain_model(model: &str) -> bool {
    !model.is_empty()
        && model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/%+~-".contains(c))
}

/// The workflow name of check 7, with the rule of `c7_uids.sh`.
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

fn run(args: &[String]) -> Result<u8, Failure> {
    let (settings, measured, image) = run_settings(args)?;
    let secrets = match settings.mode {
        Mode::Claude => Secrets::default(),
        Mode::Opencode => {
            let secrets = Secrets::parse(&read_stdin()?).map_err(|e| refused(&e))?;
            secrets.require_both().map_err(|e| refused(&e))?;
            secrets
        }
    };
    let redactor = Redactor::new(&secrets).map_err(|e| refused(&e))?;
    let bwrap = gate(measured, image)?;
    start(&settings, &secrets, &redactor, &bwrap)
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
        &["--bed", "--mode", "--model", "--run-id", "--c7-g-workflow"],
    )?;
    let (bed, mode) = flags.bed_and_mode()?;
    let settings = CheckSettings {
        bed,
        mode,
        model: flags.owned("--model"),
        run_id: flags.owned("--run-id"),
        c7_g_workflow: g_workflow(&flags)?,
    };
    let secrets = Secrets::parse(&read_stdin()?).map_err(|e| refused(&e))?;
    let mut out = io::stdout();
    let verdict = number
        .parse()
        .ok()
        .and_then(|n| checks::body(n, &mut CheckContext::new(&settings, &secrets, &mut out)))
        .ok_or_else(|| usage("check needs a number from 1 to 8"))?;
    println!("{}", verdict.result_line());
    Ok(verdict.status.exit_code())
}

fn bwrap_gate(args: &[String]) -> Result<u8, Failure> {
    let flags = Flags::parse(args, &["--measured-versions", "--image"])?;
    let line = gate(
        flags.require("--measured-versions")?,
        flags.require("--image")?,
    )?;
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
    let (command, rest) = args
        .split_first()
        .ok_or_else(|| usage("usage: workcell-live-checks run|check|bwrap-gate ..."))?;
    match command.as_str() {
        "run" => run(rest),
        "check" => check(rest),
        "bwrap-gate" => bwrap_gate(rest),
        // Hidden: probes the program runs under another uid.
        #[cfg(unix)]
        crate::exec::KILL_GROUP => kill_group(rest),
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
    fn check_arguments_round_trip() {
        let settings = CheckSettings {
            bed: Bed::Pod,
            mode: Mode::Opencode,
            model: Some("m".into()),
            run_id: Some("r-1".into()),
            c7_g_workflow: "slow".into(),
        };
        let built = crate::run::check_args(3, &settings);
        let flags = Flags::parse(
            &built[1..],
            &["--bed", "--mode", "--model", "--run-id", "--c7-g-workflow"],
        )
        .ok()
        .unwrap();
        assert_eq!(built[0], "3");
        assert_eq!(flags.get("--run-id"), Some("r-1"));
        assert_eq!(flags.bed_and_mode().ok(), Some((Bed::Pod, Mode::Opencode)));
    }
}
