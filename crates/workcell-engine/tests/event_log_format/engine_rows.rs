//! The runs behind the engine-owned fixture rows, and the tests that run them again. Each
//! scenario function returns what a later replay needs: run id, workflow, input and the scripted
//! executor.

use std::path::Path;

use serde_json::{Value, json};
use workcell_engine::{Engine, EventLog, LocalEngine, StepErrorKind, Workflow, parse_workflow};

use crate::common::flow::{ROUNDS, do_at, for_in, items, step_at, task_at};
use crate::common::{FakeExecutor, HEAD, agent, agent_at, workflow};
use crate::rows::{self, TempDir};

/// An expression that always fails to evaluate.
const BROKEN: &str = "${ 1 + \"a\" }";

pub(crate) struct Scenario {
    pub(crate) run_id: &'static str,
    pub(crate) workflow: Workflow,
    pub(crate) input: Value,
    pub(crate) exec: FakeExecutor,
}

fn scenario(run_id: &'static str, tasks: &[String]) -> Scenario {
    Scenario {
        run_id,
        workflow: workflow(tasks),
        input: json!({}),
        exec: FakeExecutor::new(),
    }
}

/// Run the scenario into a new database and compare its rows with the fixture's.
async fn check(scenario: Scenario) {
    let dir = TempDir::new(scenario.run_id);
    let db = dir.path("fresh.sqlite3");
    record(&db, &scenario).await;
    rows::assert_matches_fixture(&dir, &db, scenario.run_id);
}

async fn record(db: &Path, scenario: &Scenario) {
    LocalEngine::new(EventLog::open(db).unwrap(), scenario.exec.clone())
        .run(scenario.run_id, &scenario.workflow, scenario.input.clone())
        .await
        .unwrap();
}

// ---- outputs and skips ----

/// A string output and an object output.
pub(crate) fn agent_outputs() -> Scenario {
    let mut s = scenario("agent-outputs", &[agent("text"), agent("object")]);
    s.input = json!({ "ticket": "T-1" });
    s.exec.succeed("text", json!("done"));
    s.exec
        .succeed("object", json!({ "z": 1, "a": [true, null] }));
    s
}

pub(crate) fn skipped_by_condition() -> Scenario {
    scenario(
        "skip-condition",
        &[agent_at(2, "gated", "if: '${ false }'"), agent("last")],
    )
}

pub(crate) fn skipped_by_jump() -> Scenario {
    scenario(
        "skip-jumped",
        &[
            agent_at(2, "first", "then: last"),
            agent("middle"),
            agent("last"),
        ],
    )
}

pub(crate) fn skipped_by_exit() -> Scenario {
    let children = [agent_at(6, "one", "then: exit"), agent_at(6, "two", "")].concat();
    scenario(
        "skip-exited",
        &[do_at(2, "group", &children, ""), agent("after")],
    )
}

pub(crate) fn skipped_by_end() -> Scenario {
    scenario(
        "skip-ended",
        &[agent_at(2, "first", "then: end"), agent("never")],
    )
}

// ---- set, switch, wait ----

fn switch_on_go(run_id: &'static str, go: bool) -> Scenario {
    let mut s = scenario(
        run_id,
        &[
            task_at(2, "values", "set: { go: '${ $workflow.input.go }', n: 2 }"),
            task_at(
                2,
                "route",
                "switch:\n  - hit:\n      when: '${ .go }'\n      then: last",
            ),
            agent("middle"),
            agent("last"),
        ],
    );
    s.input = json!({ "go": go });
    s
}

pub(crate) fn switch_hit() -> Scenario {
    switch_on_go("switch-hit", true)
}

pub(crate) fn switch_no_case() -> Scenario {
    switch_on_go("switch-no-case", false)
}

/// A wait written as parts and one written as ISO 8601 text, neither longer than a millisecond.
pub(crate) fn waits() -> Scenario {
    scenario(
        "wait",
        &[
            task_at(2, "parts", "wait: { seconds: 0, milliseconds: 1 }"),
            task_at(2, "iso", "wait: PT0S"),
        ],
    )
}

// ---- loops ----

fn looped(run_id: &'static str, extra: &str, list: &Value) -> Scenario {
    let body = step_at(6, "body", "p", "");
    let mut s = scenario(run_id, &[for_in(2, "rounds", ROUNDS, extra, &[body])]);
    s.input = items(list);
    s
}

pub(crate) fn for_loop() -> Scenario {
    looped("for", "", &json!([1, 2]))
}

pub(crate) fn for_while() -> Scenario {
    looped("for-while", "while: '${ $index < 1 }'", &json!([1, 2]))
}

pub(crate) fn loop_cap() -> Scenario {
    looped("loop-cap", "while: '${ true }'", &json!([1]))
}

pub(crate) fn broken_for_in() -> Scenario {
    looped("broken-for-in", "", &json!("not an array"))
}

// ---- broken expressions ----

pub(crate) fn broken_if() -> Scenario {
    let extra = format!("if: '{BROKEN}'");
    scenario("broken-if", &[agent_at(2, "gated", &extra)])
}

pub(crate) fn broken_container_output() -> Scenario {
    let extra = format!("output:\n  as: '{BROKEN}'");
    let children = agent_at(6, "inner", "");
    scenario(
        "broken-container-output",
        &[do_at(2, "group", &children, &extra)],
    )
}

pub(crate) fn broken_container_input() -> Scenario {
    let extra = format!("input:\n  from: '{BROKEN}'");
    let children = agent_at(6, "inner", "");
    scenario(
        "broken-container-input",
        &[do_at(2, "group", &children, &extra)],
    )
}

pub(crate) fn broken_workflow_input() -> Scenario {
    let mut s = scenario("broken-workflow-input", &[agent("one")]);
    let text = format!("{HEAD}{}input:\n  from: '{BROKEN}'\n", agent("one"));
    s.workflow = parse_workflow(&text).unwrap();
    s
}

pub(crate) fn broken_workflow_output() -> Scenario {
    let mut s = scenario("broken-workflow-output", &[agent("one")]);
    let text = format!("{HEAD}{}output:\n  as: '{BROKEN}'\n", agent("one"));
    s.workflow = parse_workflow(&text).unwrap();
    s
}

// ---- failed steps ----

fn failing(run_id: &'static str, kind: StepErrorKind, message: &str) -> Scenario {
    let s = scenario(run_id, &[agent("work")]);
    s.exec.fail_always("work", message);
    s.exec.fail_kind("work", kind);
    s
}

pub(crate) fn step_failed() -> Scenario {
    failing("fail-failed", StepErrorKind::Failed, "it broke")
}

pub(crate) fn step_denied() -> Scenario {
    failing(
        "fail-denied",
        StepErrorKind::PermissionDenied,
        "not allowed",
    )
}

pub(crate) fn step_cancelled() -> Scenario {
    failing("fail-cancelled", StepErrorKind::Cancelled, "stopped")
}

pub(crate) fn step_timed_out() -> Scenario {
    failing("fail-timed-out", StepErrorKind::TimedOut, "too slow")
}

// ---- try and catch ----

/// A `try` around the agent step `work`, with `catch` as the lines of its `catch` mapping.
fn tried(run_id: &'static str, prompt: &str, catch: &str) -> Scenario {
    let guarded = step_at(8, "work", prompt, "");
    let mut task = format!("  - guard:\n      try:\n{guarded}      catch:\n");
    for line in catch.lines() {
        task.push_str("        ");
        task.push_str(line);
        task.push('\n');
    }
    scenario(run_id, &[task])
}

const RECOVER: &str = "do:\n  - recover:\n      set: { title: '${ $error.title }' }";

fn caught(run_id: &'static str, kind: StepErrorKind, message: &str) -> Scenario {
    let s = tried(run_id, "p", RECOVER);
    s.exec.fail_always("work", message);
    s.exec.fail_kind("work", kind);
    s
}

/// One failure, then the retry succeeds: `error_caught` with a runtime error.
pub(crate) fn retried() -> Scenario {
    let s = tried(
        "try-retry",
        "p",
        "retry: { limit: { attempt: { count: 1 } } }",
    );
    s.exec.fail_first("work", 1, "flaked once");
    s
}

pub(crate) fn caught_denied() -> Scenario {
    caught(
        "try-catch-denied",
        StepErrorKind::PermissionDenied,
        "not allowed",
    )
}

pub(crate) fn caught_timeout() -> Scenario {
    caught("try-catch-timeout", StepErrorKind::TimedOut, "too slow")
}

/// The prompt fails to evaluate, so the step starts with the call as written.
pub(crate) fn caught_expression() -> Scenario {
    tried("try-catch-expression", BROKEN, RECOVER)
}

// ---- optional workflow fields ----

/// Resume compares the stored workflow with the parsed one, so optional fields are stored format
/// too: `export.as`, a session, permissions, a result format and a retry delay.
pub(crate) fn optional_fields() -> Scenario {
    // The lines indented by two belong to `with`.
    let extra = "  session: shared\n  \
                 permissions: { read: allow, edit: ask, execute: deny }\n  \
                 result: json\nexport: { as: '${ $output }' }";
    let body = format!(
        "try:\n{}catch:\n  retry: {{ limit: {{ attempt: {{ count: 1 }} }}, delay: PT0S }}",
        step_at(2, "work", "p", extra)
    );
    let s = scenario("optional-fields", &[task_at(2, "guard", &body)]);
    s.exec.fail_first("work", 1, "flaked once");
    s
}

macro_rules! scenario_tests {
    ($($name:ident)+) => {
        $(
            mod $name {
                #[tokio::test]
                async fn stores_the_fixture_rows() {
                    super::check(super::$name()).await;
                }
            }
        )+
    };
}

scenario_tests! {
    agent_outputs skipped_by_condition skipped_by_jump skipped_by_exit skipped_by_end
    switch_hit switch_no_case waits
    for_loop for_while loop_cap broken_for_in
    broken_if broken_container_output broken_container_input
    broken_workflow_input broken_workflow_output
    step_failed step_denied step_cancelled step_timed_out
    retried caught_denied caught_timeout caught_expression
    optional_fields
}

#[tokio::test]
async fn the_engine_stamps_at_with_utc_milliseconds() {
    let dir = TempDir::new("at");
    let db = dir.path("fresh.sqlite3");
    record(&db, &agent_outputs()).await;
    let rows = rows::all_rows(&db);
    assert_eq!(rows.len(), 6);
    for row in rows {
        let shape: String = row
            .at
            .chars()
            .map(|c| if c.is_ascii_digit() { '0' } else { c })
            .collect();
        assert_eq!(shape, "0000-00-00T00:00:00.000Z", "{}", row.at);
    }
}
