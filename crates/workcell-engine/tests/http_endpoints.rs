//! A `call: http` step goes to the route of the endpoint it names, and the write and resume rules
//! hold for a named endpoint too (docs/adr/0041-ci-over-http.md, sections 3 and 4;
//! docs/adr/0040-http-step.md, section 6).

mod common;

use std::time::Duration;

use serde_json::{Value, json};
use workcell_engine::config::{EndpointConfig, HttpRoutes};
use workcell_engine::{
    Engine, EngineError, EventKind, EventLog, LocalEngine, RunOutcome, Workflow,
};
use workcell_testkit::claim_port;

use common::flow::{append_all, count, failed, task_at};
use common::http_stub::{Reply, Stub, api, response};
use common::{FakeExecutor, agent, events, shape, workflow};

const A: &str = "/do/0/a";
/// A timeout that cannot fire.
const NEVER: Duration = Duration::from_hours(24);
const RERUN: &str = "metadata: { onResume: rerun }";

fn endpoint(port: u16, base_path: &str) -> EndpointConfig {
    let operations: Vec<_> = ["get", "post"]
        .iter()
        .flat_map(|method| {
            ["/jobs", "/jobs/{number}"].map(|path| json!({"method": method, "path": path}))
        })
        .collect();
    serde_json::from_value(json!({
        "port": port,
        "base_path": base_path,
        "operations": operations,
        "trust": "none"
    }))
    .unwrap()
}

/// `forge`, `build` and `deploy` on these ports.
fn routes(forge: u16, build: u16, deploy: u16) -> HttpRoutes {
    HttpRoutes {
        forge: Some(api(forge)),
        endpoints: [
            ("build".to_owned(), endpoint(build, "/ci/api")),
            ("deploy".to_owned(), endpoint(deploy, "/deploy/v2")),
        ]
        .into(),
    }
}

/// The task `name`: a call of `method` on `target`, with `extra` task-level lines.
fn call(name: &str, method: &str, target: &str, extra: &str) -> String {
    let body = format!("call: http\nwith: {{ method: {method}, endpoint: '{target}' }}\n{extra}");
    task_at(2, name, &body)
}

fn build(method: &str, extra: &str) -> Workflow {
    workflow(&[call("a", method, "build:/jobs", extra)])
}

fn ok() -> Reply {
    Reply::Close(response(200, "", b"done"))
}

fn engine(log: &EventLog, routes: HttpRoutes) -> LocalEngine<FakeExecutor> {
    LocalEngine::new(log.clone(), FakeExecutor::new()).with_http(routes, NEVER)
}

/// Run `w` as run `r` with `build` answering `replies`, and `forge` and `deploy` expecting
/// nothing. Returns the outcome and the number of requests `build` got.
async fn send(log: &EventLog, w: &Workflow, replies: Vec<Reply>) -> (RunOutcome, usize) {
    let (forge, build, deploy) = (
        Stub::start(vec![]),
        Stub::start(replies),
        Stub::start(vec![]),
    );
    let routes = routes(forge.port(), build.port(), deploy.port());
    let outcome = engine(log, routes).run("r", w, json!({})).await.unwrap();
    assert_eq!((forge.finish().len(), deploy.finish().len()), (0, 0));
    (outcome, build.finish().len())
}

/// Run `w` until `stub` has read a request, then drop the run, as an engine that stops does.
async fn stop_in_flight(log: &EventLog, w: &Workflow, routes: HttpRoutes, stub: &mut Stub) {
    let engine = engine(log, routes);
    tokio::select! {
        outcome = engine.run("r", w, json!({})) => panic!("the run ended: {outcome:?}"),
        _ = stub.received() => {}
    }
}

fn payload(log: &EventLog, kind: EventKind) -> Value {
    let all = events(log, "r");
    all.into_iter().find(|e| e.kind == kind).unwrap().payload
}

fn request_lines(stub: Stub) -> Vec<String> {
    let line = |request: String| request.lines().next().unwrap().to_owned();
    stub.finish().into_iter().map(line).collect()
}

#[tokio::test]
async fn each_call_goes_to_the_route_of_its_endpoint() {
    let w = workflow(&[
        call("a", "get", "forge:/pulls", ""),
        call("b", "post", "build:/jobs", ""),
        call("c", "get", "deploy:/jobs", ""),
    ]);
    let (forge, build, deploy) = (
        Stub::start(vec![ok()]),
        Stub::start(vec![ok()]),
        Stub::start(vec![ok()]),
    );
    let routes = routes(forge.port(), build.port(), deploy.port());
    let log = EventLog::open_in_memory().unwrap();
    let outcome = engine(&log, routes).run("r", &w, json!({})).await.unwrap();
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        request_lines(forge),
        ["GET /repos/acme/allowed/pulls HTTP/1.1"]
    );
    assert_eq!(request_lines(build), ["POST /ci/api/jobs HTTP/1.1"]);
    assert_eq!(request_lines(deploy), ["GET /deploy/v2/jobs HTTP/1.1"]);
}

#[tokio::test]
async fn a_later_call_that_is_not_allowed_refuses_the_run_before_any_step() {
    let cases = [
        ("nightly:/jobs", "unknown endpoint name `nightly`"),
        (
            "build:/secrets",
            "`GET /secrets` is not a listed operation of endpoint `build`",
        ),
    ];
    for (target, refusal) in cases {
        let w = workflow(&[
            agent("first"),
            call("b", "post", "build:/jobs", ""),
            call("c", "get", target, ""),
        ]);
        let (forge, build, deploy) = (
            Stub::start(vec![]),
            Stub::start(vec![]),
            Stub::start(vec![]),
        );
        let routes = routes(forge.port(), build.port(), deploy.port());
        let (log, exec) = (EventLog::open_in_memory().unwrap(), FakeExecutor::new());
        let error = LocalEngine::new(log.clone(), exec.clone())
            .with_http(routes, NEVER)
            .run("r", &w, json!({}))
            .await
            .unwrap_err();
        assert!(matches!(error, EngineError::HttpRefused(_)), "{error:?}");
        assert_eq!(error.to_string(), format!("/do/2/c: {refusal}"));
        assert_eq!((events(&log, "r").len(), exec.calls().len()), (0, 0));
        let sent = [forge, build, deploy].map(|stub| stub.finish().len());
        assert_eq!(sent, [0, 0, 0], "{target}");
    }
}

#[tokio::test]
async fn a_write_in_flight_at_a_stop_fails_as_interrupted_and_is_not_sent_again() {
    let w = build("post", "");
    let log = EventLog::open_in_memory().unwrap();
    let mut stub = Stub::start(vec![Reply::Hold]);
    let unused = claim_port();
    let stopped = routes(unused.port(), stub.port(), unused.port());
    stop_in_flight(&log, &w, stopped, &mut stub).await;
    assert_eq!(stub.finish().len(), 1);

    let (outcome, sent) = send(&log, &w, vec![]).await;
    assert_eq!((failed(&outcome).0, sent), (A, 0));
    let failure = payload(&log, EventKind::StepFailed);
    assert_eq!(
        (&failure["kind"], &failure["outcome"]),
        (&json!("interrupted"), &json!("unknown"))
    );
    assert_eq!(count(&log, EventKind::StepStarted, A), 1);
}

#[tokio::test]
async fn a_write_with_an_unknown_outcome_is_sent_again_only_when_marked_rerun() {
    for (extra, resent) in [("", 0), (RERUN, 1)] {
        let w = build("post", extra);
        let log = EventLog::open_in_memory().unwrap();
        let (first, sent) = send(&log, &w, vec![Reply::Close(Vec::new())]).await;
        failed(&first);
        assert_eq!(sent, 1);
        assert_eq!(payload(&log, EventKind::StepFailed)["outcome"], "unknown");

        let replies = if resent == 1 { vec![ok()] } else { vec![] };
        let (second, sent) = send(&log, &w, replies).await;
        assert_eq!(sent, resent, "{extra}");
        if resent == 0 {
            assert_eq!(second, first);
        } else {
            assert_eq!(count(&log, EventKind::StepCompleted, A), 1);
        }
    }
}

#[tokio::test]
async fn a_get_in_flight_at_a_stop_is_sent_again() {
    let w = build("get", "");
    let log = EventLog::open_in_memory().unwrap();
    let mut stub = Stub::start(vec![Reply::Hold, ok()]);
    let unused = claim_port();
    let same = || routes(unused.port(), stub.port(), unused.port());
    let (first, second) = (same(), same());
    stop_in_flight(&log, &w, first, &mut stub).await;
    let outcome = engine(&log, second).run("r", &w, json!({})).await.unwrap();
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "{outcome:?}"
    );
    assert_eq!(request_lines(stub), ["GET /ci/api/jobs HTTP/1.1"; 2]);
}

#[tokio::test]
async fn a_rerun_get_goes_to_the_port_the_routes_give_now() {
    let w = build("get", "");
    let log = EventLog::open_in_memory().unwrap();
    let mut before = Stub::start(vec![Reply::Hold]);
    // Claimed while `before` holds its port, so the ports differ.
    let (forge, build, deploy) = (
        Stub::start(vec![]),
        Stub::start(vec![ok()]),
        Stub::start(vec![]),
    );
    assert_ne!(before.port(), build.port());
    let unused = claim_port();
    let old = routes(unused.port(), before.port(), unused.port());
    stop_in_flight(&log, &w, old, &mut before).await;
    assert_eq!(before.finish().len(), 1);

    let now = routes(forge.port(), build.port(), deploy.port());
    let outcome = engine(&log, now).run("r", &w, json!({})).await.unwrap();
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "{outcome:?}"
    );
    let sent = [forge, build, deploy].map(|stub| stub.finish().len());
    assert_eq!(sent, [0, 1, 0]);
}

#[tokio::test]
async fn a_refused_connection_names_the_endpoint() {
    let w = build("get", "");
    let log = EventLog::open_in_memory().unwrap();
    // Claimed, and nothing listens on it.
    let (refused, unused) = (claim_port(), claim_port());
    let routes = routes(unused.port(), refused.port(), unused.port());
    let outcome = engine(&log, routes).run("r", &w, json!({})).await.unwrap();
    let (path, message) = failed(&outcome);
    assert_eq!(path, A);
    assert!(
        message.contains("cannot connect to the route of endpoint `build`"),
        "{message}"
    );
}

#[tokio::test]
async fn step_started_records_the_endpoint_and_filled_path_and_no_port() {
    let extra = "metadata: { path: { number: '${ 7 }' } }";
    let w = workflow(&[call("a", "get", "build:/jobs/{number}", extra)]);
    let log = EventLog::open_in_memory().unwrap();
    send(&log, &w, vec![ok()]).await;
    assert_eq!(
        payload(&log, EventKind::StepStarted),
        json!({
            "method": "get",
            "endpoint": "build",
            "path": "/ci/api/jobs/7",
            "path_values": {"number": 7},
            "query": {},
            "headers": {},
            "output": "content",
            "timeout": null,
            "non_success": "fail",
            "on_resume": "hold",
            "trust": "none",
        })
    );
}

#[tokio::test]
async fn a_log_written_with_only_forge_resumes_the_same_way_with_endpoints_added() {
    for (method, resent) in [("post", 0), ("get", 1)] {
        let w = workflow(&[call("a", method, "forge:/pulls", "")]);
        let original = EventLog::open_in_memory().unwrap();
        let mut stub = Stub::start(vec![Reply::Hold]);
        let forge_only = HttpRoutes {
            forge: Some(api(stub.port())),
            ..HttpRoutes::default()
        };
        stop_in_flight(&original, &w, forge_only, &mut stub).await;
        assert_eq!(stub.finish().len(), 1);

        let mut resumed = Vec::new();
        for added in [false, true] {
            let log = EventLog::open_in_memory().unwrap();
            append_all(&log, &events(&original, "r"));
            let replies = if resent == 1 { vec![ok()] } else { vec![] };
            let (forge, unused) = (Stub::start(replies), claim_port());
            let mut now = routes(forge.port(), unused.port(), unused.port());
            if !added {
                now.endpoints.clear();
            }
            let outcome = engine(&log, now).run("r", &w, json!({})).await.unwrap();
            assert_eq!(forge.finish().len(), resent, "{method} {added}");
            let payloads: Vec<_> = events(&log, "r").into_iter().map(|e| e.payload).collect();
            resumed.push((outcome, shape(&log, "r"), payloads));
        }
        assert_eq!(resumed[0], resumed[1], "{method}");
    }
}
