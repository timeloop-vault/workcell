//! A stand-in for `srt` in the integration tests.
//!
//! It accepts exactly `--settings <file> -- <command...>`. It writes `fake-srt-record.json` next
//! to the settings file (its argv, its working directory, the parsed settings, the sorted names of
//! its environment and the name-to-value map of it; values are test paths and fixed test strings),
//! then runs the wrapped command with inherited stdio and exits with its exit code. A leading
//! `env NAME=VALUE ...` in the wrapped command is interpreted here, because `env` does not exist
//! on Windows.
//!
//! When the first writable path holds a file named [`REMOVE_MARKER`], that directory is deleted
//! before the command runs: a workspace that goes away between the engine's check and its use.
//!
//! When it holds a file named [`LAUNCHER_MARKER`], the file names how this launcher misbehaves:
//! `fail` (a message and exit 1) and `nothing` (exit 0) run no command, `sleep` never starts it,
//! and `warn` writes a warning and then runs it.

use std::path::Path;
use std::process::{Command, exit};
use std::time::Duration;

use serde_json::{Value, json};

const REMOVE_MARKER: &str = "fake-srt-remove-this-directory";
const LAUNCHER_MARKER: &str = "fake-srt-launcher";

fn die(message: &str) -> ! {
    eprintln!("fake-srt: {message}");
    exit(2);
}

/// What the launcher does in the place of, or before, running the command.
fn misbehave(mode: &str) {
    match mode {
        "fail" => {
            eprintln!("launcher: no namespaces");
            exit(1);
        }
        "nothing" => exit(0),
        "sleep" => {
            eprintln!("launcher: waiting");
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        "warn" => eprintln!("launcher: warning"),
        other => die(&format!("unknown launcher mode {other:?}")),
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let [flag, settings, separator, wrapped @ ..] = argv.as_slice() else {
        die("expected `--settings <file> -- <command...>`");
    };
    if flag != "--settings" || separator != "--" || wrapped.is_empty() {
        die("expected `--settings <file> -- <command...>`");
    }
    let settings_path = Path::new(settings);
    let text = std::fs::read_to_string(settings_path)
        .unwrap_or_else(|e| die(&format!("cannot read the settings: {e}")));
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| die(&format!("the settings are not JSON: {e}")));
    let mut names: Vec<String> = std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    let values: std::collections::BTreeMap<String, String> = std::env::vars_os()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let record = json!({
        "argv": std::env::args().collect::<Vec<_>>(),
        "cwd": std::env::current_dir().ok(),
        "settings": parsed,
        "env_names": names,
        "env": values,
    });
    let record_path = settings_path.with_file_name("fake-srt-record.json");
    if let Err(e) = std::fs::write(&record_path, record.to_string()) {
        die(&format!("cannot write the record: {e}"));
    }

    if let Some(first) = parsed["filesystem"]["allowWrite"][0].as_str()
        && Path::new(first).join(REMOVE_MARKER).is_file()
        && let Err(e) = std::fs::remove_dir_all(first)
    {
        die(&format!("cannot remove {first}: {e}"));
    }

    if let Some(first) = parsed["filesystem"]["allowWrite"][0].as_str()
        && let Ok(mode) = std::fs::read_to_string(Path::new(first).join(LAUNCHER_MARKER))
    {
        misbehave(&mode);
    }

    let mut rest = wrapped;
    let mut assignments = Vec::new();
    if rest[0] == "env" {
        rest = &rest[1..];
        while let Some((first, tail)) = rest.split_first() {
            let Some((key, value)) = first.split_once('=') else {
                break;
            };
            assignments.push((key.to_owned(), value.to_owned()));
            rest = tail;
        }
    }
    let Some((command, command_args)) = rest.split_first() else {
        die("no command to run");
    };
    match Command::new(command)
        .args(command_args)
        .envs(assignments)
        .status()
    {
        Ok(status) => exit(status.code().unwrap_or(1)),
        Err(e) => die(&format!("cannot run {command}: {e}")),
    }
}
