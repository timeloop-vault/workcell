//! Integration tests for `RunRegistry`: start, the per-run-id guard, status, list and resume.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{steps, workflow};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use workcell_engine::{
    Engine, EngineError, Event, EventKind, EventLog, LocalEngine, ResumeFailure, ResumeReport,
    RunOutcome, RunPhase, RunRegistry, RunStatus, StartError, StepError, StepExecutor, StepOutput,
    StepPhase, StepRequest, Workflow,
};

/// A step executor the test controls. Steps named in `blocking` wait until the test releases them;
/// steps named in `failing` fail; every execution is counted by step name.
#[derive(Clone)]
struct Gated {
    inner: Arc<GatedInner>,
}

struct GatedInner {
    gates: BTreeMap<String, Semaphore>,
    /// One permit per execution that has reached its gate.
    entered: Semaphore,
    counts: Mutex<BTreeMap<String, u32>>,
    failing: BTreeSet<String>,
    reject: bool,
}

impl Gated {
    fn build(blocking: &[&str], failing: &[&str], reject: bool) -> Self {
        let inner = GatedInner {
            gates: blocking
                .iter()
                .map(|name| ((*name).to_owned(), Semaphore::new(0)))
                .collect(),
            entered: Semaphore::new(0),
            counts: Mutex::new(BTreeMap::new()),
            failing: failing.iter().map(|name| (*name).to_owned()).collect(),
            reject,
        };
        Self {
            inner: Arc::new(inner),
        }
    }

    fn blocking(names: &[&str]) -> Self {
        Self::build(names, &[], false)
    }

    fn failing(names: &[&str]) -> Self {
        Self::build(&[], names, false)
    }

    fn rejecting() -> Self {
        Self::build(&[], &[], true)
    }

    /// Wait until `n` more executions have reached their gate.
    async fn entered(&self, n: u32) {
        for _ in 0..n {
            within(self.inner.entered.acquire()).await.unwrap().forget();
        }
    }

    /// Let every execution of step `name` through, now and later.
    fn release(&self, name: &str) {
        self.inner.gates[name].add_permits(1_000);
    }

    fn count(&self, name: &str) -> u32 {
        self.inner
            .counts
            .lock()
            .unwrap()
            .get(name)
            .copied()
            .unwrap_or(0)
    }
}

impl StepExecutor for Gated {
    fn validate(&self, _workflow: &Workflow) -> Result<(), StepError> {
        if self.inner.reject {
            Err(StepError::failed("no such agent".to_owned()))
        } else {
            Ok(())
        }
    }

    async fn execute(&self, request: StepRequest) -> Result<StepOutput, StepError> {
        *self
            .inner
            .counts
            .lock()
            .unwrap()
            .entry(request.name.clone())
            .or_default() += 1;
        if let Some(gate) = self.inner.gates.get(&request.name) {
            self.inner.entered.add_permits(1);
            gate.acquire().await.unwrap().forget();
        }
        if self.inner.failing.contains(&request.name) {
            return Err(StepError::failed("step broke".to_owned()));
        }
        Ok(StepOutput {
            output: json!(format!("out:{}", request.name)),
        })
    }
}

/// Fail a test that would otherwise hang.
async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .expect("timed out")
}

type Registry = RunRegistry<LocalEngine<Gated>>;

fn registry_on(log: &EventLog, exec: &Gated) -> Registry {
    let engine = LocalEngine::new(log.clone(), exec.clone());
    RunRegistry::new(Arc::new(engine), log.clone())
}

fn setup(exec: &Gated) -> (EventLog, Registry) {
    let log = EventLog::open_in_memory().unwrap();
    let registry = registry_on(&log, exec);
    (log, registry)
}

async fn state_of(registry: &Registry, run_id: &str) -> RunPhase {
    registry.status(run_id).await.unwrap().unwrap().state
}

async fn start(registry: &Registry, run_id: &str, workflow: Workflow) {
    registry
        .start(run_id.to_owned(), workflow, json!({}))
        .await
        .unwrap();
}

async fn finish(registry: &Registry, run_id: &str) -> RunStatus {
    within(registry.wait(run_id)).await;
    registry.status(run_id).await.unwrap().unwrap()
}

/// A database file that is removed, with its WAL side files, on drop.
struct Db(PathBuf);

impl Db {
    fn new(test: &str) -> Self {
        let db = Self(std::env::temp_dir().join(format!(
            "workcell-registry-it-{test}-{}.sqlite3",
            std::process::id()
        )));
        db.remove();
        db
    }

    fn remove(&self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut name = self.0.clone().into_os_string();
            name.push(suffix);
            let _ = std::fs::remove_file(name);
        }
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        self.remove();
    }
}

#[tokio::test]
async fn start_returns_before_the_run_ends() {
    let exec = Gated::blocking(&["a"]);
    let (_log, registry) = setup(&exec);
    start(&registry, "r", steps(&["a", "b"])).await;
    assert_eq!(state_of(&registry, "r").await, RunPhase::Running);

    exec.entered(1).await;
    let running = registry.status("r").await.unwrap().unwrap();
    assert_eq!(running.state, RunPhase::Running);
    assert_eq!(running.steps[0].state, StepPhase::Running);

    exec.release("a");
    let done = finish(&registry, "r").await;
    assert_eq!(done.state, RunPhase::Completed);
    assert_eq!(done.output, Some(json!("out:b")));
    assert!(done.ended_at.is_some());
    assert_eq!(done.steps.len(), 2);
}

#[tokio::test]
async fn second_start_of_an_active_id_is_refused() {
    let exec = Gated::blocking(&["a"]);
    let (_log, registry) = setup(&exec);
    start(&registry, "r", steps(&["a"])).await;
    exec.entered(1).await;

    let again = registry
        .start("r".to_owned(), steps(&["a"]), json!({}))
        .await;
    assert!(matches!(again, Err(StartError::AlreadyExists { run_id }) if run_id == "r"));
    assert_eq!(exec.count("a"), 1);

    exec.release("a");
    assert_eq!(finish(&registry, "r").await.state, RunPhase::Completed);
}

#[tokio::test]
async fn start_of_a_finished_id_is_refused() {
    let exec = Gated::blocking(&[]);
    let (_log, registry) = setup(&exec);
    start(&registry, "r", steps(&["a"])).await;
    assert_eq!(finish(&registry, "r").await.state, RunPhase::Completed);

    let again = registry
        .start("r".to_owned(), steps(&["a"]), json!({}))
        .await;
    assert!(matches!(again, Err(StartError::AlreadyExists { .. })));
    assert_eq!(exec.count("a"), 1);
    // The refused start leaves the id free of any in-memory reservation and the run untouched.
    assert_eq!(state_of(&registry, "r").await, RunPhase::Completed);
}

#[tokio::test]
async fn different_run_ids_run_at_the_same_time() {
    let exec = Gated::blocking(&["a"]);
    let (_log, registry) = setup(&exec);
    start(&registry, "one", steps(&["a"])).await;
    start(&registry, "two", steps(&["a"])).await;
    exec.entered(2).await;
    assert_eq!(exec.count("a"), 2);
    assert_eq!(state_of(&registry, "one").await, RunPhase::Running);
    assert_eq!(state_of(&registry, "two").await, RunPhase::Running);

    exec.release("a");
    assert_eq!(finish(&registry, "one").await.state, RunPhase::Completed);
    assert_eq!(finish(&registry, "two").await.state, RunPhase::Completed);
}

#[tokio::test]
async fn many_simultaneous_starts_of_one_id_admit_exactly_one() {
    let exec = Gated::blocking(&["a"]);
    let (_log, registry) = setup(&exec);
    let handles: Vec<_> = (0..32)
        .map(|_| {
            let registry = registry.clone();
            tokio::spawn(async move {
                registry
                    .start("r".to_owned(), steps(&["a"]), json!({}))
                    .await
            })
        })
        .collect();
    let mut admitted = 0;
    let mut refused = 0;
    for handle in handles {
        match handle.await.unwrap() {
            Ok(()) => admitted += 1,
            Err(StartError::AlreadyExists { .. }) => refused += 1,
            Err(other) => panic!("unexpected error: {other}"),
        }
    }
    assert_eq!((admitted, refused), (1, 31));

    exec.release("a");
    assert_eq!(finish(&registry, "r").await.state, RunPhase::Completed);
    assert_eq!(exec.count("a"), 1);
}

#[tokio::test]
async fn unknown_id_has_no_status_and_list_returns_every_run() {
    let exec = Gated::blocking(&["a"]);
    let (_log, registry) = setup(&exec);
    assert!(registry.status("nope").await.unwrap().is_none());
    assert_eq!(registry.list().await.unwrap(), Vec::<RunStatus>::new());
    // Waiting for an id that is not active returns at once.
    within(registry.wait("nope")).await;

    start(&registry, "first", steps(&["a"])).await;
    exec.entered(1).await;
    exec.release("a");
    assert_eq!(finish(&registry, "first").await.state, RunPhase::Completed);
    start(&registry, "second", steps(&["a"])).await;
    finish(&registry, "second").await;

    let listed = registry.list().await.unwrap();
    let ids: Vec<_> = listed.iter().map(|s| s.run_id.as_str()).collect();
    assert_eq!(ids, ["first", "second"]);
    assert!(listed.iter().all(|s| s.state == RunPhase::Completed));
    assert!(registry.status("nope").await.unwrap().is_none());
}

#[tokio::test]
async fn list_reports_an_unreadable_run_as_failed_and_keeps_the_others() {
    let exec = Gated::blocking(&[]);
    let (log, registry) = setup(&exec);
    let workflow_json: Value = serde_json::to_value(steps(&["a"])).unwrap();
    let append = |run_id: &str, kind: EventKind, payload: Value| {
        log.append(&workcell_engine::NewEvent {
            run_id: run_id.to_owned(),
            step_path: None,
            attempt: None,
            kind,
            payload,
        })
        .unwrap();
    };
    append(
        "good",
        EventKind::RunStarted,
        json!({"workflow": workflow_json, "input": {}}),
    );
    append("good", EventKind::RunCompleted, json!({"output": "done"}));
    append("bad", EventKind::RunStarted, json!({"secret": "hidden"}));

    let listed = registry.list().await.unwrap();
    let ids: Vec<_> = listed.iter().map(|s| s.run_id.as_str()).collect();
    assert_eq!(ids, ["good", "bad"]);
    assert_eq!(listed[0].state, RunPhase::Completed);
    assert_eq!(listed[1].state, RunPhase::Failed);
    let message = &listed[1].error.as_ref().unwrap().message;
    assert_eq!(message, "event log for this run cannot be read");
    // The single-run status still reports the error.
    assert!(registry.status("bad").await.is_err());
}

#[tokio::test]
async fn list_reports_active_runs_as_running() {
    let exec = Gated::blocking(&["a"]);
    let (_log, registry) = setup(&exec);
    start(&registry, "r", steps(&["a"])).await;
    exec.entered(1).await;
    let listed = registry.list().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, RunPhase::Running);
    exec.release("a");
    finish(&registry, "r").await;
}

#[test]
fn a_restarted_process_sees_the_run_interrupted_and_resumes_it() {
    let db = Db::new("restart");
    let wf = || steps(&["a", "b"]);
    let input = json!({"task": "demo"});

    // First process: step `a` completes, step `b` blocks, then the whole runtime goes away.
    let first = Gated::blocking(&["b"]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let log = EventLog::open(&db.0).unwrap();
        let registry = registry_on(&log, &first);
        registry
            .start("r".to_owned(), wf(), input.clone())
            .await
            .unwrap();
        first.entered(1).await;
        assert_eq!(state_of(&registry, "r").await, RunPhase::Running);
    });
    drop(runtime);
    assert_eq!(first.count("a"), 1);

    // Second process on the same database file.
    let second = Gated::blocking(&["b"]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let log = EventLog::open(&db.0).unwrap();
        let registry = registry_on(&log, &second);
        let status = registry.status("r").await.unwrap().unwrap();
        assert_eq!(status.state, RunPhase::Interrupted);
        assert_eq!(status.steps[0].state, StepPhase::Completed);
        assert_eq!(status.steps[1].state, StepPhase::Running);

        let report = registry
            .resume_interrupted(|name| {
                assert_eq!(name, "t");
                Some(wf())
            })
            .await
            .unwrap();
        assert_eq!(report.resumed, ["r"]);
        assert_eq!(report.failed, Vec::<ResumeFailure>::new());
        second.entered(1).await;
        assert_eq!(state_of(&registry, "r").await, RunPhase::Running);

        second.release("b");
        let done = finish(&registry, "r").await;
        assert_eq!(done.state, RunPhase::Completed);
        assert_eq!(done.output, Some(json!("out:b")));
        assert_eq!(done.steps[1].attempts, 2);
    });
    assert_eq!(second.count("a"), 0, "a completed step must not run again");
    assert_eq!(second.count("b"), 1);
}

#[tokio::test]
async fn resume_with_an_unknown_workflow_fails_the_run_once() {
    let (log, registry) = interrupted_run("r");
    let report = registry.resume_interrupted(|_| None).await.unwrap();
    assert_eq!(report.resumed, Vec::<String>::new());
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].run_id, "r");
    assert!(report.failed[0].message.contains("could not resume"));

    let status = registry.status("r").await.unwrap().unwrap();
    assert_eq!(status.state, RunPhase::Failed);
    let error = status.error.unwrap();
    assert!(error.message.contains("could not resume"));
    assert_eq!(error.step_path, None);
    assert_eq!(
        log.events("r").unwrap().last().unwrap().kind,
        EventKind::RunFailed
    );

    let again = registry.resume_interrupted(|_| None).await.unwrap();
    assert_eq!(again.resumed, Vec::<String>::new());
    assert_eq!(again.failed, Vec::<ResumeFailure>::new());
}

#[tokio::test]
async fn resume_with_a_changed_workflow_fails_the_run() {
    let (_log, registry) = interrupted_run("r");
    let report = registry
        .resume_interrupted(|_| Some(steps(&["a", "other"])))
        .await
        .unwrap();
    assert_eq!(report.resumed, Vec::<String>::new());
    assert_eq!(report.failed.len(), 1);
    assert!(report.failed[0].message.contains("could not resume"));
    assert!(report.failed[0].message.contains("changed"));
    assert_eq!(state_of(&registry, "r").await, RunPhase::Failed);

    let again = registry
        .resume_interrupted(|_| Some(steps(&["a", "other"])))
        .await
        .unwrap();
    assert_eq!(again, ResumeReport::default());
}

#[tokio::test]
async fn completed_and_failed_runs_are_not_resumed() {
    let exec = Gated::failing(&["bad"]);
    let (log, registry) = setup(&exec);
    start(&registry, "good", steps(&["a"])).await;
    start(&registry, "broken", steps(&["bad"])).await;
    assert_eq!(finish(&registry, "good").await.state, RunPhase::Completed);
    let broken = finish(&registry, "broken").await;
    assert_eq!(broken.state, RunPhase::Failed);
    assert_eq!(broken.error.unwrap().message, "step broke");

    // A new registry over the same log, as after a restart.
    let fresh = Gated::failing(&["bad"]);
    let restarted = registry_on(&log, &fresh);
    let report = restarted
        .resume_interrupted(|_| Some(steps(&["a"])))
        .await
        .unwrap();
    assert_eq!(report, ResumeReport::default());
    assert_eq!(fresh.count("a"), 0);
    assert_eq!(fresh.count("bad"), 0);
    assert_eq!(state_of(&restarted, "good").await, RunPhase::Completed);
    assert_eq!(state_of(&restarted, "broken").await, RunPhase::Failed);
}

/// An engine that admits every workflow and then fails the run with an error.
struct FailingEngine;

impl Engine for FailingEngine {
    fn preflight(&self, _workflow: &Workflow) -> Result<(), EngineError> {
        Ok(())
    }

    // The trait method is async; this stub has nothing to await.
    #[allow(clippy::unused_async_trait_impl)]
    async fn run(
        &self,
        run_id: &str,
        _workflow: &Workflow,
        _input: Value,
    ) -> Result<RunOutcome, EngineError> {
        Err(EngineError::InputChanged {
            run_id: run_id.to_owned(),
        })
    }
}

#[tokio::test]
async fn an_engine_error_after_admission_ends_the_run_as_failed() {
    let log = EventLog::open_in_memory().unwrap();
    let registry = RunRegistry::new(Arc::new(FailingEngine), log.clone());
    registry
        .start("r".to_owned(), steps(&["a"]), json!({}))
        .await
        .unwrap();
    let status = finish_on(&registry, "r").await;
    assert_eq!(status.state, RunPhase::Failed);
    assert!(status.error.unwrap().message.contains("different input"));
    // The failure is in the log, so it survives a restart.
    assert_eq!(
        log.events("r").unwrap().last().unwrap().kind,
        EventKind::RunFailed
    );
    // And the id stays taken.
    let again = registry
        .start("r".to_owned(), steps(&["a"]), json!({}))
        .await;
    assert!(matches!(again, Err(StartError::AlreadyExists { .. })));
}

async fn finish_on<E: Engine + 'static>(registry: &RunRegistry<E>, run_id: &str) -> RunStatus {
    within(registry.wait(run_id)).await;
    registry.status(run_id).await.unwrap().unwrap()
}

#[tokio::test]
async fn an_executor_rejection_is_refused_at_start_and_writes_nothing() {
    let exec = Gated::rejecting();
    let (log, registry) = setup(&exec);
    let refused = registry
        .start("r".to_owned(), steps(&["a"]), json!({}))
        .await;
    match refused {
        Err(StartError::NotRunnable { message }) => {
            assert!(message.contains("rejected the workflow"), "{message}");
        }
        other => panic!("expected NotRunnable, got {other:?}"),
    }
    assert_eq!(log.events("r").unwrap(), Vec::<Event>::new());
    assert!(registry.status("r").await.unwrap().is_none());
    assert_eq!(exec.count("a"), 0);
}

#[tokio::test]
async fn an_unsupported_workflow_is_refused_and_the_id_stays_free() {
    let exec = Gated::blocking(&[]);
    let (log, registry) = setup(&exec);
    let wf = workflow(&[
        "  - pause:\n      listen:\n        to:\n          one:\n            with:\n              type: example.com.approval\n"
            .to_owned(),
    ]);
    let refused = registry.start("r".to_owned(), wf, json!({})).await;
    match refused {
        Err(StartError::NotRunnable { message }) => {
            assert!(message.contains("not executable yet"), "{message}");
        }
        other => panic!("expected NotRunnable, got {other:?}"),
    }
    assert_eq!(log.events("r").unwrap(), Vec::<Event>::new());
    // The same id starts a valid workflow afterwards.
    start(&registry, "r", steps(&["a"])).await;
    assert_eq!(finish(&registry, "r").await.state, RunPhase::Completed);
}

/// A registry whose log holds run `run_id` interrupted after step `a` completed.
fn interrupted_run(run_id: &str) -> (EventLog, Registry) {
    let log = EventLog::open_in_memory().unwrap();
    let workflow_json: Value = serde_json::to_value(steps(&["a", "b"])).unwrap();
    let events = [
        (
            None,
            None,
            EventKind::RunStarted,
            json!({"workflow": workflow_json, "input": {}}),
        ),
        (Some("/do/0/a"), Some(1), EventKind::StepStarted, json!({})),
        (
            Some("/do/0/a"),
            Some(1),
            EventKind::StepCompleted,
            json!({"output": "out:a"}),
        ),
        (Some("/do/1/b"), Some(1), EventKind::StepStarted, json!({})),
    ];
    for (path, attempt, kind, payload) in events {
        log.append(&workcell_engine::NewEvent {
            run_id: run_id.to_owned(),
            step_path: path.map(str::to_owned),
            attempt,
            kind,
            payload,
        })
        .unwrap();
    }
    let registry = registry_on(&log, &Gated::blocking(&[]));
    (log, registry)
}
