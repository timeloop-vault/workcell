//! Check order, names, the NOT RUN rules of the driver, the summary and the exit code, as in
//! `cmd_check` of the bed scripts.

use crate::settings::{Bed, Mode};
use crate::verdict::{Status, Verdict};

/// Check 4 makes the session directory that 2, 3 and 5 look at; check 7 restarts serve, so 8 to
/// 12 run before it.
pub const RUN_ORDER: [u8; 12] = [1, 4, 2, 3, 5, 6, 8, 9, 10, 11, 12, 7];

pub const CHECKS: u8 = 12;

/// The statuses of checks 1 to 12, at index 0 to 11.
pub type Statuses = [Option<Status>; CHECKS as usize];

#[must_use]
pub fn name(n: u8, mode: Mode) -> &'static str {
    let opencode = mode == Mode::Opencode;
    match n {
        1 if opencode => "key injection and a real upstream answer (openai-compatible)",
        1 => "token injection and a real upstream answer",
        2 if opencode => "API key not readable or findable inside the sandbox",
        2 => "token not readable or findable inside the sandbox",
        3 => "loopback reach from inside the sandbox",
        4 if opencode => "real opencode 2.x step through the engine (hello)",
        4 => "real Claude Code step through the engine (hello)",
        5 if opencode => "opencode 2.x model requests went through agentgateway",
        5 => "opencode 2.x with auth: subscription",
        6 => "SESSION_KEY and read-only config dir",
        7 => "uid split: gateway 1001, serve 1002, harness 1000",
        8 => "command step (run: shell)",
        9 => "forge git route and command step profiles",
        10 => "`.git` protection in agent steps",
        11 => "HTTP step (call: http) through the forge API route",
        12 => "CI over HTTP workflow through the named endpoint",
        _ => "no such check",
    }
}

/// The verdict of a check the driver does not start, or `None` when it starts it.
#[must_use]
pub fn skip(
    n: u8,
    bed: Bed,
    mode: Mode,
    token_state: &str,
    check4: Option<Status>,
) -> Option<Verdict> {
    let claude = mode == Mode::Claude;
    match n {
        1 | 4 if claude && token_state != "real" => {
            let holder = match bed {
                Bed::Pod => "the Secret",
                Bed::Container => "the token copy",
            };
            Some(Verdict::not_run(format!(
                "{holder} holds the placeholder token (token state: {})",
                shown_token_state(token_state)
            )))
        }
        5 if bed == Bed::Container => Some(Verdict::not_run(
            "container mode has no opencode mode and no OpenAI-compatible model server \
             configured; this host cannot reach the model server check 5 needs, so run it in pod \
             mode with WORKCELL_E2E_MODE=opencode",
        )),
        5 if claude => Some(Verdict::not_run(
            "check 5 runs in opencode mode; run with WORKCELL_E2E_MODE=opencode",
        )),
        5 if check4 != Some(Status::Pass) => Some(Verdict::not_run(
            "check 4 (opencode hello run) did not pass, so there is nothing to confirm",
        )),
        _ => None,
    }
}

#[must_use]
pub fn shown_token_state(token_state: &str) -> &str {
    if token_state.is_empty() {
        "unknown"
    } else {
        token_state
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tally {
    pub failures: usize,
    /// Check 5 is not counted in claude mode, where it never runs.
    pub not_run: usize,
}

impl Tally {
    /// A check with no status counts as a failure.
    #[must_use]
    pub fn of(statuses: &Statuses, mode: Mode) -> Self {
        let mut tally = Self {
            failures: 0,
            not_run: 0,
        };
        for (n, status) in (1..=CHECKS).zip(statuses) {
            match status {
                Some(Status::Pass) => {}
                Some(Status::NotRun) => {
                    tally.not_run += usize::from(n != 5 || mode == Mode::Opencode);
                }
                Some(Status::Fail) | None => tally.failures += 1,
            }
        }
        tally
    }

    #[must_use]
    pub fn exit_code(self) -> u8 {
        if self.failures > 0 {
            1
        } else if self.not_run > 0 {
            3
        } else {
            0
        }
    }
}

/// The summary lines, checks 1 to 12.
#[must_use]
pub fn lines(statuses: &Statuses, mode: Mode) -> Vec<String> {
    let mut lines: Vec<String> = (1..=CHECKS)
        .zip(statuses)
        .map(|(n, status)| {
            let status = status.unwrap_or(Status::Fail);
            format!("CHECK {n}  {status:<8} {}", name(n, mode))
        })
        .collect();
    let tally = Tally::of(statuses, mode);
    let note = match mode {
        Mode::Claude => " (excluding check 5)",
        Mode::Opencode => "",
    };
    lines.push(format!(
        "failures: {}, not run{note}: {}",
        tally.failures, tally.not_run
    ));
    lines.push(format!("exit code: {}", tally.exit_code()));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: Option<Status> = Some(Status::Pass);

    fn with(n: u8, status: Option<Status>) -> Statuses {
        let mut statuses = [PASS; 12];
        statuses[usize::from(n - 1)] = status;
        statuses
    }

    #[test]
    fn exit_codes_in_both_modes() {
        let code = |statuses: &Statuses, mode| Tally::of(statuses, mode).exit_code();
        for mode in [Mode::Claude, Mode::Opencode] {
            assert_eq!(code(&[PASS; 12], mode), 0);
            assert_eq!(code(&with(2, Some(Status::NotRun)), mode), 3);
            assert_eq!(code(&with(5, Some(Status::Fail)), mode), 1);
            assert_eq!(code(&with(3, None), mode), 1);
            let mut both = with(1, Some(Status::Fail));
            both[1] = Some(Status::NotRun);
            assert_eq!(code(&both, mode), 1);
        }
        let five = with(5, Some(Status::NotRun));
        assert_eq!(code(&five, Mode::Claude), 0);
        assert_eq!(code(&five, Mode::Opencode), 3);
    }

    #[test]
    fn summary_lists_one_to_twelve() {
        let lines = lines(&with(5, Some(Status::NotRun)), Mode::Claude);
        assert_eq!(lines.len(), 14);
        assert_eq!(
            lines[0],
            "CHECK 1  PASS     token injection and a real upstream answer"
        );
        assert!(lines[4].starts_with("CHECK 5  NOT RUN  "));
        assert_eq!(lines[12], "failures: 0, not run (excluding check 5): 0");
        assert_eq!(lines[13], "exit code: 0");
    }

    #[test]
    fn check_7_runs_last_and_9_to_12_before_it() {
        assert_eq!(RUN_ORDER, [1, 4, 2, 3, 5, 6, 8, 9, 10, 11, 12, 7]);
    }

    #[test]
    fn not_run_rules() {
        let skipped = |n, bed, mode, token, check4| skip(n, bed, mode, token, check4).is_some();
        for n in [1, 4] {
            assert!(skipped(n, Bed::Pod, Mode::Claude, "placeholder", None));
            assert!(skipped(n, Bed::Container, Mode::Claude, "", None));
            assert!(!skipped(n, Bed::Pod, Mode::Claude, "real", None));
            assert!(!skipped(n, Bed::Pod, Mode::Opencode, "placeholder", None));
        }
        assert!(skipped(5, Bed::Pod, Mode::Claude, "real", PASS));
        assert!(skipped(5, Bed::Container, Mode::Claude, "real", PASS));
        assert!(skipped(
            5,
            Bed::Pod,
            Mode::Opencode,
            "real",
            Some(Status::Fail)
        ));
        assert!(skipped(5, Bed::Pod, Mode::Opencode, "real", None));
        assert!(!skipped(5, Bed::Pod, Mode::Opencode, "", PASS));
        for n in [2, 3, 6, 7, 8, 9, 10, 11, 12] {
            assert!(!skipped(n, Bed::Pod, Mode::Claude, "placeholder", None));
        }
        let text = skip(1, Bed::Pod, Mode::Claude, "", None).unwrap().sentence;
        assert!(text.ends_with("(token state: unknown)"));
    }
}
