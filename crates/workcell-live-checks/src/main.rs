//! The `workcell-live-checks` binary: the live end-to-end checks, run inside the unit.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    ExitCode::from(workcell_live_checks::cli::main(&args))
}
