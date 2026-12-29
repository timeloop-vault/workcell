//! Rerun a failed run: the checks, the `run_rerun` event and the start of the new attempt. See
//! docs/adr/0042-rerun-a-failed-run-through-the-rest-api.md, sections 1 to 3 and 6.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde_json::Value;
use thiserror::Error;

use super::{Hold, Reservation, RunRegistry, loaded_workflow};
use crate::config::EndpointTrust;
use crate::engine::{Engine, EngineError};
use crate::event_log::{EventLogError, NewEvent};
use crate::events::{EventPayload, RunRerun, fold};
use crate::model::Workflow;
use crate::status::{RunPhase, RunStatus};

/// Why a run does not count as failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotFailedReason {
    /// The run's own task still holds the run id.
    Running,
    /// The run completed, which is final.
    Completed,
    /// The run was left unfinished. Resume at start-up owns it.
    Interrupted,
    /// Another start or rerun request for the run id is being checked.
    BeingChecked,
}

impl fmt::Display for NotFailedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Running => "it is running",
            Self::Completed => "it is completed",
            Self::Interrupted => "it is interrupted",
            Self::BeingChecked => "another request for it is being checked",
        })
    }
}

/// Why a run could not be rerun. No message holds a path, so it can be shown to a client. A
/// refused or failed rerun leaves the run as it was.
#[derive(Debug, Error)]
pub enum RerunError {
    /// The log, the held ids and the failures in memory know no run with this id.
    #[error("run `{run_id}` not found")]
    NotFound {
        /// The run id.
        run_id: String,
    },

    /// Only a failed run can be rerun.
    #[error("run `{run_id}` is not failed: {reason}")]
    NotFailed {
        /// The run id.
        run_id: String,
        /// What the run is instead.
        reason: NotFailedReason,
    },

    /// The loaded workflow of the stored name is missing or differs from the stored one.
    #[error("{message}")]
    WorkflowChanged {
        /// Which of these it is. It names the workflow.
        message: String,
    },

    /// The run failed, but the log stores no workflow for it, so there is nothing to run.
    #[error("run `{run_id}` cannot be rerun: its log stores no workflow")]
    NotRerunnable {
        /// The run id.
        run_id: String,
    },

    /// The engine cannot run the workflow with the present config.
    #[error("{message}")]
    NotRunnable {
        /// The engine's message. It names the construct or agent, not a path.
        message: String,
    },

    /// The event log could not be read or written.
    #[error("the event log failed")]
    EventLog(#[from] EventLogError),

    /// The engine could not read the run's history or prepare the new attempt.
    #[error("the engine could not prepare the rerun")]
    Engine(#[from] EngineError),

    /// A task of the rerun did not finish.
    #[error("the rerun did not finish")]
    Join(#[from] tokio::task::JoinError),
}

/// A rerun that passed every check.
struct Admitted {
    workflow: Workflow,
    input: Value,
    number: u32,
    endpoints: BTreeMap<String, EndpointTrust>,
}

impl<E: Engine + 'static> RunRegistry<E> {
    /// Run a failed run again in the background, under the same run id. Must be called inside a
    /// tokio runtime.
    ///
    /// The run keeps the workflow and input that its log stores. `lookup` finds the workflow by
    /// the stored name, as in [`RunRegistry::resume_interrupted`], and it must still be the stored
    /// one. A run counts as failed when the log says so, or when the log shows it unfinished and
    /// its failure is kept in memory. `run_rerun` is written after all checks pass, then the run
    /// starts. Both happen on a task of their own, so a dropped caller cannot leave the event
    /// without a run. Every refusal writes nothing and leaves the id free.
    ///
    /// # Errors
    ///
    /// Returns a [`RerunError`] when the run is unknown, not failed or cannot be run again, or
    /// when the log cannot be read or written.
    pub async fn rerun<F>(&self, run_id: &str, lookup: F) -> Result<(), RerunError>
    where
        F: Fn(&str) -> Option<Workflow>,
    {
        // An unknown id is never reserved: it must not get in the way of a start.
        if !self.is_known(run_id).await? {
            return Err(RerunError::NotFound {
                run_id: run_id.to_owned(),
            });
        }
        if let Err(hold) = self.inner.reserve(run_id) {
            let reason = match hold {
                Hold::Run => NotFailedReason::Running,
                Hold::Check | Hold::Append => NotFailedReason::BeingChecked,
            };
            return Err(RerunError::NotFailed {
                run_id: run_id.to_owned(),
                reason,
            });
        }
        let reservation = Reservation {
            inner: Arc::clone(&self.inner),
            run_id: run_id.to_owned(),
            armed: true,
        };
        let admitted = self.check_rerun(run_id, lookup).await?;
        let registry = self.clone();
        tokio::spawn(async move { registry.append_and_start(reservation, admitted).await }).await?
    }

    /// Whether the registry or the log knows the run. Memory is looked at first.
    async fn is_known(&self, run_id: &str) -> Result<bool, RerunError> {
        {
            let shared = self.inner.shared();
            if shared.holds.contains_key(run_id) || shared.failures.contains_key(run_id) {
                return Ok(true);
            }
        }
        let log = self.inner.log.clone();
        let id = run_id.to_owned();
        Ok(tokio::task::spawn_blocking(move || log.run_exists(&id)).await??)
    }

    /// Every check of a rerun that needs the reservation. Writes nothing.
    async fn check_rerun<F>(&self, run_id: &str, lookup: F) -> Result<Admitted, RerunError>
    where
        F: Fn(&str) -> Option<Workflow>,
    {
        let log = self.inner.log.clone();
        let id = run_id.to_owned();
        let events = tokio::task::spawn_blocking(move || log.events(&id)).await??;
        let state = fold(&events)?;
        let failed_in_memory = self.inner.shared().failures.contains_key(run_id);
        let refused = match RunStatus::from_state(run_id, &state).state {
            RunPhase::Completed => Some(NotFailedReason::Completed),
            RunPhase::Failed => None,
            _ if failed_in_memory => None,
            _ if events.is_empty() => {
                return Err(RerunError::NotFound {
                    run_id: run_id.to_owned(),
                });
            }
            _ => Some(NotFailedReason::Interrupted),
        };
        if let Some(reason) = refused {
            return Err(RerunError::NotFailed {
                run_id: run_id.to_owned(),
                reason,
            });
        }
        let Some((stored_workflow, input)) = state.started else {
            return Err(RerunError::NotRerunnable {
                run_id: run_id.to_owned(),
            });
        };
        let workflow = loaded_workflow(state.workflow_name.as_deref(), &stored_workflow, &lookup)
            .map_err(|message| RerunError::WorkflowChanged { message })?;
        self.inner
            .engine
            .preflight(&workflow)
            .map_err(|error| RerunError::NotRunnable {
                message: error.to_string(),
            })?;
        let endpoints = self.inner.engine.endpoint_trust(&workflow)?;
        Ok(Admitted {
            workflow,
            input,
            number: state.reruns + 1,
            endpoints,
        })
    }

    /// Write `run_rerun` and start the run. The reservation frees the id if the write fails.
    async fn append_and_start(
        &self,
        reservation: Reservation<E>,
        admitted: Admitted,
    ) -> Result<(), RerunError> {
        let payload = RunRerun {
            number: Some(admitted.number),
            endpoints: admitted.endpoints,
        };
        let event = NewEvent {
            run_id: reservation.run_id.clone(),
            step_path: None,
            attempt: None,
            kind: RunRerun::KIND,
            payload: payload.encode().map_err(EngineError::from)?,
        };
        self.inner.begin_append(&event.run_id);
        let log = self.inner.log.clone();
        tokio::task::spawn_blocking(move || log.append(&event)).await??;
        // Not a resume: an engine error is reported as it is.
        self.spawn(reservation, admitted.workflow, admitted.input, false);
        Ok(())
    }
}
