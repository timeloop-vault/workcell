//! The runs behind the `call: http` fixture rows, against a stub of the forge API route, and what
//! running them again from those rows does. No row holds a port.

use std::path::Path;

use serde_json::json;
use workcell_engine::{Engine, EventLog, RunOutcome, Workflow};

use crate::common::flow::task_at;
use crate::common::http_stub::{Reply, Stub, engine, response};
use crate::common::{FakeExecutor, workflow};
use crate::rows::{self, TempDir};

const COMPLETED: &str = "http-completed";
const STATUS: &str = "http-status";
const UNKNOWN: &str = "http-unknown";
const INTERRUPTED: &str = "http-interrupted";

/// A one-step workflow that posts, with every part of a request that is recorded.
fn post() -> Workflow {
    let body = "call: http\nwith:\n  method: post\n  endpoint: 'forge:/pulls/{number}'\n  \
                query: { per_page: 100 }\n  headers: { accept: application/json }\n  \
                body: { title: '${ \"t\" }' }\n  output: response\n\
                metadata: { path: { number: 7 } }\ntimeout: { after: PT24H }";
    workflow(&[task_at(2, "open", body)])
}

/// Run `post` as `run_id` on the log at `db`; return the outcome and the number of requests.
async fn run(db: &Path, run_id: &str, replies: Vec<Reply>) -> (RunOutcome, usize) {
    let stub = Stub::start(replies);
    let outcome = engine(
        &EventLog::open(db).unwrap(),
        &FakeExecutor::new(),
        stub.port(),
    )
    .run(run_id, &post(), json!({}))
    .await
    .unwrap();
    (outcome, stub.finish().len())
}

/// Record a run that gets `reply` and compare its rows with the fixture's.
async fn check(run_id: &str, reply: Reply) {
    let dir = TempDir::new(run_id);
    let db = dir.path("fresh.sqlite3");
    run(&db, run_id, vec![reply]).await;
    rows::assert_matches_fixture(&dir, &db, run_id);
}

#[tokio::test]
async fn a_completed_step_stores_the_fixture_rows() {
    let headers = "content-type: application/json\r\netag: e1\r\n";
    let reply = response(201, headers, b"{\"number\":7}");
    check(COMPLETED, Reply::Close(reply)).await;
}

#[tokio::test]
async fn a_step_failed_with_a_status_stores_the_fixture_rows() {
    let reply = response(422, "", b"no such branch");
    check(STATUS, Reply::Close(reply)).await;
}

#[tokio::test]
async fn an_unknown_outcome_stores_the_fixture_rows() {
    check(UNKNOWN, Reply::Close(Vec::new())).await;
}

/// The run is dropped while the server has the request, then run again.
#[tokio::test]
async fn an_interrupted_step_stores_the_fixture_rows() {
    let dir = TempDir::new(INTERRUPTED);
    let db = dir.path("fresh.sqlite3");
    let mut stub = Stub::start(vec![Reply::Hold]);
    let log = EventLog::open(&db).unwrap();
    let engine = engine(&log, &FakeExecutor::new(), stub.port());
    let workflow = post();
    tokio::select! {
        outcome = engine.run(INTERRUPTED, &workflow, json!({})) => panic!("{outcome:?}"),
        _ = stub.received() => {}
    }
    engine.run(INTERRUPTED, &workflow, json!({})).await.unwrap();
    assert_eq!(stub.finish().len(), 1);
    rows::assert_matches_fixture(&dir, &db, INTERRUPTED);
}

#[tokio::test]
async fn a_completed_or_held_write_is_not_sent_again_from_the_stored_rows() {
    for run_id in [COMPLETED, UNKNOWN, INTERRUPTED] {
        let dir = TempDir::new("http-replay");
        let db = rows::fixture_db(&dir);
        let (outcome, sent) = run(&db, run_id, vec![]).await;
        assert_eq!(sent, 0, "{run_id}");
        let completed = matches!(outcome, RunOutcome::Completed { .. });
        assert_eq!(completed, run_id == COMPLETED, "{run_id}: {outcome:?}");
        // A held write fails the run again, which adds a `run_failed` and nothing of the step.
        let step_rows = |db: &Path| {
            let mut rows = rows::run_rows(db, run_id);
            rows.retain(|row| row.step_path.is_some());
            rows
        };
        let fresh = TempDir::new("http-stored");
        assert_eq!(step_rows(&db), step_rows(&rows::fixture_db(&fresh)));
    }
}
