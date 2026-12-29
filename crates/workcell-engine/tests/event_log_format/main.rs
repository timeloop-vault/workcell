//! Pins the rows the engine stores today against `tests/fixtures/event_log_v1.sql`, recorded from
//! real engine output. The fixture stands for databases that already exist: a change that makes a
//! test here fail changes what old logs hold.

#[path = "../common/mod.rs"]
mod common;

mod acp_rows;
mod engine_rows;
mod http_rows;
mod other_writers;
mod replay;
mod rows;

use std::collections::BTreeSet;

use workcell_engine::{EventKind, EventLog};

use rows::TempDir;

/// Takes each kind and its stored name once. The `match` has no wildcard, so a new `EventKind`
/// variant does not compile until it is listed here.
macro_rules! kinds {
    ($($variant:ident => $name:literal,)+) => {
        const KINDS: &[(EventKind, &str)] = &[$((EventKind::$variant, $name)),+];

        fn listed_name(kind: EventKind) -> &'static str {
            match kind {
                $(EventKind::$variant => $name,)+
            }
        }
    };
}

kinds! {
    RunStarted => "run_started",
    StepStarted => "step_started",
    StepCompleted => "step_completed",
    StepFailed => "step_failed",
    StepSkipped => "step_skipped",
    RunCompleted => "run_completed",
    RunFailed => "run_failed",
    SessionStarted => "session_started",
    PromptSent => "prompt_sent",
    PermissionDecided => "permission_decided",
    ToolCallUnasked => "tool_call_unasked",
    TurnEnded => "turn_ended",
    ErrorCaught => "error_caught",
    RunRerun => "run_rerun",
}

#[test]
fn a_new_database_has_the_schema_of_the_fixture() {
    let dir = TempDir::new("schema");
    let fresh = dir.path("fresh.sqlite3");
    EventLog::open(&fresh).unwrap();
    let fixture = rows::fixture_db(&dir);
    assert_eq!(rows::schema(&fresh), rows::schema(&fixture));
}

#[test]
fn every_kind_is_stored_under_its_listed_name() {
    for &(kind, name) in KINDS {
        assert_eq!(listed_name(kind), name);
        assert_eq!(kind.as_str(), name);
        assert_eq!(EventKind::parse(name).unwrap(), kind);
    }
}

#[test]
fn every_kind_has_a_fixture_row() {
    let dir = TempDir::new("kinds");
    let stored: BTreeSet<String> = rows::all_rows(&rows::fixture_db(&dir))
        .into_iter()
        .map(|row| row.kind)
        .collect();
    let missing: Vec<&str> = KINDS
        .iter()
        .map(|&(_, name)| name)
        .filter(|name| !stored.contains(*name))
        .collect();
    assert_eq!(missing, Vec::<&str>::new(), "kinds without a fixture row");
}
