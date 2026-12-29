//! Router tests of `POST /v1/runs/{run_id}/rerun`, driven as in `tests.rs`. See
//! docs/adr/0042-rerun-a-failed-run-through-the-rest-api.md, sections 1, 3 and 6.

use std::collections::BTreeMap;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;
use workcell_engine::{
    EndpointTrust, Engine, EngineError, EventKind, EventLog, LocalEngine, NewEvent, RunOutcome,
    RunRegistry, Workflow,
};
use workcell_testkit::TempDir;

use super::tests::{Rig, Stub, UNAUTHORIZED_BODY, bad_credentials, bearer, token, workflow};
use super::{WorkflowMap, router};

fn workflows() -> WorkflowMap {
    let unrunnable = workcell_engine::parse_workflow(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: unrunnable\n  version: 0.1.0\n\
         do:\n  - pause:\n      listen:\n        to:\n          one:\n            with:\n              \
         type: example.com.approval\n",
    )
    .unwrap();
    let steps: [(&str, &[&str]); 5] = [
        ("quick", &["a"]),
        ("slow", &["block"]),
        ("broken", &["fail"]),
        ("flaky", &["a", "flaky"]),
        ("held", &["flaky", "block"]),
    ];
    let mut map: WorkflowMap = steps
        .iter()
        .map(|(name, steps)| ((*name).to_owned(), workflow(name, steps)))
        .collect();
    map.insert("unrunnable".to_owned(), unrunnable);
    map
}

/// The rig of `tests.rs`, routed over the workflows above.
fn rig() -> Rig {
    let mut rig = Rig::new();
    rig.router = router(rig.registry.clone(), Arc::new(workflows()), token());
    rig
}

fn uri(run_id: &str) -> String {
    format!("/v1/runs/{run_id}/rerun")
}

/// Start a run of `workflow` and wait until it has failed.
async fn failed(rig: &Rig, workflow: &str, run_id: &str) {
    rig.start(workflow, run_id).await;
    assert_eq!(rig.finished(run_id).await["state"], "failed");
}

/// Ask for a rerun that must be refused with nothing written or run. Returns the message.
async fn refused(rig: &Rig, run_id: &str, status: StatusCode, code: &str) -> String {
    let events = rig.log.events(run_id).unwrap();
    let executed = rig.stub.inputs().len();
    let reply = rig.call("POST", &uri(run_id), None).await;
    reply.assert_error(status, code);
    assert_eq!(rig.log.events(run_id).unwrap(), events);
    assert_eq!(rig.stub.inputs().len(), executed);
    reply.json()["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned()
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

/// Seed the `run_started` of a run of `workflow`.
fn started(log: &EventLog, run_id: &str, workflow: &Workflow) {
    let payload = json!({"workflow": serde_json::to_value(workflow).unwrap(), "input": {}});
    append(log, run_id, None, EventKind::RunStarted, payload);
}

// Accepted --------------------------------------------------------------------------------------

#[tokio::test]
async fn a_rerun_is_202_and_runs_only_what_did_not_complete() {
    let rig = rig();
    failed(&rig, "flaky", "r").await;
    assert_eq!(rig.stub.inputs().len(), 2);

    let reply = rig.call("POST", &uri("r"), None).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text);
    assert_eq!(reply.location.as_deref(), Some("/v1/runs/r"));
    let body = reply.json();
    assert_eq!((&body["run_id"], &body["reruns"]), (&json!("r"), &json!(1)));

    let done = rig.finished("r").await;
    assert_eq!(
        (&done["state"], &done["reruns"]),
        (&json!("completed"), &json!(1))
    );
    assert_eq!(rig.stub.inputs().len(), 3, "step `a` ran again");
    assert_eq!(done["steps"][0]["attempts"], 1);
    assert_eq!(done["steps"][1]["attempts"], 2);
}

#[tokio::test]
async fn reruns_counts_every_rerun() {
    let rig = rig();
    failed(&rig, "broken", "r").await;
    assert_eq!(rig.get("/v1/runs/r").await.json()["reruns"], 0);
    for number in 1..=2 {
        let reply = rig.call("POST", &uri("r"), None).await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text);
        assert_eq!(reply.json()["reruns"], number);
        let ended = rig.finished("r").await;
        assert_eq!(
            (&ended["state"], &ended["reruns"]),
            (&json!("failed"), &json!(number))
        );
    }
}

#[tokio::test]
async fn a_rerun_still_going_reads_running_without_an_end() {
    let rig = rig();
    failed(&rig, "held", "r").await;
    let reply = rig.call("POST", &uri("r"), None).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text);
    rig.entered("r").await;
    for body in [reply.json(), rig.get("/v1/runs/r").await.json()] {
        assert_eq!(body["state"], "running", "{body}");
        assert!(
            body["error"].is_null() && body["ended_at"].is_null(),
            "{body}"
        );
    }
    rig.stub.release();
    assert_eq!(rig.finished("r").await["state"], "completed");
}

// Refused ---------------------------------------------------------------------------------------

#[tokio::test]
async fn any_body_is_400_invalid_request() {
    let rig = rig();
    failed(&rig, "flaky", "r").await;
    let events = rig.log.events("r").unwrap();
    // Over axum's default limit of 2 MiB.
    let large = "x".repeat(2 * 1024 * 1024 + 1);
    for body in ["{}", " ", "null", "not json", &large] {
        for run_id in ["r", "nope"] {
            let reply = rig.call("POST", &uri(run_id), Some(body)).await;
            reply.assert_error(StatusCode::BAD_REQUEST, "invalid_request");
        }
    }
    assert_eq!(rig.log.events("r").unwrap(), events);
    assert_eq!(rig.log.events("nope").unwrap(), []);
    assert_eq!(rig.stub.inputs().len(), 2);
}

#[tokio::test]
async fn an_unknown_id_is_404_and_stays_free() {
    let rig = rig();
    refused(&rig, "r", StatusCode::NOT_FOUND, "run_not_found").await;
    let status = rig.get("/v1/runs/r").await;
    status.assert_error(StatusCode::NOT_FOUND, "run_not_found");
    rig.start("quick", "r").await;
    assert_eq!(rig.finished("r").await["state"], "completed");
}

#[tokio::test]
async fn a_run_that_is_not_failed_is_409_and_the_message_says_what_it_is() {
    let rig = rig();
    let conflict = StatusCode::CONFLICT;
    rig.start("slow", "running").await;
    rig.entered("running").await;
    let message = refused(&rig, "running", conflict, "run_not_failed").await;
    assert!(message.ends_with("it is running"), "{message}");
    rig.stub.release();
    rig.finished("running").await;

    rig.start("quick", "done").await;
    rig.finished("done").await;
    let message = refused(&rig, "done", conflict, "run_not_failed").await;
    assert!(message.ends_with("it is completed"), "{message}");

    started(&rig.log, "cut", &workflows()["quick"]);
    append(
        &rig.log,
        "cut",
        Some("/do/0/a"),
        EventKind::StepStarted,
        json!({}),
    );
    let message = refused(&rig, "cut", conflict, "run_not_failed").await;
    assert!(message.ends_with("it is interrupted"), "{message}");
}

#[tokio::test]
async fn a_missing_or_changed_workflow_is_409_workflow_changed() {
    let mut rig = rig();
    failed(&rig, "broken", "r").await;
    let mut changed = workflows();
    changed.insert("broken".to_owned(), workflow("broken", &["other"]));
    for loaded in [WorkflowMap::new(), changed] {
        rig.router = router(rig.registry.clone(), Arc::new(loaded), token());
        refused(&rig, "r", StatusCode::CONFLICT, "workflow_changed").await;
    }
}

#[tokio::test]
async fn a_failed_run_that_stores_no_workflow_is_409_run_not_rerunnable() {
    let rig = rig();
    let payload = json!({"message": "refused"});
    append(&rig.log, "r", None, EventKind::RunFailed, payload);
    refused(&rig, "r", StatusCode::CONFLICT, "run_not_rerunnable").await;
}

#[tokio::test]
async fn a_refused_preflight_is_422_workflow_not_runnable() {
    let rig = rig();
    started(&rig.log, "r", &workflows()["unrunnable"]);
    let payload = json!({"message": "failed earlier"});
    append(&rig.log, "r", None, EventKind::RunFailed, payload);
    let status = StatusCode::UNPROCESSABLE_ENTITY;
    refused(&rig, "r", status, "workflow_not_runnable").await;
}

#[tokio::test]
async fn a_history_that_does_not_fold_is_a_500_that_leaks_nothing() {
    let rig = rig();
    // A run_started event without its workflow.
    append(&rig.log, "r", None, EventKind::RunStarted, json!({}));
    let status = StatusCode::INTERNAL_SERVER_ERROR;
    let message = refused(&rig, "r", status, "internal_error").await;
    assert_eq!(message, "internal error");
}

#[tokio::test]
async fn an_unreadable_event_is_a_500_that_leaks_nothing() {
    let dir = TempDir::new("rerun-unreadable");
    let path = dir.join("log.sqlite3");
    let log = EventLog::open(&path).unwrap();
    let engine = LocalEngine::new(log.clone(), Stub::default());
    let registry = RunRegistry::new(Arc::new(engine), log.clone());
    let start = registry.start("r".to_owned(), workflows()["broken"].clone(), json!({}));
    start.await.unwrap();
    registry.wait("r").await;
    // An event of a kind that this build does not know.
    let raw = rusqlite::Connection::open(&path).unwrap();
    let kind = "UPDATE events SET kind = 'kind-from-another-build' WHERE kind = 'run_failed'";
    assert_eq!(raw.execute(kind, []).unwrap(), 1);
    let rows = || -> i64 {
        let count = "SELECT count(*) FROM events";
        raw.query_row(count, [], |row| row.get(0)).unwrap()
    };
    let before = rows();

    let router = router(registry, Arc::new(workflows()), token());
    let (status, body) = send(router, "POST", &uri("r")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    let error = json!({"code": "internal_error", "message": "internal error"});
    assert_eq!(body, json!({"error": error}));
    assert_eq!(rows(), before);
}

// Two requests at once --------------------------------------------------------------------------

/// What an armed preflight does: it says that it was entered and waits for the release.
type Check = (oneshot::Sender<()>, mpsc::Receiver<()>);

/// The real engine over the stub executor, whose next preflight can be held.
struct Held {
    engine: LocalEngine<Stub>,
    check: Mutex<Option<Check>>,
}

impl Engine for Held {
    fn preflight(&self, workflow: &Workflow) -> Result<(), EngineError> {
        let armed = self.check.lock().unwrap().take();
        if let Some((entered, release)) = armed {
            entered.send(()).unwrap();
            // A dropped sender also ends the wait, so a failing assertion cannot hang the test.
            let _ = release.recv();
        }
        self.engine.preflight(workflow)
    }

    fn endpoint_trust(
        &self,
        workflow: &Workflow,
    ) -> Result<BTreeMap<String, EndpointTrust>, EngineError> {
        self.engine.endpoint_trust(workflow)
    }

    async fn run(
        &self,
        run_id: &str,
        workflow: &Workflow,
        input: Value,
    ) -> Result<RunOutcome, EngineError> {
        self.engine.run(run_id, workflow, input).await
    }
}

async fn send(router: Router, method: &str, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, bearer())
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX);
    (
        status,
        serde_json::from_slice(&bytes.await.unwrap()).unwrap(),
    )
}

/// The held preflight blocks a worker thread, so there is a second one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn of_two_reruns_at_once_only_the_first_is_checked() {
    let log = EventLog::open_in_memory().unwrap();
    let engine = Arc::new(Held {
        engine: LocalEngine::new(log.clone(), Stub::default()),
        check: Mutex::default(),
    });
    let registry = RunRegistry::new(Arc::clone(&engine), log.clone());
    let start = registry.start("r".to_owned(), workflows()["flaky"].clone(), json!({}));
    start.await.unwrap();
    registry.wait("r").await;
    let router = router(registry.clone(), Arc::new(workflows()), token());

    let (entered, has_entered) = oneshot::channel();
    let (release, released) = mpsc::channel();
    *engine.check.lock().unwrap() = Some((entered, released));
    let held = router.clone();
    let mut first = tokio::spawn(async move { send(held, "POST", &uri("r")).await });
    tokio::select! {
        signal = has_entered => signal.unwrap(),
        reply = &mut first => panic!("rerun ended without a preflight: {reply:?}"),
    }

    let (status, body) = send(router.clone(), "POST", &uri("r")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "run_not_failed");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.ends_with("another request for it is being checked"),
        "{message}"
    );
    let (_, body) = send(router.clone(), "GET", "/v1/runs/r").await;
    assert_eq!(body["state"], "failed", "{body}");

    release.send(()).unwrap();
    let (status, body) = first.await.unwrap();
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    registry.wait("r").await;
    let (_, body) = send(router, "GET", "/v1/runs/r").await;
    assert_eq!(
        (&body["state"], &body["reruns"]),
        (&json!("completed"), &json!(1))
    );
}

// Access ----------------------------------------------------------------------------------------

#[tokio::test]
async fn every_bad_credential_is_401_and_reruns_nothing() {
    let rig = rig();
    failed(&rig, "flaky", "r").await;
    let events = rig.log.events("r").unwrap();
    for (case, authorization) in bad_credentials() {
        let reply = rig.send("POST", &uri("r"), &authorization, None).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{case}");
        assert_eq!(reply.text, UNAUTHORIZED_BODY, "{case}");
        let challenge = HeaderValue::from_static("Bearer");
        assert_eq!(reply.headers[header::WWW_AUTHENTICATE], challenge, "{case}");
    }
    assert_eq!(rig.log.events("r").unwrap(), events);
    assert_eq!(rig.stub.inputs().len(), 2);
}

#[tokio::test]
async fn get_on_the_rerun_route_is_405() {
    let reply = rig().get(&uri("r")).await;
    reply.assert_error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
}

// The step outcome ------------------------------------------------------------------------------

#[tokio::test]
async fn a_failed_step_shows_an_unknown_outcome_and_otherwise_no_outcome_key() {
    let rig = rig();
    started(&rig.log, "lost", &workflows()["quick"]);
    let step = Some("/do/0/a");
    append(&rig.log, "lost", step, EventKind::StepStarted, json!({}));
    let payload = json!({"message": "no answer", "outcome": "unknown"});
    append(&rig.log, "lost", step, EventKind::StepFailed, payload);
    let payload = json!({"message": "no answer"});
    append(&rig.log, "lost", None, EventKind::RunFailed, payload);
    let body = rig.get("/v1/runs/lost").await.json();
    assert_eq!(body["steps"][0]["outcome"], "unknown", "{body}");
    assert_eq!(body["reruns"], 0);

    failed(&rig, "broken", "r").await;
    let body = rig.get("/v1/runs/r").await.json();
    let step = body["steps"][0].as_object().unwrap();
    assert_eq!(step["state"], "failed");
    assert!(!step.contains_key("outcome"), "{body}");
    assert_eq!(body["reruns"], 0);
}
