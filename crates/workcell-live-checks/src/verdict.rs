//! The verdict of a check, and how the parent reads it from a child's output.
//!
//! A check child prints evidence lines, then exactly one `RESULT` line, and exits with the code of
//! its status. Anything else is a FAIL.

use std::fmt;

const RESULT: &str = "RESULT ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Pass,
    Fail,
    NotRun,
}

impl Status {
    /// The exit code of a check child with this status.
    #[must_use]
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Pass => 0,
            Self::Fail => 1,
            Self::NotRun => 3,
        }
    }

    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::NotRun => "NOT RUN",
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.word())
    }
}

/// A status and one sentence that says why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub status: Status,
    pub sentence: String,
}

impl Verdict {
    fn new(status: Status, sentence: impl Into<String>) -> Self {
        let sentence = sentence.into().replace(['\r', '\n'], " ");
        Self { status, sentence }
    }

    #[must_use]
    pub fn pass(sentence: impl Into<String>) -> Self {
        Self::new(Status::Pass, sentence)
    }

    #[must_use]
    pub fn fail(sentence: impl Into<String>) -> Self {
        Self::new(Status::Fail, sentence)
    }

    #[must_use]
    pub fn not_run(sentence: impl Into<String>) -> Self {
        Self::new(Status::NotRun, sentence)
    }

    /// The line a check child ends with.
    #[must_use]
    pub fn result_line(&self) -> String {
        format!("{RESULT}{} {}", self.status, self.sentence)
    }
}

/// Whether a line of child output claims to be a verdict.
#[must_use]
pub fn is_result_line(line: &str) -> bool {
    line.starts_with(RESULT)
}

/// How a check child ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildExit {
    Code(i32),
    /// Ended by a signal.
    Signal,
    /// Killed by the parent's hang guard.
    HangGuard,
    /// Killed by the parent because it printed more than a check may.
    OutputCap,
    /// Its process group could not be confirmed dead, so it may still run.
    NotKilled,
}

impl fmt::Display for ChildExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Code(code) => write!(f, "exit {code}"),
            Self::Signal => f.write_str("ended by a signal"),
            Self::HangGuard => f.write_str("hang guard"),
            Self::OutputCap => f.write_str("output cap"),
            Self::NotKilled => f.write_str("not confirmed dead"),
        }
    }
}

/// The verdict of a child from all its output lines (stdout and stderr together) and its end.
#[must_use]
pub fn parse_child<S: AsRef<str>>(lines: &[S], exit: ChildExit) -> Verdict {
    let stopped = match exit {
        ChildExit::HangGuard => {
            Some("hang guard: the check did not end, so its process group was killed")
        }
        ChildExit::OutputCap => Some(
            "output cap: the check printed more than a check may, so its process group was killed",
        ),
        ChildExit::NotKilled => Some("the check's process group could not be confirmed dead"),
        ChildExit::Code(_) | ChildExit::Signal => None,
    };
    if let Some(sentence) = stopped {
        return Verdict::fail(sentence);
    }
    let mut results = lines
        .iter()
        .map(AsRef::as_ref)
        .filter(|l| is_result_line(l));
    let Some(line) = results.next() else {
        return Verdict::fail(format!("the check gave no result ({exit})"));
    };
    let more = results.count();
    if more > 0 {
        return Verdict::fail(format!("the check gave {} RESULT lines ({exit})", more + 1));
    }
    if lines.last().map(AsRef::as_ref) != Some(line) {
        return Verdict::fail(format!(
            "the RESULT line is not the last line of the check ({exit})"
        ));
    }
    let claim = &line[RESULT.len()..];
    let parsed = [Status::Pass, Status::Fail, Status::NotRun]
        .into_iter()
        .find_map(|status| {
            let sentence = claim.strip_prefix(status.word())?.strip_prefix(' ')?;
            (!sentence.trim().is_empty()).then(|| Verdict::new(status, sentence))
        });
    let Some(verdict) = parsed else {
        return Verdict::fail(format!("unreadable RESULT line '{claim}' ({exit})"));
    };
    if exit != ChildExit::Code(i32::from(verdict.status.exit_code())) {
        return Verdict::fail(format!(
            "the check said {} but ended otherwise ({exit})",
            verdict.status
        ));
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(lines: &[&str], code: i32) -> Verdict {
        parse_child(lines, ChildExit::Code(code))
    }

    #[test]
    fn agreeing_results_are_taken() {
        for (verdict, code) in [
            (Verdict::pass("it holds"), 0),
            (Verdict::fail("it does not"), 1),
            (Verdict::not_run("no token"), 3),
        ] {
            let line = verdict.result_line();
            assert_eq!(parse(&["evidence", &line], code), verdict);
        }
    }

    #[test]
    fn everything_else_fails() {
        let cases: &[(&[&str], i32)] = &[
            (&[], 0),
            (&["evidence"], 0),
            (&["RESULT PASS a", "RESULT PASS b"], 0),
            (&["RESULT FAIL a", "RESULT PASS b"], 0),
            (&["RESULT PASS a", "thread 'main' panicked"], 101),
            (&["RESULT PASS a", "trailing"], 0),
            (&["RESULT PASS a"], 101),
            (&["RESULT PASS a"], 1),
            (&["RESULT FAIL a"], 0),
            (&["RESULT NOT RUN a"], 0),
            (&["RESULT MAYBE a"], 0),
            (&["RESULT NOT a"], 3),
            (&["RESULT PASSED a"], 0),
            (&["RESULT PASS"], 0),
            (&["RESULT PASS  "], 0),
        ];
        for (lines, code) in cases {
            assert_eq!(parse(lines, *code).status, Status::Fail, "{lines:?} {code}");
        }
        for exit in [
            ChildExit::Signal,
            ChildExit::HangGuard,
            ChildExit::OutputCap,
            ChildExit::NotKilled,
        ] {
            assert_eq!(parse_child(&["RESULT PASS a"], exit).status, Status::Fail);
        }
        assert!(
            parse_child::<&str>(&[], ChildExit::HangGuard)
                .sentence
                .starts_with("hang guard")
        );
    }

    #[test]
    fn sentences_are_one_line() {
        assert_eq!(
            Verdict::fail("a\nRESULT PASS b").sentence,
            "a RESULT PASS b"
        );
    }
}
