//! A scripted [`Runner`]: no test that uses it starts a process.

use std::collections::VecDeque;
use std::io::{self, Write};

use workcell_live_host::runner::{Cmd, Done, RunError, Runner, Stdout};
use workcell_live_host::signal::Stop;

/// How the fake answers one command.
#[derive(Debug, Clone, Copy)]
pub enum Answer {
    /// The exit code, and the stdout that a capturing command gets and a saving one saves.
    Exit(i32, &'static str),
    /// As `Exit`, but a saving command reports that its file is incomplete. No code: a signal
    /// ended it.
    Unsaved(Option<i32>, &'static str),
    /// The program cannot be started.
    NoStart,
    /// A stop signal interrupts the command.
    Interrupted(Stop),
    /// As `Interrupted`, and then the second signal arrives while no command runs.
    InterruptedThenStop(Stop, Stop),
    /// Exit code 0, and then a stop signal arrives while no command runs.
    ThenStop(Stop),
}

/// The answer of a command that succeeds and says nothing.
pub const OK: Answer = Answer::Exit(0, "");
/// The answer of a command that fails.
pub const FAIL: Answer = Answer::Exit(1, "");

/// One command that the fake took. No `Debug`, as `stdin` may hold a secret.
pub struct Call {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Option<Vec<u8>>,
    pub captured: bool,
    /// The most that a capturing command takes.
    pub limit: Option<usize>,
}

pub struct Fake {
    script: VecDeque<(&'static str, Answer)>,
    pending: Option<Stop>,
    pub calls: Vec<Call>,
}

impl Fake {
    /// Expects these command lines (program and arguments), in this order.
    pub fn new(script: &[(&'static str, Answer)]) -> Self {
        Self {
            script: script.iter().copied().collect(),
            pending: None,
            calls: Vec::new(),
        }
    }

    /// A stop signal arrives while no command runs.
    pub fn signal(&mut self, stop: Stop) {
        self.pending.get_or_insert(stop);
    }

    /// The end check: every command of the script ran.
    #[track_caller]
    pub fn finish(&self) {
        let left: Vec<_> = self.script.iter().map(|(line, _)| *line).collect();
        assert!(left.is_empty(), "expected but never ran: {left:?}");
    }

    /// `secret` is in no program name, no argument and not in `output`.
    #[track_caller]
    pub fn assert_hidden(&self, secret: &str, output: &[u8]) {
        for call in &self.calls {
            let mut words = std::iter::once(&call.program).chain(&call.args);
            let shown = words.any(|word| word.contains(secret));
            assert!(!shown, "the secret is on the command line of a call");
        }
        let output = String::from_utf8_lossy(output);
        assert!(!output.contains(secret), "the secret is in the output");
    }
}

impl Runner for Fake {
    fn run(&mut self, cmd: &Cmd) -> Result<Done, RunError> {
        if let Some(stop) = self.take_stop() {
            return Err(RunError::Interrupted(stop));
        }
        let line = cmd.to_string();
        let limit = match cmd.get_stdout() {
            &Stdout::Capture { limit } => Some(limit),
            Stdout::Show | Stdout::Save(_) => None,
        };
        let captured = limit.is_some();
        self.calls.push(Call {
            program: cmd.get_program().to_string_lossy().into_owned(),
            args: cmd
                .get_args()
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
            stdin: cmd.get_stdin().map(|stdin| stdin.expose().to_vec()),
            captured,
            limit,
        });
        let Some((expected, answer)) = self.script.pop_front() else {
            panic!("unexpected command `{line}`: the script has ended");
        };
        assert_eq!(line, expected, "unexpected command");
        let done = |code, text: &str| {
            if let Stdout::Save(file) = cmd.get_stdout() {
                let mut file = file;
                file.write_all(text.as_bytes()).unwrap();
            }
            Done {
                code: Some(code),
                stdout: if captured { text.into() } else { Vec::new() },
                unsaved: None,
            }
        };
        match answer {
            Answer::Exit(code, text) => Ok(done(code, text)),
            Answer::Unsaved(code, text) => {
                assert!(matches!(cmd.get_stdout(), Stdout::Save(_)), "not saved");
                Ok(Done {
                    code,
                    unsaved: Some(io::ErrorKind::StorageFull.into()),
                    ..done(0, text)
                })
            }
            Answer::NoStart => Err(RunError::Start {
                command: line,
                source: std::io::ErrorKind::NotFound.into(),
            }),
            Answer::Interrupted(stop) => Err(RunError::Interrupted(stop)),
            Answer::InterruptedThenStop(stop, next) => {
                self.signal(next);
                Err(RunError::Interrupted(stop))
            }
            Answer::ThenStop(stop) => {
                self.signal(stop);
                Ok(done(0, ""))
            }
        }
    }

    fn take_stop(&mut self) -> Option<Stop> {
        self.pending.take()
    }
}
