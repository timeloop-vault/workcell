//! Cleanup that runs on every exit and cannot end early (ADR-0039 points 6 and 7).

use std::fmt::Display;
use std::io::Write;

use crate::runner::{Cmd, Done, RunError, Runner};
use crate::signal::Stop;

/// Notes the first stop signal that passes, so that a command which swallows the error cannot lose
/// it.
struct Noting<'a> {
    inner: &'a mut dyn Runner,
    stop: Option<Stop>,
    /// In a cleanup, a signal that arrives while no command runs must not take the next command.
    cleanup: bool,
}

impl Runner for Noting<'_> {
    fn run(&mut self, cmd: &Cmd) -> Result<Done, RunError> {
        if self.cleanup {
            self.take_stop();
        }
        let got = self.inner.run(cmd);
        if let Err(RunError::Interrupted(stop)) = &got {
            self.stop.get_or_insert(*stop);
        }
        got
    }

    fn take_stop(&mut self) -> Option<Stop> {
        let got = self.inner.take_stop();
        self.stop = self.stop.or(got);
        got
    }
}

/// A command or a piece of one. It returns its exit code.
pub type Part<C> = fn(&mut C, &mut dyn Runner, &mut dyn Write) -> u8;

/// Runs `part`. If a stop signal arrived, the exit code is the signal's, whatever the part says.
pub fn run_part<C>(part: Part<C>, ctx: &mut C, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
    run_noted(part, ctx, runner, out).0
}

/// [`run_part`], which also tells whether the part was stopped.
fn run_noted<C>(
    part: Part<C>,
    ctx: &mut C,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> (u8, bool) {
    let mut noting = Noting {
        inner: runner,
        stop: None,
        cleanup: false,
    };
    let code = part(ctx, &mut noting, out);
    // A signal may have come after the last command of the part.
    noting.take_stop();
    match noting.stop {
        Some(stop) => (stop.code(), true),
        None => (code, false),
    }
}

/// Runs `body`, and `clean` if it failed or was stopped. The exit code is that of `body`.
///
/// `up` uses this from the token step on, so that an earlier failure leaves an existing copy alone.
/// A stop can still arrive after the last act of `body`, so if `body` writes the record of a
/// completed `up`, `clean` must undo that too.
pub fn or_clean_up<C>(
    body: Part<C>,
    clean: Part<C>,
    ctx: &mut C,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> u8 {
    let code = run_part(body, ctx, runner, out);
    if code != 0 {
        say(out, format_args!("failed (exit {code}); cleaning up"));
        let mut runner = Noting {
            inner: runner,
            stop: None,
            cleanup: true,
        };
        let cleaned = run_part(clean, ctx, &mut runner, out);
        if cleaned != 0 {
            say(
                out,
                format_args!("WARNING: cleanup failed (exit {cleaned})"),
            );
        }
    }
    code
}

/// The `all` command.
pub struct All<C> {
    pub up: Part<C>,
    pub probe: Option<Part<C>>,
    pub check: Part<C>,
    pub down: Part<C>,
}

impl<C> All<C> {
    /// Always runs `down`. The exit code is the first failure of `up` or `check`, else that of
    /// `down`. A probe that fails is only reported, but one that is stopped ends the run.
    pub fn run(&self, ctx: &mut C, runner: &mut dyn Runner, out: &mut dyn Write) -> u8 {
        let mut code = run_part(self.up, ctx, runner, out);
        if code == 0
            && let Some(probe) = self.probe
        {
            let (probed, stopped) = run_noted(probe, ctx, runner, out);
            if stopped {
                code = probed;
            } else if probed != 0 {
                say(
                    out,
                    format_args!("probe failed to run (exit {probed}); going on"),
                );
            }
        }
        if code == 0 {
            code = run_part(self.check, ctx, runner, out);
        }
        let down = run_part(self.down, ctx, runner, out);
        if code == 0 { down } else { code }
    }
}

/// How a teardown step ended. A thing that is foreign is `LeftAlone`; one that is unknown is
/// `Failed`.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Done(String),
    Nothing(String),
    LeftAlone(String),
    Failed(String),
    /// Names the need that was not met. Only [`tear_down`] makes this.
    Skipped(&'static str),
}

impl Outcome {
    fn is_bad(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Skipped(_))
    }
}

/// One step of a teardown.
pub struct Step<C> {
    pub name: &'static str,
    /// Earlier steps that must have ended well before this one may act.
    pub needs: &'static [&'static str],
    pub act: fn(&mut C, &mut dyn Runner) -> Outcome,
}

/// What every step of a teardown came to, in order.
pub struct Report {
    pub outcomes: Vec<(&'static str, Outcome)>,
}

impl Report {
    /// 1 if any step failed or was skipped, else 0.
    #[must_use]
    pub fn code(&self) -> u8 {
        u8::from(self.outcomes.iter().any(|(_, outcome)| outcome.is_bad()))
    }
}

/// Goes through every step. A need that no earlier step met, a misspelt one included, skips the
/// step, so that a mistake fails the run and never deletes.
pub fn tear_down<C>(
    steps: &[Step<C>],
    ctx: &mut C,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> Report {
    let mut runner = Noting {
        inner: runner,
        stop: None,
        cleanup: true,
    };
    let mut outcomes: Vec<(&'static str, Outcome)> = Vec::new();
    for step in steps {
        let unmet = step.needs.iter().find(|&&need| {
            // All steps of that name, should there be more than one.
            let mut named = outcomes.iter().filter(|(name, _)| *name == need).peekable();
            named.peek().is_none() || named.any(|(_, outcome)| outcome.is_bad())
        });
        let outcome = if let Some(&need) = unmet {
            Outcome::Skipped(need)
        } else {
            (step.act)(ctx, &mut runner)
        };
        let name = step.name;
        match &outcome {
            Outcome::Done(what) => say(out, format_args!("{name}: {what}")),
            Outcome::Nothing(why) => say(out, format_args!("{name}: nothing to do: {why}")),
            Outcome::LeftAlone(why) => say(out, format_args!("{name}: left alone: {why}")),
            Outcome::Failed(why) => say(out, format_args!("WARNING: {name}: {why}")),
            Outcome::Skipped(need) => {
                say(out, format_args!("{name}: skipped: needs {need}"));
            }
        }
        outcomes.push((name, outcome));
    }
    Report { outcomes }
}

/// Writes one line and ignores errors: after SIGHUP the terminal is gone, and a `println!` that
/// panics would end the cleanup.
pub fn say(out: &mut dyn Write, line: impl Display) {
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}
