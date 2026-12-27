//! The `workcell-live-host` binary. It parses the command line and the settings and runs the
//! commands of pod mode and of container mode.

#[cfg(unix)]
use std::path::PathBuf;
use std::process::ExitCode;

#[cfg(unix)]
use workcell_live_host::{
    commands::{self, Ctx},
    paths::Host,
    pod_commands,
    settings::{Bed, Settings},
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
    // Cargo sets it for `cargo run`, to the directory of this crate.
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let repo = manifest.as_deref().and_then(|dir| dir.ancestors().nth(2));
    let Some(repo) = repo else {
        let script = match bed {
            Bed::Pod => "run.sh",
            Bed::Container => "container.sh",
        };
        return refused(format_args!(
            "cannot find the repo; start it with scripts/live-e2e/{script}"
        ));
    };
    run(part(bed, command), settings, repo.to_path_buf())
}

#[cfg(unix)]
fn refused(why: impl std::fmt::Display) -> ExitCode {
    eprintln!("workcell-live-host: {why}");
    ExitCode::FAILURE
}

/// The part that runs `command`, one of those that `main` accepts for `bed`.
#[cfg(unix)]
fn part(bed: Bed, command: &str) -> Part<Ctx> {
    match (bed, command) {
        (Bed::Pod, "up") => pod_commands::up,
        (Bed::Pod, "check") => pod_commands::check,
        (Bed::Pod, "down") => pod_commands::down,
        (Bed::Pod, "purge") => pod_commands::purge,
        (Bed::Pod, _) => pod_commands::all,
        (Bed::Container, "up") => commands::up,
        (Bed::Container, "probe") => commands::probe,
        (Bed::Container, "check") => commands::check,
        (Bed::Container, "down") => commands::down,
        (Bed::Container, "purge") => commands::purge,
        (Bed::Container, _) => commands::all,
    }
}

#[cfg(unix)]
fn run(part: Part<Ctx>, settings: Settings, repo: PathBuf) -> ExitCode {
    let mut ctx = Ctx::new(Host::real(), settings, repo);
    let mut system = match System::new() {
        Ok(system) => system,
        Err(error) => return refused(format_args!("cannot handle signals: {error}")),
    };
    let code = run_part(part, &mut ctx, &mut system, &mut std::io::stdout());
    ExitCode::from(code)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn each_command_of_each_bed_runs_its_own_function() {
        let pod: [(&str, Part<Ctx>); 5] = [
            ("up", pod_commands::up),
            ("check", pod_commands::check),
            ("down", pod_commands::down),
            ("purge", pod_commands::purge),
            ("all", pod_commands::all),
        ];
        let container: [(&str, Part<Ctx>); 6] = [
            ("up", commands::up),
            ("probe", commands::probe),
            ("check", commands::check),
            ("down", commands::down),
            ("purge", commands::purge),
            ("all", commands::all),
        ];
        for (bed, arms) in [(Bed::Pod, &pod[..]), (Bed::Container, &container[..])] {
            for (command, _) in arms {
                // The one expected function and no other of the bed's.
                for (other, expected) in arms {
                    assert_eq!(
                        std::ptr::fn_addr_eq(part(bed, command), *expected),
                        command == other,
                        "{bed:?} {command}, compared with {other}"
                    );
                }
            }
        }
    }
}
