//! The hidden `git-guard` subcommand: the `.git` protection of an agent step, run by the engine as
//! the harness user (docs/adr/0037, D4). It reads no config and prints one JSON object on stdout.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use workcell_engine::git_guard::{GuardReply, HELPER_REFUSED_EXIT, prepare};

const USAGE: &str = "usage: workcell git-guard --cwd <path> [--workspace <path>]";

/// Runs the arguments after `git-guard`. Exit code 0: stdout holds the plan. 3: it holds the
/// refusal. 2 wrong usage, 1 the answer could not be written.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    let (cwd, workspace) = match args {
        [flag, cwd] if flag == "--cwd" => (cwd, None),
        [flag, cwd, second, workspace] if flag == "--cwd" && second == "--workspace" => {
            (cwd, Some(Path::new(workspace)))
        }
        _ => {
            let _ = writeln!(err, "{USAGE}");
            return ExitCode::from(2);
        }
    };
    let reply = GuardReply::from(prepare(workspace, Path::new(cwd)));
    let code = match reply {
        GuardReply::Plan(_) => ExitCode::SUCCESS,
        GuardReply::Error(_) => ExitCode::from(HELPER_REFUSED_EXIT),
    };
    let written = serde_json::to_writer(&mut *out, &reply)
        .map_err(std::io::Error::from)
        .and_then(|()| out.flush());
    match written {
        Ok(()) => code,
        Err(error) => {
            let _ = writeln!(err, "error: cannot write the answer: {error}");
            ExitCode::from(1)
        }
    }
}
