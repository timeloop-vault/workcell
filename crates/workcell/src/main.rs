//! Workcell binary. Skeleton: it will host the control plane. For now it also runs the config
//! generator through the `generate` subcommand.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "usage: workcell [generate <config-dir> <out-dir>]";

/// Returns the startup banner.
fn banner() -> String {
    format!(
        "{} {}\nThis is a skeleton: only the generate subcommand works yet.",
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
        [cmd, config_dir, out_dir] if cmd == "generate" => {
            match generate(Path::new(config_dir), Path::new(out_dir), out) {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    let _ = writeln!(err, "error: {message}");
                    ExitCode::from(1)
                }
            }
        }
        _ => {
            let _ = writeln!(err, "{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Loads `<config_dir>/workcell.yaml`, generates the output tree into `out_dir` and prints one
/// relative path per written file. Errors are returned as messages that never carry file contents.
fn generate(config_dir: &Path, out_dir: &Path, out: &mut dyn Write) -> Result<(), String> {
    let path = config_dir.join("workcell.yaml");
    let yaml = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let config = workcell_config::load(&yaml).map_err(|e| e.to_string())?;
    let files = workcell_config::generate(&config).map_err(|e| e.to_string())?;
    workcell_config::write_tree(&files, out_dir).map_err(|e| e.to_string())?;
    for file in &files {
        writeln!(out, "{}", file.path).map_err(|e| format!("cannot write output: {e}"))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run(&args, &mut std::io::stdout(), &mut std::io::stderr())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_args(args: &[&str]) -> (ExitCode, String, String) {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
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
        assert!(err.is_empty());
    }

    #[test]
    fn unknown_subcommand_is_a_usage_error() {
        let (code, out, err) = run_args(&["frobnicate"]);
        assert_eq!(code, ExitCode::from(2));
        assert!(out.is_empty());
        assert!(err.contains("usage:"));
    }

    #[test]
    fn generate_with_wrong_argument_count_is_a_usage_error() {
        for args in [
            &["generate"][..],
            &["generate", "only-one"],
            &["generate", "a", "b", "c"],
        ] {
            let (code, _, err) = run_args(args);
            assert_eq!(code, ExitCode::from(2));
            assert!(err.contains("usage:"));
        }
    }

    #[test]
    fn missing_config_is_a_failure_with_an_error_line() {
        let (code, out, err) = run_args(&["generate", "no-such-config-dir-xyz", "no-such-out-xyz"]);
        assert_eq!(code, ExitCode::from(1));
        assert!(out.is_empty());
        assert!(err.starts_with("error: "));
    }
}
