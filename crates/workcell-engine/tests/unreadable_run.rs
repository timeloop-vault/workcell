//! Integration tests for a `RunRegistry` over a log that holds a run whose stored rows cannot be
//! read, such as an event kind of a newer build (issue 120).

mod common;

use std::sync::Arc;

use common::{FakeExecutor, steps};
use serde_json::json;
use workcell_engine::{
    EventKind, EventLog, LocalEngine, NewEvent, RerunError, RunPhase, RunRegistry, StartError,
    Workflow,
};
use workcell_testkit::TempDir;

const MESSAGE: &str = "event log for this run cannot be read";

/// A kind that no build knows. It must never reach a status.
const BAD_KIND: &str = "kind-from-another-build";

/// A row that `EventLog::events` cannot read.
#[derive(Clone, Copy)]
struct BadRow {
    kind: &'static str,
    payload: &'static str,
}

const UNKNOWN_KIND: BadRow = BadRow {
    kind: BAD_KIND,
    payload: "{}",
};

const PAYLOAD_NOT_JSON: BadRow = BadRow {
    kind: "run_completed",
    payload: "not json",
};

type Registry = RunRegistry<LocalEngine<FakeExecutor>>;

/// A log on a database file of its own, with a second connection for what the log cannot write.
struct Fixture {
    log: EventLog,
    registry: Registry,
    raw: rusqlite::Connection,
    _dir: TempDir,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let dir = TempDir::new(tag);
        let path = dir.join("log.sqlite3");
        let log = EventLog::open(&path).unwrap();
        let engine = LocalEngine::new(log.clone(), FakeExecutor::new());
        Self {
            registry: RunRegistry::new(Arc::new(engine), log.clone()),
            raw: rusqlite::Connection::open(&path).unwrap(),
            log,
            _dir: dir,
        }
    }

    async fn complete(&self, run_id: &str) {
        self.registry
            .start(run_id.to_owned(), workflow(), json!({}))
            .await
            .unwrap();
        self.registry.wait(run_id).await;
    }

    /// A run with a real `run_started` and nothing after it, as a stopped server leaves one.
    fn interrupted(&self, run_id: &str) {
        let workflow = serde_json::to_value(workflow()).unwrap();
        self.log
            .append(&NewEvent {
                run_id: run_id.to_owned(),
                step_path: None,
                attempt: None,
                kind: EventKind::RunStarted,
                payload: json!({"workflow": workflow, "input": {}}),
            })
            .unwrap();
    }

    /// A run with a real `run_started` and then `row`.
    fn unreadable(&self, run_id: &str, row: BadRow) {
        self.interrupted(run_id);
        self.raw
            .execute(
                "INSERT INTO events (run_id, kind, payload, at) VALUES (?1, ?2, ?3, 'x')",
                [run_id, row.kind, row.payload],
            )
            .unwrap();
    }

    fn rows(&self) -> i64 {
        self.raw
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .unwrap()
    }

    fn rows_of(&self, run_id: &str) -> i64 {
        self.raw
            .query_row(
                "SELECT COUNT(*) FROM events WHERE run_id = ?1",
                [run_id],
                |row| row.get(0),
            )
            .unwrap()
    }

    async fn assert_completed(&self, run_id: &str) {
        self.registry.wait(run_id).await;
        let status = self.registry.status(run_id).await.unwrap().unwrap();
        assert_eq!(status.state, RunPhase::Completed);
    }
}

fn workflow() -> Workflow {
    steps(&["a"])
}

fn same(name: &str) -> Option<Workflow> {
    (name == "t").then(workflow)
}

async fn assert_listed_as_failed_between_healthy_runs(tag: &str, row: BadRow) {
    let fixture = Fixture::new(tag);
    fixture.complete("first").await;
    fixture.unreadable("bad", row);
    fixture.complete("last").await;

    let listed = fixture.registry.list().await.unwrap();

    let states: Vec<_> = listed
        .iter()
        .map(|s| (s.run_id.as_str(), s.state))
        .collect();
    assert_eq!(
        states,
        [
            ("first", RunPhase::Completed),
            ("bad", RunPhase::Failed),
            ("last", RunPhase::Completed),
        ]
    );
    assert_eq!(listed[1].error.as_ref().unwrap().message, MESSAGE);
    assert!(!format!("{listed:?}").contains(BAD_KIND));
    for healthy in [&listed[0], &listed[2]] {
        let alone = fixture.registry.status(&healthy.run_id).await.unwrap();
        assert_eq!(alone.as_ref(), Some(healthy));
    }
}

#[tokio::test]
async fn list_reports_a_run_with_an_unknown_event_kind_as_failed_and_keeps_the_others() {
    assert_listed_as_failed_between_healthy_runs("unreadable-list-kind", UNKNOWN_KIND).await;
}

#[tokio::test]
async fn list_reports_a_run_with_a_payload_that_is_not_json_as_failed_and_keeps_the_others() {
    assert_listed_as_failed_between_healthy_runs("unreadable-list-json", PAYLOAD_NOT_JSON).await;
}

#[tokio::test]
async fn status_of_an_unreadable_run_is_an_error() {
    let fixture = Fixture::new("unreadable-status");
    fixture.unreadable("bad", UNKNOWN_KIND);

    assert!(fixture.registry.status("bad").await.is_err());
}

#[tokio::test]
async fn start_refuses_the_id_of_an_unreadable_run_and_writes_nothing() {
    let fixture = Fixture::new("unreadable-start");
    fixture.unreadable("bad", UNKNOWN_KIND);
    let rows = fixture.rows();

    let started = fixture
        .registry
        .start("bad".to_owned(), workflow(), json!({}))
        .await;

    assert!(matches!(started, Err(StartError::AlreadyExists { .. })));
    assert_eq!(fixture.rows(), rows);
}

#[tokio::test]
async fn rerun_of_an_unreadable_run_fails_on_the_event_log_and_frees_the_id() {
    let fixture = Fixture::new("unreadable-rerun");
    fixture.unreadable("bad", UNKNOWN_KIND);
    let rows = fixture.rows();

    // The second call would say the run is being checked if the first kept the id.
    for _ in 0..2 {
        let error = fixture.registry.rerun("bad", same).await.unwrap_err();
        assert!(matches!(error, RerunError::EventLog(_)), "{error:?}");
        assert_eq!(error.to_string(), "the event log failed");
        assert_eq!(fixture.rows(), rows);
    }
}

#[tokio::test]
async fn list_and_resume_fail_when_the_database_cannot_be_read() {
    let fixture = Fixture::new("unreadable-database");
    fixture.complete("first").await;
    fixture.raw.execute_batch("DROP TABLE events").unwrap();

    assert!(fixture.registry.list().await.is_err());
    assert!(fixture.registry.resume_interrupted(same).await.is_err());
}

#[tokio::test]
async fn list_and_resume_fail_when_the_events_of_a_listed_run_cannot_be_read() {
    let fixture = Fixture::new("unreadable-events-query");
    fixture.complete("first").await;
    // The run ids can still be read, so the failure comes from reading the events.
    fixture
        .raw
        .execute_batch("ALTER TABLE events DROP COLUMN at")
        .unwrap();
    assert_eq!(fixture.log.run_ids().unwrap(), ["first"]);

    assert!(fixture.registry.list().await.is_err());
    assert!(fixture.registry.resume_interrupted(same).await.is_err());
}

#[tokio::test]
async fn resume_skips_an_unreadable_run_and_resumes_the_healthy_run_after_it() {
    let fixture = Fixture::new("unreadable-resume-skip");
    fixture.unreadable("bad", UNKNOWN_KIND);
    fixture.interrupted("healthy");
    let bad_rows = fixture.rows_of("bad");

    // The second start reports the unreadable run again, since nothing was written for it.
    for resumed in [&["healthy"][..], &[]] {
        let report = fixture.registry.resume_interrupted(same).await.unwrap();

        assert_eq!(report.resumed, resumed);
        assert_eq!(report.failed.len(), 1, "{:?}", report.failed);
        assert_eq!(report.failed[0].run_id, "bad");
        assert!(report.failed[0].message.starts_with("could not resume"));
        fixture.assert_completed("healthy").await;
        assert_eq!(fixture.rows_of("bad"), bad_rows);
    }
}

#[tokio::test]
async fn resume_takes_up_a_skipped_run_once_its_rows_can_be_read() {
    let fixture = Fixture::new("unreadable-resume-later");
    fixture.unreadable("bad", UNKNOWN_KIND);
    let report = fixture.registry.resume_interrupted(same).await.unwrap();
    assert!(report.resumed.is_empty(), "{:?}", report.resumed);

    // Stands in for a build that can read the row.
    let deleted = fixture
        .raw
        .execute("DELETE FROM events WHERE kind = ?1", [BAD_KIND])
        .unwrap();
    assert_eq!(deleted, 1);
    let report = fixture.registry.resume_interrupted(same).await.unwrap();

    assert_eq!(report.resumed, ["bad"]);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    fixture.assert_completed("bad").await;
}

#[tokio::test]
async fn list_reports_a_run_with_a_blob_payload_as_failed_and_keeps_the_others() {
    let fixture = Fixture::new("unreadable-list-blob");
    fixture.complete("healthy").await;
    fixture.unreadable(
        "bad",
        BadRow {
            kind: "run_completed",
            payload: "{}",
        },
    );
    let changed = fixture
        .raw
        .execute(
            "UPDATE events SET payload = CAST(payload AS BLOB)
             WHERE run_id = 'bad' AND kind = 'run_completed'",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);

    let listed = fixture.registry.list().await.unwrap();

    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].run_id, "healthy");
    assert_eq!(listed[0].state, RunPhase::Completed);
    assert_eq!(listed[1].run_id, "bad");
    assert_eq!(listed[1].state, RunPhase::Failed);
    assert_eq!(listed[1].error.as_ref().unwrap().message, MESSAGE);
}
