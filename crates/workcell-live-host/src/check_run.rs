//! One run of the unit's checks, shown and saved to a file under `<work>/results` (E4).

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::files::{create_new, make_dir};
use crate::runner::{Cmd, RunError, Runner};
use crate::secrets::{Owners, Step};
use crate::settings::{Mode, Settings};
use crate::signal::Stop;
use crate::teardown::say;
use crate::token_copy::read_state;
use crate::work::WorkDir;

/// Where the unit has the list of measured versions.
const MEASURED_VERSIONS: &str = "/stage/measured-versions";

/// What [`check_run`] runs with.
#[derive(Clone, Copy)]
pub struct CheckRun<'a> {
    pub settings: &'a Settings,
    pub owners: &'a Owners,
    pub work: &'a WorkDir,
    pub unit: &'a str,
    /// Makes the command that runs the unit's program, such as `docker exec -i <unit> <program>`.
    /// The arguments follow.
    pub exec: fn() -> Cmd,
}

/// Runs the checks once and returns the program's exit code. It is 1, with a line that says why,
/// if there is none, or if a run that says 0 was not all saved or was cut off.
pub fn check_run(
    inputs: CheckRun<'_>,
    now: SystemTime,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> u8 {
    run(inputs, now, runner, out).unwrap_or_else(|why| {
        say(out, why);
        1
    })
}

fn run(
    inputs: CheckRun<'_>,
    now: SystemTime,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> Result<u8, String> {
    let CheckRun {
        settings,
        owners,
        work,
        unit,
        exec,
    } = inputs;
    // Before the results file: a refused setting leaves none.
    let stdin = Step::Run
        .stdin(settings, owners)
        .map_err(|e| e.to_string())?;
    let token_state = read_state(work).map_or("unknown", |state| state.as_str());

    let results = work.path().join("results");
    make_results(&results).map_err(|e| format!("cannot use {}: {e}", results.display()))?;
    // UTC in both, the file name too, where the shell took the local time.
    let [year, month, day, hour, minute, second] = utc(now);
    let path = results.join(format!(
        "check-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}.txt"
    ));
    let cannot_use = |e: io::Error| format!("cannot use {}: {e}", path.display());
    let file = create_new(&path).map_err(cannot_use)?;
    let mut saved = file.try_clone().map_err(cannot_use)?;

    let started = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z");
    let mut cmd = exec()
        .args(["run", "--bed", settings.bed.as_str()])
        .args(["--mode", settings.mode.as_str()])
        .args(["--token-state", token_state])
        .args(["--measured-versions", MEASURED_VERSIONS])
        .args(["--image", &settings.image])
        .args(["--unit", unit])
        .args(["--started", &started])
        .args(["--saved-as"])
        .args([&path])
        .args(["--c7-g-workflow", &settings.c7_g_workflow]);
    if settings.mode == Mode::Opencode {
        // `stdin` has refused opencode mode without a model.
        cmd = cmd.args(["--model", settings.model.as_deref().unwrap_or_default()]);
    }
    let done = runner.run(&cmd.stdin(stdin).save(file));
    // The signal ended the exec client here, which does not end the run in the unit.
    if let Err(RunError::Interrupted(stop)) = &done {
        stop_check(exec, &path, *stop, runner, out);
    }
    let done = done.map_err(|e| e.to_string())?;
    // First, so that it is said however the run ended.
    if let Some(e) = &done.unsaved {
        say(out, format!("{} is incomplete: {e}", path.display()));
    }
    let code = match done.code {
        Some(code) => {
            u8::try_from(code).map_err(|_| format!("the checks ended with the exit code {code}"))?
        }
        None => return Err("the checks were ended by a signal".to_owned()),
    };
    if done.unsaved.is_some() {
        return Ok(if code == 0 { 1 } else { code });
    }
    // An exec into the unit can give 0 when its stream drops. Only the program's last line says
    // that the run ended.
    if code == 0 && !ends_with_last_line(&mut saved, &path).map_err(cannot_use)? {
        return Err(format!(
            "the run was cut off: {} does not end with the program's last line",
            path.display()
        ));
    }
    Ok(code)
}

/// Asks the unit to end the check run that saves as `saved_as`, and no other. A failure is only a
/// warning, so that the exit code stays the signal's.
fn stop_check(
    exec: fn() -> Cmd,
    saved_as: &Path,
    stop: Stop,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) {
    say(
        out,
        format_args!("{stop}: ending the check run in the unit"),
    );
    // As in a cleanup: a signal that arrived while no command ran must not take this one.
    runner.take_stop();
    let cmd = exec().args(["stop-check", "--saved-as"]).args([saved_as]);
    if let Err(e) = runner.check(&cmd) {
        say(
            out,
            format_args!(
                "WARNING: {e}; the check run may still go on in the unit; `down` then `up` clears it"
            ),
        );
    }
}

/// Makes the directory of the results if it is missing. A link or a file there is an error.
fn make_results(dir: &Path) -> io::Result<()> {
    match make_dir(dir, 0o700) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if dir.symlink_metadata()?.is_dir() {
                Ok(())
            } else {
                Err(io::ErrorKind::NotADirectory.into())
            }
        }
        made => made,
    }
}

/// Whether the last line of `file` is `saved: <path>`. It reads the tail only, as the file's size
/// has no limit.
fn ends_with_last_line(file: &mut File, path: &Path) -> io::Result<bool> {
    let line = [b"saved: ", path.as_os_str().as_encoded_bytes(), b"\n"].concat();
    // One byte more, to see that the line starts there.
    let length = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(
        length.saturating_sub(line.len() as u64 + 1),
    ))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    Ok(tail
        .strip_suffix(line.as_slice())
        .is_some_and(|before| before.is_empty() || before == b"\n"))
}

/// Year, month, day, hour, minute and second of `time` in UTC. A time before 1970 counts as 1970.
fn utc(time: SystemTime) -> [u64; 6] {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // The days are counted from 0000-03-01, so a leap day ends its year, and in eras of 400
    // years, which all have 146097 days.
    let days = seconds / 86_400 + 719_468;
    let (era, of_era) = (days / 146_097, days % 146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    // Month 0 is March.
    let from_march = (5 * of_year + 2) / 153;
    let day = of_year - (153 * from_march + 2) / 5 + 1;
    let month = (from_march + 2) % 12 + 1;
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    let of_day = seconds % 86_400;
    [
        year,
        month,
        day,
        of_day / 3600,
        of_day / 60 % 60,
        of_day % 60,
    ]
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_date_of_a_time() {
        for (seconds, want) in [
            (0, [1970, 1, 1, 0, 0, 0]),
            (951_782_400, [2000, 2, 29, 0, 0, 0]),
            (1_709_210_096, [2024, 2, 29, 12, 34, 56]),
            (1_798_761_599, [2026, 12, 31, 23, 59, 59]),
            (1_798_761_600, [2027, 1, 1, 0, 0, 0]),
        ] {
            let time = UNIX_EPOCH + Duration::from_secs(seconds);
            assert_eq!(utc(time), want, "{seconds}");
        }
    }
}
