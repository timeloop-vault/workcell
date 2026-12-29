//! The public status of a run, derived from its events. It shares the engine's fold, so the
//! engine and the status view cannot disagree about what the log says.

use serde::Serialize;
use serde_json::Value;

use crate::config::EndpointTrust;
use crate::engine::EngineError;
use crate::event_log::Event;
pub use crate::events::FailedOutcome;
use crate::events::{RunState, SkipReason, StepFailed, StepOutcome, fold};

/// Where a run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunPhase {
    /// The run is active in this process.
    Running,
    /// The log holds `run_completed` as the latest run-level event.
    Completed,
    /// The log holds `run_failed` as the latest run-level event.
    Failed,
    /// The run started, did not finish and is not active in this process.
    Interrupted,
}

/// Where a step is, going by its latest step event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepPhase {
    /// The latest attempt started and has not ended.
    Running,
    /// The latest attempt completed.
    Completed,
    /// The latest attempt failed.
    Failed,
    /// The step was passed over without running.
    Skipped,
}

/// One step of a run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StepStatus {
    /// The step path, such as `/do/0/build`.
    pub step_path: String,
    /// The task name: the last segment of the path.
    pub name: String,
    /// Where the step is.
    pub state: StepPhase,
    /// How many times the step started.
    pub attempts: u32,
    /// The failure message, while the step is failed.
    pub error: Option<String>,
    /// Set while the step is failed and its effect is unknown. Left out otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<FailedOutcome>,
    /// Why the step was passed over, while the step is skipped.
    pub skip_reason: Option<SkipReason>,
}

/// Why a run failed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunFailure {
    /// The failed step, when a step caused the failure.
    pub step_path: Option<String>,
    /// The failure message.
    pub message: String,
}

/// A named endpoint the workflow uses, and the trust classes recorded for it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EndpointStatus {
    /// The endpoint name.
    pub name: String,
    /// Every class recorded for the run, in order, normally one. Empty when the run was recorded
    /// before classes were.
    pub trust: Vec<EndpointTrust>,
}

/// The status of one run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunStatus {
    /// The run id.
    pub run_id: String,
    /// The workflow name stored in `run_started`, if the run started.
    pub workflow: Option<String>,
    /// Where the run is. From the log alone an unfinished run is `Interrupted`; the registry
    /// reports `Running` for runs active in its process.
    pub state: RunPhase,
    /// How many times the run was rerun after a failure.
    pub reruns: u32,
    /// The steps seen so far, in order of first appearance.
    pub steps: Vec<StepStatus>,
    /// The endpoints other than `forge` that the workflow uses, sorted by name.
    pub endpoints: Vec<EndpointStatus>,
    /// The output, once the run completed.
    pub output: Option<Value>,
    /// The failure, while the run is failed.
    pub error: Option<RunFailure>,
    /// When the run started (UTC, RFC 3339).
    pub started_at: Option<String>,
    /// When the run completed or failed (UTC, RFC 3339).
    pub ended_at: Option<String>,
}

impl RunStatus {
    /// Derive the status of `run_id` from its events, in log order.
    ///
    /// # Errors
    ///
    /// Returns an [`EngineError`] when the events do not form a valid run history.
    pub fn from_events(run_id: &str, events: &[Event]) -> Result<Self, EngineError> {
        Ok(Self::from_state(run_id, &fold(events)?))
    }

    pub(crate) fn from_state(run_id: &str, state: &RunState) -> Self {
        let (phase, output, error) = if let Some(output) = &state.finished {
            (RunPhase::Completed, Some(output.clone()), None)
        } else if let Some((step_path, message)) = &state.failure {
            let failure = RunFailure {
                step_path: step_path.clone(),
                message: message.clone(),
            };
            (RunPhase::Failed, None, Some(failure))
        } else {
            (RunPhase::Interrupted, None, None)
        };
        let steps = state
            .steps
            .iter()
            .map(|trace| StepStatus {
                step_path: trace.path.clone(),
                name: trace.path.rsplit('/').next().unwrap_or_default().to_owned(),
                state: match trace.phase {
                    StepOutcome::Started => StepPhase::Running,
                    StepOutcome::Completed => StepPhase::Completed,
                    StepOutcome::Failed => StepPhase::Failed,
                    StepOutcome::Skipped => StepPhase::Skipped,
                },
                attempts: trace.attempts,
                error: trace.error.clone(),
                outcome: StepFailed::outcome_of(trace.unknown_outcome),
                skip_reason: trace.skip_reason,
            })
            .collect();
        let endpoints = state
            .endpoints
            .iter()
            .map(|(name, trust)| EndpointStatus {
                name: name.clone(),
                trust: trust.clone(),
            })
            .collect();
        Self {
            run_id: run_id.to_owned(),
            workflow: state.workflow_name.clone(),
            state: phase,
            reruns: state.reruns,
            steps,
            endpoints,
            output,
            error,
            started_at: state.started_at.clone(),
            ended_at: state.ended_at.clone(),
        }
    }

    /// A run that is active but has no events yet.
    pub(crate) fn running_without_events(run_id: &str) -> Self {
        Self::bare(run_id, RunPhase::Running, None)
    }

    /// A run whose failure could not be written to the log.
    pub(crate) fn failed_in_memory(run_id: &str, message: &str) -> Self {
        let error = RunFailure {
            step_path: None,
            message: message.to_owned(),
        };
        Self::bare(run_id, RunPhase::Failed, Some(error))
    }

    fn bare(run_id: &str, state: RunPhase, error: Option<RunFailure>) -> Self {
        Self {
            run_id: run_id.to_owned(),
            workflow: None,
            state,
            reruns: 0,
            steps: Vec::new(),
            endpoints: Vec::new(),
            output: None,
            error,
            started_at: None,
            ended_at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::event_log::EventKind;

    fn event(seq: u64, kind: EventKind, step: Option<(&str, u32)>, payload: Value) -> Event {
        Event {
            seq,
            run_id: "r".to_owned(),
            step_path: step.map(|(path, _)| path.to_owned()),
            attempt: step.map(|(_, attempt)| attempt),
            kind,
            payload,
            at: format!("t{seq}"),
        }
    }

    fn started(seq: u64) -> Event {
        let payload = json!({ "workflow": { "document": { "name": "demo" } }, "input": {} });
        event(seq, EventKind::RunStarted, None, payload)
    }

    fn step(seq: u64, kind: EventKind, path: &str, attempt: u32, payload: Value) -> Event {
        event(seq, kind, Some((path, attempt)), payload)
    }

    fn status(events: &[Event]) -> RunStatus {
        RunStatus::from_events("r", events).unwrap()
    }

    #[test]
    fn completed_run_reports_output_steps_and_times() {
        let events = [
            started(1),
            step(2, EventKind::StepStarted, "/do/0/plan", 1, json!({})),
            step(
                3,
                EventKind::StepCompleted,
                "/do/0/plan",
                1,
                json!({"output": "p"}),
            ),
            step(4, EventKind::StepStarted, "/do/1/build", 1, json!({})),
            step(
                5,
                EventKind::StepCompleted,
                "/do/1/build",
                1,
                json!({"output": "b"}),
            ),
            event(
                6,
                EventKind::RunCompleted,
                None,
                json!({"output": {"done": true}}),
            ),
        ];
        let status = status(&events);
        assert_eq!(status.run_id, "r");
        assert_eq!(status.workflow.as_deref(), Some("demo"));
        assert_eq!(status.state, RunPhase::Completed);
        assert_eq!(status.output, Some(json!({"done": true})));
        assert_eq!(status.error, None);
        assert_eq!(status.started_at.as_deref(), Some("t1"));
        assert_eq!(status.ended_at.as_deref(), Some("t6"));
        let seen: Vec<_> = status
            .steps
            .iter()
            .map(|s| (s.step_path.as_str(), s.name.as_str(), s.state, s.attempts))
            .collect();
        assert_eq!(
            seen,
            [
                ("/do/0/plan", "plan", StepPhase::Completed, 1),
                ("/do/1/build", "build", StepPhase::Completed, 1),
            ]
        );
    }

    #[test]
    fn failed_run_reports_the_failing_step_and_message() {
        let events = [
            started(1),
            step(2, EventKind::StepStarted, "/do/0/plan", 1, json!({})),
            step(
                3,
                EventKind::StepFailed,
                "/do/0/plan",
                1,
                json!({"message": "boom"}),
            ),
            event(
                4,
                EventKind::RunFailed,
                None,
                json!({"step_path": "/do/0/plan", "message": "boom"}),
            ),
        ];
        let status = status(&events);
        assert_eq!(status.state, RunPhase::Failed);
        assert_eq!(status.output, None);
        assert_eq!(
            status.error,
            Some(RunFailure {
                step_path: Some("/do/0/plan".to_owned()),
                message: "boom".to_owned()
            })
        );
        assert_eq!(status.ended_at.as_deref(), Some("t4"));
        assert_eq!(status.steps[0].state, StepPhase::Failed);
        assert_eq!(status.steps[0].error.as_deref(), Some("boom"));
    }

    #[test]
    fn run_failure_without_a_step_has_no_step_path() {
        let events = [
            started(1),
            event(
                2,
                EventKind::RunFailed,
                None,
                json!({"message": "could not resume"}),
            ),
        ];
        let status = status(&events);
        assert_eq!(status.state, RunPhase::Failed);
        assert_eq!(status.error.unwrap().step_path, None);
    }

    #[test]
    fn unfinished_run_is_interrupted_from_the_log_alone() {
        let events = [
            started(1),
            step(2, EventKind::StepStarted, "/do/0/plan", 1, json!({})),
        ];
        let status = status(&events);
        assert_eq!(status.state, RunPhase::Interrupted);
        assert_eq!(status.steps[0].state, StepPhase::Running);
        assert_eq!(status.output, None);
        assert_eq!(status.error, None);
        assert_eq!(status.ended_at, None);
    }

    #[test]
    fn rerun_after_failure_follows_the_latest_events() {
        let mut events = vec![
            started(1),
            step(2, EventKind::StepStarted, "/do/0/plan", 1, json!({})),
            step(
                3,
                EventKind::StepFailed,
                "/do/0/plan",
                1,
                json!({"message": "boom"}),
            ),
            event(
                4,
                EventKind::RunFailed,
                None,
                json!({"step_path": "/do/0/plan", "message": "boom"}),
            ),
        ];
        assert_eq!(status(&events).state, RunPhase::Failed);

        events.push(step(5, EventKind::StepStarted, "/do/0/plan", 2, json!({})));
        let retrying = status(&events);
        assert_eq!(retrying.state, RunPhase::Interrupted);
        assert_eq!(retrying.error, None);
        assert_eq!(retrying.ended_at, None);
        assert_eq!(retrying.steps[0].attempts, 2);
        assert_eq!(retrying.steps[0].state, StepPhase::Running);
        assert_eq!(retrying.steps[0].error, None);

        events.push(step(
            6,
            EventKind::StepCompleted,
            "/do/0/plan",
            2,
            json!({"output": 1}),
        ));
        events.push(event(
            7,
            EventKind::RunCompleted,
            None,
            json!({"output": 1}),
        ));
        let done = status(&events);
        assert_eq!(done.state, RunPhase::Completed);
        assert_eq!(done.output, Some(json!(1)));
        assert_eq!(done.error, None);
        assert_eq!(done.ended_at.as_deref(), Some("t7"));
        assert_eq!(done.steps.len(), 1);
        assert_eq!(done.steps[0].attempts, 2);
        assert_eq!(done.steps[0].state, StepPhase::Completed);
    }

    #[test]
    fn skipped_steps_are_reported_with_their_reason() {
        let events = [
            started(1),
            step(
                2,
                EventKind::StepSkipped,
                "/do/0/plan",
                0,
                json!({"reason": "condition"}),
            ),
            step(3, EventKind::StepStarted, "/do/1/build", 1, json!({})),
            step(
                4,
                EventKind::StepCompleted,
                "/do/1/build",
                1,
                json!({"output": "b"}),
            ),
            step(
                5,
                EventKind::StepSkipped,
                "/do/2/ship",
                0,
                json!({"reason": "ended"}),
            ),
            event(6, EventKind::RunCompleted, None, json!({"output": "b"})),
        ];
        let status = status(&events);
        assert_eq!(status.state, RunPhase::Completed);
        assert_eq!(status.steps[0].state, StepPhase::Skipped);
        assert_eq!(status.steps[0].attempts, 0);
        assert_eq!(status.steps[0].skip_reason, Some(SkipReason::Condition));
        assert_eq!(status.steps[0].error, None);
        assert_eq!(status.steps[1].state, StepPhase::Completed);
        assert_eq!(status.steps[1].skip_reason, None);
        assert_eq!(status.steps[2].skip_reason, Some(SkipReason::Ended));
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(value["steps"][0]["state"], "skipped");
        assert_eq!(value["steps"][0]["skip_reason"], "condition");
    }

    #[test]
    fn serialized_states_are_snake_case() {
        let events = [
            started(1),
            step(2, EventKind::StepStarted, "/do/0/plan", 1, json!({})),
        ];
        let value = serde_json::to_value(status(&events)).unwrap();
        assert_eq!(value["state"], "interrupted");
        assert_eq!(value["steps"][0]["state"], "running");
        assert_eq!(value["steps"][0]["step_path"], "/do/0/plan");
        for (phase, text) in [
            (RunPhase::Running, "running"),
            (RunPhase::Completed, "completed"),
            (RunPhase::Failed, "failed"),
            (RunPhase::Interrupted, "interrupted"),
        ] {
            assert_eq!(serde_json::to_value(phase).unwrap(), text);
        }
        for (phase, text) in [
            (StepPhase::Running, "running"),
            (StepPhase::Completed, "completed"),
            (StepPhase::Failed, "failed"),
            (StepPhase::Skipped, "skipped"),
        ] {
            assert_eq!(serde_json::to_value(phase).unwrap(), text);
        }
    }

    #[test]
    fn a_log_ending_in_a_rerun_is_interrupted_and_counts_it() {
        let mut events = vec![
            started(1),
            event(2, EventKind::RunFailed, None, json!({"message": "x"})),
        ];
        assert_eq!(status(&events).reruns, 0);

        events.push(event(3, EventKind::RunRerun, None, json!({"number": 1})));
        let rerun = status(&events);
        assert_eq!(rerun.state, RunPhase::Interrupted);
        assert_eq!(rerun.reruns, 1);
        assert_eq!(rerun.started_at.as_deref(), Some("t1"));
        assert_eq!(rerun.ended_at, None);
        assert_eq!(rerun.error, None);
    }

    #[test]
    fn a_step_reports_an_unknown_outcome_until_it_starts_again() {
        for (payload, outcome) in [
            (json!({"outcome": "unknown"}), Some(FailedOutcome::Unknown)),
            (
                json!({"outcome": "from a later build"}),
                Some(FailedOutcome::Unknown),
            ),
            (json!({"outcome": null}), None),
            (json!({}), None),
        ] {
            let mut events = vec![
                started(1),
                step(2, EventKind::StepFailed, "/do/0/a", 1, payload.clone()),
            ];
            let failed = status(&events);
            assert_eq!(failed.steps[0].outcome, outcome, "{payload}");
            let value = serde_json::to_value(&failed.steps[0]).unwrap();
            let expected = outcome.map(|_| json!("unknown"));
            assert_eq!(value.get("outcome"), expected.as_ref(), "{payload}");

            events.push(step(3, EventKind::StepStarted, "/do/0/a", 2, json!({})));
            assert_eq!(status(&events).steps[0].outcome, None, "{payload}");
        }
    }
}
