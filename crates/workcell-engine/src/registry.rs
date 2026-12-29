//! The run registry: starts runs in the background, guards each run id, answers what state a run
//! is in, reruns failed runs and resumes runs a stopped process left unfinished. See
//! docs/adr/0007-own-minimal-workflow-engine.md and
//! docs/adr/0042-rerun-a-failed-run-through-the-rest-api.md.

mod rerun;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use thiserror::Error;

use crate::engine::{Engine, EngineError};
use crate::event_log::{EventLog, EventLogError, NewEvent};
use crate::events::{EventPayload, RunFailed, fold};
use crate::model::Workflow;
use crate::status::{RunFailure, RunPhase, RunStatus};

pub use rerun::{NotFailedReason, RerunError};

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
    /// it, so the next start does not try it again. A run whose events cannot be read or folded
    /// is not written to, so it is reported again at every start.
    pub failed: Vec<ResumeFailure>,
}

/// Why a run id is taken in this process. An id has at most one hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// A start or a rerun is checking the id. It may still be refused, so the status of the run
    /// does not change.
    Check,
    /// A rerun passed all checks and `run_rerun` is being written.
    Append,
    /// The run's own task holds the id.
    Run,
}

#[derive(Default)]
struct Shared {
    /// Run ids that are taken in this process.
    holds: HashMap<String, Hold>,
    /// Failures that could not be written to the log, by run id.
    failures: HashMap<String, String>,
    /// How many runs were admitted in this process, reruns and resumes included.
    admissions: u64,
    /// The value of `admissions` when each run id was last admitted.
    last_admitted: HashMap<String, u64>,
}

impl Shared {
    /// What a status call notes before it reads the log.
    fn before(&self) -> Before {
        Before {
            running: self.running(),
            admissions: self.admissions,
        }
    }

    /// The run ids that a run task holds.
    fn running(&self) -> HashSet<String> {
        self.holds
            .iter()
            .filter(|(_, hold)| **hold == Hold::Run)
            .map(|(run_id, _)| run_id.clone())
            .collect()
    }

    /// Whether the run was admitted after `admissions` had the value `since`.
    fn admitted_since(&self, run_id: &str, since: u64) -> bool {
        self.last_admitted.get(run_id).is_some_and(|at| *at > since)
    }

    /// Whether a run that the log shows as `status` is running. While a rerun appends, only an
    /// interrupted reading without a failure in memory says that `run_rerun` has landed.
    fn reads_running(&self, status: &RunStatus) -> bool {
        match self.holds.get(&status.run_id) {
            Some(Hold::Run) => true,
            Some(Hold::Append) => {
                status.state == RunPhase::Interrupted && !self.failures.contains_key(&status.run_id)
            }
            Some(Hold::Check) | None => false,
        }
    }
}

/// What the registry knew when a status call began, before the log was read.
struct Before {
    /// The runs that a task held.
    running: HashSet<String>,
    /// The value of [`Shared::admissions`].
    admissions: u64,
}

struct Inner<E> {
    engine: Arc<E>,
    log: EventLog,
    shared: Mutex<Shared>,
}

impl<E> Inner<E> {
    fn shared(&self) -> MutexGuard<'_, Shared> {
        // The state is maps and a counter that stay valid if a holder panics.
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take the run id to check it. Fails with the hold it already has. An in-memory failure
    /// stays until the run is admitted.
    fn reserve(&self, run_id: &str) -> Result<(), Hold> {
        let mut shared = self.shared();
        if let Some(hold) = shared.holds.get(run_id) {
            return Err(*hold);
        }
        shared.holds.insert(run_id.to_owned(), Hold::Check);
        Ok(())
    }

    /// Mark that `run_rerun` is about to be written for a reserved id.
    fn begin_append(&self, run_id: &str) {
        self.shared().holds.insert(run_id.to_owned(), Hold::Append);
    }

    /// Give a reserved id to the run task, and drop the failure of an earlier attempt.
    fn admit(&self, run_id: &str) {
        let mut shared = self.shared();
        shared.holds.insert(run_id.to_owned(), Hold::Run);
        shared.failures.remove(run_id);
        shared.admissions += 1;
        let admission = shared.admissions;
        shared.last_admitted.insert(run_id.to_owned(), admission);
    }

    fn release(&self, run_id: &str) {
        self.shared().holds.remove(run_id);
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
/// It is the per-run-id guard the engine lacks: a start is refused when the run id is held in this
/// process or already has events in the log, and a rerun when the id is held or the run has not
/// failed. A status reads running while a run's own task holds the id, not while a request only
/// checks it. Cloning is cheap and clones share state.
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
    /// `run_id` is held or has any event. A refused start leaves a failure that is kept in memory
    /// as it was.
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
        // The id is reserved before the log is read, so two starts of one id cannot both
        // pass. The guard frees the id again on every early exit, including a dropped future.
        if self.inner.reserve(&run_id).is_err() {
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

    /// Admit the run and run the engine on a task. The task ends the hold when the run is over.
    fn spawn(&self, reservation: Reservation<E>, workflow: Workflow, input: Value, resuming: bool) {
        let inner = Arc::clone(&self.inner);
        let run_id = reservation.hand_over();
        inner.admit(&run_id);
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

    /// Wait until nothing in this process holds `run_id`: neither a run task nor a request that
    /// checks it. Returns at once for an unknown id.
    pub async fn wait(&self, run_id: &str) {
        while self.inner.shared().holds.contains_key(run_id) {
            tokio::time::sleep(WAIT_POLL).await;
        }
    }

    /// The status of one run, or `None` when it is neither active nor in the log. A run is active
    /// while its own task holds the id, and then reads running whatever the log shows. A request
    /// that only checks the id does not change the status. A run that was active when the call
    /// began is never `None`: if it finished before the log showed any of it, it still counts as
    /// running. A run that the log shows mid-way and that is no longer active is read a second
    /// time, so one that ended during the call is not reported as interrupted.
    ///
    /// # Errors
    ///
    /// Returns an [`EngineError`] when the log cannot be read or its events cannot be folded.
    pub async fn status(&self, run_id: &str) -> Result<Option<RunStatus>, EngineError> {
        let log = self.inner.log.clone();
        let id = run_id.to_owned();
        let before = self.inner.shared().before();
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
    /// Returns an [`EngineError`] when the log cannot be read. A run with an unreadable row, or
    /// with events that cannot be folded, is not an error: it is listed as failed.
    pub async fn list(&self) -> Result<Vec<RunStatus>, EngineError> {
        let log = self.inner.log.clone();
        let before = self.inner.shared().before();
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
    /// running, whatever the log shows. Any other interrupted one is read again with `read`,
    /// because the first read may have been made while the run was still going.
    ///
    /// The order matters: first see that no run task holds the id, then read. A run is released
    /// only after its last append, so a read that starts after that sees all of the run. A run
    /// that is still interrupted then really is, has its failure in memory, or was admitted again
    /// after the check. A rerun that only checks the id has written nothing. One that appends has
    /// either landed, which the interrupted reading shows, or left the failure that was there.
    async fn reread_stale(
        &self,
        mut statuses: Vec<RunStatus>,
        read: fn(&EventLog, &str) -> Result<RunStatus, EngineError>,
    ) -> Result<Vec<RunStatus>, EngineError> {
        let mut stale = Vec::new();
        {
            let shared = self.inner.shared();
            for (index, status) in statuses.iter_mut().enumerate() {
                if shared.reads_running(status) {
                    mark_running(status);
                } else if status.state == RunPhase::Interrupted {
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

    /// Add what this process knows to statuses from [`RunRegistry::reread_stale`]. A run that a
    /// task holds by now is running, whatever was read. Otherwise a status that is still
    /// interrupted is failed if its failure is in memory, keeping what the log shows of it. If the
    /// run was admitted during the call, the read may have come before the end of that attempt, so
    /// it still counts as running. In all other cases the read was complete, and the run is
    /// interrupted.
    ///
    /// Runs the log showed nothing of come from the registry. `before` holds the runs a task held
    /// before the log was read, so a run in it that finished in between still counts as running.
    /// One case is already known better: such a run that is not held now and has a failure in
    /// memory is reported as failed, once.
    fn overlay(&self, mut statuses: Vec<RunStatus>, before: &Before) -> Vec<RunStatus> {
        let shared = self.inner.shared();
        for status in &mut statuses {
            if shared.reads_running(status) {
                mark_running(status);
            } else if status.state == RunPhase::Interrupted
                && let Some(message) = shared.failures.get(&status.run_id)
            {
                mark_failed(status, message);
            } else if status.state == RunPhase::Interrupted
                && shared.admitted_since(&status.run_id, before.admissions)
            {
                mark_running(status);
            }
        }
        let known: HashSet<String> = statuses.iter().map(|s| s.run_id.clone()).collect();
        let running = shared.running();
        let mut extra: Vec<&String> = running.union(&before.running).collect();
        extra.sort();
        for run_id in extra {
            let failed = !running.contains(run_id) && shared.failures.contains_key(run_id);
            if !known.contains(run_id) && !failed {
                statuses.push(RunStatus::running_without_events(run_id));
            }
        }
        let mut lost: Vec<(&String, &String)> = shared.failures.iter().collect();
        lost.sort();
        for (run_id, message) in lost {
            if !known.contains(run_id) && !running.contains(run_id) {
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
    /// already are skipped. A run whose events cannot be read or folded is reported in
    /// [`ResumeReport::failed`], nothing is written for it, and the other runs go on.
    ///
    /// # Errors
    ///
    /// Returns an [`EngineError`] when the run ids or events cannot be read from the log for a
    /// reason other than an unreadable row, or the blocking task that reads them fails to join.
    pub async fn resume_interrupted<F>(&self, lookup: F) -> Result<ResumeReport, EngineError>
    where
        F: Fn(&str) -> Option<Workflow>,
    {
        let log = self.inner.log.clone();
        let runs = tokio::task::spawn_blocking(move || {
            let mut runs = Vec::new();
            for run_id in log.run_ids()? {
                let events = match log.events(&run_id) {
                    Ok(events) => Ok(events),
                    Err(error) if error.is_row_error() => Err(error.to_string()),
                    Err(error) => return Err(error.into()),
                };
                runs.push((run_id, events));
            }
            Ok::<_, EngineError>(runs)
        })
        .await??;

        let mut report = ResumeReport::default();
        for (run_id, events) in runs {
            let folded = events.and_then(|events| fold(&events).map_err(|error| error.to_string()));
            let state = match folded {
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
            if self.inner.shared().holds.contains_key(&run_id) {
                continue;
            }
            let found = loaded_workflow(state.workflow_name.as_deref(), &stored_workflow, &lookup);
            match found {
                Ok(workflow) => {
                    if self.inner.reserve(&run_id).is_err() {
                        continue;
                    }
                    let reservation = Reservation {
                        inner: Arc::clone(&self.inner),
                        run_id: run_id.clone(),
                        armed: true,
                    };
                    self.spawn(reservation, workflow, input, true);
                    report.resumed.push(run_id);
                }
                Err(problem) => {
                    let message = format!("could not resume: {problem}");
                    self.inner.record_failure(&run_id, message.clone()).await;
                    report.failed.push(ResumeFailure { run_id, message });
                }
            }
        }
        Ok(report)
    }
}

/// The workflow that `lookup` finds under the stored name, if it is the one the log stores. The
/// error says why it cannot be used.
fn loaded_workflow<F>(name: Option<&str>, stored: &Value, lookup: &F) -> Result<Workflow, String>
where
    F: Fn(&str) -> Option<Workflow>,
{
    let name = name.ok_or("the stored run has no workflow name")?;
    let workflow =
        lookup(name).ok_or_else(|| format!("no workflow named `{name}` is available"))?;
    match serde_json::to_value(&workflow) {
        Ok(current) if current == *stored => Ok(workflow),
        Ok(_) => Err(format!("workflow `{name}` changed since the run started")),
        Err(error) => Err(format!("workflow `{name}` cannot be encoded: {error}")),
    }
}

/// Show a run as running: it has no output, error or end yet.
fn mark_running(status: &mut RunStatus) {
    status.state = RunPhase::Running;
    status.output = None;
    status.error = None;
    status.ended_at = None;
}

/// Show a run whose failure is only in memory as failed, and keep what the log shows of it.
fn mark_failed(status: &mut RunStatus, message: &str) {
    status.state = RunPhase::Failed;
    status.output = None;
    status.error = Some(RunFailure {
        step_path: None,
        message: message.to_owned(),
    });
    status.ended_at = None;
}

/// The status of a run that has events, going by the log alone.
fn read_status(log: &EventLog, run_id: &str) -> Result<RunStatus, EngineError> {
    RunStatus::from_events(run_id, &log.events(run_id)?)
}

/// [`read_status`] for a list: one unreadable run must not hide the others, so report it as failed.
fn read_listed_status(log: &EventLog, run_id: &str) -> Result<RunStatus, EngineError> {
    let unreadable =
        || RunStatus::failed_in_memory(run_id, "event log for this run cannot be read");
    match log.events(run_id) {
        Ok(events) => Ok(RunStatus::from_events(run_id, &events).unwrap_or_else(|_| unreadable())),
        Err(error) if error.is_row_error() => Ok(unreadable()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests;
