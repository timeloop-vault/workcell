//! The trust class of a named endpoint is recorded in `run_started` and `step_started` and shown
//! in the run status; `forge` has none (docs/adr/0041-ci-over-http.md).

mod common;

use std::time::Duration;

use serde_json::{Value, json};
use workcell_engine::config::{EndpointTrust, HttpRoutes};
use workcell_engine::{Engine, Event, EventKind, EventLog, LocalEngine, RunOutcome, Workflow};

use common::flow::{append_all, status, task_at};
use common::http_stub::{Reply, Stub, api, response};
use common::{FakeExecutor, events, shape, workflow};

use EndpointTrust::{Dedicated, Disposable, None as NoCode};

/// A timeout that cannot fire.
const NEVER: Duration = Duration::from_hours(24);

/// `forge` and these named endpoints, all on `port`.
fn routes(port: u16, endpoints: &[(&str, EndpointTrust)]) -> HttpRoutes {
    let operations: Vec<_> = ["get", "post"]
        .iter()
        .flat_map(|method| {
            ["/pulls", "/pulls/{number}"].map(|path| json!({"method": method, "path": path}))
        })
        .collect();
    let endpoint = |trust| {
        serde_json::from_value(json!({
            "port": port,
            "base_path": "/ci",
            "operations": operations,
            "trust": trust
        }))
        .unwrap()
    };
    HttpRoutes {
        forge: Some(api(port)),
        endpoints: endpoints
            .iter()
            .map(|(name, trust)| ((*name).to_owned(), endpoint(*trust)))
            .collect(),
    }
}

/// The task `name`: a call of `method` on `target`, with `extra` task-level lines.
fn call(name: &str, method: &str, target: &str, extra: &str) -> String {
    let body = format!("call: http\nwith: {{ method: {method}, endpoint: '{target}' }}\n{extra}");
    task_at(2, name, &body)
}

fn ok() -> Reply {
    Reply::Close(response(200, "", b"done"))
}

fn engine(log: &EventLog, routes: HttpRoutes) -> LocalEngine<FakeExecutor> {
    LocalEngine::new(log.clone(), FakeExecutor::new()).with_http(routes, NEVER)
}

/// Run `w` as run `r` with the route answering `sent` requests, each of which must arrive.
async fn run(
    log: &EventLog,
    w: &Workflow,
    endpoints: &[(&str, EndpointTrust)],
    sent: usize,
) -> RunOutcome {
    let stub = Stub::start((0..sent).map(|_| ok()).collect());
    let engine = engine(log, routes(stub.port(), endpoints));
    let outcome = engine.run("r", w, json!({})).await.unwrap();
    assert_eq!(stub.finish().len(), sent);
    outcome
}

/// Run `w` until its request is read, then drop the run, as an engine that stops does.
async fn stopped(w: &Workflow, endpoints: &[(&str, EndpointTrust)]) -> EventLog {
    let log = EventLog::open_in_memory().unwrap();
    let mut stub = Stub::start(vec![Reply::Hold]);
    let engine = engine(&log, routes(stub.port(), endpoints));
    tokio::select! {
        outcome = engine.run("r", w, json!({})) => panic!("the run ended: {outcome:?}"),
        _ = stub.received() => {}
    }
    assert_eq!(stub.finish().len(), 1);
    log
}

fn payloads(log: &EventLog, kind: EventKind) -> Vec<Value> {
    let all = events(log, "r").into_iter();
    all.filter(|e| e.kind == kind).map(|e| e.payload).collect()
}

fn started_classes(log: &EventLog) -> Vec<Option<Value>> {
    let all = payloads(log, EventKind::StepStarted).into_iter();
    all.map(|p| p.get("trust").cloned()).collect()
}

fn listed(log: &EventLog) -> Vec<(String, Vec<EndpointTrust>)> {
    let all = status(log).endpoints.into_iter();
    all.map(|e| (e.name, e.trust)).collect()
}

fn one(name: &str, trust: &[EndpointTrust]) -> (String, Vec<EndpointTrust>) {
    (name.to_owned(), trust.to_vec())
}

fn completed(outcome: &RunOutcome) {
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn each_class_is_recorded_in_the_events_and_the_status() {
    let cases = [
        (Disposable, "disposable"),
        (Dedicated, "dedicated"),
        (NoCode, "none"),
    ];
    for (trust, text) in cases {
        let w = workflow(&[call("a", "get", "build:/pulls", "")]);
        let log = EventLog::open_in_memory().unwrap();
        completed(&run(&log, &w, &[("build", trust)], 1).await);
        let start = &payloads(&log, EventKind::RunStarted)[0];
        assert_eq!(start["endpoints"], json!({"build": text}));
        assert_eq!(started_classes(&log), [Some(json!(text))]);
        assert_eq!(listed(&log), [one("build", &[trust])]);
    }
}

#[tokio::test]
async fn each_call_has_the_class_of_its_endpoint_and_forge_has_none() {
    let w = workflow(&[
        call("a", "get", "deploy:/pulls", ""),
        call("b", "get", "forge:/pulls", ""),
        call("c", "get", "build:/pulls", ""),
    ]);
    let log = EventLog::open_in_memory().unwrap();
    let endpoints = [
        ("build", Disposable),
        ("deploy", Dedicated),
        ("idle", NoCode),
    ];
    completed(&run(&log, &w, &endpoints, 3).await);
    assert_eq!(
        payloads(&log, EventKind::RunStarted)[0]["endpoints"],
        json!({"build": "disposable", "deploy": "dedicated"})
    );
    assert_eq!(
        started_classes(&log),
        [Some(json!("dedicated")), None, Some(json!("disposable"))]
    );
    assert_eq!(
        listed(&log),
        [one("build", &[Disposable]), one("deploy", &[Dedicated])]
    );
}

#[tokio::test]
async fn an_endpoint_of_a_skipped_step_is_listed_with_its_class() {
    let w = workflow(&[call("a", "get", "build:/pulls", "if: '${ false }'")]);
    let log = EventLog::open_in_memory().unwrap();
    completed(&run(&log, &w, &[("build", Dedicated)], 0).await);
    assert_eq!(started_classes(&log), Vec::<Option<Value>>::new());
    assert_eq!(listed(&log), [one("build", &[Dedicated])]);
}

#[tokio::test]
async fn a_forge_only_run_records_no_endpoints() {
    let w = workflow(&[call("a", "get", "forge:/pulls", "")]);
    let log = EventLog::open_in_memory().unwrap();
    completed(&run(&log, &w, &[("build", Disposable)], 1).await);
    let start = &payloads(&log, EventKind::RunStarted)[0];
    assert_eq!(start.get("endpoints"), None, "{start}");
    assert_eq!(listed(&log), []);
}

#[tokio::test]
async fn a_call_that_fails_to_prepare_records_the_class() {
    let extra = "metadata: { path: { number: '${ error(\"no\") }' } }";
    let w = workflow(&[call("a", "get", "build:/pulls/{number}", extra)]);
    let log = EventLog::open_in_memory().unwrap();
    let outcome = run(&log, &w, &[("build", Disposable)], 0).await;
    assert!(matches!(outcome, RunOutcome::Failed { .. }), "{outcome:?}");
    assert_eq!(started_classes(&log), [Some(json!("disposable"))]);
    assert_eq!(listed(&log), [one("build", &[Disposable])]);
}

#[tokio::test]
async fn a_class_changed_before_resume_is_added_after_the_old_one() {
    let w = workflow(&[call("a", "get", "build:/pulls", "")]);
    let log = stopped(&w, &[("build", Dedicated)]).await;
    let before = events(&log, "r");

    completed(&run(&log, &w, &[("build", Disposable)], 1).await);
    assert_eq!(events(&log, "r")[..before.len()], before[..]);
    assert_eq!(
        started_classes(&log),
        [Some(json!("dedicated")), Some(json!("disposable"))]
    );
    assert_eq!(listed(&log), [one("build", &[Dedicated, Disposable])]);

    // A run that only replays keeps what it has.
    let after = events(&log, "r");
    completed(&run(&log, &w, &[("build", NoCode)], 0).await);
    assert_eq!(events(&log, "r"), after);
    assert_eq!(listed(&log), [one("build", &[Dedicated, Disposable])]);
}

#[test]
fn the_engine_reports_the_configured_class_of_each_used_endpoint() {
    let w = workflow(&[
        call("a", "get", "deploy:/pulls", ""),
        call("b", "get", "forge:/pulls", ""),
        call("c", "get", "build:/pulls", ""),
    ]);
    let log = EventLog::open_in_memory().unwrap();
    let endpoints = [
        ("build", Disposable),
        ("deploy", Dedicated),
        ("idle", NoCode),
    ];
    let classes = engine(&log, routes(1, &endpoints))
        .endpoint_trust(&w)
        .unwrap();
    let expected = [("build", Disposable), ("deploy", Dedicated)];
    let expected = expected.map(|(name, trust)| (name.to_owned(), trust));
    assert_eq!(classes, expected.into_iter().collect());
    assert_eq!(log.run_ids().unwrap(), Vec::<String>::new());
}

/// The events without what was added for trust classes, as an older engine wrote them.
fn without_classes(events: &[Event]) -> Vec<Event> {
    let mut old = events.to_vec();
    for event in &mut old {
        if let Some(payload) = event.payload.as_object_mut() {
            payload.remove("trust");
            payload.remove("endpoints");
        }
    }
    old
}

#[tokio::test]
async fn a_run_recorded_without_classes_resumes_as_one_with_them() {
    let endpoints = [("build", Disposable)];
    for (method, resent) in [("post", 0), ("get", 1)] {
        let w = workflow(&[call("a", method, "build:/pulls", "")]);
        let original = events(&stopped(&w, &endpoints).await, "r");
        let mut resumed = Vec::new();
        for old in [false, true] {
            let log = EventLog::open_in_memory().unwrap();
            if old {
                append_all(&log, &without_classes(&original));
                assert_eq!(listed(&log), [one("build", &[])]);
            } else {
                append_all(&log, &original);
            }
            let outcome = run(&log, &w, &endpoints, resent).await;
            resumed.push((outcome, shape(&log, "r")));
            let recorded: &[_] = if old && resent == 0 {
                &[]
            } else {
                &[Disposable]
            };
            assert_eq!(listed(&log), [one("build", recorded)], "{method} {old}");
        }
        assert_eq!(resumed[0], resumed[1], "{method}");
    }
}
