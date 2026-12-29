//! What a rerun of a failed run sends and runs: the table in section 4 of
//! docs/adr/0042-rerun-a-failed-run-through-the-rest-api.md. Every run here is started and rerun
//! through `RunRegistry`. The stub server counts every connection.

mod common;

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use serde_json::{Value, json};
use workcell_engine::config::{EndpointTrust, HttpRoutes};
use workcell_engine::{
    Engine, EventKind, EventLog, FailedOutcome, LocalEngine, RunPhase, RunRegistry, RunStatus,
    StepStatus, Workflow,
};

use common::fake::{AGENT, Rig, text, workflow_yaml};
use common::flow::{count, step_at, task_at};
use common::http_stub::{Reply, Stub, api, engine, response};
use common::{FakeExecutor, TempDb, agent, workflow};

const A: &str = "/do/0/a";
/// A timeout that cannot fire.
const NEVER: Duration = Duration::from_hours(24);

fn registry<E: Engine + 'static>(engine: E, log: &EventLog) -> RunRegistry<E> {
    RunRegistry::new(Arc::new(engine), log.clone())
}

/// Wait for a run to end and return its status.
async fn ended<E: Engine + 'static>(registry: &RunRegistry<E>, run_id: &str) -> RunStatus {
    registry.wait(run_id).await;
    registry.status(run_id).await.unwrap().unwrap()
}

async fn start<E: Engine + 'static>(registry: &RunRegistry<E>, w: &Workflow) -> RunStatus {
    registry
        .start("r".to_owned(), w.clone(), json!({}))
        .await
        .unwrap();
    ended(registry, "r").await
}

async fn rerun<E: Engine + 'static>(registry: &RunRegistry<E>, w: &Workflow) -> RunStatus {
    registry.rerun("r", |_| Some(w.clone())).await.unwrap();
    ended(registry, "r").await
}

/// The task `a`: a call of `method` on `target`, with `extra` task-level lines.
fn call(method: &str, target: &str, extra: &str) -> String {
    let body = format!("call: http\nwith: {{ method: {method}, endpoint: '{target}' }}\n{extra}");
    task_at(2, "a", &body)
}

fn ok() -> Reply {
    Reply::Close(response(200, "", b"done"))
}

fn step<'a>(status: &'a RunStatus, path: &str) -> &'a StepStatus {
    status.steps.iter().find(|s| s.step_path == path).unwrap()
}

/// Start a run of the one write `w` and rerun it, against a stub with `replies`. Returns both
/// statuses and the number of requests.
async fn twice(w: &Workflow, replies: Vec<Reply>) -> (RunStatus, RunStatus, usize) {
    let stub = Stub::start(replies);
    let log = EventLog::open_in_memory().unwrap();
    let registry = registry(engine(&log, &FakeExecutor::new(), stub.port()), &log);
    let first = start(&registry, w).await;
    assert_eq!(first.state, RunPhase::Failed);
    let second = rerun(&registry, w).await;
    assert_eq!(second.reruns, 1);
    (first, second, stub.finish().len())
}

#[tokio::test]
async fn a_completed_write_is_not_sent_again_when_a_later_step_failed() {
    let w = workflow(&[call("post", "forge:/pulls", ""), agent("b")]);
    let stub = Stub::start(vec![ok()]);
    let log = EventLog::open_in_memory().unwrap();
    let exec = FakeExecutor::new();
    exec.fail_first("b", 1, "broke");
    let registry = registry(engine(&log, &exec, stub.port()), &log);

    assert_eq!(start(&registry, &w).await.state, RunPhase::Failed);
    assert_eq!(rerun(&registry, &w).await.state, RunPhase::Completed);

    assert_eq!(stub.finish().len(), 1);
    assert_eq!(count(&log, EventKind::StepStarted, A), 1);
    assert_eq!(exec.call_names(), ["b", "b"]);
}

#[tokio::test]
async fn a_write_with_an_unknown_outcome_is_not_sent_again() {
    let w = workflow(&[call("post", "forge:/pulls", "")]);
    let cut = Reply::Close(Vec::new());
    let (first, second, sent) = twice(&w, vec![cut]).await;

    assert_eq!(sent, 1);
    assert_eq!(second.state, RunPhase::Failed);
    assert!(first.error.is_some());
    assert_eq!(second.error, first.error);
    assert_eq!(step(&first, A).outcome, Some(FailedOutcome::Unknown));
    assert_eq!(step(&second, A).outcome, Some(FailedOutcome::Unknown));
    assert_eq!(step(&second, A).error, step(&first, A).error);
}

/// The log stops taking appends while the server has the request, so the end of the step is lost
/// and the failure of the run stays in memory.
#[tokio::test]
async fn a_write_that_was_in_flight_is_not_sent_again_by_a_rerun() {
    let w = workflow(&[call("post", "forge:/pulls", "")]);
    let (answer, held) = channel();
    let mut stub = Stub::start(vec![Reply::After(held, response(200, "", b"done"))]);
    let db = TempDb::new("rerun-in-flight");
    let log = EventLog::open(&db.0).unwrap();
    let registry = registry(engine(&log, &FakeExecutor::new(), stub.port()), &log);
    let sql = |sql| {
        let connection = rusqlite::Connection::open(&db.0).unwrap();
        connection.execute_batch(sql).unwrap();
    };

    let started = registry.start("r".to_owned(), w.clone(), json!({}));
    started.await.unwrap();
    tokio::select! {
        () = registry.wait("r") => panic!("the run ended without a request"),
        _ = stub.received() => {}
    }
    sql("CREATE TRIGGER refuse BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT, 'refused'); END");
    answer.send(()).unwrap();
    assert_eq!(ended(&registry, "r").await.state, RunPhase::Failed);
    assert_eq!(count(&log, EventKind::StepStarted, A), 1);
    let events = log.events("r").unwrap();
    assert!(events.iter().all(|e| e.kind != EventKind::RunFailed));
    sql("DROP TRIGGER refuse");

    let second = rerun(&registry, &w).await;
    assert_eq!((second.state, second.reruns), (RunPhase::Failed, 1));
    assert_eq!(step(&second, A).outcome, Some(FailedOutcome::Unknown));
    assert_eq!(stub.finish().len(), 1);
}

#[tokio::test]
async fn a_write_answered_with_an_error_status_is_sent_again() {
    let w = workflow(&[call("post", "forge:/pulls", "")]);
    let refused = Reply::Close(response(500, "", b"no"));
    let (first, second, sent) = twice(&w, vec![refused, ok()]).await;

    assert_eq!(sent, 2);
    assert_eq!(step(&first, A).outcome, None);
    assert_eq!(second.state, RunPhase::Completed);
    assert_eq!(second.output, Some(json!("done")));
}

#[tokio::test]
async fn an_unknown_write_marked_on_resume_rerun_is_sent_again() {
    let w = workflow(&[call(
        "post",
        "forge:/pulls",
        "metadata: { onResume: rerun }",
    )]);
    let cut = Reply::Close(Vec::new());
    let (first, second, sent) = twice(&w, vec![cut, ok()]).await;

    assert_eq!(sent, 2);
    assert_eq!(step(&first, A).outcome, Some(FailedOutcome::Unknown));
    assert_eq!(second.state, RunPhase::Completed);
    assert_eq!(step(&second, A).outcome, None);
}

/// The endpoint `build` with this trust class, on `port`.
fn build(port: u16, trust: EndpointTrust) -> HttpRoutes {
    let endpoint = serde_json::from_value(json!({
        "port": port,
        "base_path": "/ci",
        "operations": [{"method": "get", "path": "/pulls"}],
        "trust": trust
    }))
    .unwrap();
    HttpRoutes {
        forge: Some(api(port)),
        endpoints: [("build".to_owned(), endpoint)].into(),
    }
}

#[tokio::test]
async fn a_rerun_records_the_present_trust_class_also_for_a_step_it_only_replays() {
    let w = workflow(&[call("get", "build:/pulls", ""), agent("b")]);
    let stub = Stub::start(vec![ok()]);
    let log = EventLog::open_in_memory().unwrap();
    let exec = FakeExecutor::new();
    exec.fail_first("b", 1, "broke");
    let under = |trust| {
        let engine =
            LocalEngine::new(log.clone(), exec.clone()).with_http(build(stub.port(), trust), NEVER);
        registry(engine, &log)
    };

    let first = start(&under(EndpointTrust::Dedicated), &w).await;
    assert_eq!(first.state, RunPhase::Failed);
    assert_eq!(first.endpoints[0].trust, [EndpointTrust::Dedicated]);

    let second = rerun(&under(EndpointTrust::Disposable), &w).await;
    assert_eq!(second.state, RunPhase::Completed);
    assert_eq!(second.endpoints.len(), 1);
    assert_eq!(second.endpoints[0].name, "build");
    assert_eq!(
        second.endpoints[0].trust,
        [EndpointTrust::Dedicated, EndpointTrust::Disposable]
    );
    let recorded: Vec<Value> = log
        .events("r")
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EventKind::RunRerun)
        .map(|e| e.payload["endpoints"].clone())
        .collect();
    assert_eq!(recorded, [json!({"build": "disposable"})]);
    assert_eq!(stub.finish().len(), 1);
}

#[tokio::test]
async fn a_finished_agent_turn_that_failed_the_step_is_judged_again_without_a_prompt() {
    let rig = Rig::new("rerun-judged", json!({"turn": [text("no JSON here")]}));
    let w = workflow_yaml(AGENT, "", "        result: json\n");
    let registry = registry(rig.engine(&[]), &rig.log);
    let prompts = || rig.of_kind("r", EventKind::PromptSent).len();

    let first = start(&registry, &w).await;
    assert_eq!(first.state, RunPhase::Failed);
    let turns = rig.of_kind("r", EventKind::TurnEnded);
    assert_eq!(turns[0].payload["stop_reason"], "end_turn");
    assert_eq!((prompts(), rig.launches()), (1, 1));

    let second = rerun(&registry, &w).await;
    assert_eq!(second.state, RunPhase::Failed);
    assert_eq!(second.error, first.error);
    assert_eq!(second.steps[0].attempts, 2);
    assert_eq!((prompts(), rig.launches()), (1, 1));
    rig.assert_all_exited(1).await;
}

/// A `try` around the agent step `a`, with two retries and no `catch.do`.
fn retried() -> Workflow {
    let body = format!(
        "try:\n{}catch:\n  retry:\n    limit:\n      attempt:\n        count: 2\n",
        step_at(4, "a", "p", "")
    );
    workflow(&[task_at(2, "guard", &body)])
}

#[tokio::test]
async fn used_up_retries_get_no_new_budget() {
    let w = retried();
    let log = EventLog::open_in_memory().unwrap();
    let exec = FakeExecutor::new();
    exec.fail_always("a", "broke");
    let registry = registry(LocalEngine::new(log.clone(), exec.clone()), &log);
    let paths = [0, 1, 2].map(|k| format!("/do/0/guard/try/{k}/do/0/a"));
    let caught = || {
        let events = log.events("r").unwrap();
        events
            .iter()
            .filter(|e| e.kind == EventKind::ErrorCaught)
            .count()
    };

    assert_eq!(start(&registry, &w).await.state, RunPhase::Failed);
    assert_eq!(exec.call_paths(), paths);
    let retries = caught();
    exec.clear_calls();

    let second = rerun(&registry, &w).await;
    assert_eq!(second.state, RunPhase::Failed);
    assert_eq!(exec.call_paths(), paths[2..]);
    assert_eq!(caught(), retries);
    assert_eq!(step(&second, &paths[2]).attempts, 2);
    assert_eq!(step(&second, &paths[0]).attempts, 1);
    assert_eq!(step(&second, &paths[1]).attempts, 1);
}
