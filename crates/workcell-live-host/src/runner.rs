//! The one way to run an external command (ADR-0039 point 3): the real runner is
//! [`crate::system::System`], tests use a fake.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;

use crate::signal::Stop;

/// What a child gets on stdin. It may hold a secret, so it has no `Debug`, `Display`, `Clone`,
/// `Deref` or `AsRef`: it cannot get into output or be copied by accident (ADR-0039 point 8).
pub struct Stdin(Vec<u8>);

impl Stdin {
    #[must_use]
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self(bytes.into())
    }

    /// The bytes. Only for the runner that hands them to the child.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

/// Where the child's stdout goes. Its stderr is always ours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stdout {
    /// To our stdout.
    Show,
    /// Into [`Done::stdout`].
    Capture,
}

/// One command to run. No `Debug`, as [`Stdin`] has none; `Display` leaves stdin out.
pub struct Cmd {
    program: OsString,
    args: Vec<OsString>,
    stdin: Option<Stdin>,
    stdout: Stdout,
}

impl Cmd {
    /// `program` with no arguments, nothing on stdin and its stdout shown.
    #[must_use]
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            stdin: None,
            stdout: Stdout::Show,
        }
    }

    /// Adds arguments.
    #[must_use]
    pub fn args(mut self, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    #[must_use]
    pub fn stdin(mut self, stdin: Stdin) -> Self {
        self.stdin = Some(stdin);
        self
    }

    #[must_use]
    pub fn capture(mut self) -> Self {
        self.stdout = Stdout::Capture;
        self
    }

    #[must_use]
    pub fn get_program(&self) -> &OsStr {
        &self.program
    }

    #[must_use]
    pub fn get_args(&self) -> &[OsString] {
        &self.args
    }

    /// `None` means that the child reads `/dev/null`.
    #[must_use]
    pub fn get_stdin(&self) -> Option<&Stdin> {
        self.stdin.as_ref()
    }

    #[must_use]
    pub fn get_stdout(&self) -> Stdout {
        self.stdout
    }
}

impl fmt::Display for Cmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.program.to_string_lossy())?;
        for arg in &self.args {
            write!(f, " {}", arg.to_string_lossy())?;
        }
        Ok(())
    }
}

/// How a command ended.
#[derive(Debug)]
pub struct Done {
    /// `None`: a signal that was not ours ended it.
    pub code: Option<i32>,
    /// Empty unless the command was to be captured.
    pub stdout: Vec<u8>,
}

/// Why a command gave no usable result. No variant holds stdin or captured output.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("cannot start {command}: {source}")]
    Start { command: String, source: io::Error },
    #[error("interrupted by {0}")]
    Interrupted(Stop),
    #[error("{command} {}", ending(*.code))]
    Failed { command: String, code: Option<i32> },
    #[error("{command} exited with 0 but did not take all of its stdin")]
    StdinNotTaken { command: String },
    #[error("cannot follow {command}: {source}")]
    Watch { command: String, source: io::Error },
}

fn ending(code: Option<i32>) -> String {
    match code {
        Some(code) => format!("failed with exit code {code}"),
        None => "was ended by a signal".to_owned(),
    }
}

/// Runs commands. A stop signal interrupts exactly one [`Runner::run`]: the one that is running
/// or, if none is, the next one, which returns [`RunError::Interrupted`] and starts nothing. Later
/// runs work normally, so cleanup can use the same runner.
pub trait Runner {
    /// Runs `cmd` to its end. An exit code other than 0 is `Ok`.
    ///
    /// # Errors
    ///
    /// The command cannot be started or followed, it did not take its stdin, or a stop signal
    /// interrupted it.
    fn run(&mut self, cmd: &Cmd) -> Result<Done, RunError>;

    /// Takes the stop signals that arrived while no command ran and returns the first.
    fn take_stop(&mut self) -> Option<Stop>;

    /// Runs `cmd`, which must exit with 0, and returns its captured stdout.
    ///
    /// # Errors
    ///
    /// Those of [`Runner::run`], and [`RunError::Failed`] for any other end.
    fn check(&mut self, cmd: &Cmd) -> Result<Vec<u8>, RunError> {
        let done = self.run(cmd)?;
        match done.code {
            Some(0) => Ok(done.stdout),
            code => Err(RunError::Failed {
                command: cmd.to_string(),
                code,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_displays_without_its_stdin() {
        let cmd = Cmd::new("docker")
            .args(["run", "image"])
            .stdin(Stdin::new("sk-test-not-a-real-key"));
        assert_eq!(cmd.to_string(), "docker run image");
    }

    #[test]
    fn errors_say_what_happened() {
        let command = || "tool arg".to_owned();
        let source = || io::Error::other("no");
        let cases = [
            (
                RunError::Start {
                    command: command(),
                    source: source(),
                },
                "cannot start tool arg: no",
            ),
            (RunError::Interrupted(Stop::Hangup), "interrupted by SIGHUP"),
            (
                RunError::Failed {
                    command: command(),
                    code: Some(3),
                },
                "tool arg failed with exit code 3",
            ),
            (
                RunError::Failed {
                    command: command(),
                    code: None,
                },
                "tool arg was ended by a signal",
            ),
            (
                RunError::StdinNotTaken { command: command() },
                "tool arg exited with 0 but did not take all of its stdin",
            ),
            (
                RunError::Watch {
                    command: command(),
                    source: source(),
                },
                "cannot follow tool arg: no",
            ),
        ];
        for (error, text) in cases {
            assert_eq!(error.to_string(), text);
        }
    }
}
