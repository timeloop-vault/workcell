//! The run registry: starts runs in the background, guards each run id and resumes runs a stopped
//! process left unfinished. See docs/adr/0007-own-minimal-workflow-engine.md.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use thiserror::Error;

use crate::engine::{Engine, EngineError};
use crate::event_log::{EventLog, EventLogError, NewEvent};
use crate::events::{EventPayload, RunFailed, fold};
use crate::model::Workflow;
use crate::status::{RunPhase, RunStatus};

/// How often [`RunRegistry::wait`] looks at whether the run is still active.
const WAIT_POLL: Duration = Duration::from_millis(10);

/// Why a run could not be started.
#[derive(Debug, Error)]
pub enum StartError {
    /// The run id is active in this process or already has events in the log.
    #[error("run `{run_id}` already exists")]
    AlreadyExists {
        /// The run id.
        run_id: String,
    },

    /// The engine cannot run the workflow. Nothing was written and the run id is still free.
    #[error("{message}")]
    NotRunnable {
        /// The engine's message. It names the construct or agent, not a path.
        message: String,
    },

    /// The event log failed.
    #[error(transparent)]
    EventLog(#[from] EventLogError),

    /// A blocking event log call did not finish.
    #[error("event log task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
}

/// A run that [`RunRegistry::resume_interrupted`] could not resume.
#[derive(Debug, Clone, PartialEq)]
pub struct ResumeFailure {
    /// The run id.
    pub run_id: String,
    /// Why it was not resumed.
    pub message: String,
}

/// What [`RunRegistry::resume_interrupted`] did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResumeReport {
    /// Runs that were started again in the background.
    pub resumed: Vec<String>,
    /// Runs that could not be resumed. Each one is marked failed in the log when the log accepts
    /// it, so the next start does not try it again.
    pub failed: Vec<ResumeFailure>,
}

#[derive(Default)]
struct Shared {
    /// Run ids with a task in this process (or a start in progress).
    active: HashSet<String>,
    /// Failures that could not be written to the log, by run id.
    failures: HashMap<String, String>,
}

struct Inner<E> {
    engine: Arc<E>,
    log: EventLog,
    shared: Mutex<Shared>,
}

impl<E> Inner<E> {
    fn shared(&self) -> MutexGuard<'_, Shared> {
        // The state is a set and a map that stay valid if a holder panics.
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Mark the run id active. False when it already is. Clears an old in-memory failure.
    fn reserve(&self, run_id: &str) -> bool {
        let mut shared = self.shared();
        if !shared.active.insert(run_id.to_owned()) {
            return false;
        }
        shared.failures.remove(run_id);
        true
    }

    fn release(&self, run_id: &str) {
        self.shared().active.remove(run_id);
    }

    /// Write `run_failed`. If the log refuses, keep the message in memory.
    async fn record_failure(&self, run_id: &str, message: String) {
        let payload = RunFailed {
            step_path: None,
            message: Some(message.clone()),
        };
        let written = match payload.encode() {
            Ok(payload) => {
                let event = NewEvent {
                    run_id: run_id.to_owned(),
                    step_path: None,
                    attempt: None,
                    kind: RunFailed::KIND,
                    payload,
                };
                let log = self.log.clone();
                let appended = tokio::task::spawn_blocking(move || log.append(&event)).await;
                matches!(appended, Ok(Ok(_)))
            }
            Err(_) => false,
        };
        if !written {
            self.shared().failures.insert(run_id.to_owned(), message);
        }
    }
}

/// Releases a reserved run id unless it is handed to the run task.
struct Reservation<E> {
    inner: Arc<Inner<E>>,
    run_id: String,
    armed: bool,
}

impl<E> Reservation<E> {
    fn hand_over(mut self) -> String {
        self.armed = false;
        std::mem::take(&mut self.run_id)
    }
}

impl<E> Drop for Reservation<E> {
    fn drop(&mut self) {
        if self.armed {
            self.inner.release(&self.run_id);
        }
    }
}

/// Starts runs in the background and answers questions about them.
///
/// It is the per-run-id guard the engine lacks: a run id is refused when it is active in this
/// process or already has events in the log. Cloning is cheap and clones share state.
pub struct RunRegistry<E> {
    inner: Arc<Inner<E>>,
}

impl<E> Clone for RunRegistry<E> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<E: Engine + 'static> RunRegistry<E> {
    /// Create a registry over a shared engine and the log the engine writes to.
    pub fn new(engine: Arc<E>, log: EventLog) -> Self {
        Self {
            inner: Arc::new(Inner {
                engine,
                log,
                shared: Mutex::new(Shared::default()),
            }),
        }
    }

    /// Start a run in the background and return at once. Must be called inside a tokio runtime.
    ///
    /// Refused with [`StartError::NotRunnable`] when [`Engine::preflight`] rejects the workflow;
    /// nothing is written and the id stays free. Refused with [`StartError::AlreadyExists`] when
    /// `run_id` is active or has any event.
    /// Different run ids run at the same time.
    ///
    /// # Errors
    ///
    /// Returns a [`StartError`] when the workflow is not runnable, the run id already exists, or
    /// the log cannot be read.
    pub async fn start(
        &self,
        run_id: String,
        workflow: Workflow,
        input: Value,
    ) -> Result<(), StartError> {
        self.inner
            .engine
            .preflight(&workflow)
            .map_err(|error| StartError::NotRunnable {
                message: error.to_string(),
            })?;
        // The id is marked active before the log is read, so two starts of one id cannot both
        // pass. The guard frees the id again on every early exit, including a dropped future.
        if !self.inner.reserve(&run_id) {
            return Err(StartError::AlreadyExists { run_id });
        }
        let reservation = Reservation {
            inner: Arc::clone(&self.inner),
            run_id: run_id.clone(),
            armed: true,
        };
        let log = self.inner.log.clone();
        let probe = run_id.clone();
        if tokio::task::spawn_blocking(move || log.run_exists(&probe)).await?? {
            return Err(StartError::AlreadyExists { run_id });
        }
        self.spawn(reservation, workflow, input, false);
        Ok(())
    }

    /// Run the engine on a task. The task ends the reservation when the run is over.
    fn spawn(&self, reservation: Reservation<E>, workflow: Workflow, input: Value, resuming: bool) {
        let inner = Arc::clone(&self.inner);
        let run_id = reservation.hand_over();
        tokio::spawn(async move {
            let engine = Arc::clone(&inner.engine);
            let id = run_id.clone();
            // A second task, so a panic in the engine is a `JoinError` here and the id is freed.
            let joined = tokio::spawn(async move { engine.run(&id, &workflow, input).await }).await;
            let failure = match joined {
                Ok(Ok(_)) => None,
                Ok(Err(error)) => Some(match error {
                    EngineError::WorkflowChanged { .. } | EngineError::InputChanged { .. }
                        if resuming =>
                    {
                        format!("could not resume: {error}")
                    }
                    other => other.to_string(),
                }),
                Err(error) => Some(format!("the run task failed: {error}")),
            };
            // A `RunOutcome::Failed` is already in the log; only an engine error needs recording.
            if let Some(message) = failure {
                inner.record_failure(&run_id, message).await;
            }
            inner.release(&run_id);
        });
    }

    /// Wait until `run_id` is no longer active in this process. Returns at once for an unknown id.
    pub async fn wait(&self, run_id: &str) {
        while self.inner.shared().active.contains(run_id) {
            tokio::time::sleep(WAIT_POLL).await;
        }
    }

    /// The status of one run, or `None` when it is neither active nor in the log. A run that was
    /// active when the call began is never `None`: if it finished before the log showed any of it,
    /// it still counts as running. A run that the log shows mid-way and that is no longer active is
    /// read a second time, so one that ended during the call is not reported as interrupted.
    ///
    /// # Errors
    ///
    /// Returns an [`EngineError`] when the log cannot be read or its events cannot be folded.
    pub async fn status(&self, run_id: &str) -> Result<Option<RunStatus>, EngineError> {
        let log = self.inner.log.clone();
        let id = run_id.to_owned();
        let before = self.inner.shared().active.clone();
        let events = tokio::task::spawn_blocking(move || log.events(&id)).await??;
        let mut statuses = Vec::new();
        if !events.is_empty() {
            statuses.push(RunStatus::from_events(run_id, &events)?);
        }
        let statuses = self.reread_stale(statuses, read_status).await?;
        let statuses = self.overlay(statuses, &before);
        Ok(statuses.into_iter().find(|s| s.run_id == run_id))
    }

    /// The status of every run in the log, ordered by first event, then active runs that have no
    /// events yet. This is the full status, steps included. A run that was active when the call
    /// began is always listed: if it finished before the log showed any of it, it still counts as
    /// running. As in [`RunRegistry::status`], a run that the log shows mid-way and that is no
    /// longer active is read a second time.
    ///
    /// # Errors
    ///
    /// Returns an [`EngineError`] when the log cannot be read or its events cannot be folded.
    pub async fn list(&self) -> Result<Vec<RunStatus>, EngineError> {
        let log = self.inner.log.clone();
        let before = self.inner.shared().active.clone();
        let statuses = tokio::task::spawn_blocking(move || {
            let mut statuses = Vec::new();
            for run_id in log.run_ids()? {
                statuses.push(read_listed_status(&log, &run_id)?);
            }
            Ok::<_, EngineError>(statuses)
        })
        .await??;
        let statuses = self.reread_stale(statuses, read_listed_status).await?;
        Ok(self.overlay(statuses, &before))
    }

    /// Settle the statuses that the log shows as interrupted. A run that is active now is marked
    /// running. Any other one is read again with `read`, because the first read may have been made
    /// while the run was still going.
    ///
    /// The order matters: first see that the run is not active, then read. A run is released only
    /// after its last append, so a read that starts after that sees all of the run. A run that is
    /// still interrupted then really is, or has its failure in memory.
    async fn reread_stale(
        &self,
        mut statuses: Vec<RunStatus>,
        read: fn(&EventLog, &str) -> Result<RunStatus, EngineError>,
    ) -> Result<Vec<RunStatus>, EngineError> {
        let mut stale = Vec::new();
        {
            let shared = self.inner.shared();
            for (index, status) in statuses.iter_mut().enumerate() {
                if status.state != RunPhase::Interrupted {
                    continue;
                }
                if shared.active.contains(&status.run_id) {
                    status.state = RunPhase::Running;
                } else {
                    stale.push(index);
                }
            }
        }
        if stale.is_empty() {
            return Ok(statuses);
        }
        let log = self.inner.log.clone();
        tokio::task::spawn_blocking(move || {
            for index in stale {
                statuses[index] = read(&log, &statuses[index].run_id)?;
            }
            Ok(statuses)
        })
        .await?
    }

    /// Add what this process knows to statuses from [`RunRegistry::reread_stale`]. A status that
    /// is still interrupted comes from a complete read, unless the run was resumed during the call
    /// (resume runs once at start-up, before any read is served). It is running if the run is
    /// active by now, failed if its failure is in memory, and interrupted otherwise.
    ///
    /// Runs the log showed nothing of come from the registry. `before` is the active set read
    /// before the log, so a run in it that finished in between still counts as running. One case is
    /// already known better: such a run that is not active now and has a failure in memory is
    /// reported as failed, once.
    fn overlay(&self, mut statuses: Vec<RunStatus>, before: &HashSet<String>) -> Vec<RunStatus> {
        let shared = self.inner.shared();
        for status in &mut statuses {
            if status.state != RunPhase::Interrupted {
                continue;
            }
            if shared.active.contains(&status.run_id) {
                status.state = RunPhase::Running;
            } else if let Some(message) = shared.failures.get(&status.run_id) {
                *status = RunStatus::failed_in_memory(&status.run_id, message);
            }
        }
        let known: HashSet<String> = statuses.iter().map(|s| s.run_id.clone()).collect();
        let mut extra: Vec<&String> = shared.active.union(before).collect();
        extra.sort();
        for run_id in extra {
            let failed = !shared.active.contains(run_id) && shared.failures.contains_key(run_id);
            if !known.contains(run_id) && !failed {
                statuses.push(RunStatus::running_without_events(run_id));
            }
        }
        let mut lost: Vec<(&String, &String)> = shared.failures.iter().collect();
        lost.sort();
        for (run_id, message) in lost {
            if !known.contains(run_id) && !shared.active.contains(run_id) {
                statuses.push(RunStatus::failed_in_memory(run_id, message));
            }
        }
        statuses
    }

    /// Run again every run that started but neither completed nor failed. Call once at start-up.
    ///
    /// `lookup` finds the workflow by the name stored in `run_started`. The input comes from the
    /// log. A run whose workflow is not found, or differs from the stored one, is marked failed
    /// with a "could not resume" message so the next start leaves it alone. Runs that are active
    /// already are skipped.
    ///
    /// # Errors
    ///
    /// Returns an [`EngineError`] when the run ids or events cannot be read from the log, or the
    /// blocking task that reads them fails to join.
    pub async fn resume_interrupted<F>(&self, lookup: F) -> Result<ResumeReport, EngineError>
    where
        F: Fn(&str) -> Option<Workflow>,
    {
        let log = self.inner.log.clone();
        let runs = tokio::task::spawn_blocking(move || {
            let mut runs = Vec::new();
            for run_id in log.run_ids()? {
                let events = log.events(&run_id)?;
                runs.push((run_id, events));
            }
            Ok::<_, EngineError>(runs)
        })
        .await??;

        let mut report = ResumeReport::default();
        for (run_id, events) in runs {
            let state = match fold(&events) {
                Ok(state) => state,
                Err(error) => {
                    // A log we cannot read is not rewritten.
                    report.failed.push(ResumeFailure {
                        run_id,
                        message: format!("could not resume: {error}"),
                    });
                    continue;
                }
            };
            let Some((stored_workflow, input)) = state.started.clone() else {
                continue;
            };
            if RunStatus::from_state(&run_id, &state).state != RunPhase::Interrupted {
                continue;
            }
            if self.inner.shared().active.contains(&run_id) {
                continue;
            }
            let problem = match state
                .workflow_name
                .as_deref()
                .map(|name| (name, lookup(name)))
            {
                None => Some("the stored run has no workflow name".to_owned()),
                Some((name, None)) => Some(format!("no workflow named `{name}` is available")),
                Some((name, Some(workflow))) => match serde_json::to_value(&workflow) {
                    Ok(current) if current == stored_workflow => {
                        if !self.inner.reserve(&run_id) {
                            continue;
                        }
                        let reservation = Reservation {
                            inner: Arc::clone(&self.inner),
                            run_id: run_id.clone(),
                            armed: true,
                        };
                        self.spawn(reservation, workflow, input, true);
                        report.resumed.push(run_id);
                        continue;
                    }
                    Ok(_) => Some(format!("workflow `{name}` changed since the run started")),
                    Err(error) => Some(format!("workflow `{name}` cannot be encoded: {error}")),
                },
            };
            if let Some(problem) = problem {
                let message = format!("could not resume: {problem}");
                self.inner.record_failure(&run_id, message.clone()).await;
                report.failed.push(ResumeFailure { run_id, message });
            }
        }
        Ok(report)
    }
}

/// The status of a run that has events, going by the log alone.
fn read_status(log: &EventLog, run_id: &str) -> Result<RunStatus, EngineError> {
    RunStatus::from_events(run_id, &log.events(run_id)?)
}

/// [`read_status`] for a list: one unreadable run must not hide the others, so report it as failed.
fn read_listed_status(log: &EventLog, run_id: &str) -> Result<RunStatus, EngineError> {
    let events = log.events(run_id)?;
    Ok(RunStatus::from_events(run_id, &events).unwrap_or_else(|_| {
        RunStatus::failed_in_memory(run_id, "event log for this run cannot be read")
    }))
}
