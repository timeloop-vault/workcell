//! Opens the fixture as an existing database and checks what each reader makes of its rows.

use std::fmt::Write as _;
use std::path::Path;

use rusqlite::Connection;
use serde_json::{Value, json};
use workcell_engine::acp::{DeniedRequest, ResumePlan, TurnRecord, resume_plan};
use workcell_engine::{Engine, EventLog, LocalEngine, RunOutcome, RunStatus, Workflow};

use crate::acp_rows::{NARROW_RUN, RESUME_RUN, TURN_RUN, narrowed_workflow, workflow};
use crate::common::FakeExecutor;
use crate::engine_rows::{self as runs, Scenario};
use crate::rows::{self, TempDir};

/// Per run: phase, start and end (milliseconds of `at`), then the run failure, if any. Per step:
/// path below `/do`, phase, attempts, then the skip reason or the error, if any.
const STATUS: &str = r#"
agent-outputs Completed 001-006 | 0/text Completed 1 | 1/object Completed 1
skip-condition Completed 007-011 | 0/gated Skipped 0 Condition | 1/last Completed 1
skip-jumped Completed 012-018 | 0/first Completed 1 | 1/middle Skipped 0 Jumped | 2/last Completed 1
skip-exited Completed 019-025 | 0/group/do/0/one Completed 1 | 0/group/do/1/two Skipped 0 Exited | 1/after Completed 1
skip-ended Completed 026-030 | 0/first Completed 1 | 1/never Skipped 0 Ended
switch-hit Completed 031-039 | 0/values Completed 1 | 1/route Completed 1 | 2/middle Skipped 0 Jumped | 3/last Completed 1
switch-no-case Completed 040-049 | 0/values Completed 1 | 1/route Completed 1 | 2/middle Completed 1 | 3/last Completed 1
wait Completed 050-055 | 0/parts Completed 1 | 1/iso Completed 1
for Completed 056-061 | 0/rounds/for/0/do/0/body Completed 1 | 0/rounds/for/1/do/0/body Completed 1
for-while Completed 062-065 | 0/rounds/for/0/do/0/body Completed 1
loop-cap Failed 066-071 /do/0/rounds: loop cap reached: /do/0/rounds ran 1 passes and `while` is still true | 0/rounds/for/0/do/0/body Completed 1 | 0/rounds Failed 1 loop cap reached: /do/0/rounds ran 1 passes and `while` is still true
broken-for-in Failed 072-075 /do/0/rounds: /do/0/rounds: `for.in` must yield an array | 0/rounds Failed 1 /do/0/rounds: `for.in` must yield an array
broken-if Failed 076-079 /do/0/gated: /do/0/gated: `if` expression `1 + "a"` failed: cannot calculate with these values | 0/gated Failed 1 /do/0/gated: `if` expression `1 + "a"` failed: cannot calculate with these values
broken-container-output Failed 080-085 /do/0/group: /do/0/group: expression in `output.as`: expression `1 + "a"` failed: cannot calculate with these values | 0/group/do/0/inner Completed 1 | 0/group Failed 1 /do/0/group: expression in `output.as`: expression `1 + "a"` failed: cannot calculate with these values
broken-container-input Failed 086-089 /do/0/group: /do/0/group: expression in `input.from`: expression `1 + "a"` failed: cannot calculate with these values | 0/group Failed 1 /do/0/group: expression in `input.from`: expression `1 + "a"` failed: cannot calculate with these values
broken-workflow-input Failed 090-091 -: expression in `input.from`: expression `1 + "a"` failed: cannot calculate with these values
broken-workflow-output Failed 092-095 -: workflow expression in `output.as`: expression `1 + "a"` failed: cannot calculate with these values | 0/one Completed 1
fail-failed Failed 096-099 /do/0/work: it broke | 0/work Failed 1 it broke
fail-denied Failed 100-103 /do/0/work: not allowed | 0/work Failed 1 not allowed
fail-cancelled Failed 104-107 /do/0/work: stopped | 0/work Failed 1 stopped
fail-timed-out Failed 108-111 /do/0/work: too slow | 0/work Failed 1 too slow
try-retry Completed 112-118 | 0/guard/try/0/do/0/work Failed 1 flaked once | 0/guard/try/1/do/0/work Completed 1
try-catch-denied Completed 119-125 | 0/guard/try/0/do/0/work Failed 1 not allowed | 0/guard/catch/do/0/recover Completed 1
try-catch-timeout Completed 126-132 | 0/guard/try/0/do/0/work Failed 1 too slow | 0/guard/catch/do/0/recover Completed 1
try-catch-expression Completed 133-139 | 0/guard/try/0/do/0/work Failed 1 expression in `with.prompt`: expression `1 + "a"` failed: cannot calculate with these values | 0/guard/catch/do/0/recover Completed 1
resume-refused Failed 140-142 -: could not resume: no workflow named `t` is available | 0/work Running 1
command Completed 143-146 | 0/greet Completed 1
acp-turn Completed 147-159 | 0/work Completed 1
acp-resume Completed 160-180 | 0/work Completed 3
optional-fields Completed 181-187 | 0/guard/try/0/do/0/work Failed 1 flaked once | 0/guard/try/1/do/0/work Completed 1
command-forge Completed 188-191 | 0/fetch Completed 1
acp-narrow Completed 192-199 | 0/work Completed 1
http-completed Completed 200-203 | 0/open Completed 1
http-status Failed 204-207 /do/0/open: the call was answered with status 422: no such branch | 0/open Failed 1 the call was answered with status 422: no such branch
http-unknown Failed 208-211 /do/0/open: the connection failed before a response arrived | 0/open Failed 1 the connection failed before a response arrived
http-interrupted Failed 212-215 /do/0/open: the engine stopped while the call was in flight; its outcome is unknown and it is not sent again | 0/open Failed 1 the engine stopped while the call was in flight; its outcome is unknown and it is not sent again
rerun Completed 216-223 | 0/work Completed 2
"#;

fn stored_output(db: &Path, run_id: &str) -> Option<Value> {
    let rows = rows::run_rows(db, run_id);
    let row = rows.iter().rfind(|row| row.kind == "run_completed")?;
    Some(serde_json::from_str::<Value>(&row.payload).unwrap()["output"].clone())
}

fn summary(status: &RunStatus) -> String {
    let ms = |at: &Option<String>| at.as_deref().unwrap()[20..23].to_owned();
    let (start, end) = (ms(&status.started_at), ms(&status.ended_at));
    let mut line = format!("{} {:?} {start}-{end}", status.run_id, status.state);
    if let Some(failure) = &status.error {
        let path = failure.step_path.as_deref().unwrap_or("-");
        write!(line, " {path}: {}", failure.message).unwrap();
    }
    for step in &status.steps {
        let path = step.step_path.strip_prefix("/do/").unwrap();
        write!(line, " | {path} {:?} {}", step.state, step.attempts).unwrap();
        let reason = step.skip_reason.map(|reason| format!("{reason:?}"));
        for note in reason.iter().chain(&step.error) {
            write!(line, " {note}").unwrap();
        }
    }
    line
}

#[test]
fn every_stored_run_has_the_expected_status() {
    let dir = TempDir::new("status");
    let db = rows::fixture_db(&dir);
    let log = EventLog::open(&db).unwrap();
    let mut lines = String::from("\n");
    for run_id in log.run_ids().unwrap() {
        let status = RunStatus::from_events(&run_id, &log.events(&run_id).unwrap()).unwrap();
        assert_eq!(status.workflow.as_deref(), Some("t"), "{run_id}");
        assert_eq!(status.output, stored_output(&db, &run_id), "{run_id}");
        assert_eq!(status.reruns, u32::from(run_id == "rerun"), "{run_id}");
        lines = lines + &summary(&status) + "\n";
    }
    assert_eq!(lines, STATUS);
}

/// The rerun must end with the recorded output and the fixture's rows, calling only `calls`.
async fn rerun(db: &Path, s: Scenario, calls: &[&str]) {
    let exec = FakeExecutor::new();
    let engine = LocalEngine::new(EventLog::open(db).unwrap(), exec.clone());
    let outcome = engine.run(s.run_id, &s.workflow, s.input).await.unwrap();
    rows::assert_matches_fixture(&TempDir::new("want"), db, s.run_id);
    let output = stored_output(db, s.run_id).unwrap();
    assert_eq!(outcome, RunOutcome::Completed { output }, "{}", s.run_id);
    assert_eq!(exec.call_names(), calls, "{}", s.run_id);
}

#[tokio::test]
async fn a_finished_run_is_returned_from_the_log() {
    let acp = |run_id, build: fn(&Path) -> Workflow| Scenario {
        run_id,
        workflow: build(Path::new("/example/rig/work")),
        input: json!({}),
        exec: FakeExecutor::new(),
    };
    for scenario in [
        runs::agent_outputs(),
        runs::skipped_by_condition(),
        runs::skipped_by_jump(),
        runs::skipped_by_exit(),
        runs::skipped_by_end(),
        runs::switch_hit(),
        runs::switch_no_case(),
        runs::waits(),
        runs::for_loop(),
        runs::for_while(),
        runs::retried(),
        runs::caught_denied(),
        runs::caught_expression(),
        runs::optional_fields(),
        acp(TURN_RUN, workflow),
        acp(RESUME_RUN, workflow),
        acp(NARROW_RUN, narrowed_workflow),
    ] {
        rerun(&rows::fixture_db(&TempDir::new("finished")), scenario, &[]).await;
    }
}

#[tokio::test]
async fn an_interrupted_run_resumes_from_the_stored_rows() {
    // Each run is cut after the row `last`.
    let cases: [(Scenario, i64, &[&str]); 8] = [
        (runs::agent_outputs(), 5, &[]),
        (runs::switch_no_case(), 42, &["middle", "last"]),
        // Cut after the stored decision, `"case": null`.
        (runs::switch_no_case(), 44, &["middle", "last"]),
        (runs::switch_hit(), 35, &["last"]),
        (runs::switch_hit(), 36, &["last"]),
        (runs::skipped_by_condition(), 8, &["last"]),
        (runs::retried(), 115, &["work"]),
        (runs::caught_denied(), 122, &[]),
    ];
    for (scenario, last, calls) in cases {
        let dir = TempDir::new("resume");
        let db = rows::fixture_db(&dir);
        Connection::open(&db)
            .unwrap()
            .execute("DELETE FROM events WHERE seq > ?1", [last])
            .unwrap();
        rerun(&db, scenario, calls).await;
    }
}

#[test]
fn the_resume_plan_is_read_from_the_stored_acp_rows() {
    let dir = TempDir::new("plan");
    let log = EventLog::open(rows::fixture_db(&dir)).unwrap();
    let plan = |run_id, before| {
        let mut events = log.events(run_id).unwrap();
        events.retain(|event| event.seq < before);
        resume_plan(&events).unwrap()
    };
    let denied = |kind: Option<&str>, title: &str| DeniedRequest {
        kind: kind.map(str::to_owned),
        title: title.to_owned(),
    };
    let record = TurnRecord {
        stop_reason: "end_turn".to_owned(),
        text: "done".to_owned(),
        denied: vec![
            denied(Some("execute"), "Run a"),
            denied(None, "Switch mode"),
        ],
    };
    assert_eq!(plan(TURN_RUN, u64::MAX), ResumePlan::Finished(record));
    let session_id = "fake-session-1".to_owned();
    // The last turn so far ended with `max_tokens`.
    assert_eq!(plan(RESUME_RUN, 175), ResumePlan::Reattach { session_id });
    assert_eq!(plan(TURN_RUN, 149), ResumePlan::Fresh);
}
