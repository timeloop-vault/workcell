//! Replay of a run's events: what a run's log says about the run and each of its steps.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::RunRerun;
use super::endpoints::{EndpointClasses, record_run, record_step};
use super::log::{Event, EventKind};
use super::payload::{
    ErrorCaught, RunCompleted, RunFailed, RunStarted, StepCompleted, StepFailed, StepSkipped, read,
};
use crate::engine::EngineError;
use crate::executor::StepErrorKind;

/// A failure a `try` caught, as `error_caught` records it.
#[derive(Clone)]
pub(crate) struct CaughtFailure {
    /// What the `try` did: run the body again, or run `catch.do`.
    pub(crate) action: CatchAction,
    /// The `$error` object.
    pub(crate) error: Value,
    /// The path of the `try` that caught it.
    pub(crate) try_path: String,
}

/// What a `try` did with a caught failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CatchAction {
    Retry,
    Catch,
}

/// A failure whose effect is unknown, as `step_failed` records it.
pub(crate) struct UnknownFailure {
    pub(crate) kind: StepErrorKind,
    pub(crate) message: String,
    pub(crate) status: Option<u16>,
}

/// What is derived from a run's events. The engine resumes from it and the status view reports it.
#[derive(Default)]
pub(crate) struct RunState {
    /// The stored workflow and input, once `run_started` is logged.
    pub(crate) started: Option<(Value, Value)>,
    /// The recorded output when the last run-level event is `run_completed`.
    pub(crate) finished: Option<Value>,
    /// Output of each completed step, by step path.
    pub(crate) completed: BTreeMap<String, Value>,
    /// Why each skipped step was passed over, by step path.
    pub(crate) skipped: BTreeMap<String, SkipReason>,
    /// Number of `step_started` events per step path.
    pub(crate) attempts: BTreeMap<String, u32>,
    /// The steps whose latest `step_started` has no result, failure or skip after it, as the log
    /// stood when the call began.
    pub(crate) in_flight: BTreeSet<String>,
    /// The steps whose latest `step_failed` has an unknown outcome and that have no later start or
    /// result, as the log stood when the call began.
    pub(crate) unknown: BTreeMap<String, UnknownFailure>,
    /// The failures a `try` caught, by the path of the failed step. A rerun raises them again
    /// instead of running the step.
    pub(crate) caught: BTreeMap<String, CaughtFailure>,
    /// The workflow name stored in `run_started`, when there is one.
    pub(crate) workflow_name: Option<String>,
    /// When `run_started` was logged.
    pub(crate) started_at: Option<String>,
    /// When the last run-level event was logged, if it is `run_completed` or `run_failed`.
    pub(crate) ended_at: Option<String>,
    /// The step path (if any) and message of the last run-level event when it is `run_failed`.
    /// A later `run_rerun`, `step_started` or `step_skipped` clears it.
    pub(crate) failure: Option<(Option<String>, String)>,
    /// Number of `run_rerun` events.
    pub(crate) reruns: u32,
    /// The trust classes recorded for each named endpoint of the stored workflow.
    pub(crate) endpoints: EndpointClasses,
    /// Every step seen, in order of first appearance.
    pub(crate) steps: Vec<StepTrace>,
}

/// What the events say about one step.
pub(crate) struct StepTrace {
    pub(crate) path: String,
    /// State after the latest step event.
    pub(crate) phase: StepOutcome,
    pub(crate) attempts: u32,
    /// The message of the latest `step_failed`, kept while the step is failed.
    pub(crate) error: Option<String>,
    /// Whether the latest failure has an unknown outcome, while the step is failed.
    pub(crate) unknown_outcome: bool,
    /// Why the step was passed over, while the step is skipped.
    pub(crate) skip_reason: Option<SkipReason>,
}

/// The latest step event for a step.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepOutcome {
    Started,
    Completed,
    Failed,
    Skipped,
}

/// Why a step was passed over without running. Stored as `snake_case` text in the `reason` field
/// of `step_skipped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// The task's `if` condition was false.
    Condition,
    /// A `then` jump went past the step.
    Jumped,
    /// A `then: exit` left the task list.
    Exited,
    /// A `then: end` ended the workflow.
    Ended,
}

impl SkipReason {
    /// The text stored in the `reason` payload field.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Condition => "condition",
            Self::Jumped => "jumped",
            Self::Exited => "exited",
            Self::Ended => "ended",
        }
    }

    /// Parse the stored text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "condition" => Self::Condition,
            "jumped" => Self::Jumped,
            "exited" => Self::Exited,
            "ended" => Self::Ended,
            _ => return None,
        })
    }
}

/// The value of a field replay cannot do without; `None` is a corrupt log.
fn required<T>(event: &Event, name: &'static str, value: Option<T>) -> Result<T, EngineError> {
    value.ok_or(EngineError::CorruptLog {
        seq: event.seq,
        kind: event.kind,
        field: name,
    })
}

/// The failed step path and the record of an `error_caught` event.
fn caught_failure(event: &Event) -> Result<(String, CaughtFailure), EngineError> {
    let recorded: ErrorCaught = read(&event.payload);
    let failed = required(event, "step_path", recorded.step_path)?;
    let action = required(event, "action", recorded.action)?;
    let error = required(event, "error", recorded.error)?;
    let try_path = required(event, "step_path", event.step_path.clone())?;
    Ok((
        failed,
        CaughtFailure {
            action,
            error,
            try_path,
        },
    ))
}

/// Whether a `step_failed` payload says that the effect of the step is unknown. Any `outcome`
/// counts, also one this build does not know: to read it as none would send a write again.
fn has_unknown_outcome(payload: &Value) -> bool {
    let outcome = payload.get("outcome");
    outcome.is_some_and(|outcome| !outcome.is_null())
}

/// Keep [`RunState::in_flight`] and [`RunState::unknown`] up to date with one step event.
fn track_held(state: &mut RunState, event: &Event, path: &str) {
    if event.kind == EventKind::StepStarted {
        state.in_flight.insert(path.to_owned());
        state.unknown.remove(path);
        return;
    }
    state.in_flight.remove(path);
    match event.kind {
        EventKind::StepCompleted => {
            state.unknown.remove(path);
        }
        EventKind::StepFailed => {
            let recorded: StepFailed = read(&event.payload);
            if has_unknown_outcome(&event.payload) {
                let failure = UnknownFailure {
                    kind: recorded.kind.unwrap_or_default(),
                    message: recorded.message.unwrap_or_default(),
                    status: recorded.status,
                };
                state.unknown.insert(path.to_owned(), failure);
            } else {
                state.unknown.remove(path);
            }
        }
        _ => {}
    }
}

/// Take over what `run_started` records, and clear how the run ended.
fn run_started(state: &mut RunState, event: &Event) -> Result<(), EngineError> {
    let recorded: RunStarted = read(&event.payload);
    let workflow = required(event, "workflow", recorded.workflow)?;
    state.workflow_name = workflow
        .pointer("/document/name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    record_run(&mut state.endpoints, &workflow, &recorded.endpoints);
    state.started = Some((workflow, required(event, "input", recorded.input)?));
    state.started_at = Some(event.at.clone());
    state.finished = None;
    state.failure = None;
    state.ended_at = None;
    Ok(())
}

/// Count a rerun, take over the classes it records, and clear how the run ended.
fn run_rerun(state: &mut RunState, event: &Event) {
    let recorded: RunRerun = read(&event.payload);
    if let Some((workflow, _)) = &state.started {
        record_run(&mut state.endpoints, workflow, &recorded.endpoints);
    }
    state.reruns += 1;
    state.failure = None;
    state.ended_at = None;
}

pub(crate) fn fold(events: &[Event]) -> Result<RunState, EngineError> {
    let mut state = RunState::default();
    for event in events {
        match event.kind {
            EventKind::RunStarted => run_started(&mut state, event)?,
            EventKind::RunRerun => run_rerun(&mut state, event),
            EventKind::RunCompleted => {
                let recorded: RunCompleted = read(&event.payload);
                state.finished = Some(required(event, "output", recorded.output)?);
                state.failure = None;
                state.ended_at = Some(event.at.clone());
            }
            EventKind::RunFailed => {
                state.finished = None;
                let recorded: RunFailed = read(&event.payload);
                let message = recorded.message.unwrap_or_default();
                state.failure = Some((recorded.step_path, message));
                state.ended_at = Some(event.at.clone());
            }
            EventKind::StepStarted
            | EventKind::StepCompleted
            | EventKind::StepFailed
            | EventKind::StepSkipped => {
                // The log refuses step events without a path, so a missing one means a foreign
                // writer; treat it as corrupt rather than guess.
                let path = event.step_path.clone().ok_or(EngineError::CorruptLog {
                    seq: event.seq,
                    kind: event.kind,
                    field: "step_path",
                })?;
                let index = if let Some(index) = state.steps.iter().position(|s| s.path == path) {
                    index
                } else {
                    state.steps.push(StepTrace {
                        path: path.clone(),
                        phase: StepOutcome::Started,
                        attempts: 0,
                        error: None,
                        unknown_outcome: false,
                        skip_reason: None,
                    });
                    state.steps.len() - 1
                };
                track_held(&mut state, event, &path);
                let trace = &mut state.steps[index];
                match event.kind {
                    EventKind::StepStarted => {
                        record_step(&mut state.endpoints, &event.payload);
                        trace.phase = StepOutcome::Started;
                        trace.attempts += 1;
                        trace.error = None;
                        trace.unknown_outcome = false;
                        trace.skip_reason = None;
                        // A re-run after a failure has begun.
                        state.failure = None;
                        state.ended_at = None;
                        *state.attempts.entry(path).or_insert(0) += 1;
                    }
                    EventKind::StepCompleted => {
                        trace.phase = StepOutcome::Completed;
                        trace.error = None;
                        trace.unknown_outcome = false;
                        trace.skip_reason = None;
                        let recorded: StepCompleted = read(&event.payload);
                        let output = required(event, "output", recorded.output)?;
                        state.completed.insert(path, output);
                    }
                    EventKind::StepSkipped => {
                        let recorded: StepSkipped = read(&event.payload);
                        let reason = required(event, "reason", recorded.reason)?;
                        trace.phase = StepOutcome::Skipped;
                        trace.error = None;
                        trace.unknown_outcome = false;
                        trace.skip_reason = Some(reason);
                        state.skipped.insert(path, reason);
                        // A skip is progress, like a start: a re-run has moved on.
                        state.failure = None;
                        state.ended_at = None;
                    }
                    _ => {
                        trace.phase = StepOutcome::Failed;
                        let recorded: StepFailed = read(&event.payload);
                        trace.error = Some(recorded.message.unwrap_or_default());
                        trace.unknown_outcome = has_unknown_outcome(&event.payload);
                        trace.skip_reason = None;
                    }
                }
            }
            EventKind::ErrorCaught => {
                // Keyed on the `try` path, which has no step of its own, so it adds no step.
                let (failed, caught) = caught_failure(event)?;
                state.caught.insert(failed, caught);
            }
            // ACP activity is audit data; it does not change run or step state.
            EventKind::SessionStarted
            | EventKind::PromptSent
            | EventKind::PermissionDecided
            | EventKind::ToolCallUnasked
            | EventKind::TurnEnded => {}
        }
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn logged(seq: u64, path: Option<&str>, kind: EventKind, payload: Value) -> Event {
        Event {
            seq,
            run_id: "r".to_owned(),
            step_path: path.map(str::to_owned),
            attempt: path.map(|_| 0),
            kind,
            payload,
            at: format!("t{seq}"),
        }
    }

    fn run_started(seq: u64) -> Event {
        let payload = json!({ "workflow": { "document": { "name": "n" } }, "input": {} });
        logged(seq, None, EventKind::RunStarted, payload)
    }

    #[test]
    fn fold_records_a_skipped_step_without_an_attempt() {
        let events = [
            run_started(1),
            logged(
                2,
                Some("/do/0/a"),
                EventKind::StepSkipped,
                json!({"reason": "jumped"}),
            ),
        ];
        let state = fold(&events).unwrap();
        assert_eq!(state.steps.len(), 1);
        let trace = &state.steps[0];
        assert!(trace.phase == StepOutcome::Skipped);
        assert_eq!(trace.attempts, 0);
        assert_eq!(trace.skip_reason, Some(SkipReason::Jumped));
        assert_eq!(trace.error, None);
        assert_eq!(state.skipped["/do/0/a"], SkipReason::Jumped);
        assert!(state.attempts.is_empty());
        assert!(state.completed.is_empty());
    }

    #[test]
    fn fold_holds_a_failed_step_with_any_outcome() {
        for (payload, held) in [
            (json!({ "outcome": "unknown" }), true),
            (json!({ "outcome": "from a later build" }), true),
            (json!({ "outcome": 1 }), true),
            (json!({ "outcome": null }), false),
            (json!({}), false),
        ] {
            let events = [
                run_started(1),
                logged(2, Some("/do/0/a"), EventKind::StepFailed, payload.clone()),
            ];
            let state = fold(&events).unwrap();
            assert_eq!(state.unknown.contains_key("/do/0/a"), held, "{payload}");
        }
    }

    #[test]
    fn fold_rejects_a_missing_or_unknown_skip_reason() {
        for payload in [json!({}), json!({"reason": "bored"}), json!({"reason": 3})] {
            let events = [
                run_started(1),
                logged(2, Some("/do/0/a"), EventKind::StepSkipped, payload),
            ];
            assert!(matches!(
                fold(&events),
                Err(EngineError::CorruptLog {
                    seq: 2,
                    kind: EventKind::StepSkipped,
                    field: "reason"
                })
            ));
        }
    }

    #[test]
    fn fold_finishes_a_run_with_a_skipped_step() {
        let events = [
            run_started(1),
            logged(
                2,
                Some("/do/0/a"),
                EventKind::StepSkipped,
                json!({"reason": "condition"}),
            ),
            logged(3, None, EventKind::RunCompleted, json!({"output": "done"})),
        ];
        let state = fold(&events).unwrap();
        assert_eq!(state.finished, Some(json!("done")));
        assert_eq!(state.ended_at.as_deref(), Some("t3"));
        assert!(state.failure.is_none());
    }

    #[test]
    fn fold_treats_a_skip_after_a_failure_as_progress() {
        let events = [
            run_started(1),
            logged(
                2,
                None,
                EventKind::RunFailed,
                json!({"message": "x", "step_path": "/do/0/a"}),
            ),
            logged(
                3,
                Some("/do/1/b"),
                EventKind::StepSkipped,
                json!({"reason": "condition"}),
            ),
        ];
        let state = fold(&events).unwrap();
        assert!(state.failure.is_none());
        assert!(state.ended_at.is_none());
    }

    #[test]
    fn fold_names_the_required_field_that_is_missing_or_invalid() {
        use EventKind::{ErrorCaught, RunCompleted, RunStarted, StepCompleted};

        let step = Some("/do/0/a");
        let caught = |payload| (step, ErrorCaught, payload);
        let cases = [
            ((None, RunStarted, json!({ "input": 1 })), "workflow"),
            ((None, RunStarted, json!({ "workflow": {} })), "input"),
            ((None, RunCompleted, json!({})), "output"),
            ((step, StepCompleted, json!(["x"])), "output"),
            (
                caught(json!({ "action": "retry", "error": {} })),
                "step_path",
            ),
            (
                caught(json!({ "step_path": 1, "action": "retry", "error": {} })),
                "step_path",
            ),
            (caught(json!({ "step_path": "/a", "error": {} })), "action"),
            (
                caught(json!({ "step_path": "/a", "action": "stop", "error": {} })),
                "action",
            ),
            (
                caught(json!({ "step_path": "/a", "action": "catch" })),
                "error",
            ),
            (
                (
                    None,
                    ErrorCaught,
                    json!({ "step_path": "/a", "action": "catch", "error": {} }),
                ),
                "step_path",
            ),
        ];
        for ((path, kind, payload), expected) in cases {
            let events = [logged(1, path, kind, payload)];
            let Err(EngineError::CorruptLog { field, .. }) = fold(&events) else {
                panic!("no corrupt log for {expected}");
            };
            assert_eq!(field, expected);
        }
    }

    #[test]
    fn fold_clears_the_end_of_a_failed_run_at_a_rerun() {
        let events = [
            run_started(1),
            logged(2, None, EventKind::RunFailed, json!({"message": "x"})),
            logged(3, None, EventKind::RunRerun, json!({"number": 1})),
        ];
        let state = fold(&events).unwrap();
        assert!(state.failure.is_none());
        assert!(state.ended_at.is_none());
        assert_eq!(state.reruns, 1);
    }

    #[test]
    fn fold_counts_rerun_events_whatever_their_payload_says() {
        for payload in [
            json!({"number": 7}),
            json!({"number": "two"}),
            json!({"endpoints": "not a map"}),
            json!(["not an object"]),
            json!(null),
        ] {
            let events = [
                run_started(1),
                logged(2, None, EventKind::RunRerun, payload.clone()),
                logged(3, None, EventKind::RunRerun, payload.clone()),
            ];
            assert_eq!(fold(&events).unwrap().reruns, 2, "{payload}");
        }
    }
}
