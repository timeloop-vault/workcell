//! The typed error of the ACP executor. It becomes a [`StepError`] at the executor boundary.

use std::path::PathBuf;

use thiserror::Error;

use crate::executor::{StepError, StepEventsError};
use crate::launch::error::SessionError;
use crate::launch::git_guard::GitGuardError;
use crate::policy::PolicyError;

/// Why the ACP executor could not run or validate a step.
#[derive(Debug, Error)]
pub enum AcpError {
    /// A step names an agent that is not in the table.
    #[error("step `{path}`: agent `{agent}` is not defined")]
    UnknownAgent {
        /// The step path.
        path: String,
        /// The agent name.
        agent: String,
    },

    /// A step tried to widen its agent's permission ceiling.
    #[error("step `{path}`: {source}")]
    Widening {
        /// The step path.
        path: String,
        /// What was widened.
        #[source]
        source: PolicyError,
    },

    /// A step sets `session`, which this executor does not support yet.
    #[error("step `{path}`: the `session` field is not supported yet")]
    SessionUnsupported {
        /// The step path.
        path: String,
    },

    /// The harness could not be launched or the ACP exchange failed.
    #[error("ACP error: {0}")]
    Protocol(String),

    /// The harness process could not be started.
    #[error("cannot launch the harness `{command}`: {source}")]
    Launch {
        /// The command that was run.
        command: String,
        /// The operating system's error.
        #[source]
        source: std::io::Error,
    },

    /// The harness's session directory, files or srt settings could not be prepared. The message
    /// holds names and paths, never environment values.
    #[error("cannot prepare the harness session: {0}")]
    Session(#[from] SessionError),

    /// The `.git` guard of agent steps refused the step before the harness was started.
    #[error("the .git protection of agent steps refused the step (ADR-0037, D4): {0}")]
    GitGuard(#[source] GitGuardError),

    /// The task running the `.git` guard panicked or was cancelled.
    #[error("the git guard task failed (ADR-0037, D4): {0}")]
    GitGuardTask(#[source] tokio::task::JoinError),

    /// The harness runs as another user and no program is configured to run the guard as it.
    #[error(
        "the .git protection of agent steps (ADR-0037, D4) needs a helper program to run as the \
         harness user, and none is configured"
    )]
    GitGuardHelperMissing,

    /// The guard's helper process did not answer as agreed.
    #[error("the git guard helper failed (ADR-0037, D4): {reason}; stderr: {stderr:?}")]
    GitGuardHelper {
        /// What went wrong, with the exit status when there is one.
        reason: String,
        /// The first bytes the helper wrote to stderr.
        stderr: String,
    },

    /// The step's working directory is a relative path. It would resolve differently inside srt.
    #[error("the working directory {} is not absolute", path.display())]
    RelativeWorkingDirectory {
        /// The directory the step asked for.
        path: PathBuf,
    },

    /// The step's working directory does not exist.
    #[error("the working directory {} does not exist or is not a directory", path.display())]
    MissingWorkingDirectory {
        /// The directory the step asked for.
        path: PathBuf,
    },

    /// The ACP exchange failed because the harness process exited abnormally.
    ///
    /// The message carries the exit status and the protocol error, never the stderr tail: stderr
    /// can hold anything, and the message goes into the event log. The tail stays in this value.
    #[error("the harness exited abnormally ({status}); ACP error: {protocol}")]
    HarnessExited {
        /// The exit status, as the operating system reports it.
        status: String,
        /// What the protocol layer reported.
        protocol: String,
        /// The last bytes the harness wrote to stderr. Not part of the message.
        stderr_tail: String,
    },

    /// The harness process group survived SIGKILL, so the step cannot end cleanly. The leader is
    /// left behind unreaped.
    #[error(
        "the harness process group {pid} could not be stopped ({}){}",
        if *signal_failed { "the kill signal was not delivered" } else { "it did not exit after the kill signal" },
        cause.as_deref().map_or_else(String::new, |c| format!("; the turn had already failed: {c}"))
    )]
    HarnessStuck {
        /// The leader's process id, which is also the group id.
        pid: u32,
        /// True when the kill helper (or direct kill) failed; false when the harness did not die.
        signal_failed: bool,
        /// The error the turn itself ended with, when it failed before the harness got stuck, so
        /// the first failure is not lost.
        cause: Option<String>,
    },

    /// Recording an event failed.
    #[error("recording an ACP event failed: {0}")]
    Events(#[from] StepEventsError),

    /// An earlier attempt left an event this executor cannot read back.
    ///
    /// The message names the kind only: a parse error can quote a stored value.
    #[error("the `{kind}` event from an earlier attempt is unreadable")]
    History {
        /// The event kind.
        kind: &'static str,
    },
}

impl AcpError {
    /// The harness's last stderr output, when it exited abnormally. For a human to read; keep it
    /// out of the event log.
    #[must_use]
    pub fn stderr_tail(&self) -> Option<&str> {
        match self {
            Self::HarnessExited { stderr_tail, .. } => Some(stderr_tail),
            _ => None,
        }
    }

    /// Wrap an error from the protocol crate.
    // Used as a `map_err` function pointer, which hands the error over by value.
    #[allow(clippy::needless_pass_by_value)]
    pub(crate) fn protocol(error: agent_client_protocol::Error) -> Self {
        Self::Protocol(error.to_string())
    }
}

impl From<AcpError> for StepError {
    fn from(error: AcpError) -> Self {
        StepError::failed(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stuck_harness_message_names_the_group_and_the_cause() {
        let delivered = AcpError::HarnessStuck {
            pid: 4321,
            signal_failed: false,
            cause: None,
        }
        .to_string();
        assert!(delivered.contains("4321"), "{delivered}");
        assert!(delivered.contains("did not exit"), "{delivered}");
        let failed = AcpError::HarnessStuck {
            pid: 4321,
            signal_failed: true,
            cause: None,
        };
        assert!(failed.to_string().contains("not delivered"));
        assert!(failed.stderr_tail().is_none());
    }

    #[test]
    fn a_stuck_harness_message_carries_the_turn_error_only_when_there_is_one() {
        let without = AcpError::HarnessStuck {
            pid: 77,
            signal_failed: false,
            cause: None,
        }
        .to_string();
        assert_eq!(
            without,
            "the harness process group 77 could not be stopped (it did not exit after the kill signal)"
        );
        assert!(!without.contains("already failed"), "{without}");
        let with = AcpError::HarnessStuck {
            pid: 77,
            signal_failed: true,
            cause: Some("the model timed out".to_owned()),
        }
        .to_string();
        assert_eq!(
            with,
            "the harness process group 77 could not be stopped (the kill signal was not delivered); \
             the turn had already failed: the model timed out"
        );
        // The step error keeps the whole text.
        let step: StepError = AcpError::HarnessStuck {
            pid: 77,
            signal_failed: true,
            cause: Some("boom".to_owned()),
        }
        .into();
        assert!(format!("{step:?}").contains("boom"), "{step:?}");
    }
}
