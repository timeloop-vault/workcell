//! The driver: runs the twelve checks and judges what they print.

use std::io::Write;

use crate::identity::Identity;
use crate::redact::Redactor;
use crate::secrets::Secrets;
use crate::settings::{Bed, CheckSettings, Mode};
use crate::summary::{self, RUN_ORDER, Statuses};
use crate::verdict::{self, ChildExit, Status, Verdict};

const RUN_ID: &str = "RUNID ";
/// The verdict of every check after one that may still run.
const NOT_STARTED: &str = "not started: an earlier process group could not be confirmed dead, so \
                           this check could run beside it";

/// Everything `run` is told that is not secret.
#[derive(Clone, Debug)]
pub struct RunSettings {
    pub bed: Bed,
    pub mode: Mode,
    pub token_state: String,
    pub model: Option<String>,
    pub c7_g_workflow: String,
    pub unit: String,
    /// The start time, as the caller words it, for the first line.
    pub started: Option<String>,
    /// Where the caller saves the output, only to be named in it.
    pub saved_as: Option<String>,
}

/// The line a check prints to hand its run id to later checks.
#[must_use]
pub fn run_id_line(id: &str) -> String {
    format!("{RUN_ID}{id}")
}

/// The child processes the driver starts.
pub trait Children {
    /// Removes the file an earlier `hello` run left, before check 4. A failure does not matter,
    /// except [`ChildExit::NotKilled`].
    fn remove_old_hello(&mut self) -> ChildExit;

    /// Removes, before check 1, what an earlier run left that would make a check fail falsely, and
    /// hands over one line for each removal that failed.
    fn clear_leftovers(&mut self, line: &mut dyn FnMut(&[u8])) -> ChildExit;

    /// Runs `check <args>` as `identity` with `stdin`, and hands over each output line (stdout and
    /// stderr together, without the line break) as it comes.
    fn check(
        &mut self,
        identity: Identity,
        args: &[String],
        stdin: &str,
        line: &mut dyn FnMut(&[u8]),
    ) -> ChildExit;
}

/// The one way out: every line is redacted here.
pub(crate) struct Output<'a> {
    redactor: &'a Redactor,
    out: &'a mut dyn Write,
}

impl<'a> Output<'a> {
    pub(crate) fn new(redactor: &'a Redactor, out: &'a mut dyn Write) -> Self {
        Self { redactor, out }
    }

    pub(crate) fn emit(&mut self, line: &[u8]) {
        let mut line = self.redactor.line(line);
        line.push(b'\n');
        // A reader that went away changes no verdict; the exit code still tells.
        let _ = self.out.write_all(&line).and_then(|()| self.out.flush());
    }

    pub(crate) fn text(&mut self, line: &str) {
        self.emit(line.as_bytes());
    }
}

/// The arguments of `check` for check `n`.
#[must_use]
pub fn check_args(n: u8, settings: &CheckSettings) -> Vec<String> {
    let mut args = vec![n.to_string()];
    let mut flag = |name: &str, value: &str| args.extend([name.to_owned(), value.to_owned()]);
    flag("--bed", settings.bed.word());
    flag("--mode", settings.mode.word());
    if let Some(model) = &settings.model {
        flag("--model", model);
    }
    if let Some(id) = &settings.run_id {
        flag("--run-id", id);
    }
    flag("--c7-g-workflow", &settings.c7_g_workflow);
    if !settings.token_state.is_empty() {
        flag("--token-state", &settings.token_state);
    }
    args
}

fn plain_run_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn run_check(
    n: u8,
    settings: &CheckSettings,
    secrets: &Secrets,
    children: &mut dyn Children,
    output: &mut Output<'_>,
) -> (Verdict, Option<String>, ChildExit) {
    let mut lines = Vec::new();
    let mut run_id = None;
    let exit = children.check(
        Identity::for_check(n),
        &check_args(n, settings),
        &secrets.for_check(n).to_stdin(),
        &mut |raw| {
            let line = String::from_utf8_lossy(raw).replace('\r', "");
            if let Some(id) = line.strip_prefix(RUN_ID) {
                if plain_run_id(id) {
                    run_id = Some(id.to_owned());
                }
                output.text(&format!("  run id: {id}"));
            } else if !verdict::is_result_line(&line) {
                let mut indented = b"  ".to_vec();
                indented.extend(raw.iter().filter(|b| **b != b'\r'));
                output.emit(&indented);
            }
            lines.push(line);
        },
    );
    (verdict::parse_child(&lines, exit), run_id, exit)
}

/// Runs all checks and returns the exit code of `run`. `bwrap` is the line of the passed version
/// gate.
pub fn run(
    settings: &RunSettings,
    secrets: &Secrets,
    redactor: &Redactor,
    bwrap: &str,
    children: &mut dyn Children,
    out: &mut dyn Write,
) -> u8 {
    let (bed, mode) = (settings.bed, settings.mode);
    let mut output = Output { redactor, out };
    let started = settings
        .started
        .as_ref()
        .map_or_else(String::new, |s| format!(", {s}"));
    output.text(&format!(
        "live e2e check, {} {}, token state: {}{started}",
        bed.word(),
        settings.unit,
        summary::shown_token_state(&settings.token_state),
    ));
    if let Some(path) = &settings.saved_as {
        output.text(&format!("output is redacted and saved to {path}"));
    }
    output.text(bwrap);
    if mode == Mode::Opencode {
        output.text("mode: opencode (upstream shown as <upstream>)");
    }

    let mut statuses: Statuses = [None; summary::CHECKS as usize];
    let mut check = CheckSettings {
        bed,
        mode,
        model: settings.model.clone(),
        run_id: None,
        c7_g_workflow: settings.c7_g_workflow.clone(),
        token_state: settings.token_state.clone(),
    };
    // Set once a process group may still be running: nothing more is started then.
    let mut left_alive = false;
    match children.clear_leftovers(&mut |line| output.emit(&[b"  ", line].concat())) {
        ChildExit::Code(0) => {}
        ChildExit::NotKilled => {
            left_alive = true;
            output.text(
                "  the removal of leftovers left a process group that could not be confirmed dead",
            );
        }
        other => output.text(&format!(
            "  the removal of leftovers did not end well ({other:?})"
        )),
    }
    for n in RUN_ORDER {
        output.text("");
        output.text(&format!("== CHECK {n}: {}", summary::name(n, mode)));
        if n == 4 && !left_alive && children.remove_old_hello() == ChildExit::NotKilled {
            left_alive = true;
            output.text(
                "  the removal of the old hello file left a process group that could not be \
                 confirmed dead",
            );
        }
        let verdict = if left_alive {
            Verdict::fail(NOT_STARTED)
        } else {
            let skipped = summary::skip(n, bed, mode, &settings.token_state, statuses[3]);
            skipped.unwrap_or_else(|| {
                let (verdict, run_id, exit) = run_check(n, &check, secrets, children, &mut output);
                left_alive = exit == ChildExit::NotKilled;
                if n == 4 {
                    check.run_id = run_id;
                }
                verdict
            })
        };
        statuses[usize::from(n - 1)] = Some(verdict.status);
        output.text(&record_line(n, verdict.status, &verdict.sentence));
    }

    output.text("");
    output.text("== SUMMARY");
    for line in summary::lines(&statuses, mode) {
        output.text(&line);
    }
    if let Some(path) = &settings.saved_as {
        output.text(&format!("saved: {path}"));
    }
    summary::Tally::of(&statuses, mode).exit_code()
}

fn record_line(n: u8, status: Status, sentence: &str) -> String {
    format!("CHECK {n}: {status} - {sentence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        /// Check number, identity, arguments and stdin of each start.
        started: Vec<(u8, Identity, Vec<String>, String)>,
        removed: usize,
        check4_fails: bool,
        /// The check that is left running.
        not_killed: Option<u8>,
        removal_not_killed: bool,
        /// The line of a removal of a leftover that failed, and how that removal ended.
        leftovers: Option<(&'static str, ChildExit)>,
        /// How often leftovers were cleared, and how many checks had started then.
        cleared: Vec<usize>,
    }

    impl Children for Fake {
        fn remove_old_hello(&mut self) -> ChildExit {
            self.removed += 1;
            if self.removal_not_killed {
                ChildExit::NotKilled
            } else {
                ChildExit::Code(0)
            }
        }

        fn clear_leftovers(&mut self, line: &mut dyn FnMut(&[u8])) -> ChildExit {
            self.cleared.push(self.started.len());
            let Some((text, exit)) = self.leftovers else {
                return ChildExit::Code(0);
            };
            line(text.as_bytes());
            exit
        }

        fn check(
            &mut self,
            identity: Identity,
            args: &[String],
            stdin: &str,
            line: &mut dyn FnMut(&[u8]),
        ) -> ChildExit {
            let n: u8 = args[0].parse().unwrap();
            self.started
                .push((n, identity, args.to_vec(), stdin.to_owned()));
            line(b"saw sk-ant-abc at models.example.com\r");
            if n == 4 {
                line(run_id_line("run-1").as_bytes());
            }
            let verdict = if n == 4 && self.check4_fails {
                Verdict::fail("no")
            } else {
                Verdict::pass("yes, key1")
            };
            line(verdict.result_line().as_bytes());
            if self.not_killed == Some(n) {
                return ChildExit::NotKilled;
            }
            ChildExit::Code(i32::from(verdict.status.exit_code()))
        }
    }

    fn drive(mode: Mode, token: &str, fake: &mut Fake) -> (u8, String) {
        let settings = RunSettings {
            bed: Bed::Pod,
            mode,
            token_state: token.into(),
            model: None,
            c7_g_workflow: "slow".into(),
            unit: "wce2e".into(),
            started: None,
            saved_as: None,
        };
        let secrets = match mode {
            Mode::Claude => Secrets::default(),
            // As `run` reads it: the raw key comes in, and only its pattern goes on.
            Mode::Opencode => Secrets::from_caller(
                "upstream=http://models.example.com/v1\nkey=key1\n\
                 control-url=https://control.test\n",
            )
            .unwrap(),
        };
        let redactor = Redactor::new(&secrets).unwrap();
        let mut out = Vec::new();
        let code = run(&settings, &secrets, &redactor, "bw", fake, &mut out);
        (code, String::from_utf8(out).unwrap())
    }

    fn order(fake: &Fake) -> Vec<u8> {
        fake.started.iter().map(|s| s.0).collect()
    }

    #[test]
    fn opencode_runs_all_in_order_and_redacts() {
        let mut fake = Fake::default();
        let (code, out) = drive(Mode::Opencode, "", &mut fake);
        assert_eq!(code, 0);
        assert_eq!(order(&fake), RUN_ORDER);
        assert_eq!(fake.removed, 1);
        assert!(!out.contains("key1") && !out.contains("example") && !out.contains("sk-ant"));
        assert!(out.contains("  saw [REDACTED] at <upstream>\n"));
        assert!(out.contains("CHECK 1: PASS - yes, [REDACTED]\n"));
        assert!(!out.contains("RESULT"));
        for (n, identity, args, stdin) in &fake.started {
            assert_eq!(*identity, Identity::for_check(*n));
            assert!(!args.join(" ").contains("example"));
            assert_eq!(
                args.contains(&"run-1".to_owned()),
                [2, 3, 5, 6, 8, 9, 10, 11, 12, 7].contains(n)
            );
            assert_eq!(stdin.starts_with("upstream="), *n == 1);
            assert_eq!(stdin.starts_with("key-pattern="), *n == 2);
            assert!(!stdin.contains("key1") && !args.join(" ").contains("key1"));
            assert_eq!(stdin.starts_with("control-url="), *n == 8);
            assert!(!args.join(" ").contains("control.test"));
            assert_eq!(stdin.is_empty(), ![1, 2, 8].contains(n));
        }
    }

    #[test]
    fn placeholder_and_failed_check_4_give_not_run() {
        let mut fake = Fake::default();
        let (code, out) = drive(Mode::Claude, "placeholder", &mut fake);
        assert_eq!(code, 3);
        assert_eq!(order(&fake), [2, 3, 6, 8, 9, 10, 11, 12, 7]);
        assert_eq!(fake.removed, 1);
        assert!(out.contains("CHECK 4: NOT RUN - the Secret holds the placeholder token"));

        let mut fake = Fake {
            check4_fails: true,
            ..Fake::default()
        };
        let (code, out) = drive(Mode::Opencode, "", &mut fake);
        assert_eq!(code, 1);
        assert!(!order(&fake).contains(&5));
        assert!(out.contains("CHECK 5: NOT RUN - check 4"));
    }

    #[test]
    fn nothing_starts_beside_a_group_that_may_still_run() {
        let mut fake = Fake {
            not_killed: Some(4),
            ..Fake::default()
        };
        let (code, out) = drive(Mode::Claude, "real", &mut fake);
        assert_eq!(code, 1);
        assert_eq!(order(&fake), [1, 4]);
        assert!(out.contains("CHECK 4: FAIL - the check's process group could not be confirmed"));
        for n in [2, 3, 5, 6, 8, 9, 10, 11, 12, 7] {
            assert!(
                out.contains(&format!("CHECK {n}: FAIL - not started:")),
                "{n}"
            );
        }

        let mut fake = Fake {
            removal_not_killed: true,
            ..Fake::default()
        };
        let (code, out) = drive(Mode::Claude, "real", &mut fake);
        assert_eq!(code, 1);
        assert_eq!(order(&fake), [1]);
        assert!(out.contains("removal of the old hello file left a process group"));
        assert!(out.contains("CHECK 4: FAIL - not started:"));
    }

    #[test]
    fn leftovers_are_cleared_once_before_check_1_and_a_failure_changes_no_verdict() {
        let mut fake = Fake {
            leftovers: Some(("could not remove x", ChildExit::Code(0))),
            ..Fake::default()
        };
        let (code, out) = drive(Mode::Claude, "real", &mut fake);
        assert_eq!((code, &fake.cleared), (0, &vec![0]));
        let at = out.find("  could not remove x\n").unwrap();
        assert!(at < out.find("== CHECK 1").unwrap(), "{out}");

        let mut fake = Fake {
            leftovers: Some(("", ChildExit::NotKilled)),
            ..Fake::default()
        };
        let (code, out) = drive(Mode::Claude, "real", &mut fake);
        assert_eq!(code, 1);
        assert_eq!(order(&fake), [0_u8; 0]);
        assert!(out.contains("removal of leftovers left a process group"));
        assert!(out.contains("CHECK 1: FAIL - not started:"));
    }

    #[test]
    fn run_ids_that_could_be_options_are_dropped() {
        assert!(plain_run_id("0b1c-22"));
        for bad in ["", "--mode", "a b", "../x"] {
            assert!(!plain_run_id(bad), "{bad}");
        }
    }
}
