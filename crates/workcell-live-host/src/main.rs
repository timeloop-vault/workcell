//! The `workcell-live-host` binary. So far it parses the command line and the settings, and
//! changes nothing.

use std::process::ExitCode;

#[cfg(unix)]
use workcell_live_host::{
    paths::Host,
    settings::{Bed, SettingError, Settings},
};

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("workcell-live-host: this program runs on Linux only");
    ExitCode::FAILURE
}

#[cfg(unix)]
fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let words: Vec<_> = args.iter().filter_map(|a| a.to_str()).collect();
    let (bed, command) = match (args.len(), words.as_slice()) {
        (2, ["pod", command @ ("up" | "check" | "down" | "purge" | "all")]) => (Bed::Pod, *command),
        (
            2,
            [
                "container",
                command @ ("up" | "probe" | "check" | "down" | "purge" | "all"),
            ],
        ) => (Bed::Container, *command),
        _ => {
            eprintln!(
                "usage: workcell-live-host pod up|check|down|purge|all\n       \
                 workcell-live-host container up|probe|check|down|purge|all"
            );
            return ExitCode::from(2);
        }
    };
    if let Err(error) = validate(bed, command) {
        eprintln!("workcell-live-host: {error}");
        return ExitCode::FAILURE;
    }
    let script = match bed {
        Bed::Pod => "run.sh",
        Bed::Container => "container.sh",
    };
    eprintln!(
        "workcell-live-host: {} {command} is not in this program yet; use scripts/live-e2e/{script}",
        bed.as_str()
    );
    ExitCode::FAILURE
}

/// Refuses what `command` refuses, in the order of the shell drivers. Once `up` is built, it must
/// clear its completed-`up` record between the first refusals and the later ones (R1, E2).
#[cfg(unix)]
fn validate(bed: Bed, command: &str) -> Result<(), SettingError> {
    let settings = Settings::read(bed, &Host::real(), |name| std::env::var_os(name))?;
    if matches!(command, "up" | "all") {
        settings.egress_wait()?;
    }
    if matches!(command, "up" | "all" | "check") {
        settings.check_run_settings()?;
    }
    Ok(())
}
