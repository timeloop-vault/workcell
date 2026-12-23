//! Workcell binary: the config generator (`generate`) and the control plane (`serve`).

mod api;
mod git_guard;
mod serve;

/// Held while a unit test spawns a process or briefly listens on a readiness address. On Unix a
/// child forked in between has a copy of the listener until it execs, so the address would still
/// answer after the test dropped it.
#[cfg(test)]
static SPAWN_OR_LISTEN: std::sync::Mutex<()> = std::sync::Mutex::new(());

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "usage: workcell [generate [--harness <name>] <config-dir> <out-dir>]\n       \
workcell serve --config <engine.json> --workflows <dir> --db <file> --auth-token-file <path> \
[--listen <addr:port>] [--allow-non-loopback]";

/// The parsed `generate` arguments.
#[derive(Debug, PartialEq)]
struct GenerateArgs<'a> {
    /// The harness name from `--harness`, already checked to be a known name.
    harness: Option<&'a str>,
    config_dir: &'a str,
    out_dir: &'a str,
}

/// Why `generate` arguments were refused. Both are usage errors.
#[derive(Debug, PartialEq)]
enum ArgError {
    /// Wrong shape: bad flag, missing value or wrong number of positionals.
    Usage,
    /// `--harness` named a harness that does not exist (carries only the given name).
    UnknownHarness(String),
}

/// Parses the arguments after `generate`. `--harness <name>` and `--harness=<name>` are accepted
/// before the two positionals.
fn parse_generate_args(args: &[String]) -> Result<GenerateArgs<'_>, ArgError> {
    let mut harness = None;
    let mut positionals = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let value = if arg == "--harness" {
            Some(iter.next().ok_or(ArgError::Usage)?.as_str())
        } else {
            arg.strip_prefix("--harness=")
        };
        if let Some(name) = value {
            if workcell_config::parse_harness(name).is_none() {
                return Err(ArgError::UnknownHarness(name.to_string()));
            }
            harness = Some(name);
        } else if arg.starts_with("--") {
            return Err(ArgError::Usage);
        } else {
            positionals.push(arg.as_str());
        }
    }
    match positionals[..] {
        [config_dir, out_dir] => Ok(GenerateArgs {
            harness,
            config_dir,
            out_dir,
        }),
        _ => Err(ArgError::Usage),
    }
}

/// Returns the startup banner.
fn banner() -> String {
    format!(
        "{} {}\nThis is a skeleton: only generate and serve work yet.\n{USAGE}",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION")
    )
}

/// Runs the command line `args` (without the program name). Normal output goes to `out`, errors
/// and usage to `err`. Exit code 0 is success, 1 a failure, 2 wrong usage.
fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    match args {
        [] => {
            let _ = writeln!(out, "{}", banner());
            ExitCode::SUCCESS
        }
        [cmd, rest @ ..] if cmd == "generate" => match parse_generate_args(rest) {
            Ok(parsed) => match generate(&parsed, out) {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    let _ = writeln!(err, "error: {message}");
                    ExitCode::from(1)
                }
            },
            Err(ArgError::UnknownHarness(name)) => {
                let _ = writeln!(
                    err,
                    "unknown harness {name:?}: valid harnesses are claude-code, opencode"
                );
                let _ = writeln!(err, "{USAGE}");
                ExitCode::from(2)
            }
            Err(ArgError::Usage) => {
                let _ = writeln!(err, "{USAGE}");
                ExitCode::from(2)
            }
        },
        [cmd, rest @ ..] if cmd == "serve" => serve::run(rest, out, err),
        // Hidden: the engine calls it, so it is not in the usage text.
        [cmd, rest @ ..] if cmd == workcell_engine::git_guard::HELPER_SUBCOMMAND => {
            git_guard::run(rest, out, err)
        }
        _ => {
            let _ = writeln!(err, "{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Loads `<config_dir>/workcell.yaml`, generates the output tree for the `--harness` override or
/// else the config's own harness into `out_dir`, then prints `harness: <name>` and one relative
/// path per written file. Nothing is printed on failure. Errors are returned as messages that never
/// carry file contents.
fn generate(args: &GenerateArgs<'_>, out: &mut dyn Write) -> Result<(), String> {
    let path = Path::new(args.config_dir).join("workcell.yaml");
    let yaml = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let config = workcell_config::load(&yaml).map_err(|e| e.to_string())?;
    let harness = args
        .harness
        .and_then(workcell_config::parse_harness)
        .unwrap_or(config.harness);
    let files = workcell_config::generate_for(&config, harness).map_err(|e| e.to_string())?;
    workcell_config::write_tree(&files, Path::new(args.out_dir)).map_err(|e| e.to_string())?;
    let mut text = format!("harness: {}\n", workcell_config::harness_name(harness));
    for file in &files {
        text.push_str(&file.path);
        text.push('\n');
    }
    out.write_all(text.as_bytes())
        .map_err(|e| format!("cannot write output: {e}"))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run(&args, &mut std::io::stdout(), &mut std::io::stderr())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_args(args: &[&str]) -> (ExitCode, String, String) {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&args, &mut out, &mut err);
        (
            code,
            String::from_utf8_lossy(&out).into_owned(),
            String::from_utf8_lossy(&err).into_owned(),
        )
    }

    #[test]
    fn banner_names_the_crate_and_says_skeleton() {
        let text = banner();
        assert!(text.starts_with("workcell "));
        assert!(text.contains("skeleton"));
    }

    #[test]
    fn no_arguments_print_the_banner() {
        let (code, out, err) = run_args(&[]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(out.starts_with("workcell "));
        assert_eq!(err, "");
    }

    #[test]
    fn unknown_subcommand_is_a_usage_error() {
        let (code, out, err) = run_args(&["frobnicate"]);
        assert_eq!(code, ExitCode::from(2));
        assert_eq!(out, "");
        assert!(err.contains("usage:"));
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn generate_with_wrong_argument_count_is_a_usage_error() {
        for args in [
            &["generate"][..],
            &["generate", "only-one"],
            &["generate", "a", "b", "c"],
            &["generate", "--harness", "opencode", "only-one"],
        ] {
            let (code, out, err) = run_args(args);
            assert_eq!(code, ExitCode::from(2));
            assert_eq!(out, "");
            assert!(err.contains("usage:"));
        }
    }

    #[test]
    fn parse_without_a_flag() {
        let args = strings(&["cfg", "out"]);
        assert_eq!(
            parse_generate_args(&args),
            Ok(GenerateArgs {
                harness: None,
                config_dir: "cfg",
                out_dir: "out"
            })
        );
    }

    #[test]
    fn parse_flag_with_separate_value_and_with_equals() {
        for raw in [
            &["--harness", "opencode", "cfg", "out"][..],
            &["--harness=opencode", "cfg", "out"],
        ] {
            let args = strings(raw);
            let parsed = parse_generate_args(&args).unwrap();
            assert_eq!(parsed.harness, Some("opencode"));
            assert_eq!((parsed.config_dir, parsed.out_dir), ("cfg", "out"));
        }
    }

    #[test]
    fn parse_flag_without_a_value_is_a_usage_error() {
        assert_eq!(
            parse_generate_args(&strings(&["cfg", "out", "--harness"])),
            Err(ArgError::Usage)
        );
    }

    #[test]
    fn parse_unknown_harness_carries_only_the_given_name() {
        assert_eq!(
            parse_generate_args(&strings(&["--harness", "nope", "cfg", "out"])),
            Err(ArgError::UnknownHarness("nope".to_string()))
        );
        assert_eq!(
            parse_generate_args(&strings(&["--harness=nope", "cfg", "out"])),
            Err(ArgError::UnknownHarness("nope".to_string()))
        );
    }

    #[test]
    fn parse_unknown_flag_is_a_usage_error() {
        assert_eq!(
            parse_generate_args(&strings(&["--bogus", "cfg", "out"])),
            Err(ArgError::Usage)
        );
    }

    #[test]
    fn unknown_harness_names_the_valid_ones_and_exits_2() {
        let (code, out, err) = run_args(&["generate", "--harness", "nope", "a", "b"]);
        assert_eq!(code, ExitCode::from(2));
        assert_eq!(out, "");
        assert!(err.contains("claude-code") && err.contains("opencode"));
        assert!(err.contains("usage:"));
    }

    #[test]
    fn missing_config_is_a_failure_with_an_error_line() {
        let (code, out, err) = run_args(&["generate", "no-such-config-dir-xyz", "no-such-out-xyz"]);
        assert_eq!(code, ExitCode::from(1));
        assert_eq!(out, "");
        assert!(err.starts_with("error: "));
    }
}
