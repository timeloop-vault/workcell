//! The teardown module: `all`, the step list and the cleanup of a failed `up`. The `all` exit
//! codes of the shell driver's former stub tests are among them.

use std::io::{self, Write};

use workcell_live_host::runner::{Cmd, RunError, Runner, Stdin};
use workcell_live_host::signal::Stop::{Hangup, Interrupt, Terminate};
use workcell_live_host::teardown::{
    All, Outcome, Part, Step, or_clean_up, run_part, say, tear_down,
};

use crate::fake::{Answer, FAIL, Fake, OK};

type Script<'a> = &'a [(&'static str, Answer)];

const SECRET: &str = "sk-test-not-a-real-key";

/// Runs one command as a part does: its exit code, and 1 for any other error.
fn sh(runner: &mut dyn Runner, out: &mut dyn Write, cmd: &Cmd) -> u8 {
    match runner.check(cmd) {
        Ok(_) => 0,
        Err(e) => {
            say(out, &e);
            match e {
                RunError::Failed { code, .. } => code.map_or(1, |c| u8::try_from(c).unwrap()),
                _ => 1,
            }
        }
    }
}

fn tool(runner: &mut dyn Runner, out: &mut dyn Write, verb: &str) -> u8 {
    sh(runner, out, &Cmd::new("tool").args([verb, "unit"]))
}

/// A step's act: exit code 0 is done, 2 is nothing, 3 is foreign, all else is a failure.
fn act(runner: &mut dyn Runner, line: &str) -> Outcome {
    let mut words = line.split(' ');
    let cmd = Cmd::new(words.next().unwrap()).args(words);
    match runner.run(&cmd).map(|done| done.code) {
        Ok(Some(0)) => Outcome::Done("done".to_owned()),
        Ok(Some(2)) => Outcome::Nothing("absent".to_owned()),
        Ok(Some(3)) => Outcome::LeftAlone("foreign".to_owned()),
        Ok(code) => Outcome::Failed(format!("{cmd} gave {code:?}")),
        Err(e) => Outcome::Failed(e.to_string()),
    }
}

macro_rules! step {
    ($name:literal, $needs:expr, $line:literal) => {
        Step {
            name: $name,
            needs: $needs,
            act: |(), runner| act(runner, $line),
        }
    };
}

const DOWN: &[Step<()>] = &[
    step!("stop", &[], "tool stop unit"),
    step!("remove", &[], "tool rm unit"),
];

const ALL: All<()> = All {
    up: |(), runner, out| tool(runner, out, "up"),
    probe: Some(|(), runner, out| tool(runner, out, "probe")),
    check: |(), runner, out| tool(runner, out, "test"),
    down: |(), runner, out| tear_down(DOWN, &mut (), runner, out).code(),
};

const UP: (&str, Answer) = ("tool up unit", OK);
const PROBE: (&str, Answer) = ("tool probe unit", OK);
const TEST: (&str, Answer) = ("tool test unit", OK);
const STOP: (&str, Answer) = ("tool stop unit", OK);
const RM: (&str, Answer) = ("tool rm unit", OK);
const RM_FAILS: (&str, Answer) = ("tool rm unit", FAIL);

/// Runs `all` over the script and returns its exit code and output.
fn all(script: Script) -> (u8, String) {
    let mut fake = Fake::new(script);
    let mut out = Vec::new();
    let code = ALL.run(&mut (), &mut fake, &mut out);
    fake.finish();
    (code, String::from_utf8(out).unwrap())
}

#[test]
fn all_runs_down_and_keeps_the_first_failure() {
    let up7 = ("tool up unit", Answer::Exit(7, ""));
    let no_up = ("tool up unit", Answer::NoStart);
    let probe5 = ("tool probe unit", Answer::Exit(5, ""));
    let test3 = ("tool test unit", Answer::Exit(3, ""));
    let cases: [(u8, Script); 5] = [
        (7, &[up7, STOP, RM_FAILS]),
        (1, &[no_up, STOP, RM]),
        (3, &[UP, probe5, test3, STOP, RM_FAILS]),
        (1, &[UP, PROBE, TEST, STOP, RM_FAILS]),
        (0, &[UP, PROBE, TEST, STOP, RM]),
    ];
    for (want, script) in cases {
        let (code, out) = all(script);
        assert_eq!(code, want, "{out}");
        let reported = out.contains("probe failed to run (exit 5)");
        assert_eq!(reported, want == 3, "{out}");
    }
}

#[test]
fn a_stopped_all_runs_down_and_exits_with_the_signal() {
    let cases: [(u8, Script); 5] = [
        (
            143,
            &[("tool up unit", Answer::Interrupted(Terminate)), STOP, RM],
        ),
        (
            130,
            &[
                UP,
                ("tool probe unit", Answer::Interrupted(Interrupt)),
                STOP,
                RM,
            ],
        ),
        (
            143,
            &[("tool up unit", Answer::ThenStop(Terminate)), STOP, RM],
        ),
        (
            129,
            &[
                UP,
                PROBE,
                TEST,
                ("tool stop unit", Answer::Interrupted(Hangup)),
                RM,
            ],
        ),
        (
            130,
            &[
                UP,
                PROBE,
                TEST,
                ("tool stop unit", Answer::ThenStop(Interrupt)),
                RM,
            ],
        ),
    ];
    for (want, script) in cases {
        let (code, out) = all(script);
        assert_eq!(code, want, "{out}");
    }
}

#[test]
fn a_stop_after_a_failure_is_the_code_and_takes_no_command_of_down() {
    let failed: Part<()> = |(), runner, out| {
        tool(runner, out, "up");
        7
    };
    let plain = All {
        up: failed,
        probe: None,
        check: |(), _, _| 0,
        down: |(), runner, out| tool(runner, out, "rm"),
    };
    let mut fake = Fake::new(&[("tool up unit", Answer::ThenStop(Terminate)), RM]);
    assert_eq!(plain.run(&mut (), &mut fake, &mut Vec::new()), 143);
    fake.finish();
}

#[test]
fn a_stop_after_a_failed_probe_skips_the_check() {
    let stopped = All {
        probe: Some(|(), runner, out| {
            tool(runner, out, "probe");
            5
        }),
        ..ALL
    };
    let probe = ("tool probe unit", Answer::ThenStop(Terminate));
    let mut fake = Fake::new(&[UP, probe, STOP, RM]);
    assert_eq!(stopped.run(&mut (), &mut fake, &mut Vec::new()), 143);
    fake.finish();
}

#[test]
fn a_stop_between_two_commands_of_a_cleanup_takes_neither() {
    let two: Part<()> = |(), runner, out| {
        tool(runner, out, "stop");
        tool(runner, out, "rm")
    };
    let script = [("tool stop unit", Answer::ThenStop(Hangup)), RM];
    let mut fake = Fake::new(&script);
    let failed: Part<()> = |(), _, _| 7;
    let code = or_clean_up(failed, two, &mut (), &mut fake, &mut Vec::new());
    assert_eq!(code, 7);
    fake.finish();

    let step = Step {
        name: "unit",
        needs: &[],
        act: |(), runner| {
            act(runner, "tool stop unit");
            act(runner, "tool rm unit")
        },
    };
    let mut fake = Fake::new(&script);
    let report = tear_down(&[step], &mut (), &mut fake, &mut Vec::new());
    assert_eq!(report.code(), 0);
    fake.finish();
}

#[test]
fn a_part_that_swallows_the_interruption_ends_with_the_signal() {
    let parts: [Part<()>; 2] = [
        |(), runner, out| {
            tool(runner, out, "up");
            0
        },
        |(), runner, out| tool(runner, out, "up"),
    ];
    for part in parts {
        let mut fake = Fake::new(&[("tool up unit", Answer::Interrupted(Hangup))]);
        assert_eq!(run_part(part, &mut (), &mut fake, &mut Vec::new()), 129);
        fake.finish();
    }
}

#[test]
fn every_step_runs_whichever_one_fails() {
    const STEPS: &[Step<()>] = &[
        step!("a", &[], "tool rm a"),
        step!("b", &[], "tool rm b"),
        step!("c", &[], "tool rm c"),
    ];
    let down: Part<()> = |(), runner, out| tear_down(STEPS, &mut (), runner, out).code();
    let failures = [
        (FAIL, 1),
        (Answer::NoStart, 1),
        (Answer::Interrupted(Interrupt), 130),
    ];
    for (at, name) in ["a", "b", "c"].into_iter().enumerate() {
        for (failure, want) in failures {
            let mut script = [("tool rm a", OK), ("tool rm b", OK), ("tool rm c", OK)];
            script[at].1 = failure;
            let mut fake = Fake::new(&script);
            let mut out = Vec::new();
            assert_eq!(run_part(down, &mut (), &mut fake, &mut out), want);
            fake.finish();
            let out = String::from_utf8(out).unwrap();
            assert!(out.contains(&format!("WARNING: {name}: ")), "{out}");
            assert_eq!(out.matches("WARNING").count(), 1, "{out}");
        }
    }
}

const CONTAINER: &[Step<()>] = &[
    step!("look", &[], "tool look unit"),
    step!("unit", &["look"], "tool rm unit"),
    step!("token", &[], "tool rm token"),
    step!("stage", &["look"], "tool rm stage"),
    step!("profile", &["unit"], "tool rm profile"),
];

const POD: &[Step<()>] = &[
    step!("look", &[], "tool look unit"),
    step!("unit", &["look"], "tool rm unit"),
    step!("secret", &["look"], "tool rm secret"),
    step!("stage", &["look", "unit"], "tool rm stage"),
    step!("profile", &["look", "unit"], "tool rm profile"),
];

const MISTAKES: &[Step<()>] = &[
    step!("first", &[], "tool rm first"),
    step!("misspelt", &["frist"], "tool rm misspelt"),
    step!("early", &["last"], "tool rm early"),
    step!("last", &[], "tool rm last"),
    step!("twice", &[], "tool rm one"),
    step!("twice", &[], "tool rm two"),
    step!("after", &["twice"], "tool rm after"),
];

/// Runs the steps and checks the exit code and which steps were skipped for which need.
#[track_caller]
fn needs(steps: &[Step<()>], script: Script, code: u8, skipped: &[(&str, &str)]) {
    let mut fake = Fake::new(script);
    let report = tear_down(steps, &mut (), &mut fake, &mut Vec::new());
    fake.finish();
    let got: Vec<_> = report
        .outcomes
        .iter()
        .filter_map(|(name, outcome)| match outcome {
            Outcome::Skipped(need) => Some((*name, *need)),
            _ => None,
        })
        .collect();
    assert_eq!(got, skipped);
    assert_eq!(report.code(), code);
}

const LOOK: (&str, Answer) = ("tool look unit", OK);
const TOKEN: (&str, Answer) = ("tool rm token", OK);
const STAGE: (&str, Answer) = ("tool rm stage", OK);
const PROFILE: (&str, Answer) = ("tool rm profile", OK);
const SECRET_STEP: (&str, Answer) = ("tool rm secret", OK);
const CANNOT_TELL: (&str, Answer) = ("tool look unit", FAIL);

#[test]
fn container_mode_needs() {
    needs(
        CONTAINER,
        &[CANNOT_TELL, TOKEN],
        1,
        &[("unit", "look"), ("stage", "look"), ("profile", "unit")],
    );
    let kept: Script = &[LOOK, RM_FAILS, TOKEN, STAGE];
    needs(CONTAINER, kept, 1, &[("profile", "unit")]);
    let foreign = ("tool rm unit", Answer::Exit(3, ""));
    needs(CONTAINER, &[LOOK, foreign, TOKEN, STAGE, PROFILE], 0, &[]);
    let absent = ("tool look unit", Answer::Exit(2, ""));
    let gone = ("tool rm unit", Answer::Exit(2, ""));
    needs(CONTAINER, &[absent, gone, TOKEN, STAGE, PROFILE], 0, &[]);
}

#[test]
fn pod_mode_needs() {
    needs(
        POD,
        &[CANNOT_TELL],
        1,
        &[
            ("unit", "look"),
            ("secret", "look"),
            ("stage", "look"),
            ("profile", "look"),
        ],
    );
    needs(
        POD,
        &[LOOK, RM_FAILS, SECRET_STEP],
        1,
        &[("stage", "unit"), ("profile", "unit")],
    );
}

#[test]
fn a_need_that_no_earlier_step_has_skips_the_step() {
    needs(
        MISTAKES,
        &[
            ("tool rm first", OK),
            ("tool rm last", OK),
            ("tool rm one", FAIL),
            ("tool rm two", OK),
        ],
        1,
        &[("misspelt", "frist"), ("early", "last"), ("after", "twice")],
    );
}

#[test]
fn a_stop_between_steps_takes_no_command() {
    let down: Part<()> = |(), runner, out| tear_down(DOWN, &mut (), runner, out).code();
    let cases: [(u8, bool, Script); 2] = [
        (
            129,
            false,
            &[("tool stop unit", Answer::ThenStop(Hangup)), RM],
        ),
        (143, true, &[STOP, RM]),
    ];
    for (want, before, script) in cases {
        let mut fake = Fake::new(script);
        if before {
            fake.signal(Terminate);
        }
        let mut out = Vec::new();
        assert_eq!(run_part(down, &mut (), &mut fake, &mut out), want);
        fake.finish();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "stop: done\nremove: done\n"
        );
    }
}

/// An `up` that reaches its token step only after a first command succeeded.
fn up(ctx: &mut (), runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    let early = tool(runner, out, "look");
    if early != 0 {
        return early;
    }
    let body: Part<()> = |(), runner, out| sh(runner, out, &Cmd::new("tool").args(["copy"]));
    let clean: Part<()> = |(), runner, out| sh(runner, out, &Cmd::new("tool").args(["uncopy"]));
    or_clean_up(body, clean, ctx, runner, out)
}

#[test]
fn a_failed_or_stopped_up_cleans_up_once_and_keeps_its_code() {
    let copy = ("tool copy", OK);
    let fails = ("tool copy", Answer::Exit(7, ""));
    let interrupted = ("tool copy", Answer::Interrupted(Interrupt));
    let then_stop = ("tool copy", Answer::ThenStop(Terminate));
    let undo = ("tool uncopy", OK);
    // The last column says whether a failed cleanup is reported.
    let cases: [(u8, Script, bool); 6] = [
        (7, &[LOOK, fails, undo], false),
        (130, &[LOOK, interrupted, undo], false),
        (143, &[LOOK, then_stop, undo], false),
        (0, &[LOOK, copy], false),
        (7, &[LOOK, fails, ("tool uncopy", FAIL)], true),
        (1, &[CANNOT_TELL], false),
    ];
    for (want, script, warns) in cases {
        let mut fake = Fake::new(script);
        let mut out = Vec::new();
        assert_eq!(run_part(up, &mut (), &mut fake, &mut out), want);
        fake.finish();
        let out = String::from_utf8(out).unwrap();
        let warned = out.contains("WARNING: cleanup failed (exit 1)");
        assert_eq!(warned, warns, "{out}");
    }
}

/// A terminal that is gone.
struct Gone;

impl Write for Gone {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

#[test]
fn output_that_fails_changes_no_code_and_stops_no_step() {
    let probe5 = ("tool probe unit", Answer::Exit(5, ""));
    let mut fake = Fake::new(&[UP, probe5, TEST, ("tool stop unit", FAIL), RM]);
    assert_eq!(ALL.run(&mut (), &mut fake, &mut Gone), 1);
    fake.finish();
    let mut fake = Fake::new(&[LOOK, ("tool copy", FAIL), ("tool uncopy", FAIL)]);
    assert_eq!(run_part(up, &mut (), &mut fake, &mut Gone), 1);
    fake.finish();
}

#[test]
fn a_secret_leaves_only_on_stdin() {
    let part: Part<()> = |(), runner, out| {
        let load = Cmd::new("tool").args(["load"]).stdin(Stdin::new(SECRET));
        sh(runner, out, &load.capture())
    };
    for answer in [OK, FAIL, Answer::NoStart] {
        let mut fake = Fake::new(&[("tool load", answer)]);
        let mut out = Vec::new();
        run_part(part, &mut (), &mut fake, &mut out);
        fake.finish();
        assert_eq!(fake.calls[0].stdin.as_deref(), Some(SECRET.as_bytes()));
        assert!(fake.calls[0].captured);
        fake.assert_hidden(SECRET, &out);
    }
}
