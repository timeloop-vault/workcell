//! Engine tests of a run as a whole, with the fake executor the other test files share.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use workcell_workflow::ValidateError;

use super::*;
use crate::event_log::EventKind;
use crate::executor::{StepError, StepOutput, StepRequest};
use crate::model::DurationError;
use crate::parse_workflow;

mod data_flow;
mod preflight;

/// Records every request; fails the listed `(path, attempt)` pairs.
#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<(String, u32)>>,
    fail: Mutex<BTreeSet<(String, u32)>>,
    /// The run ids `run_finished` was called with.
    finished: Mutex<Vec<String>>,
    /// Make `run_finished` return an error.
    finish_fails: std::sync::atomic::AtomicBool,
    /// Scripted output per task name; others output `"out:<name>"`.
    outputs: Mutex<BTreeMap<String, Value>>,
    /// Every request received.
    requests: Mutex<Vec<StepRequest>>,
}

impl StepExecutor for &Fake {
    // The trait method is async; this fake has nothing to await.
    #[allow(clippy::unused_async_trait_impl)]
    async fn run_finished(&self, run_id: &str) -> Result<(), StepError> {
        self.finished.lock().unwrap().push(run_id.to_owned());
        if self.finish_fails.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(StepError::failed("clean-up failed"));
        }
        Ok(())
    }

    // The trait method is async; this fake has nothing to await.
    #[allow(clippy::unused_async_trait_impl)]
    async fn execute(&self, request: StepRequest) -> Result<StepOutput, StepError> {
        let key = (request.step_path.clone(), request.attempt);
        self.calls.lock().unwrap().push(key.clone());
        self.requests.lock().unwrap().push(request.clone());
        if self.fail.lock().unwrap().contains(&key) {
            return Err(StepError::failed("boom"));
        }
        let scripted = self.outputs.lock().unwrap().get(&request.name).cloned();
        Ok(StepOutput {
            output: scripted.unwrap_or_else(|| json!(format!("out:{}", request.name))),
        })
    }
}

const HEAD: &str = "document:\n  dsl: 1.0.0\n  namespace: e\n  name: n\n  version: \"1\"\ndo:\n";

fn agent(name: &str) -> String {
    format!(
        "  - {name}:\n      call: agent-session:1.0.0@default\n      with: {{ agent: a, prompt: p, cwd: /work }}\n"
    )
}

fn two_steps() -> Workflow {
    parse_workflow(&format!("{HEAD}{}{}", agent("one"), agent("two"))).unwrap()
}

#[test]
fn a_validate_error_keeps_its_text_as_an_engine_error() {
    let errors = || {
        let path = || "/do/0/a".to_owned();
        [
            ValidateError::NotExecutableYet {
                path: path(),
                construct: "`fork`".to_owned(),
            },
            ValidateError::BackwardJump {
                path: path(),
                target: "b".to_owned(),
            },
            ValidateError::BadWaitDuration {
                path: path(),
                source: DurationError::Overflow,
            },
            ValidateError::BadRetryDelay {
                path: path(),
                source: DurationError::Overflow,
            },
            ValidateError::BadRunTimeout {
                path: path(),
                source: DurationError::Overflow,
            },
            ValidateError::ZeroRunTimeout { path: path() },
        ]
    };
    for (expected, error) in errors().into_iter().zip(errors()) {
        assert_eq!(EngineError::from(error).to_string(), expected.to_string());
    }
}

fn kinds(log: &EventLog) -> Vec<EventKind> {
    log.events("r").unwrap().iter().map(|e| e.kind).collect()
}

#[tokio::test]
async fn unexecutable_construct_is_rejected_without_writing() {
    let yaml = format!(
        "{HEAD}{}  - w:\n      listen:\n        to:\n          one:\n            with:\n              \
         type: example.com.approval\n",
        agent("one")
    );
    let workflow = parse_workflow(&yaml).unwrap();
    let log = EventLog::open_in_memory().unwrap();
    let fake = Fake::default();
    let engine = LocalEngine::new(log.clone(), &fake);
    let err = engine.run("r", &workflow, json!({})).await.unwrap_err();
    assert!(
        matches!(&err, EngineError::NotExecutableYet { path, .. } if path == "/do/1/w"),
        "{err:?}"
    );
    assert_eq!(log.events("r").unwrap(), Vec::<Event>::new());
    assert!(fake.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rerun_skips_completed_step_and_retries_failed_one() {
    let log = EventLog::open_in_memory().unwrap();
    let fake = Fake::default();
    fake.fail
        .lock()
        .unwrap()
        .insert(("/do/1/two".to_owned(), 1));
    let engine = LocalEngine::new(log.clone(), &fake);
    let workflow = two_steps();
    engine.run("r", &workflow, json!({})).await.unwrap();
    fake.calls.lock().unwrap().clear();

    let outcome = engine.run("r", &workflow, json!({})).await.unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!("out:two")
        }
    );
    assert_eq!(*fake.calls.lock().unwrap(), [("/do/1/two".to_owned(), 2)]);
}

#[tokio::test]
async fn run_finished_is_called_once_per_completed_call_and_never_for_a_failure() {
    let log = EventLog::open_in_memory().unwrap();
    let fake = Fake::default();
    fake.fail
        .lock()
        .unwrap()
        .insert(("/do/1/two".to_owned(), 1));
    let engine = LocalEngine::new(log.clone(), &fake);
    let workflow = two_steps();
    engine.run("r", &workflow, json!({})).await.unwrap();
    assert!(fake.finished.lock().unwrap().is_empty());

    // The retry completes the run.
    engine.run("r", &workflow, json!({})).await.unwrap();
    assert_eq!(*fake.finished.lock().unwrap(), ["r"]);

    // A repeat call finds the run completed and cleans up again, without running a step.
    fake.calls.lock().unwrap().clear();
    engine.run("r", &workflow, json!({})).await.unwrap();
    assert_eq!(*fake.finished.lock().unwrap(), ["r", "r"]);
    assert!(fake.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_run_finished_error_leaves_the_run_completed() {
    let log = EventLog::open_in_memory().unwrap();
    let fake = Fake::default();
    fake.finish_fails
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let engine = LocalEngine::new(log.clone(), &fake);
    let workflow = two_steps();
    let expected = RunOutcome::Completed {
        output: json!("out:two"),
    };
    assert_eq!(
        engine.run("r", &workflow, json!({})).await.unwrap(),
        expected
    );
    assert_eq!(
        engine.run("r", &workflow, json!({})).await.unwrap(),
        expected
    );
    assert_eq!(fake.finished.lock().unwrap().len(), 2);
    assert_eq!(kinds(&log).last(), Some(&EventKind::RunCompleted));
}
