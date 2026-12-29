//! The append-only SQLite event log. See docs/adr/0007-own-minimal-workflow-engine.md.
//!
//! The log is the single source of truth for a run: state is derived by folding events, and there
//! is no state table. The API is synchronous; the engine bridges to async itself.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OpenFlags, params};
use thiserror::Error;

/// The schema version this build writes and accepts.
const SCHEMA_VERSION: i64 = 1;

/// How long a statement waits for a lock held by another connection.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

const SCHEMA: &str = "
CREATE TABLE events (
    seq       INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id    TEXT NOT NULL,
    step_path TEXT,
    attempt   INTEGER,
    kind      TEXT NOT NULL,
    payload   TEXT NOT NULL,
    at        TEXT NOT NULL
);
CREATE INDEX events_run_id_seq ON events (run_id, seq);
";

/// What happened. Stored as `snake_case` text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
    /// A run began.
    RunStarted,
    /// A step attempt began.
    StepStarted,
    /// A step attempt finished successfully.
    StepCompleted,
    /// A step attempt failed.
    StepFailed,
    /// A step was passed over without running. Not an attempt; it carries attempt 0.
    StepSkipped,
    /// A run finished successfully.
    RunCompleted,
    /// A run failed.
    RunFailed,
    /// The harness session was created or resumed. Emitted by an executor.
    SessionStarted,
    /// A prompt was sent to the harness. Emitted by an executor.
    PromptSent,
    /// The permission policy answered a tool-call request. Emitted by an executor.
    PermissionDecided,
    /// A tool call appeared without a preceding permission request. Emitted by an executor.
    ToolCallUnasked,
    /// The harness turn ended. Emitted by an executor.
    TurnEnded,
    /// A `try` caught a failed step. Written by the engine on the `try` task's path, with the
    /// attempt number of the guarded list that failed.
    ErrorCaught,
    /// A failed run was asked to run again. Written by the registry.
    RunRerun,
}

impl EventKind {
    /// The text stored in the `kind` column.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RunStarted => "run_started",
            Self::StepStarted => "step_started",
            Self::StepCompleted => "step_completed",
            Self::StepFailed => "step_failed",
            Self::StepSkipped => "step_skipped",
            Self::RunCompleted => "run_completed",
            Self::RunFailed => "run_failed",
            Self::SessionStarted => "session_started",
            Self::PromptSent => "prompt_sent",
            Self::PermissionDecided => "permission_decided",
            Self::ToolCallUnasked => "tool_call_unasked",
            Self::TurnEnded => "turn_ended",
            Self::ErrorCaught => "error_caught",
            Self::RunRerun => "run_rerun",
        }
    }

    /// Parse the stored text.
    ///
    /// # Errors
    ///
    /// Returns [`EventLogError::UnknownKind`] when `text` is not a stored kind name.
    pub fn parse(text: &str) -> Result<Self, EventLogError> {
        Ok(match text {
            "run_started" => Self::RunStarted,
            "step_started" => Self::StepStarted,
            "step_completed" => Self::StepCompleted,
            "step_failed" => Self::StepFailed,
            "step_skipped" => Self::StepSkipped,
            "run_completed" => Self::RunCompleted,
            "run_failed" => Self::RunFailed,
            "session_started" => Self::SessionStarted,
            "prompt_sent" => Self::PromptSent,
            "permission_decided" => Self::PermissionDecided,
            "tool_call_unasked" => Self::ToolCallUnasked,
            "turn_ended" => Self::TurnEnded,
            "error_caught" => Self::ErrorCaught,
            "run_rerun" => Self::RunRerun,
            other => return Err(EventLogError::UnknownKind(other.to_owned())),
        })
    }

    /// True for the ACP activity kinds, which an executor emits through `StepEvents`.
    #[must_use]
    pub fn is_acp_activity(self) -> bool {
        matches!(
            self,
            Self::SessionStarted
                | Self::PromptSent
                | Self::PermissionDecided
                | Self::ToolCallUnasked
                | Self::TurnEnded
        )
    }

    /// True for events about one step attempt, which carry a step path and an attempt number.
    #[must_use]
    pub fn is_step_event(self) -> bool {
        matches!(
            self,
            Self::StepStarted
                | Self::StepCompleted
                | Self::StepFailed
                | Self::StepSkipped
                | Self::ErrorCaught
        ) || self.is_acp_activity()
    }
}

/// Why an event log operation failed.
#[derive(Debug, Error)]
pub enum EventLogError {
    /// SQLite reported an error.
    #[error("event log database error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// A payload could not be encoded or decoded as JSON.
    #[error("event log payload error: {0}")]
    Json(#[from] serde_json::Error),

    /// The database has a schema version this build does not understand.
    #[error("unsupported event log schema version {found} (this build supports 0 and 1)")]
    UnsupportedSchemaVersion {
        /// The `user_version` found in the database.
        found: i64,
    },

    /// The database has no schema version but already holds tables, so it is not an event log.
    #[error("the database is not an event log: it has no schema version but already has tables")]
    NotAnEventLog,

    /// The `kind` column holds text that is not a known event kind.
    #[error("unknown event kind `{0}` in the event log")]
    UnknownKind(String),

    /// A step event lacks its step path or attempt, or a run event carries one.
    #[error("{kind} event {problem}", kind = .kind.as_str())]
    InvalidEvent {
        /// The kind of the rejected event.
        kind: EventKind,
        /// What is wrong with it.
        problem: &'static str,
    },

    /// Another thread panicked while holding the database lock.
    #[error("event log lock is poisoned")]
    Poisoned,

    /// A stored number is outside the range of its Rust type.
    #[error("event log value out of range in column `{column}`")]
    OutOfRange {
        /// The column holding the value.
        column: &'static str,
    },
}

impl EventLogError {
    /// True when the error is about one stored row and not the database.
    ///
    /// Such a row, for instance one with a kind of a newer build, spoils only its own run, so a
    /// reader of many runs can report that run and go on. Any other error may affect every run
    /// and must not be passed over.
    pub(crate) fn is_row_error(&self) -> bool {
        match self {
            Self::UnknownKind(_) | Self::Json(_) | Self::OutOfRange { .. } => true,
            Self::Sqlite(error) => matches!(
                error,
                rusqlite::Error::InvalidColumnType(..)
                    | rusqlite::Error::FromSqlConversionFailure(..)
                    | rusqlite::Error::IntegralValueOutOfRange(..)
                    | rusqlite::Error::Utf8Error(..)
            ),
            Self::UnsupportedSchemaVersion { .. }
            | Self::NotAnEventLog
            | Self::InvalidEvent { .. }
            | Self::Poisoned => false,
        }
    }
}

/// An event to append. The log assigns `seq` and `at`.
#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    /// The run the event belongs to.
    pub run_id: String,
    /// The step, such as `/do/0/build`. `None` for run events.
    pub step_path: Option<String>,
    /// 1-based attempt number. `None` for run events.
    pub attempt: Option<u32>,
    /// What happened.
    pub kind: EventKind,
    /// Event details.
    pub payload: serde_json::Value,
}

/// An event as stored in the log.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Position in the log, increasing.
    pub seq: u64,
    /// The run the event belongs to.
    pub run_id: String,
    /// The step, such as `/do/0/build`. `None` for run events.
    pub step_path: Option<String>,
    /// 1-based attempt number. `None` for run events.
    pub attempt: Option<u32>,
    /// What happened.
    pub kind: EventKind,
    /// Event details.
    pub payload: serde_json::Value,
    /// When SQLite recorded it: UTC, RFC 3339 with milliseconds.
    pub at: String,
}

/// A handle to the event log. Cloning is cheap and clones share one connection.
#[derive(Debug, Clone)]
pub struct EventLog {
    conn: Arc<Mutex<Connection>>,
}

impl EventLog {
    /// Open the log at `path`, creating the file and schema when the database is fresh.
    ///
    /// The connection uses the write-ahead log, full synchronous writes and a busy timeout of
    /// five seconds, so status reads can run while a run writes. If the file system cannot do
    /// WAL, SQLite keeps its own journal mode and the other settings still apply.
    ///
    /// # Errors
    ///
    /// Returns an [`EventLogError`] when the file cannot be opened or initialised, holds a
    /// schema this build does not know, or is a database that is not an event log
    /// ([`EventLogError::NotAnEventLog`]).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, EventLogError> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        Self::init(conn)
    }

    /// Open an existing log for reading only, such as one another process is writing. No database
    /// is created, no journal mode or schema is changed, and [`EventLog::append`] fails.
    ///
    /// The files beside the database are another matter: the log is in WAL mode, and reading one
    /// whose writer has closed creates its `-wal` and `-shm` files. The caller must therefore run
    /// as the uid that owns the database, or the files it leaves can lock the writer out.
    ///
    /// # Errors
    ///
    /// Returns an [`EventLogError`] when the file cannot be opened, holds a schema this build does
    /// not know, or has no schema ([`EventLogError::NotAnEventLog`]).
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self, EventLogError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match version {
            SCHEMA_VERSION => Ok(Self {
                conn: Arc::new(Mutex::new(conn)),
            }),
            0 => Err(EventLogError::NotAnEventLog),
            found => Err(EventLogError::UnsupportedSchemaVersion { found }),
        }
    }

    /// Open a log that lives only in memory.
    ///
    /// # Errors
    ///
    /// Returns an [`EventLogError`] when the log cannot be initialised.
    pub fn open_in_memory() -> Result<Self, EventLogError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, EventLogError> {
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match version {
            0 => {
                let tables: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
                    [],
                    |row| row.get(0),
                )?;
                if tables > 0 {
                    return Err(EventLogError::NotAnEventLog);
                }
                conn.execute_batch(&format!(
                    "BEGIN; {SCHEMA} PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"
                ))?;
            }
            SCHEMA_VERSION => {}
            found => return Err(EventLogError::UnsupportedSchemaVersion { found }),
        }
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, EventLogError> {
        self.conn.lock().map_err(|_| EventLogError::Poisoned)
    }

    /// Append an event and return its `seq`.
    ///
    /// Step events (`step_*`) must carry both `step_path` and `attempt`; run events must carry
    /// neither.
    ///
    /// # Errors
    ///
    /// Returns [`EventLogError::InvalidEvent`] when the step fields do not match the kind, or an
    /// [`EventLogError`] when the database write fails.
    pub fn append(&self, event: &NewEvent) -> Result<u64, EventLogError> {
        let has_step = event.step_path.is_some();
        let has_attempt = event.attempt.is_some();
        let problem = if event.kind.is_step_event() {
            (!(has_step && has_attempt)).then_some("needs both a step path and an attempt")
        } else {
            (has_step || has_attempt).then_some("must not carry a step path or an attempt")
        };
        if let Some(problem) = problem {
            return Err(EventLogError::InvalidEvent {
                kind: event.kind,
                problem,
            });
        }
        let payload = serde_json::to_string(&event.payload)?;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO events (run_id, step_path, attempt, kind, payload, at)
             VALUES (?1, ?2, ?3, ?4, ?5, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
            params![
                event.run_id,
                event.step_path,
                event.attempt,
                event.kind.as_str(),
                payload
            ],
        )?;
        u64::try_from(conn.last_insert_rowid())
            .map_err(|_| EventLogError::OutOfRange { column: "seq" })
    }

    /// The ids of all runs in the log, ordered by their first event.
    ///
    /// # Errors
    ///
    /// Returns an [`EventLogError`] when the database read fails.
    pub fn run_ids(&self) -> Result<Vec<String>, EventLogError> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT run_id FROM events GROUP BY run_id ORDER BY MIN(seq)")?;
        Ok(stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?)
    }

    /// Whether the log holds any event of `run_id`.
    ///
    /// # Errors
    ///
    /// Returns an [`EventLogError`] when the database read fails.
    pub fn run_exists(&self, run_id: &str) -> Result<bool, EventLogError> {
        let conn = self.lock()?;
        Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE run_id = ?1)",
            [run_id],
            |row| row.get(0),
        )?)
    }

    /// All events of one run, in `seq` order.
    ///
    /// # Errors
    ///
    /// Returns an [`EventLogError`] when the database read fails or a stored row is invalid.
    pub fn events(&self, run_id: &str) -> Result<Vec<Event>, EventLogError> {
        type Raw = (
            i64,
            String,
            Option<String>,
            Option<i64>,
            String,
            String,
            String,
        );
        let raw: Vec<Raw> = {
            let conn = self.lock()?;
            let mut stmt = conn.prepare(
                "SELECT seq, run_id, step_path, attempt, kind, payload, at
                 FROM events WHERE run_id = ?1 ORDER BY seq",
            )?;
            stmt.query_map([run_id], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })?
            .collect::<Result<_, _>>()?
        };
        raw.into_iter()
            .map(|(seq, run_id, step_path, attempt, kind, payload, at)| {
                Ok(Event {
                    seq: u64::try_from(seq)
                        .map_err(|_| EventLogError::OutOfRange { column: "seq" })?,
                    run_id,
                    step_path,
                    attempt: attempt
                        .map(u32::try_from)
                        .transpose()
                        .map_err(|_| EventLogError::OutOfRange { column: "attempt" })?,
                    kind: EventKind::parse(&kind)?,
                    payload: serde_json::from_str(&payload)?,
                    at,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
