//! Tests of the REST API router, driven in process with `tower::ServiceExt::oneshot`, a stub step
//! executor and an in-memory event log. No socket is opened.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tower::ServiceExt;
use workcell_engine::{
    Event, EventKind, EventLog, LocalEngine, NewEvent, RunRegistry, RunStatus, StepError,
    StepExecutor, StepOutput, StepRequest, Workflow, parse_workflow,
};

use super::{WorkflowMap, is_valid_run_id, openapi, router};

/// A step executor the test controls. A step named `block` waits for the test to release it, a
/// step named `fail` fails, a step named `flaky` fails the first time it runs, any other step outputs `out:<name>`. Every run input is recorded.
#[derive(Clone, Default)]
struct Stub {
    inner: Arc<StubInner>,
}

struct StubInner {
    gate: Semaphore,
    entered: Semaphore,
    inputs: Mutex<Vec<Value>>,
    prompts: Mutex<Vec<String>>,
    flaked: AtomicBool,
}

impl Default for StubInner {
    fn default() -> Self {
        Self {
            gate: Semaphore::new(0),
            entered: Semaphore::new(0),
            inputs: Mutex::default(),
            prompts: Mutex::default(),
            flaked: AtomicBool::new(false),
        }
    }
}

impl Stub {
    /// Wait until one `block` step has started.
    async fn entered(&self) {
        within(self.inner.entered.acquire()).await.unwrap().forget();
    }

    /// Let every `block` step through, now and later.
    fn release(&self) {
        self.inner.gate.add_permits(1_000);
    }

    fn inputs(&self) -> Vec<Value> {
        self.inner.inputs.lock().unwrap().clone()
    }

    fn prompts(&self) -> Vec<String> {
        self.inner.prompts.lock().unwrap().clone()
    }
}

impl StepExecutor for Stub {
    async fn execute(&self, request: StepRequest) -> Result<StepOutput, StepError> {
        self.inner.inputs.lock().unwrap().push(request.run_input);
        self.inner
            .prompts
            .lock()
            .unwrap()
            .push(request.call.prompt.clone());
        match request.name.as_str() {
            "block" => {
                self.inner.entered.add_permits(1);
                self.inner.gate.acquire().await.unwrap().forget();
            }
            "fail" => return Err(StepError::failed("step broke".to_owned())),
            "flaky" if !self.inner.flaked.swap(true, Ordering::SeqCst) => {
                return Err(StepError::failed("flaked".to_owned()));
            }
            _ => {}
        }
        Ok(StepOutput {
            output: json!(format!("out:{}", request.name)),
        })
    }
}

/// Fail a test that would otherwise hang.
async fn within<F: std::future::Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .expect("timed out")
}

fn workflow(name: &str, steps: &[&str]) -> Workflow {
    use std::fmt::Write as _;
    let mut text = format!(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: {name}\n  version: 0.1.0\ndo:\n"
    );
    for step in steps {
        write!(
            text,
            "  - {step}:\n      call: agent-session:1.0.0@default\n      \
             with: {{ agent: a, prompt: p, cwd: /work }}\n"
        )
        .unwrap();
    }
    parse_workflow(&text).unwrap()
}

const HEAD: &str =
    "document:\n  dsl: 1.0.0\n  namespace: example\n  name: w\n  version: 0.1.0\ndo:\n";
const CALL: &str = "            call: agent-session:1.0.0@default\n            \
                    with: { agent: a, prompt: p, cwd: /work }\n";

/// A `for` loop over two items whose body is the step `a`; `extra` are task-level lines.
fn looped(extra: &str) -> Workflow {
    parse_workflow(&format!(
        "{HEAD}  - loop:\n      for: {{ each: round, in: '${{ [1, 2] }}' }}\n{extra}      do:\n        - a:\n\
         {CALL}"
    ))
    .unwrap()
}

type Registry = RunRegistry<LocalEngine<Stub>>;

/// A router over a stub executor with three workflows: `quick` (steps a, b), `slow` (one step that
/// blocks) and `broken` (one step that fails).
struct Rig {
    router: Router,
    registry: Registry,
    stub: Stub,
    log: EventLog,
}

impl Rig {
    fn new() -> Self {
        let log = EventLog::open_in_memory().unwrap();
        let stub = Stub::default();
        let engine = LocalEngine::new(log.clone(), stub.clone());
        let registry = RunRegistry::new(Arc::new(engine), log.clone());
        let mut workflows = WorkflowMap::new();
        workflows.insert("quick".to_owned(), workflow("quick", &["a", "b"]));
        workflows.insert("slow".to_owned(), workflow("slow", &["block"]));
        workflows.insert("broken".to_owned(), workflow("broken", &["fail"]));
        workflows.insert("loop".to_owned(), looped(""));
        workflows.insert("capped".to_owned(), looped("      while: '${ true }'\n"));
        workflows.insert(
            "guarded".to_owned(),
            parse_workflow(&format!(
                "{HEAD}  - guarded:\n      try:\n        - flaky:\n{CALL}      catch:\n        \
                 retry:\n          limit:\n            attempt:\n              count: 1\n"
            ))
            .unwrap(),
        );
        workflows.insert(
            "unrunnable".to_owned(),
            parse_workflow(
                "document:\n  dsl: 1.0.0\n  namespace: example\n  name: unrunnable\n  \
                 version: 0.1.0\ndo:\n  - pause:\n      listen:\n        to:\n          one:\n            \
                 with:\n              type: example.com.approval\n",
            )
            .unwrap(),
        );
        Self {
            router: router(registry.clone(), Arc::new(workflows)),
            registry,
            stub,
            log,
        }
    }

    async fn call(&self, method: &str, uri: &str, body: Option<&str>) -> Reply {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.unwrap_or_default().to_owned()))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_owned());
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        Reply {
            status,
            location,
            text: String::from_utf8(bytes.to_vec()).unwrap(),
        }
    }

    async fn post(&self, body: &str) -> Reply {
        self.call("POST", "/v1/runs", Some(body)).await
    }

    async fn get(&self, uri: &str) -> Reply {
        self.call("GET", uri, None).await
    }

    /// Start a run of `workflow` under `run_id` and expect 202.
    async fn start(&self, workflow: &str, run_id: &str) {
        let reply = self
            .post(&json!({"workflow": workflow, "run_id": run_id}).to_string())
            .await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text);
    }

    /// Wait until the run is no longer active, then read its status over the API.
    async fn finished(&self, run_id: &str) -> Value {
        within(self.registry.wait(run_id)).await;
        let reply = self.get(&format!("/v1/runs/{run_id}")).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
        reply.json()
    }
}

struct Reply {
    status: StatusCode,
    location: Option<String>,
    text: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {:?}", self.text))
    }

    /// Check the one error shape and return the code.
    fn assert_error(&self, status: StatusCode, code: &str) {
        assert_eq!(self.status, status, "{}", self.text);
        let body = self.json();
        let top = body.as_object().unwrap();
        assert_eq!(top.len(), 1, "{body}");
        let error = top["error"].as_object().unwrap();
        assert_eq!(error.len(), 2, "{body}");
        assert_eq!(error["code"], code, "{body}");
        assert!(error["message"].as_str().is_some_and(|m| !m.is_empty()));
    }
}

// POST /v1/runs ---------------------------------------------------------------------------------

#[tokio::test]
async fn start_answers_202_with_location_and_the_run() {
    let rig = Rig::new();
    let reply = rig
        .post(r#"{"workflow":"slow","run_id":"my-run","input":{"task":"demo"}}"#)
        .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    assert_eq!(reply.location.as_deref(), Some("/v1/runs/my-run"));
    let body = reply.json();
    assert_eq!(body["run_id"], "my-run");
    assert_eq!(body["state"], "running");
    assert!(body["output"].is_null() && body["error"].is_null());
    rig.stub.entered().await;
    rig.stub.release();
    assert_eq!(rig.finished("my-run").await["state"], "completed");
}

#[tokio::test]
async fn a_generated_run_id_is_a_uuid() {
    let rig = Rig::new();
    let reply = rig.post(r#"{"workflow":"quick"}"#).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let body = reply.json();
    let run_id = body["run_id"].as_str().unwrap();
    assert!(uuid::Uuid::parse_str(run_id).is_ok(), "{run_id}");
    assert_eq!(reply.location, Some(format!("/v1/runs/{run_id}")));
    assert_eq!(rig.finished(run_id).await["state"], "completed");

    let other = rig.post(r#"{"workflow":"quick"}"#).await.json();
    assert_ne!(other["run_id"], body["run_id"]);
}

#[tokio::test]
async fn a_supplied_run_id_is_used() {
    let rig = Rig::new();
    rig.start("quick", "Run_1.a-b").await;
    let status = rig.finished("Run_1.a-b").await;
    assert_eq!(status["run_id"], "Run_1.a-b");
    assert_eq!(status["workflow"], "quick");
}

#[tokio::test]
async fn input_defaults_to_null_and_is_passed_to_the_run() {
    let rig = Rig::new();
    rig.post(r#"{"workflow":"slow","run_id":"no-input"}"#).await;
    rig.stub.entered().await;
    rig.post(r#"{"workflow":"slow","run_id":"with-input","input":{"n":[1,2]}}"#)
        .await;
    rig.stub.entered().await;
    rig.stub.release();
    rig.finished("no-input").await;
    rig.finished("with-input").await;
    let mut inputs = rig.stub.inputs();
    inputs.sort_by_key(Value::to_string);
    assert_eq!(inputs, [json!(null), json!({"n": [1, 2]})]);
}

#[tokio::test]
async fn the_run_input_flows_through_prompts_export_and_output() {
    let rig = Rig::new();
    let flow = parse_workflow(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: flow\n  version: 0.1.0\n\
         do:\n  - first:\n      call: agent-session:1.0.0@default\n      with:\n        \
         agent: a\n        cwd: /work\n        \
         prompt: '${ \"Plan: \\($workflow.input.ask)\" }'\n      \
         export:\n        as: '${ ($context // {}) + { first: . } }'\n  \
         - second:\n      call: agent-session:1.0.0@default\n      with:\n        \
         agent: a\n        cwd: /work\n        \
         prompt: '${ \"Build: \\($context.first) after \\(.)\" }'\n\
         output:\n  as: '${ { plan: $context.first, built: . } }'\n",
    )
    .unwrap();
    let mut workflows = WorkflowMap::new();
    workflows.insert("flow".to_owned(), flow);
    let router = router(rig.registry.clone(), Arc::new(workflows));
    let request = Request::builder()
        .method("POST")
        .uri("/v1/runs")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"workflow": "flow", "run_id": "df", "input": {"ask": "add a health endpoint"}})
                .to_string(),
        ))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    let done = rig.finished("df").await;
    assert_eq!(done["state"], "completed", "{done}");
    assert_eq!(
        done["output"],
        json!({"plan": "out:first", "built": "out:second"})
    );
    assert_eq!(
        rig.stub.prompts(),
        [
            "Plan: add a health endpoint",
            "Build: out:first after out:first"
        ]
    );
}

#[tokio::test]
async fn an_unknown_workflow_is_404_and_starts_nothing() {
    let rig = Rig::new();
    let reply = rig.post(r#"{"workflow":"nope","run_id":"r"}"#).await;
    reply.assert_error(StatusCode::NOT_FOUND, "workflow_not_found");
    assert!(reply.text.contains("nope"));
    assert!(rig.registry.status("r").await.unwrap().is_none());
}

#[tokio::test]
async fn a_workflow_the_engine_cannot_run_is_422_and_starts_nothing() {
    let rig = Rig::new();
    let reply = rig.post(r#"{"workflow":"unrunnable","run_id":"r"}"#).await;
    reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "workflow_not_runnable");
    assert!(reply.text.contains("not executable yet"), "{}", reply.text);
    assert!(rig.registry.status("r").await.unwrap().is_none());
    assert_eq!(rig.log.events("r").unwrap(), Vec::<Event>::new());
    // The run id is still free.
    let reply = rig.post(r#"{"workflow":"quick","run_id":"r"}"#).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
}

#[tokio::test]
async fn the_same_run_id_is_409_while_running_and_after_it_finished() {
    let rig = Rig::new();
    rig.start("slow", "r").await;
    rig.stub.entered().await;
    let again = rig.post(r#"{"workflow":"slow","run_id":"r"}"#).await;
    again.assert_error(StatusCode::CONFLICT, "run_exists");

    rig.stub.release();
    assert_eq!(rig.finished("r").await["state"], "completed");
    let again = rig.post(r#"{"workflow":"quick","run_id":"r"}"#).await;
    again.assert_error(StatusCode::CONFLICT, "run_exists");
    // The refused starts did not run anything or change the run.
    assert_eq!(rig.stub.inputs().len(), 1);
    assert_eq!(rig.get("/v1/runs/r").await.json()["workflow"], "slow");
}

#[tokio::test]
async fn invalid_run_ids_are_400() {
    let rig = Rig::new();
    for bad in [
        "",
        &"a".repeat(129),
        "a/b",
        "..",
        "a.",
        "-a",
        ".a",
        "a b",
        "a\\b",
    ] {
        let body = json!({"workflow": "quick", "run_id": bad}).to_string();
        let reply = rig.post(&body).await;
        reply.assert_error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    // A run id of the wrong JSON type is refused too.
    rig.post(r#"{"workflow":"quick","run_id":7}"#)
        .await
        .assert_error(StatusCode::BAD_REQUEST, "invalid_request");
    assert_eq!(rig.registry.list().await.unwrap(), Vec::<RunStatus>::new());
}

#[tokio::test]
async fn bad_request_bodies_are_400_invalid_request() {
    let rig = Rig::new();
    for body in [
        "",
        "not json",
        "{",
        "[]",
        "null",
        r"{}",
        r#"{"input":{}}"#,
        r#"{"workflow":5}"#,
        r#"{"workflow":"quick","surprise":true}"#,
        r#"{"workflow":"quick","runid":"r"}"#,
    ] {
        let reply = rig.post(body).await;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{body}: {}",
            reply.text
        );
        reply.assert_error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    assert_eq!(rig.registry.list().await.unwrap(), Vec::<RunStatus>::new());
}

// GET /v1/runs/{id} -----------------------------------------------------------------------------

#[tokio::test]
async fn status_shows_running_then_completed_with_steps_and_output() {
    let rig = Rig::new();
    rig.start("slow", "r").await;
    rig.stub.entered().await;
    let running = rig.get("/v1/runs/r").await.json();
    assert_eq!(running["state"], "running");
    assert_eq!(running["workflow"], "slow");
    assert_eq!(running["steps"][0]["name"], "block");
    assert_eq!(running["steps"][0]["state"], "running");
    assert_eq!(running["steps"][0]["step_path"], "/do/0/block");
    assert!(running["ended_at"].is_null());
    assert!(running["started_at"].is_string());

    rig.stub.release();
    let done = rig.finished("r").await;
    assert_eq!(done["state"], "completed");
    assert_eq!(done["output"], "out:block");
    assert_eq!(done["steps"][0]["state"], "completed");
    assert_eq!(done["steps"][0]["attempts"], 1);
    assert!(done["ended_at"].is_string());
    assert!(done["error"].is_null());
}

#[tokio::test]
async fn a_run_with_two_steps_lists_both() {
    let rig = Rig::new();
    rig.start("quick", "r").await;
    let done = rig.finished("r").await;
    let names: Vec<_> = done["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!(done["output"], "out:b");
}

#[tokio::test]
async fn a_failed_run_shows_the_error() {
    let rig = Rig::new();
    rig.start("broken", "r").await;
    let failed = rig.finished("r").await;
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["error"]["message"], "step broke");
    assert_eq!(failed["error"]["step_path"], "/do/0/fail");
    assert_eq!(failed["steps"][0]["state"], "failed");
    assert_eq!(failed["steps"][0]["error"], "step broke");
    assert!(failed["output"].is_null());
}

#[tokio::test]
async fn a_for_loop_lists_one_step_per_pass() {
    let rig = Rig::new();
    rig.start("loop", "r").await;
    let done = rig.finished("r").await;
    assert_eq!(done["state"], "completed", "{done}");
    let steps = done["steps"].as_array().unwrap();
    let paths: Vec<_> = steps
        .iter()
        .map(|s| s["step_path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"/do/0/loop/for/0/do/0/a"), "{paths:?}");
    assert!(paths.contains(&"/do/0/loop/for/1/do/0/a"), "{paths:?}");
    for step in steps.iter().filter(|s| s["name"] == "a") {
        assert_eq!(step["state"], "completed");
        assert_eq!(step["attempts"], 1);
    }
}

#[tokio::test]
async fn hitting_the_loop_cap_fails_the_run() {
    let rig = Rig::new();
    rig.start("capped", "r").await;
    let failed = rig.finished("r").await;
    assert_eq!(failed["state"], "failed", "{failed}");
    assert_eq!(failed["error"]["step_path"], "/do/0/loop");
    let message = failed["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("loop cap reached:"), "{message}");
    assert!(message.contains("/do/0/loop"), "{message}");
    assert!(failed["output"].is_null());
}

#[tokio::test]
async fn a_retried_try_lists_the_failed_and_the_completed_attempt() {
    let rig = Rig::new();
    rig.start("guarded", "r").await;
    let done = rig.finished("r").await;
    assert_eq!(done["state"], "completed", "{done}");
    assert!(done["error"].is_null());
    let step = |path: &str| {
        done["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["step_path"] == path)
            .unwrap_or_else(|| panic!("no step {path}: {done}"))
            .clone()
    };
    let first = step("/do/0/guarded/try/0/do/0/flaky");
    assert_eq!(first["state"], "failed");
    assert_eq!(first["error"], "flaked");
    assert_eq!(first["name"], "flaky");
    assert_eq!(step("/do/0/guarded/try/1/do/0/flaky")["state"], "completed");
}

#[tokio::test]
async fn an_unknown_run_is_404_run_not_found() {
    let rig = Rig::new();
    let reply = rig.get("/v1/runs/nope").await;
    reply.assert_error(StatusCode::NOT_FOUND, "run_not_found");
}

#[tokio::test]
async fn a_corrupt_log_is_a_500_that_leaks_nothing() {
    let rig = Rig::new();
    // A run_started event without its workflow: the status cannot be read.
    rig.log
        .append(&NewEvent {
            run_id: "bad".to_owned(),
            step_path: None,
            attempt: None,
            kind: EventKind::RunStarted,
            payload: json!({}),
        })
        .unwrap();
    let reply = rig.get("/v1/runs/bad").await;
    reply.assert_error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error");
    assert_eq!(reply.json()["error"]["message"], "internal error");
    // The list does not fail as a whole: the unreadable run shows as failed.
    let list = rig.get("/v1/runs").await;
    assert_eq!(list.status, StatusCode::OK);
    let runs = list.json();
    assert_eq!(runs["runs"][0]["run_id"], "bad");
    assert_eq!(runs["runs"][0]["state"], "failed");
}

#[tokio::test]
async fn a_skipped_step_is_rendered_with_its_reason() {
    let rig = Rig::new();
    let append = |step: Option<(&str, u32)>, kind: EventKind, payload: Value| {
        rig.log
            .append(&NewEvent {
                run_id: "sk".to_owned(),
                step_path: step.map(|(p, _)| p.to_owned()),
                attempt: step.map(|(_, a)| a),
                kind,
                payload,
            })
            .unwrap();
    };
    append(
        None,
        EventKind::RunStarted,
        json!({"workflow": {"document": {"name": "demo"}}, "input": {}}),
    );
    append(
        Some(("/do/0/maybe", 0)),
        EventKind::StepSkipped,
        json!({"reason": "condition"}),
    );
    let reply = rig.get("/v1/runs/sk").await;
    assert_eq!(reply.status, StatusCode::OK);
    let body = reply.json();
    assert_eq!(body["steps"][0]["state"], "skipped");
    assert_eq!(body["steps"][0]["skip_reason"], "condition");
    assert_eq!(body["steps"][0]["attempts"], 0);
    assert!(body["steps"][0]["error"].is_null());
}

// GET /v1/runs and the rest ---------------------------------------------------------------------

#[tokio::test]
async fn list_returns_every_run_oldest_first() {
    let rig = Rig::new();
    assert_eq!(rig.get("/v1/runs").await.json(), json!({"runs": []}));
    rig.start("quick", "first").await;
    rig.finished("first").await;
    rig.start("broken", "second").await;
    rig.finished("second").await;
    rig.start("slow", "third").await;
    rig.stub.entered().await;

    let reply = rig.get("/v1/runs").await;
    assert_eq!(reply.status, StatusCode::OK);
    let body = reply.json();
    let runs = body["runs"].as_array().unwrap();
    let seen: Vec<_> = runs
        .iter()
        .map(|r| (r["run_id"].as_str().unwrap(), r["state"].as_str().unwrap()))
        .collect();
    assert_eq!(
        seen,
        [
            ("first", "completed"),
            ("second", "failed"),
            ("third", "running")
        ]
    );
    assert_eq!(runs[0]["steps"].as_array().unwrap().len(), 2);
    rig.stub.release();
    rig.finished("third").await;
}

#[tokio::test]
async fn an_unknown_path_is_404_not_found() {
    let rig = Rig::new();
    for uri in ["/", "/v2/runs", "/v1/runs/a/b", "/v1"] {
        rig.get(uri)
            .await
            .assert_error(StatusCode::NOT_FOUND, "not_found");
    }
}

#[tokio::test]
async fn a_wrong_method_is_405_in_the_error_shape() {
    let rig = Rig::new();
    for (method, uri) in [
        ("DELETE", "/v1/runs"),
        ("PUT", "/v1/runs/r"),
        ("POST", "/openapi.json"),
    ] {
        let reply = rig.call(method, uri, None).await;
        reply.assert_error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
    }
}

// OpenAPI ---------------------------------------------------------------------------------------

fn doc() -> Value {
    serde_json::to_value(openapi()).unwrap()
}

#[test]
fn the_openapi_document_has_a_version_and_the_three_operations() {
    let doc = doc();
    assert!(doc["openapi"].as_str().unwrap().starts_with("3."));
    assert!(doc["info"]["title"].is_string());
    let paths = doc["paths"].as_object().unwrap();
    let mut names: Vec<_> = paths.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["/v1/runs", "/v1/runs/{run_id}"]);
    let methods = |path: &str| {
        let mut m: Vec<_> = paths[path].as_object().unwrap().keys().cloned().collect();
        m.sort();
        m
    };
    assert_eq!(methods("/v1/runs"), ["get", "post"]);
    assert_eq!(methods("/v1/runs/{run_id}"), ["get"]);
}

fn response_codes(operation: &Value) -> Vec<String> {
    let mut codes: Vec<_> = operation["responses"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    codes.sort();
    codes
}

fn schema_ref(value: &Value) -> &str {
    value["$ref"].as_str().unwrap_or_default()
}

#[test]
fn the_openapi_document_describes_the_responses_of_each_operation() {
    let doc = doc();
    let post = &doc["paths"]["/v1/runs"]["post"];
    assert_eq!(
        response_codes(post),
        ["202", "400", "404", "409", "422", "500"]
    );
    assert!(
        schema_ref(&post["requestBody"]["content"]["application/json"]["schema"])
            .ends_with("/StartRunRequest")
    );
    let accepted = &post["responses"]["202"];
    assert!(schema_ref(&accepted["content"]["application/json"]["schema"]).ends_with("/RunBody"));
    assert!(accepted["headers"]["Location"].is_object());
    for code in ["400", "404", "409", "422", "500"] {
        let schema = &post["responses"][code]["content"]["application/json"]["schema"];
        assert!(schema_ref(schema).ends_with("/ErrorBody"), "{code}");
    }

    let list = &doc["paths"]["/v1/runs"]["get"];
    assert_eq!(response_codes(list), ["200", "500"]);
    let ok = &list["responses"]["200"]["content"]["application/json"]["schema"];
    assert!(schema_ref(ok).ends_with("/RunListBody"));

    let get = &doc["paths"]["/v1/runs/{run_id}"]["get"];
    assert_eq!(response_codes(get), ["200", "404", "500"]);
    let parameter = &get["parameters"][0];
    assert_eq!(parameter["name"], "run_id");
    assert_eq!(parameter["in"], "path");
    assert_eq!(parameter["required"], true);
    let ok = &get["responses"]["200"]["content"]["application/json"]["schema"];
    assert!(schema_ref(ok).ends_with("/RunBody"));
}

#[test]
fn the_openapi_document_has_the_schemas() {
    let doc = doc();
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    for name in [
        "StartRunRequest",
        "RunBody",
        "RunListBody",
        "RunState",
        "StepBody",
        "StepState",
        "SkipReason",
        "RunFailureBody",
        "ErrorBody",
        "ErrorDetail",
    ] {
        assert!(schemas.contains_key(name), "missing schema {name}");
    }
    let request = &schemas["StartRunRequest"]["properties"];
    for field in ["workflow", "input", "run_id"] {
        assert!(request[field].is_object(), "StartRunRequest.{field}");
    }
    assert_eq!(schemas["StartRunRequest"]["required"], json!(["workflow"]));
    let states = serde_json::to_string(&schemas["RunState"]).unwrap();
    for state in ["running", "completed", "failed", "interrupted"] {
        assert!(states.contains(state), "RunState lacks {state}");
    }
    let error = &schemas["ErrorDetail"]["properties"];
    assert!(error["code"].is_object() && error["message"].is_object());
}

#[tokio::test]
async fn openapi_json_serves_the_document() {
    let rig = Rig::new();
    let reply = rig.get("/openapi.json").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json(), doc());
}

// Run ids ---------------------------------------------------------------------------------------

#[test]
fn run_id_validation_table() {
    let long_ok = "a".repeat(128);
    let too_long = "a".repeat(129);
    let valid = [
        "a",
        "0",
        "A",
        "run-1",
        "run_1",
        "a.b",
        "a..b",
        "a-",
        "a_",
        "1.2.3",
        "550e8400-e29b-41d4-a716-446655440000",
        long_ok.as_str(),
    ];
    for id in valid {
        assert!(is_valid_run_id(id), "{id:?} should be valid");
    }
    let invalid = [
        "",
        too_long.as_str(),
        "a/b",
        "a\\b",
        "..",
        ".",
        "a.",
        "a..",
        "-a",
        "_a",
        ".a",
        "a b",
        " a",
        "a\n",
        "a:b",
        "a%2fb",
        "\u{e5}",
        "a\u{e5}",
    ];
    for id in invalid {
        assert!(!is_valid_run_id(id), "{id:?} should be invalid");
    }
}
