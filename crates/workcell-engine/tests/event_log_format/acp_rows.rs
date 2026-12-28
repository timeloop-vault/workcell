//! The runs behind the ACP fixture rows: a real `AcpExecutor` driving the fake agent. A later
//! replay needs the run ids and `workflow`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::Connection;
use serde_json::{Value, json};
use workcell_engine::{Engine, EventLog, PermissionAction, PermissionKind, Workflow};

use crate::common::fake::{
    AGENT, FixedApprover, NEVER, Rig, SilentApprover, permission, text, workflow_in,
};
use crate::rows::{self, TempDir};

/// One attempt: a new session, policy answers, an approved ask and unasked calls.
pub(crate) const TURN_RUN: &str = "acp-turn";

/// Three attempts: new (ask without an approver), resumed (ask timed out), then loaded.
pub(crate) const RESUME_RUN: &str = "acp-resume";

/// The step narrows the agent's ceiling.
pub(crate) const NARROW_RUN: &str = "acp-narrow";

/// The one-step workflow of the turn and resume runs.
pub(crate) fn workflow(cwd: &Path) -> Workflow {
    workflow_in(cwd, AGENT, "", "")
}

/// The workflow of the narrowed run.
pub(crate) fn narrowed_workflow(cwd: &Path) -> Workflow {
    workflow_in(cwd, AGENT, "edit: deny", "")
}

/// A rig that logs to a file, so that the stored text can be read, and its working directory.
fn file_rig(run_id: &str) -> (Rig, Workflow) {
    let mut rig = Rig::new(run_id, json!({}));
    rig.log = EventLog::open(rig.dir.join("log.sqlite3")).unwrap();
    let cwd = rig.dir.join("work");
    std::fs::create_dir(&cwd).unwrap();
    (rig, workflow(&cwd))
}

/// Replace the list of inherited variable names, which depends on the machine.
fn fix_env_base(payload: &str) -> String {
    let Some((head, rest)) = payload.split_once(r#""env_base":["#) else {
        return payload.to_owned();
    };
    let (names, tail) = rest.split_once(']').unwrap();
    let quoted = |name: &str| name.len() > 1 && name.starts_with('"') && name.ends_with('"');
    assert!(names.split(',').all(quoted), "not a list of names: {names}");
    format!(r#"{head}"env_base":["PATH"]{tail}"#)
}

/// Replace the time an approver took. Without an approver it is always 0 and stays as stored.
fn fix_waited_ms(payload: &str) -> String {
    let asked = payload.contains(r#""approver":""#) || payload.contains(r#""timed_out":true"#);
    match payload.split_once(r#""waited_ms":"#) {
        Some((head, rest)) if asked => {
            let tail = rest.trim_start_matches(|c: char| c.is_ascii_digit());
            assert_ne!(tail, rest, "waited_ms is not a number: {payload}");
            format!(r#"{head}"waited_ms":7{tail}"#)
        }
        _ => payload.to_owned(),
    }
}

/// Replace a path that is a whole JSON string. Both are encoded, because JSON escapes the
/// backslashes of a Windows path.
fn fix_path(payload: &str, path: &str, fixed: &str) -> String {
    let quoted = |text: &str| serde_json::to_string(text).unwrap();
    payload.replace(&quoted(path), &quoted(fixed))
}

#[test]
fn a_windows_path_is_replaced_only_as_a_whole_string() {
    let payload = r#"{"command":"C:\\build\\fake-agent.exe","cwd":"C:\\Temp\\rig\\work","near":"C:\\Temp\\rig\\work2","below":"C:\\Temp\\rig\\work\\sub"}"#;
    let payload = fix_path(payload, r"C:\build\fake-agent.exe", "/example/fake-agent");
    let payload = fix_path(&payload, r"C:\Temp\rig\work", "/example/rig/work");
    assert_eq!(
        payload,
        r#"{"command":"/example/fake-agent","cwd":"/example/rig/work","near":"C:\\Temp\\rig\\work2","below":"C:\\Temp\\rig\\work\\sub"}"#
    );
}

/// Edit the stored text of what varies between runs and machines, then compare.
fn check(rig: &Rig, run_id: &str) {
    let db = rig.dir.join("log.sqlite3");
    let paths = [
        (
            env!("CARGO_BIN_EXE_fake-acp-agent").into(),
            "/example/fake-agent",
        ),
        (rig.dir.join("scenario.json"), "/example/rig/scenario.json"),
        (rig.dir.join("work"), "/example/rig/work"),
        (rig.dir.clone(), "/example/rig"),
    ];
    let conn = Connection::open(&db).unwrap();
    for row in rows::all_rows(&db) {
        let mut payload = row.payload;
        for (path, fixed) in &paths {
            payload = fix_path(&payload, path.to_str().unwrap(), fixed);
        }
        let payload = fix_waited_ms(&fix_env_base(&payload));
        conn.execute(
            "UPDATE events SET payload = ?1 WHERE seq = ?2",
            (payload, row.seq),
        )
        .unwrap();
    }
    rows::assert_matches_fixture(&TempDir::new(run_id), &db, run_id);
}

#[tokio::test]
async fn one_turn_stores_the_fixture_rows() {
    let (rig, workflow) = file_rig(TURN_RUN);
    rig.harness.pass_through("WORKCELL_EXAMPLE_PASSED");
    rig.harness.fixed("WORKCELL_EXAMPLE_FIXED", "example");
    let options: &[(&str, &str)] = &[("yes", "allow_once"), ("no", "reject_once")];
    rig.harness
        .set_scenario(json!({"on_reject": "continue", "turn": [
            permission("p-allow", Some("read"), "Read a", options),
            permission("p-deny", Some("execute"), "Run a", &[("yes", "allow_once")]),
            permission("p-ask", Some("edit"), "Edit a", options),
            permission("p-no-kind", None, "Switch mode", options),
            {"type": "tool_update", "id": "u-kind", "kind": "fetch", "title": "Fetch a",
             "status": "completed"},
            {"type": "tool_update", "id": "u-bare", "status": "completed"},
            text("done"),
        ]}));
    let ceiling = [
        (PermissionKind::Read, PermissionAction::Allow),
        (PermissionKind::Execute, PermissionAction::Deny),
        (PermissionKind::Edit, PermissionAction::Ask),
    ];
    rig.engine_with(&ceiling, Some(FixedApprover::new(true)), NEVER)
        .run(TURN_RUN, &workflow, json!({}))
        .await
        .unwrap();
    check(&rig, TURN_RUN);
}

#[tokio::test]
async fn resumed_attempts_store_the_fixture_rows() {
    let (rig, workflow) = file_rig(RESUME_RUN);
    let ask: Value = permission("ask", Some("edit"), "Edit a", &[("no", "reject_once")]);
    let ceiling = [(PermissionKind::Edit, PermissionAction::Ask)];
    // The first two turns stop early, so the next attempt reattaches.
    let attempts = [
        (
            json!({"resume": true, "load_session": true, "stop_reason": "max_tokens",
                   "on_reject": "continue", "turn": [ask.clone()]}),
            rig.engine(&ceiling),
        ),
        // The approver never answers, so this timeout fires for certain.
        (
            json!({"resume": true, "load_session": true, "stop_reason": "max_tokens",
                   "on_reject": "continue", "turn": [ask]}),
            rig.engine_with(
                &ceiling,
                Some(Arc::new(SilentApprover)),
                Duration::from_millis(1),
            ),
        ),
        (
            json!({"resume": true, "resume_fails": true, "load_session": true,
                   "turn": [text("done")]}),
            rig.engine(&ceiling),
        ),
    ];
    for (scenario, engine) in attempts {
        rig.harness.set_scenario(scenario);
        engine.run(RESUME_RUN, &workflow, json!({})).await.unwrap();
    }
    check(&rig, RESUME_RUN);
}

#[tokio::test]
async fn a_narrowed_step_stores_the_fixture_rows() {
    let (rig, _) = file_rig(NARROW_RUN);
    let workflow = narrowed_workflow(&rig.dir.join("work"));
    let ask = permission("p-step", Some("edit"), "Edit a", &[("no", "reject_once")]);
    rig.harness
        .set_scenario(json!({"on_reject": "continue", "turn": [ask, text("done")]}));
    rig.engine(&[(PermissionKind::Edit, PermissionAction::Allow)])
        .run(NARROW_RUN, &workflow, json!({}))
        .await
        .unwrap();
    check(&rig, NARROW_RUN);
}
