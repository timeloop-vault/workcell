//! The typed error of the ACP executor. It becomes a [`StepError`] at the executor boundary.

use thiserror::Error;

use crate::executor::{StepError, StepEventsError};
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
    pub fn stderr_tail(&self) -> Option<&str> {
        match self {
            Self::HarnessExited { stderr_tail, .. } => Some(stderr_tail),
            _ => None,
        }
    }

    /// Wrap an error from the protocol crate.
    pub(crate) fn protocol(error: agent_client_protocol::Error) -> Self {
        Self::Protocol(error.to_string())
    }
}

impl From<AcpError> for StepError {
    fn from(error: AcpError) -> Self {
        StepError::failed(error.to_string())
    }
}
