//! A check run that a stop signal interrupts is ended in the unit too, with `stop-check`.

use workcell_live_host::commands::{self, Ctx};
use workcell_live_host::pod_commands;
use workcell_live_host::signal::Stop::{Hangup, Interrupt, Terminate};
use workcell_live_host::teardown::Part;

use crate::container_bed::{Ran, Unit, our_image, ours};
use crate::fake::{Answer, FAIL, OK};
use crate::pod_bed::{EXEC, PodUnit, There};

const CONTAINER_EXEC: &str = "docker exec -i wce2e-container /stage/bin/workcell-live-checks";

#[derive(Debug, Clone, Copy)]
enum Via {
    Check,
    All,
}

/// Each command of each mode: whether it is pod mode, and how `check` runs.
const EVERY: [(bool, Via); 4] = [
    (false, Via::Check),
    (false, Via::All),
    (true, Via::Check),
    (true, Via::All),
];

/// The `stop-check` of the run that [`ran`] starts, with `{work}` to be filled in.
fn stop_check_line(exec: &str) -> String {
    format!("{exec} stop-check --saved-as {{work}}/results/check-20240229-123456.txt")
}

/// Runs `check` or `all` on a new bed. The check run is answered with `run`, or with a whole run
/// that passes. With `stop`, a `stop-check` follows it, which is answered with that.
fn ran(pod: bool, via: Via, run: Option<Answer>, stop: Option<Answer>) -> Ran {
    if pod {
        let mut u = PodUnit::new();
        let mut script = match via {
            Via::Check => {
                u.up();
                Vec::new()
            }
            Via::All => u.up_script(There::default()),
        };
        script.extend(u.check_script(run.unwrap_or(Answer::Exit(0, u.check_lines().1))));
        script.extend(stop.map(|answer| (u.line(&stop_check_line(EXEC)), answer)));
        let part: Part<Ctx> = match via {
            Via::Check => pod_commands::check,
            Via::All => {
                script.extend(u.down_script());
                pod_commands::all
            }
        };
        return u.run(part, &script);
    }
    let mut u = Unit::new();
    let mut script = match via {
        Via::Check => {
            u.up();
            Vec::new()
        }
        Via::All => {
            let mut script = u.up_script();
            script.extend(crate::container_rest::probe_script(&u, OK, OK));
            script
        }
    };
    let (line, saved) = u.check_lines();
    script.extend(ours());
    script.extend([our_image(), (line, run.unwrap_or(Answer::Exit(0, saved)))]);
    script.extend(stop.map(|answer| (u.line(&stop_check_line(CONTAINER_EXEC)), answer)));
    let part: Part<Ctx> = match via {
        Via::Check => commands::check,
        Via::All => {
            script.extend(u.down_script());
            commands::all
        }
    };
    u.run(part, &script)
}

/// [`ran`] with a run that `run` interrupts and a `stop-check` that is answered with `answer`.
fn interrupted(pod: bool, via: Via, run: Answer, answer: Answer) -> Ran {
    ran(pod, via, Some(run), Some(answer))
}

#[test]
fn every_stop_signal_ends_the_run_in_the_unit() {
    for (pod, via) in EVERY {
        for stop in [Hangup, Interrupt, Terminate] {
            let ran = interrupted(pod, via, Answer::Interrupted(stop), OK);
            assert_eq!(ran.code, stop.code(), "{}", ran.out);
            let said = format!("{stop}: ending the check run in the unit\n");
            assert!(ran.out.contains(&said), "{}", ran.out);
            assert!(!ran.out.contains("may still go on"), "{}", ran.out);
            // The value of `--saved-as` of the one call that has `word`.
            let saved_as = |word: &str| {
                let mut calls = ran.fake.calls.iter();
                let has = |args: &[String], want| args.iter().any(|a| a == want);
                let found = calls.find(|c| has(&c.args, word) && has(&c.args, "--saved-as"));
                let call = found.unwrap();
                let mut args = call.args.iter().skip_while(|a| *a != "--saved-as");
                (args.nth(1).unwrap(), call)
            };
            let (run_path, _) = saved_as("run");
            let (stop_path, call) = saved_as("stop-check");
            assert_eq!(stop_path, run_path);
            assert!(call.stdin.is_none() && !call.captured);
        }
    }
}

#[test]
fn a_stop_check_that_fails_warns_and_keeps_the_exit_code() {
    for (pod, via) in EVERY {
        for (answer, part) in [
            (FAIL, "failed with exit code 1"),
            (Answer::NoStart, "cannot start"),
            (Answer::Interrupted(Terminate), "interrupted by SIGTERM"),
        ] {
            // `all` still runs `down`: every line of its script must run.
            let ran = interrupted(pod, via, Answer::Interrupted(Interrupt), answer);
            assert_eq!(ran.code, Interrupt.code(), "{}", ran.out);
            let mut lines = ran.out.lines();
            let warning = lines.find(|l| l.starts_with("WARNING: ") && l.contains("check run"));
            let warning = warning.unwrap();
            assert!(warning.contains(part), "{warning}");
            let end = "; the check run may still go on in the unit; `down` then `up` clears it";
            assert!(warning.ends_with(end), "{warning}");
        }
    }
}

#[test]
fn a_signal_between_the_two_commands_does_not_take_the_stop_check() {
    for (pod, via) in EVERY {
        let run = Answer::InterruptedThenStop(Hangup, Terminate);
        let ran = interrupted(pod, via, run, OK);
        assert_eq!(ran.code, Hangup.code(), "{}", ran.out);
        assert!(!ran.out.contains("may still go on"), "{}", ran.out);
    }
}

#[test]
fn a_run_that_no_signal_interrupted_has_no_stop_check() {
    for (pod, via) in EVERY {
        for (run, code) in [
            (None, 0),
            (Some(Answer::Exit(1, "")), 1),
            (Some(Answer::Exit(3, "")), 3),
            (Some(Answer::Exit(0, "cut\n")), 1),
            (Some(Answer::Unsaved(None, "")), 1),
        ] {
            // A `stop-check` would be a command that the script does not have.
            let ran = ran(pod, via, run, None);
            assert_eq!(ran.code, code, "{}", ran.out);
        }
    }
}
