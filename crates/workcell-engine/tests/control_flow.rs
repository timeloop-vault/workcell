//! Behaviour tests for conditional control flow (ADR-0027): `if`, `switch`, `set`, forward `then`,
//! skipped-task records and replay. They go through the public API only.

mod common;

use std::fmt::Write as _;

use common::*;
use serde_json::{Value, json};
use workcell_engine::engine::MAX_STEP_RESULT_BYTES;
use workcell_engine::{
    Engine, EngineError, Event, EventKind, EventLog, LocalEngine, NewEvent, RunOutcome, RunPhase,
    RunStatus, SkipReason, StepPhase, Workflow, parse_workflow,
};

// ---- builders ----

/// A task at list indent `indent` whose body lines sit at the task's own indent plus 4.
fn task_at(indent: usize, name: &str, body: &str) -> String {
    let pad = " ".repeat(indent);
    let mut text = format!("{pad}- {name}:\n");
    for line in body.lines() {
        writeln!(text, "{pad}    {line}").unwrap();
    }
    text
}

/// A `do` task with `children` (built at indent + 8) and `extra` task-level lines.
fn do_at(indent: usize, name: &str, children: &str, extra: &str) -> String {
    let pad = " ".repeat(indent);
    let mut text = format!("{pad}- {name}:\n{pad}    do:\n{children}");
    for line in extra.lines() {
        writeln!(text, "{pad}    {line}").unwrap();
    }
    text
}

/// An agent step whose prompt shows the data flowing in and the context.
fn probe(name: &str, extra: &str) -> String {
    let body = format!(
        "call: agent-session:1.0.0@default\nwith:\n  agent: a\n  prompt: '${{ \"in=\\(. | \
         tojson) ctx=\\($context | tojson)\" }}'\n  cwd: /work\n{extra}"
    );
    task_at(2, name, &body)
}

/// A workflow with `top` lines (such as a workflow `output`) before `do:`.
fn workflow_with(top: &str, tasks: &[String]) -> Workflow {
    let head = HEAD.strip_suffix("do:\n").unwrap();
    parse_workflow(&format!("{head}{top}do:\n{}", tasks.concat())).unwrap()
}

// ---- observations ----

fn setup() -> (EventLog, FakeExecutor) {
    (EventLog::open_in_memory().unwrap(), FakeExecutor::new())
}

async fn go_as(
    log: &EventLog,
    exec: &FakeExecutor,
    id: &str,
    w: &Workflow,
    input: Value,
) -> RunOutcome {
    LocalEngine::new(log.clone(), exec.clone())
        .run(id, w, input)
        .await
        .unwrap()
}

async fn go(log: &EventLog, exec: &FakeExecutor, w: &Workflow) -> RunOutcome {
    go_as(log, exec, "r", w, json!({})).await
}

fn completed(output: Value) -> RunOutcome {
    RunOutcome::Completed { output }
}

fn ran(exec: &FakeExecutor) -> Vec<String> {
    exec.call_paths()
}

fn prompt_of(exec: &FakeExecutor, name: &str) -> String {
    let calls = exec.calls();
    calls
        .iter()
        .find(|c| c.name == name)
        .unwrap()
        .call
        .prompt
        .clone()
}

fn skips(log: &EventLog) -> Vec<(String, String)> {
    events(log, "r")
        .iter()
        .filter(|e| e.kind == EventKind::StepSkipped)
        .map(|e| {
            (
                e.step_path.clone().unwrap(),
                e.payload["reason"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn sorted_skips(log: &EventLog) -> Vec<(String, String)> {
    let mut all = skips(log);
    all.sort();
    all
}

fn pair(path: &str, reason: &str) -> (String, String) {
    (path.to_owned(), reason.to_owned())
}

fn count(log: &EventLog, kind: EventKind, path: &str) -> usize {
    events(log, "r")
        .iter()
        .filter(|e| e.kind == kind && e.step_path.as_deref() == Some(path))
        .count()
}

fn status(log: &EventLog) -> RunStatus {
    RunStatus::from_events("r", &events(log, "r")).unwrap()
}

/// `(path, phase, skip reason)` of every step in the status, sorted by path.
fn phases(log: &EventLog) -> Vec<(String, StepPhase, Option<SkipReason>)> {
    let mut all: Vec<_> = status(log)
        .steps
        .into_iter()
        .map(|s| (s.step_path, s.state, s.skip_reason))
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

fn phase(
    path: &str,
    state: StepPhase,
    reason: Option<SkipReason>,
) -> (String, StepPhase, Option<SkipReason>) {
    (path.to_owned(), state, reason)
}

/// The recorded result of a step.
fn result_of(log: &EventLog, path: &str) -> Value {
    events(log, "r")
        .iter()
        .find(|e| e.kind == EventKind::StepCompleted && e.step_path.as_deref() == Some(path))
        .unwrap()
        .payload["output"]
        .clone()
}

fn append_all(log: &EventLog, events: &[Event]) {
    for e in events {
        log.append(&NewEvent {
            run_id: e.run_id.clone(),
            step_path: e.step_path.clone(),
            attempt: e.attempt,
            kind: e.kind,
            payload: e.payload.clone(),
        })
        .unwrap();
    }
}

fn failed(outcome: &RunOutcome) -> (&str, &str) {
    match outcome {
        RunOutcome::Failed { step_path, message } => (step_path, message),
        other @ RunOutcome::Completed { .. } => panic!("expected a failed run, got {other:?}"),
        _ => panic!("unexpected outcome"),
    }
}

// ---- 1. `if` ----

#[tokio::test]
async fn a_true_if_runs_the_step_and_applies_its_flow() {
    let (log, exec) = setup();
    exec.succeed("one", json!({"n": 1}));
    let w = workflow(&[
        agent("one"),
        agent_at(
            2,
            "gated",
            "if: '${ .n == 1 }'\nthen: end\noutput:\n  as: '${ \"changed\" }'",
        ),
        agent("last"),
    ]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!("changed")));
    assert_eq!(ran(&exec), ["/do/0/one", "/do/1/gated"]);
    assert_eq!(skips(&log), [pair("/do/2/last", "ended")]);
}

#[tokio::test]
async fn a_false_if_skips_and_passes_its_input_on_without_its_flow() {
    let (log, exec) = setup();
    exec.succeed("one", json!({"n": 1}));
    let skipped_extra = "if: '${ .n == 2 }'\nthen: end\noutput:\n  as: '${ \"changed\" }'\n\
                         export:\n  as: '${ { leaked: true } }'";
    let w = workflow(&[
        agent("one"),
        agent_at(2, "gated", skipped_extra),
        probe("last", ""),
    ]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!("out:last")));
    // `then: end` was not applied, so the last task ran.
    assert_eq!(ran(&exec), ["/do/0/one", "/do/2/last"]);
    // The input of the skipped task flowed on unchanged, and `export.as` did not run.
    assert_eq!(prompt_of(&exec, "last"), r#"in={"n":1} ctx={}"#);
    assert_eq!(skips(&log), [pair("/do/1/gated", "condition")]);
    assert_eq!(
        phases(&log),
        [
            phase("/do/0/one", StepPhase::Completed, None),
            phase(
                "/do/1/gated",
                StepPhase::Skipped,
                Some(SkipReason::Condition)
            ),
            phase("/do/2/last", StepPhase::Completed, None),
        ]
    );
    let steps = status(&log).steps;
    let gated = steps.iter().find(|s| s.name == "gated").unwrap();
    assert_eq!(gated.attempts, 0);
    assert_eq!(count(&log, EventKind::StepStarted, "/do/1/gated"), 0);
}

// ---- 2. non-boolean conditions, `if` on a `do` ----

#[tokio::test]
async fn a_non_boolean_if_fails_the_run_at_the_task_and_names_the_type() {
    for (expr, kind) in [("null", "null"), ("\"yes\"", "string"), ("1", "number")] {
        let (log, exec) = setup();
        let w = workflow(&[
            agent("one"),
            agent_at(2, "bad", &format!("if: '${{ {expr} }}'")),
            agent("three"),
        ]);
        let outcome = go(&log, &exec, &w).await;
        let (path, message) = failed(&outcome);
        assert_eq!(path, "/do/1/bad");
        assert!(message.contains(kind), "{kind}: {message}");
        assert_eq!(ran(&exec), ["/do/0/one"]);
        let all = events(&log, "r");
        let touching: Vec<_> = all
            .iter()
            .filter(|e| e.step_path.as_deref() == Some("/do/1/bad"))
            .collect();
        let kinds: Vec<_> = touching.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [EventKind::StepStarted, EventKind::StepFailed]);
        assert_eq!(
            touching[0].payload,
            json!({ "if": format!("${{ {expr} }}") })
        );
        let last = all.last().unwrap();
        assert_eq!(last.kind, EventKind::RunFailed);
        assert_eq!(last.payload["step_path"], "/do/1/bad");
        let run = status(&log);
        assert_eq!(run.state, RunPhase::Failed);
        assert_eq!(run.error.unwrap().step_path.as_deref(), Some("/do/1/bad"));
        // The failed task is listed; the tasks the run never reached are not.
        assert_eq!(run.steps.len(), 2);
        let bad = run.steps.iter().find(|s| s.name == "bad").unwrap();
        assert_eq!(bad.state, StepPhase::Failed);
        assert_eq!(bad.attempts, 1);
    }
}

#[tokio::test]
async fn a_false_if_on_a_do_is_one_skipped_record_and_no_children() {
    let (log, exec) = setup();
    let children = agent_at(10, "g0", "") + &agent_at(10, "g1", "");
    let w = workflow(&[
        do_at(2, "grp", &children, "if: '${ false }'"),
        agent("after"),
    ]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!("out:after")));
    assert_eq!(ran(&exec), ["/do/1/after"]);
    assert_eq!(skips(&log), [pair("/do/0/grp", "condition")]);
    assert_eq!(
        phases(&log),
        [
            phase("/do/0/grp", StepPhase::Skipped, Some(SkipReason::Condition)),
            phase("/do/1/after", StepPhase::Completed, None),
        ]
    );
}

#[tokio::test]
async fn a_true_if_on_a_do_runs_the_children_with_no_record_of_its_own() {
    let (log, exec) = setup();
    let children = agent_at(10, "g0", "") + &agent_at(10, "g1", "");
    let w = workflow(&[do_at(2, "grp", &children, "if: '${ true }'")]);
    go(&log, &exec, &w).await;
    assert_eq!(ran(&exec), ["/do/0/grp/do/0/g0", "/do/0/grp/do/1/g1"]);
    assert_eq!(skips(&log), Vec::<(String, String)>::new());
    assert_eq!(status(&log).steps.len(), 2);
}

// ---- 3. switch ----

fn switch_flow(cases: &str, extra: &str, tail: &[&str]) -> Workflow {
    let mut tasks = vec![task_at(2, "route", &format!("switch:\n{cases}\n{extra}"))];
    tasks.extend(tail.iter().map(|name| agent(name)));
    workflow(&tasks)
}

#[tokio::test]
async fn the_first_true_case_in_declaration_order_wins() {
    let (log, exec) = setup();
    let cases = "  - first:\n      when: '${ true }'\n      then: y\n  - second:\n      when: '${ true }'\n      then: z";
    let w = switch_flow(cases, "", &["x", "y", "z"]);
    go(&log, &exec, &w).await;
    assert_eq!(ran(&exec), ["/do/2/y", "/do/3/z"]);
    assert_eq!(
        result_of(&log, "/do/0/route"),
        json!({"case": "first", "then": "y"})
    );
    assert_eq!(skips(&log), [pair("/do/1/x", "jumped")]);
}

#[tokio::test]
async fn a_default_declared_first_is_taken_only_when_no_when_case_is_true() {
    let cases =
        "  - other:\n      then: y\n  - hit:\n      when: '${ $workflow.input.go }'\n      then: z";
    let w = switch_flow(cases, "", &["x", "y", "z"]);

    let (log, exec) = setup();
    go_as(&log, &exec, "r", &w, json!({"go": true})).await;
    assert_eq!(
        result_of(&log, "/do/0/route"),
        json!({"case": "hit", "then": "z"})
    );
    assert_eq!(ran(&exec), ["/do/3/z"]);

    let (log, exec) = setup();
    go_as(&log, &exec, "r", &w, json!({"go": false})).await;
    assert_eq!(
        result_of(&log, "/do/0/route"),
        json!({"case": "other", "then": "y"})
    );
    assert_eq!(ran(&exec), ["/do/2/y", "/do/3/z"]);
    assert_eq!(skips(&log), [pair("/do/1/x", "jumped")]);
}

#[tokio::test]
async fn no_match_and_no_default_goes_on_to_the_next_task() {
    let (log, exec) = setup();
    let cases = "  - never:\n      when: '${ false }'\n      then: z";
    let w = switch_flow(cases, "", &["x", "z"]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!("out:z")));
    assert_eq!(ran(&exec), ["/do/1/x", "/do/2/z"]);
    assert_eq!(
        result_of(&log, "/do/0/route"),
        json!({"case": null, "then": "continue"})
    );
    assert_eq!(skips(&log), Vec::<(String, String)>::new());
}

#[tokio::test]
async fn the_switch_tasks_own_then_applies_when_no_case_matches() {
    let (log, exec) = setup();
    let cases = "  - never:\n      when: '${ false }'\n      then: x";
    let w = switch_flow(cases, "then: z", &["x", "z"]);
    go(&log, &exec, &w).await;
    assert_eq!(ran(&exec), ["/do/2/z"]);
    assert_eq!(
        result_of(&log, "/do/0/route"),
        json!({"case": null, "then": "z"})
    );
    assert_eq!(skips(&log), [pair("/do/1/x", "jumped")]);
}

#[tokio::test]
async fn a_matched_cases_then_replaces_the_switch_tasks_own_then() {
    let (log, exec) = setup();
    let cases = "  - hit:\n      when: '${ true }'\n      then: continue";
    let w = switch_flow(cases, "then: z", &["x", "z"]);
    go(&log, &exec, &w).await;
    assert_eq!(ran(&exec), ["/do/1/x", "/do/2/z"]);
    assert_eq!(
        result_of(&log, "/do/0/route"),
        json!({"case": "hit", "then": "continue"})
    );
}

#[tokio::test]
async fn a_non_boolean_when_fails_the_step_and_names_the_type() {
    for (expr, kind) in [("null", "null"), ("\"yes\"", "string"), ("1", "number")] {
        let (log, exec) = setup();
        let cases = format!("  - bad:\n      when: '${{ {expr} }}'\n      then: x");
        let w = switch_flow(&cases, "", &["x"]);
        let outcome = go(&log, &exec, &w).await;
        let (path, message) = failed(&outcome);
        assert_eq!(path, "/do/0/route");
        assert!(message.contains(kind), "{kind}: {message}");
        assert_eq!(ran(&exec), Vec::<String>::new());
        assert_eq!(count(&log, EventKind::StepCompleted, "/do/0/route"), 0);
        assert_eq!(status(&log).state, RunPhase::Failed);
    }
}

#[tokio::test]
async fn a_when_after_the_winning_case_is_not_evaluated() {
    let (log, exec) = setup();
    let cases = "  - first:\n      when: '${ true }'\n      then: continue\n  - broken:\n      when: '${ \"not a boolean\" }'\n      then: continue";
    let w = switch_flow(cases, "", &["x"]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!("out:x")));
}

#[tokio::test]
async fn data_and_context_flow_past_a_switch_unchanged() {
    let (log, exec) = setup();
    exec.succeed("one", json!({"n": 1}));
    let route = task_at(
        2,
        "route",
        "switch:\n  - hit:\n      when: '${ .n == 1 }'\n      then: continue",
    );
    let w = workflow(&[agent("one"), route, probe("last", "")]);
    go(&log, &exec, &w).await;
    assert_eq!(prompt_of(&exec, "last"), r#"in={"n":1} ctx={}"#);
    assert_eq!(
        result_of(&log, "/do/1/route"),
        json!({"case": "hit", "then": "continue"})
    );
}

// ---- 4. directives ----

#[tokio::test]
async fn then_names_a_later_task_and_the_tasks_between_are_jumped() {
    let (log, exec) = setup();
    let w = workflow(&[
        agent_at(2, "a", "then: d"),
        agent("b"),
        agent("c"),
        agent("d"),
    ]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!("out:d")));
    assert_eq!(ran(&exec), ["/do/0/a", "/do/3/d"]);
    assert_eq!(
        sorted_skips(&log),
        [pair("/do/1/b", "jumped"), pair("/do/2/c", "jumped")]
    );
    assert_eq!(
        phases(&log),
        [
            phase("/do/0/a", StepPhase::Completed, None),
            phase("/do/1/b", StepPhase::Skipped, Some(SkipReason::Jumped)),
            phase("/do/2/c", StepPhase::Skipped, Some(SkipReason::Jumped)),
            phase("/do/3/d", StepPhase::Completed, None),
        ]
    );
}

#[tokio::test]
async fn exit_in_a_nested_do_cuts_off_that_list_and_the_outer_list_goes_on() {
    let (log, exec) = setup();
    let children = agent_at(10, "g0", "then: exit") + &agent_at(10, "g1", "");
    let w = workflow(&[do_at(2, "grp", &children, ""), agent("after")]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!("out:after")));
    assert_eq!(ran(&exec), ["/do/0/grp/do/0/g0", "/do/1/after"]);
    assert_eq!(skips(&log), [pair("/do/0/grp/do/1/g1", "exited")]);
}

#[tokio::test]
async fn the_do_tasks_own_then_applies_after_its_list_finishes_normally() {
    let (log, exec) = setup();
    let children = agent_at(10, "g0", "") + &agent_at(10, "g1", "");
    let w = workflow(&[
        do_at(2, "grp", &children, "then: last"),
        agent("mid"),
        agent("last"),
    ]);
    go(&log, &exec, &w).await;
    assert_eq!(
        ran(&exec),
        ["/do/0/grp/do/0/g0", "/do/0/grp/do/1/g1", "/do/2/last"]
    );
    assert_eq!(skips(&log), [pair("/do/1/mid", "jumped")]);
}

#[tokio::test]
async fn the_do_tasks_own_then_applies_after_an_inner_exit() {
    let (log, exec) = setup();
    let children = agent_at(10, "g0", "then: exit") + &agent_at(10, "g1", "");
    let w = workflow(&[
        do_at(2, "grp", &children, "then: last"),
        agent("mid"),
        agent("last"),
    ]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!("out:last")));
    assert_eq!(ran(&exec), ["/do/0/grp/do/0/g0", "/do/2/last"]);
    assert_eq!(
        sorted_skips(&log),
        [
            pair("/do/0/grp/do/1/g1", "exited"),
            pair("/do/1/mid", "jumped"),
        ]
    );
}

#[tokio::test]
async fn end_in_a_nested_do_cuts_off_every_enclosing_list_and_completes_the_run() {
    let (log, exec) = setup();
    let inner_children = agent_at(18, "h0", "then: end") + &agent_at(18, "h1", "");
    let children =
        agent_at(10, "g0", "") + &do_at(10, "g1", &inner_children, "") + &agent_at(10, "g2", "");
    let w = workflow(&[
        agent("a"),
        do_at(2, "grp", &children, "then: z"),
        agent("z"),
    ]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!("out:h0")));
    assert_eq!(
        ran(&exec),
        ["/do/0/a", "/do/1/grp/do/0/g0", "/do/1/grp/do/1/g1/do/0/h0"]
    );
    assert_eq!(
        sorted_skips(&log),
        [
            pair("/do/1/grp/do/1/g1/do/1/h1", "ended"),
            pair("/do/1/grp/do/2/g2", "ended"),
            pair("/do/2/z", "ended"),
        ]
    );
    assert_eq!(status(&log).state, RunPhase::Completed);
}

#[tokio::test]
async fn top_level_exit_and_end_complete_the_run_and_apply_the_workflow_output() {
    for directive in ["exit", "end"] {
        let (log, exec) = setup();
        let reason = if directive == "exit" {
            "exited"
        } else {
            "ended"
        };
        let w = workflow_with(
            "output:\n  as: '${ { got: . } }'\n",
            &[
                agent_at(2, "a", &format!("then: {directive}")),
                agent("b"),
                agent("c"),
            ],
        );
        let outcome = go(&log, &exec, &w).await;
        assert_eq!(outcome, completed(json!({"got": "out:a"})));
        assert_eq!(ran(&exec), ["/do/0/a"]);
        assert_eq!(
            sorted_skips(&log),
            [pair("/do/1/b", reason), pair("/do/2/c", reason)]
        );
        assert_eq!(status(&log).state, RunPhase::Completed);
    }
}

#[tokio::test]
async fn a_passed_over_do_is_one_record() {
    for (directive, reason) in [("z", "jumped"), ("exit", "exited"), ("end", "ended")] {
        let (log, exec) = setup();
        let children = agent_at(10, "g0", "") + &agent_at(10, "g1", "");
        let w = workflow(&[
            agent_at(2, "a", &format!("then: {directive}")),
            do_at(2, "grp", &children, ""),
            agent("z"),
        ]);
        go(&log, &exec, &w).await;
        let all = skips(&log);
        assert!(all.contains(&pair("/do/1/grp", reason)), "{all:?}");
        assert!(
            all.iter().all(|(path, _)| !path.contains("/grp/do/")),
            "{all:?}"
        );
    }
}

// ---- 5. refusals at run start ----

async fn refused(w: &Workflow) -> EngineError {
    let (log, exec) = setup();
    let err = LocalEngine::new(log.clone(), exec.clone())
        .run("r", w, json!({}))
        .await
        .unwrap_err();
    assert_eq!(events(&log, "r"), Vec::<Event>::new(), "nothing is logged");
    assert_eq!(ran(&exec), Vec::<String>::new());
    err
}

#[tokio::test]
async fn backward_and_self_jumps_are_refused_for_a_task_then_and_a_case_then() {
    let case =
        |target: &str| format!("switch:\n  - c:\n      when: '${{ true }}'\n      then: {target}");
    let cases = [
        (
            workflow(&[agent("a"), agent_at(2, "b", "then: a")]),
            "/do/1/b",
            "a",
        ),
        (workflow(&[agent_at(2, "a", "then: a")]), "/do/0/a", "a"),
        (
            workflow(&[agent("a"), task_at(2, "route", &case("a"))]),
            "/do/1/route",
            "a",
        ),
        (
            workflow(&[agent("a"), task_at(2, "route", &case("route"))]),
            "/do/1/route",
            "route",
        ),
    ];
    for (w, path, target) in cases {
        let err = refused(&w).await;
        assert!(
            matches!(&err, EngineError::BackwardJump { path: p, target: t } if p == path && t == target),
            "{path}: {err:?}"
        );
    }
}

#[tokio::test]
async fn data_flow_on_a_do_and_on_a_switch_is_refused() {
    let keys = [
        "input:\n  from: '${ . }'",
        "output:\n  as: '${ . }'",
        "export:\n  as: '${ . }'",
    ];
    for key in keys {
        let children = agent_at(10, "g0", "");
        let on_do = workflow(&[do_at(2, "grp", &children, key)]);
        let err = refused(&on_do).await;
        assert!(
            matches!(&err, EngineError::NotExecutableYet { path, .. } if path == "/do/0/grp"),
            "{key}: {err:?}"
        );
        let body = format!("switch:\n  - c:\n      then: continue\n{key}");
        let on_switch = workflow(&[task_at(2, "route", &body)]);
        let err = refused(&on_switch).await;
        assert!(
            matches!(&err, EngineError::NotExecutableYet { path, .. } if path == "/do/0/route"),
            "{key}: {err:?}"
        );
    }
}

#[tokio::test]
async fn for_wait_try_listen_and_fork_are_still_refused() {
    let agent_body = "call: agent-session:1.0.0@default\nwith: { agent: a, prompt: p, cwd: /work }";
    let bodies = [
        "wait: PT1S".to_owned(),
        format!(
            "for:\n  each: file\n  in: '${{ .files }}'\ndo:\n  - check:\n      {}",
            agent_body.replace('\n', "\n      ")
        ),
        format!(
            "try:\n  - flaky:\n      {}\ncatch:\n  retry:\n    limit:\n      attempt:\n        count: 3\n    delay: PT5S\n  do:\n    - give-up:\n        wait: {{ milliseconds: 10 }}",
            agent_body.replace('\n', "\n      ")
        ),
        "listen:\n  to:\n    one:\n      with:\n        type: example.com.approval".to_owned(),
        format!(
            "fork:\n  branches:\n    - left:\n        {}",
            agent_body.replace('\n', "\n        ")
        ),
    ];
    for body in bodies {
        let w = workflow(&[agent("a"), task_at(2, "x", &body)]);
        let err = refused(&w).await;
        assert!(
            matches!(&err, EngineError::NotExecutableYet { path, .. } if path == "/do/1/x"),
            "{body}: {err:?}"
        );
    }
}

// ---- 6. set ----

#[tokio::test]
async fn set_evaluates_expression_values_and_keeps_literals() {
    let (log, exec) = setup();
    let body = "set:\n  mode: quick\n  title: '${ $workflow.input.ask }'\n  count: 3\n  flag: true\n  nested:\n    x: '${ .ask }'\n    arr: [1, '${ .ask }']";
    let w = workflow(&[task_at(2, "s", body)]);
    let outcome = go_as(&log, &exec, "r", &w, json!({"ask": "fix"})).await;
    let expected = json!({
        "mode": "quick", "title": "fix", "count": 3, "flag": true,
        "nested": {"x": "fix", "arr": [1, "fix"]}
    });
    assert_eq!(outcome, completed(expected.clone()));
    assert!(ran(&exec).is_empty(), "set does not call the executor");
    assert_eq!(result_of(&log, "/do/0/s"), expected);
    let started = events(&log, "r")
        .into_iter()
        .find(|e| e.kind == EventKind::StepStarted)
        .unwrap();
    assert_eq!(started.attempt, Some(1));
    assert_eq!(started.payload["set"]["title"], "${ $workflow.input.ask }");
}

#[tokio::test]
async fn set_takes_a_single_expression_string() {
    let (log, exec) = setup();
    let w = workflow(&[task_at(2, "s", "set: '${ { a: .n + 1 } }'")]);
    let outcome = go_as(&log, &exec, "r", &w, json!({"n": 1})).await;
    assert_eq!(outcome, completed(json!({"a": 2})));
}

#[tokio::test]
async fn set_reads_its_transformed_input() {
    let (log, exec) = setup();
    let body = "set:\n  v: '${ . }'\n  w: '${ $input }'\ninput:\n  from: '${ { z: 5 } }'";
    let w = workflow(&[task_at(2, "s", body)]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!({"v": {"z": 5}, "w": {"z": 5}})));
}

#[tokio::test]
async fn a_set_export_reaches_a_later_step_through_the_context() {
    let (log, exec) = setup();
    let body = "set:\n  mode: quick\nexport:\n  as: '${ $context + . }'";
    let w = workflow(&[task_at(2, "s", body), probe("last", "")]);
    go(&log, &exec, &w).await;
    assert_eq!(
        prompt_of(&exec, "last"),
        r#"in={"mode":"quick"} ctx={"mode":"quick"}"#
    );
}

#[tokio::test]
async fn a_failing_set_expression_fails_the_step_and_a_rerun_is_attempt_two() {
    let (log, exec) = setup();
    let w = workflow(&[task_at(2, "s", "set:\n  x: '${ .n + \"x\" }'")]);
    let input = json!({"n": 1});
    let first = go_as(&log, &exec, "r", &w, input.clone()).await;
    assert_eq!(failed(&first).0, "/do/0/s");
    assert_eq!(count(&log, EventKind::StepStarted, "/do/0/s"), 1);
    assert_eq!(count(&log, EventKind::StepFailed, "/do/0/s"), 1);
    let again = go_as(&log, &exec, "r", &w, input).await;
    assert_eq!(failed(&again).0, "/do/0/s");
    let attempts: Vec<_> = events(&log, "r")
        .iter()
        .filter(|e| e.step_path.as_deref() == Some("/do/0/s"))
        .map(|e| (e.kind, e.attempt))
        .collect();
    assert_eq!(
        attempts,
        [
            (EventKind::StepStarted, Some(1)),
            (EventKind::StepFailed, Some(1)),
            (EventKind::StepStarted, Some(2)),
            (EventKind::StepFailed, Some(2)),
        ]
    );
    assert_eq!(status(&log).steps[0].attempts, 2);
}

#[tokio::test]
async fn a_set_result_over_the_limit_fails_the_step() {
    let (log, exec) = setup();
    let w = workflow(&[task_at(2, "s", "set: '${ [range(0; 300000)] }'")]);
    let outcome = go(&log, &exec, &w).await;
    let (path, message) = failed(&outcome);
    assert_eq!(path, "/do/0/s");
    assert!(
        message.contains(&MAX_STEP_RESULT_BYTES.to_string()),
        "{message}"
    );
    assert_eq!(count(&log, EventKind::StepCompleted, "/do/0/s"), 0);
    assert_eq!(count(&log, EventKind::StepFailed, "/do/0/s"), 1);
}

// ---- 7-10. replay ----

/// one, a false `if`, a switch that jumps over `passed`, a `set` that exports, and a last step.
fn branching() -> Workflow {
    workflow(&[
        agent("one"),
        agent_at(2, "gated", "if: '${ false }'"),
        task_at(
            2,
            "route",
            "switch:\n  - hit:\n      when: '${ true }'\n      then: build",
        ),
        agent("passed"),
        task_at(
            2,
            "build",
            "set:\n  mode: quick\nexport:\n  as: '${ $context + . }'",
        ),
        probe("last", ""),
    ])
}

fn branching_phases() -> Vec<(String, StepPhase, Option<SkipReason>)> {
    vec![
        phase("/do/0/one", StepPhase::Completed, None),
        phase(
            "/do/1/gated",
            StepPhase::Skipped,
            Some(SkipReason::Condition),
        ),
        phase("/do/2/route", StepPhase::Completed, None),
        phase("/do/3/passed", StepPhase::Skipped, Some(SkipReason::Jumped)),
        phase("/do/4/build", StepPhase::Completed, None),
        phase("/do/5/last", StepPhase::Completed, None),
    ]
}

/// The output of an uninterrupted run of the workflow.
async fn uninterrupted(w: &Workflow) -> (RunOutcome, Vec<Event>) {
    let (log, exec) = setup();
    let outcome = go(&log, &exec, w).await;
    (outcome, events(&log, "r"))
}

#[tokio::test]
async fn a_rerun_replays_skips_and_decisions_and_runs_only_the_failed_step() {
    let w = branching();
    let (log, exec) = setup();
    exec.fail_first("last", 1, "boom");
    let first = go(&log, &exec, &w).await;
    assert_eq!(failed(&first).0, "/do/5/last");
    assert_eq!(ran(&exec), ["/do/0/one", "/do/5/last"]);
    exec.clear_calls();

    let outcome = go(&log, &exec, &w).await;
    let (expected, _) = uninterrupted(&w).await;
    assert_eq!(outcome, expected);
    assert_eq!(ran(&exec), ["/do/5/last"]);
    assert_eq!(exec.calls()[0].attempt, 2);
    // The context was rebuilt from the recorded `set` result.
    assert!(prompt_of(&exec, "last").contains(r#"ctx={"mode":"quick"}"#));

    for path in ["/do/1/gated", "/do/3/passed"] {
        assert_eq!(count(&log, EventKind::StepSkipped, path), 1, "{path}");
    }
    for path in ["/do/2/route", "/do/4/build"] {
        assert_eq!(count(&log, EventKind::StepStarted, path), 1, "{path}");
    }
    assert_eq!(phases(&log), branching_phases());
    assert_eq!(status(&log).steps.len(), 6);
    assert_eq!(status(&log).state, RunPhase::Completed);
}

#[tokio::test]
async fn a_rerun_of_a_completed_run_with_skips_changes_nothing() {
    let w = branching();
    let (log, exec) = setup();
    let first = go(&log, &exec, &w).await;
    let before = events(&log, "r");
    exec.clear_calls();
    let again = go(&log, &exec, &w).await;
    assert_eq!(again, first);
    assert_eq!(ran(&exec), Vec::<String>::new());
    assert_eq!(events(&log, "r"), before);
    assert_eq!(phases(&log), branching_phases());
}

/// Index of the `step_completed` event of `path`.
fn completed_at(all: &[Event], path: &str) -> usize {
    all.iter()
        .position(|e| e.kind == EventKind::StepCompleted && e.step_path.as_deref() == Some(path))
        .unwrap()
}

#[tokio::test]
async fn a_crash_after_a_switch_completed_fills_in_the_jumped_records_once() {
    let w = branching();
    let (expected, full) = uninterrupted(&w).await;
    let cut = completed_at(&full, "/do/2/route");
    let (log, exec) = setup();
    append_all(&log, &full[..=cut]);
    assert_eq!(count(&log, EventKind::StepSkipped, "/do/3/passed"), 0);

    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, expected);
    // `build` is a `set`: it runs without the executor.
    assert_eq!(ran(&exec), ["/do/5/last"]);
    assert_eq!(count(&log, EventKind::StepCompleted, "/do/4/build"), 1);
    assert_eq!(
        sorted_skips(&log),
        [
            pair("/do/1/gated", "condition"),
            pair("/do/3/passed", "jumped")
        ]
    );
    assert_eq!(phases(&log), branching_phases());
    assert_eq!(count(&log, EventKind::StepStarted, "/do/2/route"), 1);
}

#[tokio::test]
async fn a_crash_in_the_middle_of_the_jumped_records_writes_only_the_missing_one() {
    let w = workflow(&[
        task_at(
            2,
            "route",
            "switch:\n  - hit:\n      when: '${ true }'\n      then: last",
        ),
        agent("p1"),
        agent("p2"),
        agent("last"),
    ]);
    let (expected, full) = uninterrupted(&w).await;
    let first_skip = full
        .iter()
        .position(|e| e.kind == EventKind::StepSkipped)
        .unwrap();
    let (log, exec) = setup();
    append_all(&log, &full[..=first_skip]);

    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, expected);
    assert_eq!(ran(&exec), ["/do/3/last"]);
    for path in ["/do/1/p1", "/do/2/p2"] {
        assert_eq!(count(&log, EventKind::StepSkipped, path), 1, "{path}");
    }
}

#[tokio::test]
async fn a_crash_after_a_switch_that_ends_the_run_fills_in_the_ended_records() {
    let w = workflow(&[
        agent("one"),
        task_at(
            2,
            "route",
            "switch:\n  - hit:\n      when: '${ true }'\n      then: end",
        ),
        agent("a"),
        agent("b"),
    ]);
    let (expected, full) = uninterrupted(&w).await;
    assert_eq!(expected, completed(json!("out:one")));
    let cut = completed_at(&full, "/do/1/route");
    let (log, exec) = setup();
    append_all(&log, &full[..=cut]);

    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, expected);
    assert_eq!(ran(&exec), Vec::<String>::new());
    assert_eq!(
        sorted_skips(&log),
        [pair("/do/2/a", "ended"), pair("/do/3/b", "ended")]
    );
    assert_eq!(status(&log).state, RunPhase::Completed);
}

#[tokio::test]
async fn a_recorded_switch_case_the_workflow_lacks_is_an_error() {
    let w = branching();
    let (_, full) = uninterrupted(&w).await;
    let cut = completed_at(&full, "/do/2/route");
    for recorded in [json!("ghost"), json!(5)] {
        let (log, exec) = setup();
        let mut head = full[..=cut].to_vec();
        head[cut].payload = json!({"output": {"case": recorded, "then": "build"}});
        append_all(&log, &head);
        let err = LocalEngine::new(log.clone(), exec.clone())
            .run("r", &w, json!({}))
            .await
            .unwrap_err();
        let shown = recorded
            .as_str()
            .map_or_else(|| recorded.to_string(), str::to_owned);
        assert!(
            matches!(&err, EngineError::UnknownSwitchCase { path, case }
                if path == "/do/2/route" && *case == shown),
            "{err:?}"
        );
        assert_eq!(ran(&exec), Vec::<String>::new());
    }
}

// ---- 11. more replay and failure cases ----

/// `(kind, attempt)` of every event of `path`, in log order.
fn trail(log: &EventLog, path: &str) -> Vec<(EventKind, Option<u32>)> {
    events(log, "r")
        .iter()
        .filter(|e| e.step_path.as_deref() == Some(path))
        .map(|e| (e.kind, e.attempt))
        .collect()
}

/// A log of an uninterrupted run of `w`.
async fn uninterrupted_log(w: &Workflow) -> EventLog {
    let (log, exec) = setup();
    go(&log, &exec, w).await;
    log
}

#[tokio::test]
async fn a_crash_inside_a_set_reruns_it_as_attempt_two() {
    let w = workflow(&[
        agent("one"),
        task_at(
            2,
            "s",
            "set:\n  mode: quick\nexport:\n  as: '${ $context + . }'",
        ),
        probe("last", ""),
    ]);
    let (expected, full) = uninterrupted(&w).await;
    let started = full
        .iter()
        .position(|e| e.kind == EventKind::StepStarted && e.step_path.as_deref() == Some("/do/1/s"))
        .unwrap();
    let (log, exec) = setup();
    append_all(&log, &full[..=started]);
    assert_eq!(count(&log, EventKind::StepCompleted, "/do/1/s"), 0);

    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, expected);
    assert_eq!(ran(&exec), ["/do/2/last"]);
    assert_eq!(
        trail(&log, "/do/1/s"),
        [
            (EventKind::StepStarted, Some(1)),
            (EventKind::StepStarted, Some(2)),
            (EventKind::StepCompleted, Some(2)),
        ]
    );
    assert!(prompt_of(&exec, "last").contains(r#"ctx={"mode":"quick"}"#));
    assert_eq!(status(&log).state, RunPhase::Completed);
}

#[tokio::test]
async fn a_true_if_on_a_do_does_not_stop_the_rerun_and_only_the_failed_child_reruns() {
    let children = agent_at(10, "g0", "") + &agent_at(10, "g1", "");
    let w = workflow(&[do_at(2, "grp", &children, "if: '${ true }'")]);
    let (log, exec) = setup();
    exec.fail_first("g1", 1, "boom");
    let first = go(&log, &exec, &w).await;
    assert_eq!(failed(&first).0, "/do/0/grp/do/1/g1");
    exec.clear_calls();

    let outcome = go(&log, &exec, &w).await;
    let (expected, _) = uninterrupted(&w).await;
    assert_eq!(outcome, expected);
    assert_eq!(ran(&exec), ["/do/0/grp/do/1/g1"]);
    assert_eq!(exec.calls()[0].attempt, 2);
    assert_eq!(skips(&log), Vec::<(String, String)>::new());
    assert_eq!(count(&log, EventKind::StepStarted, "/do/0/grp/do/0/g0"), 1);
    assert_eq!(status(&log).state, RunPhase::Completed);
}

#[tokio::test]
async fn a_true_if_on_a_step_that_did_not_finish_lets_it_run_again() {
    let w = workflow(&[
        agent_at(2, "one", "export:\n  as: '${ { go: true } }'"),
        agent_at(2, "gated", "if: '${ $context.go }'"),
    ]);
    let (log, exec) = setup();
    exec.fail_first("gated", 1, "boom");
    let first = go(&log, &exec, &w).await;
    assert_eq!(failed(&first).0, "/do/1/gated");
    exec.clear_calls();

    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!("out:gated")));
    assert_eq!(ran(&exec), ["/do/1/gated"]);
    assert_eq!(exec.calls()[0].attempt, 2);
    assert_eq!(skips(&log), Vec::<(String, String)>::new());
    assert_eq!(
        trail(&log, "/do/1/gated"),
        [
            (EventKind::StepStarted, Some(1)),
            (EventKind::StepFailed, Some(1)),
            (EventKind::StepStarted, Some(2)),
            (EventKind::StepCompleted, Some(2)),
        ]
    );
}

/// A `do` inside a `do`, with `directive` on the first innermost task, then more tasks after each.
fn depth_two(directive: &str) -> Workflow {
    let inner = agent_at(18, "h0", &format!("then: {directive}")) + &agent_at(18, "h1", "");
    let outer = do_at(10, "inner", &inner, "") + &agent_at(10, "g2", "");
    workflow(&[do_at(2, "outer", &outer, ""), agent("after")])
}

#[tokio::test]
async fn a_rerun_at_depth_two_writes_each_passed_over_record_once() {
    let cases = [
        (
            "exit",
            vec![pair("/do/0/outer/do/0/inner/do/1/h1", "exited")],
            vec!["/do/0/outer/do/1/g2", "/do/1/after"],
        ),
        (
            "end",
            vec![
                pair("/do/0/outer/do/0/inner/do/1/h1", "ended"),
                pair("/do/0/outer/do/1/g2", "ended"),
                pair("/do/1/after", "ended"),
            ],
            vec![],
        ),
    ];
    for (directive, want_skips, want_ran) in cases {
        let w = depth_two(directive);
        let (expected, full) = uninterrupted(&w).await;
        let reference = uninterrupted_log(&w).await;
        assert_eq!(sorted_skips(&reference), want_skips, "{directive}");
        let cut = completed_at(&full, "/do/0/outer/do/0/inner/do/0/h0");
        let (log, exec) = setup();
        append_all(&log, &full[..=cut]);
        assert_eq!(skips(&log), Vec::<(String, String)>::new());

        let outcome = go(&log, &exec, &w).await;
        assert_eq!(outcome, expected, "{directive}");
        assert_eq!(ran(&exec), want_ran, "{directive}");
        assert_eq!(sorted_skips(&log), want_skips, "{directive}");
        assert_eq!(phases(&log), phases(&reference), "{directive}");
        assert_eq!(status(&log).state, RunPhase::Completed);
        // A second rerun changes nothing.
        let before = events(&log, "r");
        go(&log, &exec, &w).await;
        assert_eq!(events(&log, "r"), before, "{directive}");
    }
}

#[tokio::test]
async fn a_rerun_at_depth_two_after_a_failure_before_the_directive_converges() {
    for directive in ["exit", "end"] {
        let w = depth_two(directive);
        let (expected, _) = uninterrupted(&w).await;
        let reference = uninterrupted_log(&w).await;
        let (log, exec) = setup();
        exec.fail_first("h0", 1, "boom");
        let first = go(&log, &exec, &w).await;
        assert_eq!(failed(&first).0, "/do/0/outer/do/0/inner/do/0/h0");
        assert_eq!(skips(&log), Vec::<(String, String)>::new());

        let outcome = go(&log, &exec, &w).await;
        assert_eq!(outcome, expected, "{directive}");
        assert_eq!(sorted_skips(&log), sorted_skips(&reference), "{directive}");
        let once = skips(&log).len();
        assert_eq!(
            once,
            sorted_skips(&log)
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
        );
    }
}

#[tokio::test]
async fn a_rerun_after_a_non_boolean_if_fails_again_as_attempt_two() {
    let w = workflow(&[
        agent("one"),
        agent_at(2, "bad", "if: '${ 1 }'"),
        agent("three"),
    ]);
    let (log, exec) = setup();
    let first = go(&log, &exec, &w).await;
    assert_eq!(failed(&first).0, "/do/1/bad");
    assert_eq!(
        trail(&log, "/do/1/bad"),
        [
            (EventKind::StepStarted, Some(1)),
            (EventKind::StepFailed, Some(1))
        ]
    );

    let again = go(&log, &exec, &w).await;
    assert_eq!(failed(&again).0, "/do/1/bad");
    assert!(failed(&again).1.contains("number"), "{again:?}");
    assert_eq!(
        trail(&log, "/do/1/bad"),
        [
            (EventKind::StepStarted, Some(1)),
            (EventKind::StepFailed, Some(1)),
            (EventKind::StepStarted, Some(2)),
            (EventKind::StepFailed, Some(2)),
        ]
    );
    for e in events(&log, "r")
        .iter()
        .filter(|e| e.kind == EventKind::StepStarted && e.step_path.as_deref() == Some("/do/1/bad"))
    {
        assert_eq!(e.payload, json!({ "if": "${ 1 }" }));
    }
    assert_eq!(events(&log, "r").last().unwrap().kind, EventKind::RunFailed);
    assert_eq!(ran(&exec), ["/do/0/one"]);
    let run = status(&log);
    assert_eq!(run.state, RunPhase::Failed);
    let bad = run.steps.iter().find(|s| s.name == "bad").unwrap();
    assert_eq!((bad.state, bad.attempts), (StepPhase::Failed, 2));
    assert_eq!(run.steps.len(), 2);
}

#[tokio::test]
async fn a_broken_if_on_a_do_lists_the_container_as_failed_and_no_children() {
    let children = agent_at(10, "g0", "") + &agent_at(10, "g1", "");
    let w = workflow(&[do_at(2, "grp", &children, "if: '${ \"yes\" }'")]);
    let (log, exec) = setup();
    let first = go(&log, &exec, &w).await;
    assert_eq!(failed(&first).0, "/do/0/grp");
    assert_eq!(ran(&exec), Vec::<String>::new());
    assert_eq!(
        trail(&log, "/do/0/grp"),
        [
            (EventKind::StepStarted, Some(1)),
            (EventKind::StepFailed, Some(1))
        ]
    );
    let run = status(&log);
    assert_eq!(run.steps.len(), 1);
    assert_eq!(run.steps[0].step_path, "/do/0/grp");
    assert_eq!(run.steps[0].state, StepPhase::Failed);
    assert!(events(&log, "r").iter().all(|e| {
        e.step_path
            .as_deref()
            .is_none_or(|p| !p.contains("/grp/do/"))
    }));

    let again = go(&log, &exec, &w).await;
    assert_eq!(failed(&again).0, "/do/0/grp");
    assert_eq!(status(&log).steps[0].attempts, 2);
    assert_eq!(status(&log).steps.len(), 1);
}

#[tokio::test]
async fn a_rerun_after_a_when_error_retries_the_switch_as_attempt_two() {
    let cases = "  - bad:\n      when: '${ \"yes\" }'\n      then: x";
    let w = switch_flow(cases, "", &["x"]);
    let (log, exec) = setup();
    let first = go(&log, &exec, &w).await;
    assert_eq!(failed(&first).0, "/do/0/route");
    let again = go(&log, &exec, &w).await;
    assert_eq!(failed(&again).0, "/do/0/route");

    let relevant: Vec<_> = shape(&log, "r")
        .into_iter()
        .filter(|(kind, path, _)| {
            path.as_deref() == Some("/do/0/route") || *kind == EventKind::RunFailed
        })
        .collect();
    assert_eq!(
        relevant,
        [
            step_ev(EventKind::StepStarted, "/do/0/route", 1),
            step_ev(EventKind::StepFailed, "/do/0/route", 1),
            run_ev(EventKind::RunFailed),
            step_ev(EventKind::StepStarted, "/do/0/route", 2),
            step_ev(EventKind::StepFailed, "/do/0/route", 2),
            run_ev(EventKind::RunFailed),
        ]
    );
    assert_eq!(ran(&exec), Vec::<String>::new());
    let run = status(&log);
    assert_eq!(
        (run.steps[0].state, run.steps[0].attempts),
        (StepPhase::Failed, 2)
    );
}

#[tokio::test]
async fn task_in_a_when_is_the_switch_task() {
    let (log, exec) = setup();
    let cases = "  - hit:\n      when: '${ $task.name == \"route\" }'\n      then: z\n  - other:\n      then: x";
    let w = switch_flow(cases, "", &["x", "z"]);
    go(&log, &exec, &w).await;
    assert_eq!(
        result_of(&log, "/do/0/route"),
        json!({"case": "hit", "then": "z"})
    );
    assert_eq!(ran(&exec), ["/do/2/z"]);
}
