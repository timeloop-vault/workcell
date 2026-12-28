//! A write of `call: http` is never sent again unprompted: resume and rerun from the event log
//! (docs/adr/0040-http-step.md, section 6). The stub server counts every connection, and every
//! wait ends on bytes or a closed connection.

mod common;

use serde_json::{Value, json};
use workcell_engine::{Engine, EngineError, EventKind, EventLog, NewEvent, RunOutcome, Workflow};

use common::flow::{append_all, count, failed, step_at, task_at};
use common::http_stub::{Reply, Stub, engine, response};
use common::{FakeExecutor, TempDb, agent, events, workflow};

/// The writes of the step kind.
const WRITES: [&str; 4] = ["post", "patch", "put", "delete"];
/// The step under test, when it is the first task, and when it is inside the `try` task `t`.
const A: &str = "/do/0/a";
const INTERRUPTED: &str = "https://serverlessworkflow.io/spec/1.0.0/errors/interrupted";

/// The task `a`: a call of `method`, with `extra` task-level lines.
fn call(indent: usize, method: &str, extra: &str) -> String {
    let body =
        format!("call: http\nwith: {{ method: {method}, endpoint: 'forge:/pulls' }}\n{extra}");
    task_at(indent, "a", &body)
}

fn one(method: &str, extra: &str) -> Workflow {
    workflow(&[call(2, method, extra)])
}

const RERUN: &str = "metadata: { onResume: rerun }";

fn ok() -> Reply {
    Reply::Close(response(200, "", b"done"))
}

fn cut() -> Reply {
    Reply::Close(Vec::new())
}

/// Run `w` as run `r` against a stub with `replies`; return the outcome and the request count.
async fn go(
    log: &EventLog,
    exec: &FakeExecutor,
    w: &Workflow,
    input: &Value,
    replies: Vec<Reply>,
) -> (RunOutcome, usize) {
    let stub = Stub::start(replies);
    let outcome = engine(log, exec, stub.port())
        .run("r", w, input.clone())
        .await
        .unwrap();
    (outcome, stub.finish().len())
}

async fn send(log: &EventLog, w: &Workflow, replies: Vec<Reply>) -> (RunOutcome, usize) {
    go(log, &FakeExecutor::new(), w, &json!({}), replies).await
}

/// A copy of the events of `log` up to the first of `kind`.
fn cut_after(log: &EventLog, kind: EventKind) -> EventLog {
    let all = events(log, "r");
    let at = all.iter().position(|e| e.kind == kind).unwrap();
    let copy = EventLog::open_in_memory().unwrap();
    append_all(&copy, &all[..=at]);
    copy
}

/// The log of an engine that stopped while the first call of `w` was in flight.
async fn stopped_in_flight(w: &Workflow) -> EventLog {
    let log = EventLog::open_in_memory().unwrap();
    send(&log, w, vec![cut()]).await;
    cut_after(&log, EventKind::StepStarted)
}

/// The payloads of the `step_failed` events of the step at `path`.
fn failures(log: &EventLog, path: &str) -> Vec<(u32, Value)> {
    events(log, "r")
        .into_iter()
        .filter(|e| e.kind == EventKind::StepFailed && e.step_path.as_deref() == Some(path))
        .map(|e| (e.attempt.unwrap(), e.payload))
        .collect()
}

fn step_events(log: &EventLog) -> usize {
    events(log, "r")
        .iter()
        .filter(|e| e.step_path.is_some())
        .count()
}

#[tokio::test]
async fn a_write_in_flight_at_a_stop_fails_as_interrupted_and_is_not_sent() {
    for method in WRITES {
        let w = one(method, "");
        let log = stopped_in_flight(&w).await;
        let (first, sent) = send(&log, &w, vec![]).await;
        assert_eq!((failed(&first).0, sent), (A, 0), "{method}");
        let recorded = failures(&log, A);
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, 1, "on the attempt that started it");
        assert_eq!(recorded[0].1["kind"], "interrupted");
        assert_eq!(recorded[0].1["outcome"], "unknown");
        assert_eq!(count(&log, EventKind::StepStarted, A), 1);

        let steps = step_events(&log);
        let (second, sent) = send(&log, &w, vec![]).await;
        assert_eq!(
            (second, sent, step_events(&log)),
            (first, 0, steps),
            "{method}"
        );
    }
}

#[tokio::test]
async fn a_get_or_a_write_marked_rerun_in_flight_at_a_stop_is_sent_again() {
    for (method, extra) in [("get", ""), ("post", RERUN)] {
        let w = one(method, extra);
        let log = stopped_in_flight(&w).await;
        let (outcome, sent) = send(&log, &w, vec![ok()]).await;
        assert_eq!(
            outcome,
            RunOutcome::Completed {
                output: json!("done")
            }
        );
        assert_eq!(sent, 1, "{method}");
        let attempts: Vec<_> = events(&log, "r")
            .iter()
            .filter(|e| e.kind == EventKind::StepStarted)
            .map(|e| e.attempt)
            .collect();
        assert_eq!(attempts, [Some(1), Some(2)]);
    }
}

#[tokio::test]
async fn a_write_with_an_unknown_outcome_fails_the_same_way_on_a_rerun_without_being_sent() {
    let json_type = "content-type: application/json\r\n";
    let full = vec![b'a'; 1_048_576];
    let over = vec![b'a'; 1_048_577];
    let cases = [
        ("closed with no answer", cut(), "before a response"),
        (
            "cut body",
            Reply::Close(b"HTTP/1.1 200 X\r\ncontent-length: 10\r\n\r\nhalf".to_vec()),
            "was cut off",
        ),
        (
            "body too large",
            Reply::Close(response(200, "", &over)),
            "over the limit",
        ),
        (
            "not JSON",
            Reply::Close(response(201, json_type, b"{")),
            "is not the JSON",
        ),
        (
            "result too large",
            Reply::Close(response(200, "", &full)),
            "the step result is",
        ),
    ];
    let w = one("post", "");
    for (name, reply, message) in cases {
        let log = EventLog::open_in_memory().unwrap();
        let (first, sent) = send(&log, &w, vec![reply]).await;
        assert!(failed(&first).1.contains(message), "{name}: {first:?}");
        assert_eq!(sent, 1, "{name}");
        let recorded = failures(&log, A);
        assert_eq!(recorded[0].1["kind"], "failed", "{name}");
        assert_eq!(recorded[0].1["outcome"], "unknown", "{name}");

        let (second, sent) = send(&log, &w, vec![]).await;
        assert_eq!((second, sent), (first, 0), "{name}");
        assert_eq!(failures(&log, A), recorded, "{name}");
    }
}

/// How far a timeout of some milliseconds gets depends on the machine, and a call that timed out
/// while connecting was not sent. So the limit grows until it expires after sending began.
#[tokio::test]
async fn a_write_that_timed_out_waiting_for_the_answer_is_not_sent_again() {
    let mut millis = 5;
    let (log, w, first) = loop {
        let extra = format!("timeout: {{ after: {{ milliseconds: {millis} }} }}");
        let w = one("post", &extra);
        let log = EventLog::open_in_memory().unwrap();
        let (first, sent) = send(&log, &w, vec![Reply::Hold]).await;
        if failed(&first).1.contains("while connecting") {
            millis *= 2;
            continue;
        }
        let message = failed(&first).1;
        assert!(message.contains("waiting for the response"), "{message}");
        assert_eq!(sent, 1);
        break (log, w, first);
    };
    let recorded = failures(&log, A);
    assert_eq!(recorded[0].1["kind"], "timed_out");
    assert_eq!(recorded[0].1["outcome"], "unknown");
    let (second, sent) = send(&log, &w, vec![]).await;
    assert_eq!((second, sent), (first, 0));
}

#[tokio::test]
async fn an_unknown_outcome_is_sent_again_for_a_write_marked_rerun_and_for_a_get() {
    for (method, extra, recorded) in [("post", RERUN, json!("unknown")), ("get", "", Value::Null)] {
        let w = one(method, extra);
        let log = EventLog::open_in_memory().unwrap();
        let (first, _) = send(&log, &w, vec![cut()]).await;
        failed(&first);
        assert_eq!(failures(&log, A)[0].1["outcome"], recorded, "{method}");
        let (_, sent) = send(&log, &w, vec![ok()]).await;
        assert_eq!(
            (sent, count(&log, EventKind::StepCompleted, A)),
            (1, 1),
            "{method}"
        );
    }
}

#[tokio::test]
async fn a_write_answered_with_an_error_status_is_sent_again_on_a_rerun() {
    let json_type = "content-type: application/json\r\n";
    for reply in [response(500, "", b"no"), response(500, json_type, b"{")] {
        let w = one("post", "");
        let log = EventLog::open_in_memory().unwrap();
        let (first, _) = send(&log, &w, vec![Reply::Close(reply)]).await;
        failed(&first);
        let recorded = &failures(&log, A)[0].1;
        assert_eq!(
            (&recorded["status"], &recorded["outcome"]),
            (&json!(500), &Value::Null)
        );
        let (_, sent) = send(&log, &w, vec![ok()]).await;
        assert_eq!((sent, count(&log, EventKind::StepCompleted, A)), (1, 1));
    }
}

#[tokio::test]
async fn a_write_that_could_not_connect_is_tried_again_on_a_rerun() {
    let w = one("post", "");
    let log = EventLog::open_in_memory().unwrap();
    // A claimed port has no listener.
    let claim = workcell_testkit::claim_port();
    for attempt in [1, 2] {
        let outcome = engine(&log, &FakeExecutor::new(), claim.port())
            .run("r", &w, json!({}))
            .await
            .unwrap();
        assert!(failed(&outcome).1.contains("cannot connect"), "{outcome:?}");
        assert_eq!(count(&log, EventKind::StepStarted, A), attempt);
        assert_eq!(failures(&log, A)[attempt - 1].1["outcome"], Value::Null);
    }
}

#[tokio::test]
async fn a_write_whose_path_value_does_not_match_is_prepared_again_and_never_sent() {
    let body = "call: http\nwith: { method: delete, endpoint: 'forge:/pulls/{number}' }\n\
                metadata: { path: { number: '${ .n }' } }";
    let w = workflow(&[task_at(2, "a", body)]);
    let log = EventLog::open_in_memory().unwrap();
    for attempt in [1, 2] {
        let (outcome, sent) =
            go(&log, &FakeExecutor::new(), &w, &json!({"n": "x/y"}), vec![]).await;
        assert!(failed(&outcome).1.contains("`{number}`"), "{outcome:?}");
        assert_eq!((sent, count(&log, EventKind::StepFailed, A)), (0, attempt));
    }
}

#[tokio::test]
async fn a_completed_write_is_not_sent_again_when_a_later_step_fails_and_the_run_is_rerun() {
    let w = workflow(&[call(2, "post", ""), agent("later")]);
    let log = EventLog::open_in_memory().unwrap();
    let exec = FakeExecutor::new();
    exec.fail_first("later", 1, "boom");
    let (first, sent) = go(&log, &exec, &w, &json!({}), vec![ok()]).await;
    assert_eq!((failed(&first).0, sent), ("/do/1/later", 1));
    let (second, sent) = go(&log, &exec, &w, &json!({}), vec![]).await;
    assert!(matches!(second, RunOutcome::Completed { .. }), "{second:?}");
    assert_eq!(sent, 0);
}

/// `try` around the post `a`, with `catch` lines under `catch`.
fn guarded(catch: &str) -> Workflow {
    let body = format!("try:\n{}catch:\n{catch}", call(6, "post", ""));
    workflow(&[task_at(2, "t", &body)])
}

/// A `try` whose `catch.do` is the agent step `fix`, prompted with `$error.type`.
fn caught_by_fix() -> Workflow {
    let fix = step_at(8, "fix", "${ $error.type }", "");
    guarded(&format!("  do:\n{fix}"))
}

#[tokio::test]
async fn an_unknown_failure_not_yet_caught_is_caught_on_a_rerun_with_its_type() {
    let w = caught_by_fix();
    let stopped = stopped_in_flight(&w).await;
    send(&stopped, &w, vec![]).await;
    let log = cut_after(&stopped, EventKind::StepFailed);
    assert_eq!(
        events(&log, "r").last().unwrap().kind,
        EventKind::StepFailed
    );

    let exec = FakeExecutor::new();
    let (outcome, sent) = go(&log, &exec, &w, &json!({}), vec![]).await;
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "{outcome:?}"
    );
    assert_eq!(sent, 0);
    assert_eq!(exec.calls()[0].call.prompt, INTERRUPTED);
}

#[tokio::test]
async fn an_interrupted_write_a_try_caught_is_raised_again_without_a_request() {
    let w = caught_by_fix();
    let log = stopped_in_flight(&w).await;
    let exec = FakeExecutor::new();
    exec.fail_first("fix", 1, "boom");
    let (first, sent) = go(&log, &exec, &w, &json!({}), vec![]).await;
    assert_eq!(
        (failed(&first).1.contains("boom"), sent),
        (true, 0),
        "{first:?}"
    );
    let (second, sent) = go(&log, &exec, &w, &json!({}), vec![]).await;
    assert!(matches!(second, RunOutcome::Completed { .. }), "{second:?}");
    assert_eq!(sent, 0);
    assert_eq!(exec.calls()[1].call.prompt, INTERRUPTED);
}

#[tokio::test]
async fn a_try_with_retry_sends_a_write_with_an_unknown_outcome_once_per_attempt() {
    let w = guarded("  retry:\n    limit:\n      attempt:\n        count: 2\n");
    let log = EventLog::open_in_memory().unwrap();
    let (first, sent) = send(&log, &w, vec![cut(), cut(), cut()]).await;
    failed(&first);
    assert_eq!(sent, 3);
    let (second, sent) = send(&log, &w, vec![]).await;
    assert_eq!((second, sent), (first, 0));
}

#[tokio::test]
async fn nothing_is_evaluated_again_for_a_held_write() {
    // On a second evaluation the first `if` would be false, and the second and `input.from` an
    // error. A log that has the step started under any of them can only be made by hand.
    for (line, n) in [
        ("if: '${ .n == 2 }'", json!(1)),
        ("if: '${ .n + 1 > 1 }'", json!("x")),
        ("input: { from: '${ .n + 1 }' }", json!("x")),
    ] {
        let w = one("post", line);
        let input = json!({ "n": n });
        let original = EventLog::open_in_memory().unwrap();
        go(&original, &FakeExecutor::new(), &w, &input, vec![]).await;
        let log = cut_after(&original, EventKind::RunStarted);
        log.append(&NewEvent {
            run_id: "r".to_owned(),
            step_path: Some(A.to_owned()),
            attempt: Some(1),
            kind: EventKind::StepStarted,
            payload: json!({}),
        })
        .unwrap();

        let (outcome, sent) = go(&log, &FakeExecutor::new(), &w, &input, vec![]).await;
        assert_eq!((failed(&outcome).0, sent), (A, 0), "{line}");
        assert_eq!(failures(&log, A)[0].1["kind"], "interrupted", "{line}");
        assert_eq!(count(&log, EventKind::StepSkipped, A), 0);
    }
}

#[tokio::test]
async fn dropping_a_run_while_the_server_has_the_request_leaves_an_interrupted_write() {
    let w = one("post", "");
    let log = EventLog::open_in_memory().unwrap();
    let mut stub = Stub::start(vec![Reply::Hold]);
    let engine = engine(&log, &FakeExecutor::new(), stub.port());
    tokio::select! {
        outcome = engine.run("r", &w, json!({})) => panic!("the run ended: {outcome:?}"),
        _ = stub.received() => {}
    }
    let outcome = engine.run("r", &w, json!({})).await.unwrap();
    failed(&outcome);
    assert_eq!(failures(&log, A)[0].1["kind"], "interrupted");
    assert_eq!(stub.finish().len(), 1);
}

#[tokio::test]
async fn nothing_is_sent_when_step_started_cannot_be_appended() {
    let w = one("post", "");
    let started = stopped_in_flight(&w).await;
    let db = TempDb::new("http-read-only");
    let writable = EventLog::open(&db.0).unwrap();
    append_all(&writable, &events(&started, "r")[..1]);
    let log = EventLog::open_read_only(&db.0).unwrap();
    let stub = Stub::start(vec![]);
    let error = engine(&log, &FakeExecutor::new(), stub.port())
        .run("r", &w, json!({}))
        .await
        .unwrap_err();
    assert!(matches!(error, EngineError::EventLog(_)), "{error:?}");
    assert_eq!(stub.finish().len(), 0);
}

#[tokio::test]
async fn step_started_and_an_unknown_step_failed_have_these_payloads() {
    let body = "call: http\nwith:\n  method: patch\n  endpoint: 'forge:/pulls/{number}'\n  \
                query: { page: '${ .n }' }\n  body: { title: '${ \"t\" }' }\n\
                metadata: { path: { number: '${ .n }' } }";
    let w = workflow(&[task_at(2, "a", body)]);
    let log = EventLog::open_in_memory().unwrap();
    go(
        &log,
        &FakeExecutor::new(),
        &w,
        &json!({"n": 7}),
        vec![cut()],
    )
    .await;
    let payload = |kind| {
        events(&log, "r")
            .into_iter()
            .find(|e| e.kind == kind)
            .unwrap()
            .payload
    };
    assert_eq!(
        payload(EventKind::StepStarted),
        json!({
            "method": "patch",
            "endpoint": "forge",
            "path": "/repos/acme/allowed/pulls/7",
            "path_values": {"number": 7},
            "query": {"page": 7},
            "headers": {},
            "body": {"title": "t"},
            "output": "content",
            "timeout": null,
            "non_success": "fail",
            "on_resume": "hold",
        })
    );
    assert_eq!(
        payload(EventKind::StepFailed),
        json!({
            "kind": "failed",
            "message": "the connection failed before a response arrived",
            "outcome": "unknown",
        })
    );
}
