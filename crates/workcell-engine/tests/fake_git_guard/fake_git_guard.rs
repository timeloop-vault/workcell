//! A stand-in for the `workcell git-guard` helper in the integration tests.
//!
//! The engine gives its helper no extra arguments and only `PATH`, so a test chooses what this
//! program does by the name of the link it starts it through:
//!
//! - `guard-real`: the real guard, as `workcell git-guard` runs it.
//! - `guard-sentinel`: a plan that the real guard would never make.
//! - `guard-not-json`: exit 0 with something that is not JSON.
//! - `guard-error-exit-0`: exit 0 with a refusal.
//! - `guard-plan-exit-3`: exit 3 with a plan.
//! - `guard-exit-7`: exit 7 with text on stderr, longer than an error carries.
//! - `guard-flood`: exit 0 with more on stdout than the engine reads.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::exit;

use workcell_engine::git_guard::{GuardReply, HELPER_REFUSED_EXIT, prepare};
use workcell_engine::{GitGuardError, GuardPlan};

fn answer(reply: &GuardReply, code: i32) -> ! {
    let mut out = std::io::stdout();
    if serde_json::to_writer(&mut out, reply).is_err() || out.flush().is_err() {
        exit(1);
    }
    exit(code);
}

fn main() {
    let mut args = std::env::args();
    let name = args
        .next()
        .and_then(|first| Some(Path::new(&first).file_name()?.to_str()?.to_owned()))
        .unwrap_or_default();
    let args: Vec<String> = args.collect();
    match name.as_str() {
        "guard-real" => {
            let (cwd, workspace) = match args.as_slice() {
                [_, _, cwd] => (cwd, None),
                [_, _, cwd, _, workspace] => (cwd, Some(Path::new(workspace))),
                _ => exit(2),
            };
            let reply = GuardReply::from(prepare(workspace, Path::new(cwd)));
            let code = match reply {
                GuardReply::Plan(_) => 0,
                GuardReply::Error(_) => i32::from(HELPER_REFUSED_EXIT),
            };
            answer(&reply, code);
        }
        "guard-sentinel" => {
            let mut plan = GuardPlan::default();
            plan.deny_write
                .push(PathBuf::from("/nonexistent/from-the-helper"));
            answer(&GuardReply::Plan(plan), 0);
        }
        "guard-not-json" => {
            let _ = std::io::stdout().write_all(b"this is not JSON");
        }
        "guard-error-exit-0" => {
            let path = PathBuf::from("/nonexistent/refused");
            answer(&GuardReply::Error(GitGuardError::HardLink { path }), 0);
        }
        "guard-plan-exit-3" => answer(
            &GuardReply::Plan(GuardPlan::default()),
            i32::from(HELPER_REFUSED_EXIT),
        ),
        "guard-exit-7" => {
            eprint!("stderr-head {} stderr-tail", "x".repeat(5000));
            exit(7);
        }
        "guard-flood" => {
            // The engine closes the pipe once it has read too much: the error is expected.
            let _ = std::io::stdout().write_all(&vec![b'x'; 2 * 1024 * 1024]);
        }
        _ => exit(2),
    }
}
