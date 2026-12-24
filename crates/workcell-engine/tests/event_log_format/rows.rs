//! Raw access to event log database files with `rusqlite`, so that the tests see the stored text
//! and not what `EventLog` makes of it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use rusqlite::{Connection, types::Value as SqlValue};

const FIXTURE: &str = include_str!("../fixtures/event_log_v1.sql");

/// A temp directory of one test, removed with everything in it (the WAL files too) on drop.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(test: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "workcell-event-log-format-{test}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Create a database file in `dir` from the fixture.
pub(crate) fn fixture_db(dir: &TempDir) -> PathBuf {
    let path = dir.path("fixture.sqlite3");
    Connection::open(&path)
        .unwrap()
        .execute_batch(FIXTURE)
        .unwrap();
    path
}

/// One stored row, column by column.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    pub(crate) seq: i64,
    pub(crate) run_id: String,
    pub(crate) step_path: Option<String>,
    pub(crate) attempt: Option<i64>,
    pub(crate) kind: String,
    pub(crate) payload: String,
    pub(crate) at: String,
}

/// Every row of the database, in `seq` order.
pub(crate) fn all_rows(db: &Path) -> Vec<Row> {
    let conn = Connection::open(db).unwrap();
    let mut statement = conn
        .prepare(
            "SELECT seq, run_id, step_path, attempt, kind, payload, at FROM events ORDER BY seq",
        )
        .unwrap();
    statement
        .query_map([], |row| {
            Ok(Row {
                seq: row.get(0)?,
                run_id: row.get(1)?,
                step_path: row.get(2)?,
                attempt: row.get(3)?,
                kind: row.get(4)?,
                payload: row.get(5)?,
                at: row.get(6)?,
            })
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The rows of one run, in `seq` order.
pub(crate) fn run_rows(db: &Path, run_id: &str) -> Vec<Row> {
    let mut rows = all_rows(db);
    rows.retain(|row| row.run_id == run_id);
    rows
}

/// The schema objects with their SQL text, and `user_version`.
pub(crate) fn schema(db: &Path) -> (Vec<Vec<SqlValue>>, i64) {
    let conn = Connection::open(db).unwrap();
    let mut statement = conn
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name")
        .unwrap();
    let objects = statement
        .query_map([], |row| (0..4).map(|column| row.get(column)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let version = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    (objects, version)
}

/// Compare the rows of one run in `fresh` with those of the fixture, ignoring `seq` and `at`.
pub(crate) fn assert_matches_fixture(dir: &TempDir, fresh: &Path, run_id: &str) {
    let expected = run_rows(&fixture_db(dir), run_id);
    let actual = run_rows(fresh, run_id);
    assert!(!expected.is_empty(), "the fixture has no run `{run_id}`");
    let pinned = |row: &Row| Row {
        seq: 0,
        at: String::new(),
        ..row.clone()
    };
    for index in 0..expected.len().max(actual.len()) {
        let want = expected.get(index).map(pinned);
        let got = actual.get(index).map(pinned);
        assert!(
            want == got,
            "run `{run_id}`, row {index} differs\nexpected: {want:#?}\nactual: {got:#?}"
        );
    }
}
