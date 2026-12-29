//! Integration tests for `RunRegistry::rerun` and the status of a held run id. See
//! docs/adr/0042-rerun-a-failed-run-through-the-rest-api.md, sections 1 to 3 and 6.

mod common;

use std::collections::BTreeMap;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::task::Poll;

use common::{FakeExecutor, steps};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use workcell_engine::{
    EndpointTrust, Engine, EngineError, Event, EventKind, EventLog, LocalEngine, NewEvent,
    NotFailedReason, RerunError, RunOutcome, RunPhase, RunRegistry, RunStatus, StartError,
    StepError, StepExecutor, StepOutput, StepPhase, StepRequest, Workflow,
};
use workcell_testkit::TempDir;

/// The fake executor, with one step that can be made to wait.
#[derive(Clone)]
struct Gated {
    fake: FakeExecutor,
    held: Arc<Mutex<Option<String>>>,
    /// One permit per execution that has reached its gate.
    entered: Arc<Semaphore>,
    open: Arc<Semaphore>,
}

impl Gated {
    fn new() -> Self {
        Self {
            fake: FakeExecutor::new(),
            held: Arc::default(),
            entered: Arc::new(Semaphore::new(0)),
            open: Arc::new(Semaphore::new(0)),
        }
    }

    fn hold(&self, name: &str) {
        *self.held.lock().unwrap() = Some(name.to_owned());
    }

    async fn entered(&self) {
        self.entered.acquire().await.unwrap().forget();
    }

    fn release(&self) {
        self.open.add_permits(1_000);
    }

    fn count(&self, name: &str) -> usize {
        let names = self.fake.call_names();
        names.iter().filter(|call| *call == name).count()
    }
}

impl StepExecutor for Gated {
    fn validate(&self, workflow: &Workflow) -> Result<(), StepError> {
        self.fake.validate(workflow)
    }

    async fn execute(&self, request: StepRequest) -> Result<StepOutput, StepError> {
        if self.held.lock().unwrap().as_deref() == Some(request.name.as_str()) {
            self.entered.add_permits(1);
            self.open.acquire().await.unwrap().forget();
        }
        self.fake.execute(request).await
    }
}

/// An engine that writes only the run events, or nothing, and can be held at two points.
struct Stub {
    log: EventLog,
    /// The last event of a run, or `None` for a run that writes nothing and returns an error.
    ends_with: Option<EventKind>,
    /// One permit once the last event is written.
    ended: Semaphore,
    /// One permit lets one run return.
    leave: Semaphore,
    /// When set, the next preflight signals, waits for the release and then refuses.
    check: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}

impl Stub {
    fn registry(log: &EventLog, ends_with: Option<EventKind>) -> (Arc<Self>, RunRegistry<Self>) {
        let stub = Arc::new(Self {
            log: log.clone(),
            ends_with,
            ended: Semaphore::new(0),
            leave: Semaphore::new(0),
            check: Mutex::default(),
        });
        (Arc::clone(&stub), RunRegistry::new(stub, log.clone()))
    }
}

impl Engine for Stub {
    fn preflight(&self, _workflow: &Workflow) -> Result<(), EngineError> {
        let armed = self.check.lock().unwrap().take();
        let Some((entered, release)) = armed else {
            return Ok(());
        };
        entered.send(()).unwrap();
        // A dropped sender also ends the wait, so a failing assertion cannot hang the test.
        let _ = release.recv();
        Err(EngineError::ExecutorRejected(StepError::failed(
            "refused after the wait".to_owned(),
        )))
    }

    fn endpoint_trust(
        &self,
        _workflow: &Workflow,
    ) -> Result<BTreeMap<String, EndpointTrust>, EngineError> {
        Ok(BTreeMap::new())
    }

    async fn run(
        &self,
        run_id: &str,
        workflow: &Workflow,
        input: Value,
    ) -> Result<RunOutcome, EngineError> {
        let Some(last) = self.ends_with else {
            return Err(EngineError::InputChanged {
                run_id: run_id.to_owned(),
            });
        };
        if !self.log.run_exists(run_id)? {
            let started = json!({"workflow": serde_json::to_value(workflow)?, "input": input});
            append(&self.log, run_id, None, EventKind::RunStarted, started);
        }
        let payload = json!({"message": "stub failed", "output": "stub done"});
        append(&self.log, run_id, None, last, payload);
        self.ended.add_permits(1);
        self.leave.acquire().await.unwrap().forget();
        Ok(RunOutcome::Completed {
            output: Value::Null,
        })
    }
}

fn append(log: &EventLog, run_id: &str, step: Option<&str>, kind: EventKind, payload: Value) {
    log.append(&NewEvent {
        run_id: run_id.to_owned(),
        step_path: step.map(str::to_owned),
        attempt: step.map(|_| 1),
        kind,
        payload,
    })
    .unwrap();
}

/// A log on a database file, whose appends can be refused while reads go on.
struct Db(TempDir);

impl Db {
    fn open(&self) -> EventLog {
        EventLog::open(self.0.join("log.sqlite3")).unwrap()
    }

    fn sql(&self, sql: &str) {
        let connection = rusqlite::Connection::open(self.0.join("log.sqlite3")).unwrap();
        connection.execute_batch(sql).unwrap();
    }

    fn refuse_appends(&self) {
        self.sql(
            "CREATE TRIGGER refuse BEFORE INSERT ON events \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        );
    }

    fn accept_appends(&self) {
        self.sql("DROP TRIGGER refuse");
    }
}

type Registry = RunRegistry<LocalEngine<Gated>>;

fn registry_on(log: &EventLog, exec: &Gated) -> Registry {
    let engine = LocalEngine::new(log.clone(), exec.clone());
    RunRegistry::new(Arc::new(engine), log.clone())
}

fn current_thread() -> tokio::runtime::Runtime {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    builder
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
}

fn workflow() -> Workflow {
    steps(&["a", "b"])
}

fn same(name: &str) -> Option<Workflow> {
    (name == "t").then(workflow)
}

async fn start<E: Engine + 'static>(registry: &RunRegistry<E>, run_id: &str) {
    let started = registry.start(run_id.to_owned(), workflow(), json!({}));
    started.await.unwrap();
}

async fn status<E: Engine + 'static>(registry: &RunRegistry<E>, run_id: &str) -> RunStatus {
    registry.status(run_id).await.unwrap().unwrap()
}

async fn finish<E: Engine + 'static>(registry: &RunRegistry<E>, run_id: &str) -> RunStatus {
    registry.wait(run_id).await;
    status(registry, run_id).await
}

/// Start run `r`, in which step `b` fails.
async fn failed_run(registry: &Registry, exec: &Gated) -> RunStatus {
    exec.fake.fail_first("b", 1, "step broke");
    start(registry, "r").await;
    let failed = finish(registry, "r").await;
    assert_eq!(failed.state, RunPhase::Failed);
    failed
}

fn reruns_in(events: &[Event]) -> Vec<usize> {
    let kinds = events.iter().map(|event| event.kind).enumerate();
    kinds
        .filter_map(|(index, kind)| (kind == EventKind::RunRerun).then_some(index))
        .collect()
}

/// Try a rerun that must be refused. It writes nothing and leaves the status as it was. A second
/// try gets the same answer, so the first left no hold behind.
async fn refused<E: Engine + 'static>(
    registry: &RunRegistry<E>,
    log: &EventLog,
    run_id: &str,
    lookup: impl Fn(&str) -> Option<Workflow>,
) -> RerunError {
    let events = log.events(run_id).unwrap();
    let before = registry.status(run_id).await.unwrap();
    let first = registry.rerun(run_id, &lookup).await.unwrap_err();
    assert_eq!(log.events(run_id).unwrap(), events);
    assert_eq!(registry.status(run_id).await.unwrap(), before);
    let second = registry.rerun(run_id, &lookup).await.unwrap_err();
    assert_eq!(second.to_string(), first.to_string());
    first
}

fn not_failed(error: &RerunError) -> NotFailedReason {
    match error {
        RerunError::NotFailed { reason, .. } => *reason,
        other => panic!("expected NotFailed, got {other:?}"),
    }
}

#[tokio::test]
async fn a_rerun_repeats_only_the_failed_step_and_counts_up() {
    let exec = Gated::new();
    let log = EventLog::open_in_memory().unwrap();
    let registry = registry_on(&log, &exec);
    exec.fake.fail_first("b", 2, "step broke");
    start(&registry, "r").await;
    let first = finish(&registry, "r").await;
    assert_eq!((first.state, first.reruns), (RunPhase::Failed, 0));

    registry.rerun("r", same).await.unwrap();
    let again = finish(&registry, "r").await;
    assert_eq!((again.state, again.reruns), (RunPhase::Failed, 1));

    registry.rerun("r", same).await.unwrap();
    let done = finish(&registry, "r").await;
    assert_eq!((done.state, done.reruns), (RunPhase::Completed, 2));
    assert_eq!(done.output, Some(json!("out:b")));
    assert_eq!(done.started_at, first.started_at);
    assert_eq!((exec.count("a"), exec.count("b")), (1, 3));

    let events = log.events("r").unwrap();
    let reruns = reruns_in(&events);
    assert_eq!(reruns.len(), 2);
    for (number, index) in (1..).zip(reruns) {
        assert_eq!(events[index - 1].kind, EventKind::RunFailed);
        assert_eq!(events[index].payload, json!({"number": number}));
    }
}

#[tokio::test]
async fn an_unknown_id_is_not_found_and_stays_free() {
    let exec = Gated::new();
    let log = EventLog::open_in_memory().unwrap();
    let registry = registry_on(&log, &exec);
    let error = refused(&registry, &log, "r", same).await;
    assert!(matches!(error, RerunError::NotFound { .. }), "{error:?}");
    assert!(registry.status("r").await.unwrap().is_none());
    assert_eq!(registry.list().await.unwrap(), []);
    start(&registry, "r").await;
    assert_eq!(finish(&registry, "r").await.state, RunPhase::Completed);
}

#[tokio::test]
async fn a_run_that_is_not_failed_is_refused() {
    let exec = Gated::new();
    exec.hold("a");
    let log = EventLog::open_in_memory().unwrap();
    let registry = registry_on(&log, &exec);

    start(&registry, "r").await;
    exec.entered().await;
    let error = refused(&registry, &log, "r", same).await;
    assert_eq!(not_failed(&error), NotFailedReason::Running);
    exec.release();
    assert_eq!(finish(&registry, "r").await.state, RunPhase::Completed);
    let error = refused(&registry, &log, "r", same).await;
    assert_eq!(not_failed(&error), NotFailedReason::Completed);

    let started = json!({"workflow": serde_json::to_value(workflow()).unwrap(), "input": {}});
    append(&log, "cut", None, EventKind::RunStarted, started);
    append(
        &log,
        "cut",
        Some("/do/0/a"),
        EventKind::StepStarted,
        json!({}),
    );
    let error = refused(&registry, &log, "cut", same).await;
    assert_eq!(not_failed(&error), NotFailedReason::Interrupted);
    assert_eq!(status(&registry, "cut").await.state, RunPhase::Interrupted);
}

#[tokio::test]
async fn a_failed_run_is_refused_for_its_workflow_or_the_preflight() {
    let exec = Gated::new();
    let log = EventLog::open_in_memory().unwrap();
    let registry = registry_on(&log, &exec);
    failed_run(&registry, &exec).await;

    let missing = refused(&registry, &log, "r", |_| None).await;
    let changed = refused(&registry, &log, "r", |_| Some(steps(&["a", "other"]))).await;
    for error in [missing, changed] {
        assert!(
            matches!(error, RerunError::WorkflowChanged { .. }),
            "{error:?}"
        );
    }
    let rejecting = Gated::new();
    rejecting.fake.reject_workflows("no such agent");
    let rejecting = registry_on(&log, &rejecting);
    let error = refused(&rejecting, &log, "r", same).await;
    assert!(matches!(error, RerunError::NotRunnable { .. }), "{error:?}");

    registry.rerun("r", same).await.unwrap();
    assert_eq!(finish(&registry, "r").await.state, RunPhase::Completed);
}

#[tokio::test]
async fn a_failed_run_without_a_stored_workflow_is_not_rerunnable() {
    let db = Db(TempDir::new("rerun"));
    let log = db.open();
    db.refuse_appends();
    let (_stub, registry) = Stub::registry(&log, None);
    start(&registry, "r").await;
    assert_eq!(finish(&registry, "r").await.state, RunPhase::Failed);
    db.accept_appends();

    let error = refused(&registry, &log, "r", same).await;
    assert!(
        matches!(error, RerunError::NotRerunnable { .. }),
        "{error:?}"
    );
    assert_eq!(log.events("r").unwrap(), []);
    assert_eq!(status(&registry, "r").await.state, RunPhase::Failed);
}

#[tokio::test]
async fn a_refused_append_leaves_the_run_failed_and_a_later_rerun_works() {
    let db = Db(TempDir::new("rerun"));
    let log = db.open();
    let exec = Gated::new();
    let registry = registry_on(&log, &exec);
    failed_run(&registry, &exec).await;

    db.refuse_appends();
    let error = refused(&registry, &log, "r", same).await;
    assert!(matches!(error, RerunError::EventLog(_)), "{error:?}");
    assert_eq!(status(&registry, "r").await.state, RunPhase::Failed);
    assert_eq!(exec.count("b"), 1);

    db.accept_appends();
    registry.rerun("r", same).await.unwrap();
    let done = finish(&registry, "r").await;
    assert_eq!((done.state, done.reruns), (RunPhase::Completed, 1));
}

#[tokio::test]
async fn a_failure_kept_in_memory_survives_a_refused_start_and_can_be_rerun() {
    let db = Db(TempDir::new("rerun"));
    let log = db.open();
    let exec = Gated::new();
    let registry = registry_on(&log, &exec);
    failed_run(&registry, &exec).await;

    // The rerun is cut off from the log while step `b` runs, so its failure stays in memory.
    exec.hold("b");
    registry.rerun("r", same).await.unwrap();
    exec.entered().await;
    db.refuse_appends();
    exec.release();
    let failed = finish(&registry, "r").await;
    assert_eq!((failed.state, failed.reruns), (RunPhase::Failed, 1));
    let states: Vec<_> = failed.steps.iter().map(|step| step.state).collect();
    assert_eq!(states, [StepPhase::Completed, StepPhase::Running]);
    assert!(failed.error.is_some());
    let from_log = status(&registry_on(&log, &exec), "r").await;
    assert_eq!(from_log.state, RunPhase::Interrupted);

    let again = registry.start("r".to_owned(), workflow(), json!({})).await;
    assert!(matches!(again, Err(StartError::AlreadyExists { .. })));
    assert_eq!(status(&registry, "r").await, failed);

    db.accept_appends();
    registry.rerun("r", same).await.unwrap();
    let done = finish(&registry, "r").await;
    assert_eq!((done.state, done.reruns), (RunPhase::Completed, 2));
    assert_eq!((exec.count("a"), exec.count("b")), (1, 3));
}

/// A run whose last event is written, but whose task still holds the id, reads running.
#[tokio::test]
async fn a_held_id_reads_running_after_the_last_event() {
    for (last, phase) in [
        (EventKind::RunFailed, RunPhase::Failed),
        (EventKind::RunCompleted, RunPhase::Completed),
    ] {
        let log = EventLog::open_in_memory().unwrap();
        let (stub, registry) = Stub::registry(&log, Some(last));
        start(&registry, "r").await;
        stub.ended.acquire().await.unwrap().forget();

        let one = status(&registry, "r").await;
        let listed = registry.list().await.unwrap();
        for seen in [&one, &listed[0]] {
            assert_eq!(seen.state, RunPhase::Running);
            assert_eq!((&seen.output, &seen.error), (&None, &None));
            assert_eq!(seen.ended_at, None);
        }
        let error = refused(&registry, &log, "r", same).await;
        assert_eq!(not_failed(&error), NotFailedReason::Running);

        stub.leave.add_permits(1);
        let done = finish(&registry, "r").await;
        assert_eq!(done.state, phase);
        assert!(done.ended_at.is_some());
    }
}

#[test]
fn a_rerun_being_checked_keeps_the_status_and_refuses_others() {
    let runtime = current_thread();
    let log = EventLog::open_in_memory().unwrap();
    let (stub, registry) = Stub::registry(&log, Some(EventKind::RunFailed));
    stub.leave.add_permits(1);
    let failed = runtime.block_on(async {
        start(&registry, "r").await;
        finish(&registry, "r").await
    });
    assert_eq!(failed.state, RunPhase::Failed);
    let events = log.events("r").unwrap();

    std::thread::scope(|scope| {
        let (entered, has_entered) = channel();
        let (release, released) = channel();
        *stub.check.lock().unwrap() = Some((entered, released));
        // The preflight blocks its thread, so the first rerun has a thread and runtime of its own.
        let first = scope.spawn(|| current_thread().block_on(registry.rerun("r", same)));
        while has_entered.try_recv().is_err() {
            assert!(!first.is_finished(), "rerun ended without a preflight");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        runtime.block_on(async {
            assert_eq!(status(&registry, "r").await, failed);
            assert_eq!(
                registry.list().await.unwrap(),
                std::slice::from_ref(&failed)
            );
            let second = registry.rerun("r", same).await.unwrap_err();
            assert_eq!(not_failed(&second), NotFailedReason::BeingChecked);
            let started = registry.start("r".to_owned(), workflow(), json!({})).await;
            assert!(matches!(started, Err(StartError::AlreadyExists { .. })));
        });

        release.send(()).unwrap();
        let outcome = first.join().unwrap();
        assert!(matches!(outcome, Err(RerunError::NotRunnable { .. })));
    });
    assert_eq!(log.events("r").unwrap(), events);
    assert_eq!(runtime.block_on(status(&registry, "r")), failed);
}

#[test]
fn a_start_being_checked_does_not_show_in_status_or_list() {
    current_thread().block_on(async {
        let log = EventLog::open_in_memory().unwrap();
        let registry = registry_on(&log, &Gated::new());
        let (unblock, gate) = channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = gate.recv();
        });
        let mut starting = pin!(registry.start("r".to_owned(), workflow(), json!({})));
        let first = poll_fn(|cx| Poll::Ready(starting.as_mut().poll(cx))).await;
        assert!(first.is_pending(), "the log read must still be queued");
        unblock.send(()).unwrap();
        blocker.await.unwrap();

        // The start is not polled again yet, so it keeps its hold on the id.
        assert!(registry.status("r").await.unwrap().is_none());
        assert_eq!(registry.list().await.unwrap(), []);

        starting.await.unwrap();
        assert_eq!(finish(&registry, "r").await.state, RunPhase::Completed);
    });
}

/// The order is forced, not timed. `lookup` runs after the log was read and before the append, and
/// takes the one blocking thread there. So the poll that calls it returns with `run_rerun` not yet
/// written, and the future is dropped at that point.
#[test]
fn a_dropped_caller_does_not_stop_an_admitted_rerun() {
    current_thread().block_on(async {
        let exec = Gated::new();
        let log = EventLog::open_in_memory().unwrap();
        let registry = registry_on(&log, &exec);
        failed_run(&registry, &exec).await;

        let (unblock, gate) = channel::<()>();
        let gate = Mutex::new(Some(gate));
        let looked_up = AtomicBool::new(false);
        {
            let mut rerun = pin!(registry.rerun("r", |name| {
                if let Some(gate) = gate.lock().unwrap().take() {
                    tokio::task::spawn_blocking(move || {
                        let _ = gate.recv();
                    });
                }
                looked_up.store(true, Ordering::SeqCst);
                same(name)
            }));
            poll_fn(|cx| {
                let polled = rerun.as_mut().poll(cx);
                assert!(polled.is_pending(), "the append must still be queued");
                if looked_up.load(Ordering::SeqCst) {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
        }
        assert_eq!(reruns_in(&log.events("r").unwrap()), [] as [usize; 0]);

        unblock.send(()).unwrap();
        let done = finish(&registry, "r").await;
        assert_eq!((done.state, done.reruns), (RunPhase::Completed, 1));
    });
}

#[test]
fn a_rerun_cut_off_by_a_stop_is_resumed_as_the_same_rerun() {
    let db = Db(TempDir::new("rerun"));
    let exec = Gated::new();

    // First process: the run fails, is rerun, and the process stops while step `b` is held.
    let runtime = current_thread();
    runtime.block_on(async {
        let registry = registry_on(&db.open(), &exec);
        failed_run(&registry, &exec).await;
        exec.hold("b");
        registry.rerun("r", same).await.unwrap();
        exec.entered().await;
    });
    drop(runtime);

    current_thread().block_on(async {
        let log = db.open();
        let registry = registry_on(&log, &exec);
        let cut = status(&registry, "r").await;
        assert_eq!((cut.state, cut.reruns), (RunPhase::Interrupted, 1));

        let report = registry.resume_interrupted(same).await.unwrap();
        assert_eq!(report.resumed, ["r"]);
        exec.release();
        let done = finish(&registry, "r").await;
        assert_eq!((done.state, done.reruns), (RunPhase::Completed, 1));
        assert_eq!(reruns_in(&log.events("r").unwrap()).len(), 1);
    });
    assert_eq!(exec.count("a"), 1);
}
