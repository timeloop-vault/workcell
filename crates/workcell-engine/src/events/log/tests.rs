use super::*;
use serde_json::json;

fn run_event(run_id: &str, kind: EventKind) -> NewEvent {
    NewEvent {
        run_id: run_id.to_owned(),
        step_path: None,
        attempt: None,
        kind,
        payload: json!({}),
    }
}

fn step_event(run_id: &str, kind: EventKind, attempt: u32) -> NewEvent {
    NewEvent {
        run_id: run_id.to_owned(),
        step_path: Some("/do/0/build".to_owned()),
        attempt: Some(attempt),
        kind,
        payload: json!({"note": "ok", "n": [1, 2]}),
    }
}

#[test]
fn append_then_read_back_in_order() {
    let log = EventLog::open_in_memory().unwrap();
    log.append(&run_event("r1", EventKind::RunStarted)).unwrap();
    log.append(&step_event("r1", EventKind::StepStarted, 1))
        .unwrap();
    log.append(&step_event("r1", EventKind::StepFailed, 1))
        .unwrap();
    log.append(&run_event("r1", EventKind::RunFailed)).unwrap();

    let events = log.events("r1").unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        [
            EventKind::RunStarted,
            EventKind::StepStarted,
            EventKind::StepFailed,
            EventKind::RunFailed
        ]
    );
    assert_eq!(events[0].step_path, None);
    assert_eq!(events[0].attempt, None);
    assert_eq!(events[1].step_path.as_deref(), Some("/do/0/build"));
    assert_eq!(events[1].attempt, Some(1));
    assert_eq!(events[1].run_id, "r1");
    assert_eq!(events[1].payload, json!({"note": "ok", "n": [1, 2]}));
}

#[test]
fn step_skipped_round_trips_with_attempt_zero() {
    assert_eq!(EventKind::StepSkipped.as_str(), "step_skipped");
    assert_eq!(
        EventKind::parse("step_skipped").unwrap(),
        EventKind::StepSkipped
    );
    assert!(EventKind::StepSkipped.is_step_event());
    let log = EventLog::open_in_memory().unwrap();
    let mut skipped = step_event("r1", EventKind::StepSkipped, 0);
    skipped.payload = json!({"reason": "condition"});
    log.append(&skipped).unwrap();
    let events = log.events("r1").unwrap();
    assert_eq!(events[0].kind, EventKind::StepSkipped);
    assert_eq!(events[0].attempt, Some(0));
    assert_eq!(events[0].payload, json!({"reason": "condition"}));
}

#[test]
fn runs_do_not_mix() {
    let log = EventLog::open_in_memory().unwrap();
    log.append(&run_event("a", EventKind::RunStarted)).unwrap();
    log.append(&run_event("b", EventKind::RunStarted)).unwrap();
    log.append(&run_event("a", EventKind::RunCompleted))
        .unwrap();
    assert_eq!(log.events("a").unwrap().len(), 2);
    assert_eq!(log.events("b").unwrap().len(), 1);
    assert_eq!(log.events("c").unwrap(), Vec::<Event>::new());
}

#[test]
fn seq_increases() {
    let log = EventLog::open_in_memory().unwrap();
    let first = log.append(&run_event("a", EventKind::RunStarted)).unwrap();
    let second = log.append(&run_event("b", EventKind::RunStarted)).unwrap();
    assert!(second > first);
    let seqs: Vec<_> = log.events("a").unwrap().iter().map(|e| e.seq).collect();
    assert_eq!(seqs, [first]);
}

#[test]
fn at_is_utc_rfc3339_with_millis() {
    let log = EventLog::open_in_memory().unwrap();
    log.append(&run_event("a", EventKind::RunStarted)).unwrap();
    let at = log.events("a").unwrap().remove(0).at;
    // 2026-01-02T03:04:05.678Z
    let b = at.as_bytes();
    assert_eq!(at.len(), 24, "{at}");
    assert!(at.ends_with('Z'));
    for (i, c) in [
        (4, b'-'),
        (7, b'-'),
        (10, b'T'),
        (13, b':'),
        (16, b':'),
        (19, b'.'),
    ] {
        assert_eq!(b[i], c, "{at}");
    }
    let digits = [0..4, 5..7, 8..10, 11..13, 14..16, 17..19, 20..23];
    for r in digits {
        assert!(b[r].iter().all(u8::is_ascii_digit), "{at}");
    }
}

#[test]
fn step_and_run_field_rule_is_enforced() {
    let log = EventLog::open_in_memory().unwrap();
    let mut no_attempt = step_event("a", EventKind::StepStarted, 1);
    no_attempt.attempt = None;
    let mut no_path = step_event("a", EventKind::StepCompleted, 1);
    no_path.step_path = None;
    let mut run_with_path = run_event("a", EventKind::RunStarted);
    run_with_path.step_path = Some("/do/0/x".to_owned());
    let mut run_with_attempt = run_event("a", EventKind::RunCompleted);
    run_with_attempt.attempt = Some(1);
    for bad in [no_attempt, no_path, run_with_path, run_with_attempt] {
        assert!(matches!(
            log.append(&bad),
            Err(EventLogError::InvalidEvent { .. })
        ));
    }
    assert_eq!(log.events("a").unwrap(), Vec::<Event>::new());
}

/// A unique temp database path; the file is removed on drop, also when a test panics.
struct TempDb(std::path::PathBuf);

impl TempDb {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "workcell-event-log-{name}-{}.sqlite3",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        Self(path)
    }

    /// The file `SQLite` keeps beside the database under `suffix`.
    fn sidecar(&self, suffix: &str) -> std::path::PathBuf {
        let mut name = self.0.clone().into_os_string();
        name.push(suffix);
        name.into()
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.sidecar("-wal"));
        let _ = std::fs::remove_file(self.sidecar("-shm"));
    }
}

#[test]
fn file_backed_log_survives_reopen() {
    let db = TempDb::new("reopen");
    let first = {
        let log = EventLog::open(&db.0).unwrap();
        log.append(&run_event("a", EventKind::RunStarted)).unwrap()
    };
    let log = EventLog::open(&db.0).unwrap();
    let second = log
        .append(&run_event("a", EventKind::RunCompleted))
        .unwrap();
    let events = log.events("a").unwrap();
    drop(log);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].seq, first);
    assert_eq!(events[1].seq, second);
}

#[test]
fn read_only_reads_beside_a_writer_and_writes_nothing() {
    let db = TempDb::new("readonly");
    assert!(EventLog::open_read_only(&db.0).is_err());
    assert!(!db.0.exists(), "nothing is created");

    let writer = EventLog::open(&db.0).unwrap();
    writer
        .append(&run_event("a", EventKind::RunStarted))
        .unwrap();
    let reader = EventLog::open_read_only(&db.0).unwrap();
    assert_eq!(reader.events("a").unwrap().len(), 1);
    assert!(matches!(
        reader.append(&run_event("a", EventKind::RunCompleted)),
        Err(EventLogError::Sqlite(_))
    ));
    writer
        .append(&run_event("a", EventKind::RunCompleted))
        .unwrap();
    assert_eq!(reader.events("a").unwrap().len(), 2);
}

#[test]
fn read_only_reads_after_the_writer_closed() {
    let db = TempDb::new("readonly-closed");
    {
        let writer = EventLog::open(&db.0).unwrap();
        writer
            .append(&run_event("a", EventKind::RunStarted))
            .unwrap();
    }
    let wal = db.sidecar("-wal");
    assert!(!wal.exists(), "the closing writer removes its log");
    let reader = EventLog::open_read_only(&db.0).unwrap();
    assert_eq!(reader.events("a").unwrap().len(), 1);
    assert!(wal.exists() && db.sidecar("-shm").exists());
}

#[test]
fn read_only_refuses_a_database_without_the_schema() {
    let db = TempDb::new("readonly-empty");
    Connection::open(&db.0)
        .unwrap()
        .execute_batch("CREATE TABLE notes (id INTEGER PRIMARY KEY)")
        .unwrap();
    assert!(matches!(
        EventLog::open_read_only(&db.0),
        Err(EventLogError::NotAnEventLog)
    ));
}

#[test]
fn unsupported_user_version_is_rejected() {
    let db = TempDb::new("version");
    {
        let conn = Connection::open(&db.0).unwrap();
        conn.execute_batch("PRAGMA user_version = 7").unwrap();
    }
    let result = EventLog::open(&db.0);
    assert!(matches!(
        result,
        Err(EventLogError::UnsupportedSchemaVersion { found: 7 })
    ));
}

#[test]
fn foreign_database_is_refused_and_left_untouched() {
    let db = TempDb::new("foreign");
    {
        let conn = Connection::open(&db.0).unwrap();
        conn.execute_batch("CREATE TABLE notes (id INTEGER PRIMARY KEY)")
            .unwrap();
    }
    assert!(matches!(
        EventLog::open(&db.0),
        Err(EventLogError::NotAnEventLog)
    ));
    let conn = Connection::open(&db.0).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(tables, ["notes"]);
}

#[test]
fn unknown_kind_is_a_typed_error() {
    let log = EventLog::open_in_memory().unwrap();
    log.conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO events (run_id, kind, payload, at) VALUES ('a', 'bogus', '{}', 'x')",
            [],
        )
        .unwrap();
    assert!(matches!(
        log.events("a"),
        Err(EventLogError::UnknownKind(k)) if k == "bogus"
    ));
}

#[test]
fn event_log_is_send_sync_and_clones_share_state() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<EventLog>();
    let log = EventLog::open_in_memory().unwrap();
    let other = log.clone();
    other
        .append(&run_event("a", EventKind::RunStarted))
        .unwrap();
    assert_eq!(log.events("a").unwrap().len(), 1);
}

/// A database path that is removed, with its WAL side files, on drop.
struct TempFile(std::path::PathBuf);

impl TempFile {
    fn new(test: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "workcell-event-log-{test}-{}.sqlite3",
            std::process::id()
        ));
        let file = Self(path);
        file.remove();
        file
    }

    fn remove(&self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut name = self.0.clone().into_os_string();
            name.push(suffix);
            let _ = std::fs::remove_file(name);
        }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        self.remove();
    }
}

fn pragma<T: rusqlite::types::FromSql>(log: &EventLog, name: &str) -> T {
    log.conn
        .lock()
        .unwrap()
        .query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))
        .unwrap()
}

#[test]
fn file_log_uses_wal_full_sync_and_a_busy_timeout() {
    let file = TempFile::new("pragmas");
    let log = EventLog::open(&file.0).unwrap();
    assert_eq!(pragma::<String>(&log, "journal_mode"), "wal");
    assert_eq!(pragma::<i64>(&log, "synchronous"), 2);
    assert_eq!(pragma::<i64>(&log, "busy_timeout"), 5000);
    log.append(&run_event("a", EventKind::RunStarted)).unwrap();
    drop(log);

    // Reopening a log that is already in WAL mode works and keeps the data.
    let log = EventLog::open(&file.0).unwrap();
    assert_eq!(pragma::<String>(&log, "journal_mode"), "wal");
    assert_eq!(log.events("a").unwrap().len(), 1);
}

#[test]
fn in_memory_log_still_opens_and_works() {
    let log = EventLog::open_in_memory().unwrap();
    log.append(&run_event("a", EventKind::RunStarted)).unwrap();
    assert!(log.run_exists("a").unwrap());
}

#[test]
fn run_ids_are_ordered_by_first_event() {
    let log = EventLog::open_in_memory().unwrap();
    assert_eq!(log.run_ids().unwrap(), Vec::<String>::new());
    log.append(&run_event("second", EventKind::RunStarted))
        .unwrap();
    log.append(&run_event("first", EventKind::RunStarted))
        .unwrap();
    log.append(&run_event("second", EventKind::RunCompleted))
        .unwrap();
    log.append(&run_event("third", EventKind::RunStarted))
        .unwrap();
    log.append(&run_event("first", EventKind::RunFailed))
        .unwrap();
    assert_eq!(log.run_ids().unwrap(), ["second", "first", "third"]);
}

#[test]
fn run_exists_is_true_only_for_runs_with_events() {
    let log = EventLog::open_in_memory().unwrap();
    assert!(!log.run_exists("a").unwrap());
    log.append(&run_event("a", EventKind::RunStarted)).unwrap();
    assert!(log.run_exists("a").unwrap());
    assert!(!log.run_exists("b").unwrap());
    assert!(!log.run_exists("").unwrap());
}

#[test]
fn is_row_error_is_true_only_for_errors_about_one_stored_row() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    let read = |sql: &str| -> EventLogError {
        conn.query_row(sql, [], |row| row.get::<_, String>(0))
            .unwrap_err()
            .into()
    };
    let row_errors = [
        EventLogError::UnknownKind("x".to_owned()),
        serde_json::from_str::<serde_json::Value>("x")
            .unwrap_err()
            .into(),
        EventLogError::OutOfRange { column: "attempt" },
        // A BLOB, and text that is not UTF-8, where text is expected.
        read("SELECT X'00'"),
        read("SELECT CAST(X'FF' AS TEXT)"),
        rusqlite::Error::IntegralValueOutOfRange(0, -1).into(),
    ];
    for error in row_errors {
        assert!(error.is_row_error(), "{error:?}");
    }

    let other_errors = [
        read("SELECT kind FROM events"),
        EventLogError::Poisoned,
        EventLogError::NotAnEventLog,
        EventLogError::UnsupportedSchemaVersion { found: 2 },
        EventLogError::InvalidEvent {
            kind: EventKind::RunStarted,
            problem: "x",
        },
    ];
    for error in other_errors {
        assert!(!error.is_row_error(), "{error:?}");
    }
}
