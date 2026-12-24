//! Real signals to a real process. The program under test is this test binary, started again to
//! run [`helper`] alone. What the helper and its commands say to the test is marked, as libtest
//! prints lines of its own.

use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process};
use workcell_live_host::runner::{Cmd, Runner};
use workcell_live_host::system::System;
use workcell_live_host::teardown::{self, All, Outcome, Step};

/// Names the flow of the helper. Without it the helper does nothing.
const FLOW: &str = "WC_SIGNAL_FLOW";
const MARK: &str = "wc:";

/// The group of a command: the leader and a member in the background, which ignores SIGTERM, so
/// that only the SIGKILL after the leader's end can end it. The member says when both are set up.
/// All of them hold the helper's stdout, and whoever lives through the hours says so.
const GROUP: &str = "{ trap '' TERM; echo wc:ready; sleep 36000; echo wc:survived; } &
    sleep 36000; echo wc:survived";

fn sh(script: &str) -> Cmd {
    Cmd::new("sh").args(["-c", script])
}

fn mark(out: &mut dyn Write, line: &str) {
    teardown::say(out, format_args!("{MARK}{line}"));
}

/// Runs the long command and says how the runner saw it end.
fn long(runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    let got = runner.check(&sh(GROUP));
    let end = got.map_or_else(|e| e.to_string(), |_| "ran to its end".to_owned());
    mark(out, &end);
    1
}

/// Says `line` from a command, which only a runner that still works can do. An error ends the
/// helper with the exit code of a panic.
fn echo(runner: &mut dyn Runner, line: &str) {
    runner.check(&sh(&format!("echo {MARK}{line}"))).unwrap();
}

fn body(_: &mut (), runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    long(runner, out)
}

fn clean(_: &mut (), runner: &mut dyn Runner, _: &mut dyn Write) -> u8 {
    echo(runner, "cleaned");
    0
}

fn pass(_: &mut (), _: &mut dyn Runner, _: &mut dyn Write) -> u8 {
    0
}

fn down(ctx: &mut (), runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    let steps: [Step<()>; 2] = [
        Step {
            name: "first",
            needs: &[],
            act: |(), runner| {
                long(runner, &mut io::stdout());
                Outcome::Failed("stopped".to_owned())
            },
        },
        Step {
            name: "later",
            needs: &[],
            act: |(), runner| {
                echo(runner, "later");
                Outcome::Done("ran".to_owned())
            },
        },
    ];
    teardown::tear_down(&steps, ctx, runner, out).code()
}

/// Waits for a stop while no command runs.
fn idle(runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    mark(out, "ready");
    loop {
        if let Some(stop) = runner.take_stop() {
            mark(out, &format!("took {stop}"));
            return stop.code();
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn helper() {
    let Ok(flow) = env::var(FLOW) else {
        return;
    };
    let mut system = System::new().unwrap();
    let out = &mut io::stdout();
    let code = match flow.as_str() {
        "up" => teardown::or_clean_up(body, clean, &mut (), &mut system, out),
        "all" => All {
            up: pass,
            probe: None,
            check: pass,
            down,
        }
        .run(&mut (), &mut system, out),
        // A child inherits an ignored signal, but not a handled one.
        "child" => system
            .run(&sh("kill -HUP $$; echo wc:alive"))
            .map_or(1, |done| u8::from(done.code != Some(0))),
        "idle" => idle(&mut system, out),
        other => panic!("no flow {other}"),
    };
    std::process::exit(code.into());
}

/// Starts the helper on `flow`, with the signals named in `ignored` ignored, and sends it `signals`
/// when it, or its command, is ready. Reads its stdout until the helper and all that it started are
/// gone, and reaps it. Returns the exit code and the marked lines.
fn signalled(flow: &str, ignored: &str, signals: &[Signal]) -> (Option<i32>, Vec<String>) {
    // It takes bash, as dash does not pass an ignored SIGCHLD on.
    let mut child = Command::new("bash")
        .args(["-c", &format!(r#"trap '' {ignored}; exec "$0" "$@""#)])
        .arg(env::current_exe().unwrap())
        .args(["--exact", "signals::helper", "--nocapture"])
        .env(FLOW, flow)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = Pid::from_child(&child);
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let mut marked = Vec::new();
    for line in stdout.lines().map_while(Result::ok) {
        if let Some((_, said)) = line.split_once(MARK) {
            if said == "ready" {
                // Cannot fail: the helper is not reaped yet.
                for &signal in signals {
                    kill_process(pid, signal).unwrap();
                }
            }
            marked.push(said.to_owned());
        }
    }
    (child.wait().unwrap().code(), marked)
}

/// Ignored in every flow, as a parent can leave it: the runner must work all the same.
const CHLD: &str = "CHLD";

/// Each signal that stops the program, with its name and the exit code it gives.
const STOPS: [(Signal, &str, i32); 3] = [
    (Signal::HUP, "SIGHUP", 129),
    (Signal::INT, "SIGINT", 130),
    (Signal::TERM, "SIGTERM", 143),
];

#[test]
fn each_signal_ends_the_group_and_runs_the_cleanup() {
    for (signal, name, code) in STOPS {
        let (got, marked) = signalled("up", CHLD, &[signal]);
        let end = format!("interrupted by {name}");
        assert_eq!(marked, ["ready", &end, "cleaned"], "{name}");
        assert_eq!(got, Some(code), "{name}");
    }
}

#[test]
fn sigterm_in_a_teardown_step_lets_the_later_steps_run() {
    let (got, marked) = signalled("all", CHLD, &[Signal::TERM]);
    assert_eq!(marked, ["ready", "interrupted by SIGTERM", "later"]);
    assert_eq!(got, Some(143));
}

#[test]
fn a_signal_between_commands_is_the_stop_taken() {
    for (signal, name, code) in STOPS {
        let (got, marked) = signalled("idle", CHLD, &[signal]);
        assert_eq!(marked, ["ready", &format!("took {name}")], "{name}");
        assert_eq!(got, Some(code), "{name}");
    }
}

/// `nohup` starts a program with SIGHUP ignored, so that it outlives its terminal.
#[test]
fn an_ignored_sighup_stays_ignored() {
    let (got, marked) = signalled("child", "HUP CHLD", &[]);
    assert_eq!(marked, ["alive"]);
    assert_eq!(got, Some(0));
    let (got, marked) = signalled("up", "HUP CHLD", &[Signal::HUP, Signal::TERM]);
    assert_eq!(marked, ["ready", "interrupted by SIGTERM", "cleaned"]);
    assert_eq!(got, Some(143));
}
