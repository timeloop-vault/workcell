//! The `workcell-live-host` binary. It parses the command line and the settings and runs the
//! commands of container mode. Pod mode is not in it yet.

use std::process::ExitCode;

#[cfg(unix)]
use workcell_live_host::{
    commands::{self, Ctx},
    paths::Host,
    settings::{Bed, SettingError, Settings},
    system::System,
    teardown::{Part, run_part},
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
    let settings = match Settings::read(bed, &Host::real(), |name| std::env::var_os(name)) {
        Ok(settings) => settings,
        Err(error) => return refused(error),
    };
    match bed {
        Bed::Pod => pod(command, &settings),
        Bed::Container => container(command, settings),
    }
}

#[cfg(unix)]
fn refused(why: impl std::fmt::Display) -> ExitCode {
    eprintln!("workcell-live-host: {why}");
    ExitCode::FAILURE
}

/// Refuses what `command` refuses, in the order of the shell driver, and then says that pod mode
/// is not built.
#[cfg(unix)]
fn pod(command: &str, settings: &Settings) -> ExitCode {
    if let Err(error) = validate(settings, command) {
        return refused(error);
    }
    refused(format_args!(
        "pod {command} is not in this program yet; use scripts/live-e2e/run.sh"
    ))
}

#[cfg(unix)]
fn validate(settings: &Settings, command: &str) -> Result<(), SettingError> {
    if matches!(command, "up" | "all") {
        settings.egress_wait()?;
    }
    if matches!(command, "up" | "all" | "check") {
        settings.check_run_settings()?;
    }
    Ok(())
}

#[cfg(unix)]
fn container(command: &str, settings: Settings) -> ExitCode {
    // Cargo sets it for `cargo run`, to the directory of this crate.
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").map(std::path::PathBuf::from);
    let Some(repo) = manifest.as_deref().and_then(|dir| dir.ancestors().nth(2)) else {
        return refused("cannot find the repo; start it with scripts/live-e2e/container.sh");
    };
    let part: Part<Ctx> = match command {
        "up" => commands::up,
        "probe" => commands::probe,
        "check" => commands::check,
        "down" => commands::down,
        "purge" => commands::purge,
        _ => commands::all,
    };
    let mut ctx = Ctx::new(Host::real(), settings, repo.to_path_buf());
    let mut system = match System::new() {
        Ok(system) => system,
        Err(error) => return refused(format_args!("cannot handle signals: {error}")),
    };
    let code = run_part(part, &mut ctx, &mut system, &mut std::io::stdout());
    ExitCode::from(code)
}
