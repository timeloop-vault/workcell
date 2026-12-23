//! Behaviour tests for `try` / `catch` / `retry`: attempts with their number in the step path,
//! `$error`, the `error_caught` record, unwinding, container data flow and replay. They go through
//! the public API only.

mod common;

use std::fmt::Write as _;

use common::*;
use serde_json::{Value, json};
use workcell_engine::{
    Engine, EngineError, Event, EventKind, EventLog, LocalEngine, NewEvent, RunOutcome, RunPhase,
    RunStatus, StepErrorKind, StepPhase, Workflow, parse_workflow,
};

// ---- builders ----

/// An agent step at list indent `indent` whose prompt is `prompt` (a plain string or a whole
/// `${ ... }` expression), with `extra` lines at the task's own indent plus 4.
fn step_at(indent: usize, name: &str, prompt: &str, extra: &str) -> String {
    let pad = " ".repeat(indent);
    let mut text = format!(
        "{pad}- {name}:\n{pad}    call: agent-session:1.0.0@default\n{pad}    with:\n\
         {pad}      agent: a\n{pad}      prompt: '{prompt}'\n{pad}      cwd: /work\n"
    );
    for line in extra.lines() {
        writeln!(text, "{pad}    {line}").unwrap();
    }
    text
}

/// A step of the guarded list of a top-level `try` (indent 8).
fn g(name: &str) -> String {
    step_at(8, name, "p", "")
}

/// A step of the `catch.do` list of a top-level `try` (indent 10).
fn h(name: &str) -> String {
    step_at(10, name, "p", "")
}

/// A `try` task at list indent `indent`. `guarded` is built at indent + 6 and `catch_do` at
/// indent + 8. `retry` is text for the lines under `catch.retry` (see [`retries`]), or empty.
fn try_in(
    indent: usize,
    name: &str,
    guarded: &[String],
    retry: &str,
    catch_do: &[String],
    extra: &str,
) -> String {
    let pad = " ".repeat(indent);
    let mut text = format!("{pad}- {name}:\n{pad}    try:\n{}", guarded.concat());
    writeln!(text, "{pad}    catch:").unwrap();
    for line in retry.lines() {
        writeln!(text, "{pad}      {line}").unwrap();
    }
    if !catch_do.is_empty() {
        writeln!(text, "{pad}      do:").unwrap();
        text.push_str(&catch_do.concat());
    }
    for line in extra.lines() {
        writeln!(text, "{pad}    {line}").unwrap();
    }
    text
}

/// A top-level `try` task.
fn try_at(name: &str, guarded: &[String], retry: &str, catch_do: &[String], extra: &str) -> String {
    try_in(2, name, guarded, retry, catch_do, extra)
}

/// `catch.retry` with `count` retries and a delay of 2 milliseconds.
fn retries(count: u64) -> String {
    format!(
        "retry:\n  limit:\n    attempt:\n      count: {count}\n  delay: {{ milliseconds: 2 }}\n"
    )
}

/// `catch.retry` with `count` retries and no delay.
fn retries_no_delay(count: u64) -> String {
    format!("retry:\n  limit:\n    attempt:\n      count: {count}\n")
}

/// A `for` task at list indent `indent`; `children` are built at indent + 6.
fn for_in(indent: usize, name: &str, spec: &str, extra: &str, children: &[String]) -> String {
    let pad = " ".repeat(indent);
    let mut text = format!("{pad}- {name}:\n{pad}    for: {spec}\n");
    for line in extra.lines() {
        writeln!(text, "{pad}    {line}").unwrap();
    }
    writeln!(text, "{pad}    do:").unwrap();
    text.push_str(&children.concat());
    text
}

const ROUNDS: &str = "{ each: round, in: '${ .items }' }";

fn items(list: &Value) -> Value {
    json!({ "items": list })
}

/// The prompt that shows `$error.detail` and `$error.instance`.
const ERROR_PROMPT: &str = "${ \"\\($error.detail)|\\($error.instance)\" }";

// ---- observations ----

fn setup() -> (EventLog, FakeExecutor) {
    (EventLog::open_in_memory().unwrap(), FakeExecutor::new())
}

async fn go(log: &EventLog, exec: &FakeExecutor, w: &Workflow, input: Value) -> RunOutcome {
    LocalEngine::new(log.clone(), exec.clone())
        .run("r", w, input)
        .await
        .unwrap()
}

fn completed(output: &str) -> RunOutcome {
    RunOutcome::Completed {
        output: json!(output),
    }
}

fn ran(exec: &FakeExecutor) -> Vec<String> {
    exec.call_paths()
}

fn prompts_of(exec: &FakeExecutor, name: &str) -> Vec<String> {
    exec.calls()
        .into_iter()
        .filter(|c| c.name == name)
        .map(|c| c.call.prompt)
        .collect()
}

fn status(log: &EventLog) -> RunStatus {
    RunStatus::from_events("r", &events(log, "r")).unwrap()
}

fn caught(log: &EventLog) -> Vec<Event> {
    events(log, "r")
        .into_iter()
        .filter(|e| e.kind == EventKind::ErrorCaught)
        .collect()
}

/// `(try path, attempt, failed step, action)` of every `error_caught`.
fn caught_summary(log: &EventLog) -> Vec<(String, u32, String, String)> {
    caught(log)
        .into_iter()
        .map(|e| {
            (
                e.step_path.clone().unwrap(),
                e.attempt.unwrap(),
                e.payload["step_path"].as_str().unwrap().to_owned(),
                e.payload["action"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn count_kind(log: &EventLog, kind: EventKind) -> usize {
    events(log, "r").iter().filter(|e| e.kind == kind).count()
}

fn count_at(log: &EventLog, kind: EventKind, path: &str) -> usize {
    events(log, "r")
        .iter()
        .filter(|e| e.kind == kind && e.step_path.as_deref() == Some(path))
        .count()
}

fn failed(outcome: &RunOutcome) -> (&str, &str) {
    match outcome {
        RunOutcome::Failed { step_path, message } => (step_path, message),
        other => panic!("expected a failed run, got {other:?}"),
    }
}

const T: &str = "/do/0/guard";

fn attempt(k: u32, rest: &str) -> String {
    format!("{T}/try/{k}/do/{rest}")
}

fn guard_task(guarded: &[String], retry: &str, catch_do: &[String]) -> Workflow {
    workflow(&[try_at("guard", guarded, retry, catch_do, "")])
}

const ERROR_TYPE: &str = "https://serverlessworkflow.io/spec/1.0.0/errors";

// ---- the happy path and retries ----

#[tokio::test]
async fn a_body_that_succeeds_has_no_catch_and_numbers_its_first_attempt_zero() {
    let (log, exec) = setup();
    let w = guard_task(&[g("a"), g("b")], &retries(2), &[h("c")]);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(outcome, completed("out:b"));
    assert_eq!(ran(&exec), [attempt(0, "0/a"), attempt(0, "1/b")]);
    assert_eq!(caught(&log).len(), 0);
    assert_eq!(status(&log).state, RunPhase::Completed);
}

#[tokio::test]
async fn a_failure_is_retried_as_a_whole_numbered_attempt() {
    let (log, exec) = setup();
    exec.fail_first("b", 1, "boom");
    let w = guard_task(&[g("a"), g("b")], &retries(2), &[h("c")]);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(outcome, completed("out:b"));
    // The whole body runs again, including `a`, which had succeeded.
    assert_eq!(
        ran(&exec),
        [
            attempt(0, "0/a"),
            attempt(0, "1/b"),
            attempt(1, "0/a"),
            attempt(1, "1/b")
        ]
    );
    assert_eq!(
        caught_summary(&log),
        [(T.to_owned(), 0, attempt(0, "1/b"), "retry".to_owned())]
    );
    let record = &caught(&log)[0].payload["error"];
    assert_eq!(record["type"], json!(format!("{ERROR_TYPE}/runtime")));
    assert_eq!(record["detail"], json!("boom"));
    assert_eq!(record["instance"], json!(attempt(0, "1/b")));
    assert!(record["title"].is_string());

    let status = status(&log);
    assert_eq!(status.state, RunPhase::Completed);
    let phase = |path: &str| {
        status
            .steps
            .iter()
            .find(|s| s.step_path == path)
            .map(|s| s.state)
    };
    assert_eq!(phase(&attempt(0, "1/b")), Some(StepPhase::Failed));
    assert_eq!(phase(&attempt(1, "1/b")), Some(StepPhase::Completed));
    // `error_caught` is keyed on the `try` path, which has no step of its own.
    assert_eq!(phase(T), None);
}

#[tokio::test]
async fn the_retry_delay_is_optional() {
    for retry in [retries(1), retries_no_delay(1)] {
        let (log, exec) = setup();
        exec.fail_first("a", 1, "boom");
        let w = guard_task(&[g("a")], &retry, &[]);
        assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:a"));
        assert_eq!(ran(&exec), [attempt(0, "0/a"), attempt(1, "0/a")]);
    }
}

#[tokio::test]
async fn used_up_retries_run_catch_do_with_the_error() {
    let (log, exec) = setup();
    exec.fail_always("b", "boom");
    let handler = step_at(10, "h", ERROR_PROMPT, "");
    let w = guard_task(&[g("a"), g("b")], &retries(2), &[handler]);
    let outcome = go(&log, &exec, &w, json!({})).await;
    // The try's output is the output of `catch.do`.
    assert_eq!(outcome, completed("out:h"));
    let b_runs: Vec<_> = ran(&exec)
        .into_iter()
        .filter(|p| p.ends_with("/b"))
        .collect();
    assert_eq!(
        b_runs,
        [attempt(0, "1/b"), attempt(1, "1/b"), attempt(2, "1/b")]
    );
    assert_eq!(ran(&exec).last().unwrap(), &format!("{T}/catch/do/0/h"));
    assert_eq!(
        prompts_of(&exec, "h"),
        [format!("boom|{}", attempt(2, "1/b"))]
    );
    assert_eq!(
        caught_summary(&log),
        [
            (T.to_owned(), 0, attempt(0, "1/b"), "retry".to_owned()),
            (T.to_owned(), 1, attempt(1, "1/b"), "retry".to_owned()),
            (T.to_owned(), 2, attempt(2, "1/b"), "catch".to_owned()),
        ]
    );
    assert_eq!(status(&log).state, RunPhase::Completed);
}

#[tokio::test]
async fn used_up_retries_without_catch_do_fail_the_run_at_the_failed_step() {
    let (log, exec) = setup();
    exec.fail_always("b", "boom");
    let w = guard_task(&[g("a"), g("b")], &retries(1), &[]);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(failed(&outcome), (attempt(1, "1/b").as_str(), "boom"));
    // Only the first failure was caught; the last one was not.
    assert_eq!(
        caught_summary(&log),
        [(T.to_owned(), 0, attempt(0, "1/b"), "retry".to_owned())]
    );
    assert_eq!(count_kind(&log, EventKind::RunFailed), 1);
    assert_eq!(status(&log).state, RunPhase::Failed);
}

#[tokio::test]
async fn a_catch_with_only_do_runs_it_on_the_first_failure() {
    let (log, exec) = setup();
    exec.fail_first("a", 1, "boom");
    let w = guard_task(&[g("a"), g("b")], "", &[h("c")]);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(outcome, completed("out:c"));
    assert_eq!(ran(&exec), [attempt(0, "0/a"), format!("{T}/catch/do/0/c")]);
    assert_eq!(
        caught_summary(&log),
        [(T.to_owned(), 0, attempt(0, "0/a"), "catch".to_owned())]
    );
    // `b` never ran, so it has no record.
    assert!(
        !events(&log, "r")
            .iter()
            .any(|e| e.step_path.as_deref() == Some(attempt(0, "1/b").as_str()))
    );
}

// ---- where a failure goes ----

#[tokio::test]
async fn a_failure_inside_catch_do_fails_the_run() {
    let (log, exec) = setup();
    exec.fail_always("a", "boom");
    exec.fail_always("c", "again");
    let w = guard_task(&[g("a")], "", &[h("c")]);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(
        failed(&outcome),
        (format!("{T}/catch/do/0/c").as_str(), "again")
    );
    assert_eq!(caught_summary(&log).len(), 1);
}

#[tokio::test]
async fn a_failure_inside_catch_do_is_caught_by_an_outer_try() {
    let (log, exec) = setup();
    exec.fail_always("a", "boom");
    exec.fail_always("c", "again");
    let inner = try_in(
        8,
        "inner",
        &[step_at(14, "a", "p", "")],
        "",
        &[step_at(16, "c", "p", "")],
        "",
    );
    let outer_handler = step_at(10, "o", ERROR_PROMPT, "");
    let w = workflow(&[try_at("outer", &[inner], "", &[outer_handler], "")]);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(outcome, completed("out:o"));
    let inner_path = "/do/0/outer/try/0/do/0/inner";
    assert_eq!(
        caught_summary(&log),
        [
            (
                inner_path.to_owned(),
                0,
                format!("{inner_path}/try/0/do/0/a"),
                "catch".to_owned()
            ),
            (
                "/do/0/outer".to_owned(),
                0,
                format!("{inner_path}/catch/do/0/c"),
                "catch".to_owned()
            ),
        ]
    );
    assert_eq!(
        prompts_of(&exec, "o"),
        [format!("again|{inner_path}/catch/do/0/c")]
    );
}

#[tokio::test]
async fn the_nearest_try_catches_and_the_outer_one_never_sees_it() {
    let (log, exec) = setup();
    exec.fail_always("b", "boom");
    let inner = try_in(
        8,
        "inner",
        &[step_at(14, "b", "p", "")],
        "",
        &[step_at(16, "ih", "p", "")],
        "",
    );
    let outer_handler = step_at(10, "oh", "p", "");
    let w = workflow(&[try_at("outer", &[inner], &retries(1), &[outer_handler], "")]);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(outcome, completed("out:ih"));
    let summary = caught_summary(&log);
    assert_eq!(summary.len(), 1, "{summary:?}");
    assert_eq!(summary[0].0, "/do/0/outer/try/0/do/0/inner");
    assert!(!ran(&exec).iter().any(|p| p.contains("/oh")));
}

/// An outer `try` (one retry, `catch.do` `oh`) around an inner `try` (one retry, no `catch.do`)
/// whose step `b` is the one that fails.
fn nested_guard() -> Workflow {
    let inner = try_in(
        8,
        "inner",
        &[step_at(14, "b", "p", "")],
        &retries_no_delay(1),
        &[],
        "",
    );
    let outer_handler = step_at(10, "oh", ERROR_PROMPT, "");
    workflow(&[try_in(
        2,
        "outer",
        &[inner],
        &retries_no_delay(1),
        &[outer_handler],
        "",
    )])
}

const OUTER: &str = "/do/0/outer";

fn inner_b(outer_attempt: u32, inner_attempt: u32) -> String {
    format!("{OUTER}/try/{outer_attempt}/do/0/inner/try/{inner_attempt}/do/0/b")
}

#[tokio::test]
async fn a_try_with_nothing_left_passes_the_failure_to_the_next_enclosing_try() {
    let (log, exec) = setup();
    exec.fail_always("b", "boom");
    let w = nested_guard();
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(outcome, completed("out:oh"));
    assert_eq!(
        ran(&exec),
        [
            inner_b(0, 0),
            inner_b(0, 1),
            inner_b(1, 0),
            inner_b(1, 1),
            format!("{OUTER}/catch/do/0/oh"),
        ]
    );
    let inner = |k: u32| format!("{OUTER}/try/{k}/do/0/inner");
    let retry = "retry".to_owned();
    assert_eq!(
        caught_summary(&log),
        [
            (inner(0), 0, inner_b(0, 0), retry.clone()),
            // Inner attempt 1 fails with nothing left: the inner try writes nothing.
            (OUTER.to_owned(), 0, inner_b(0, 1), retry.clone()),
            (inner(1), 0, inner_b(1, 0), retry),
            (OUTER.to_owned(), 1, inner_b(1, 1), "catch".to_owned()),
        ]
    );
    assert_eq!(prompts_of(&exec, "oh"), [format!("boom|{}", inner_b(1, 1))]);
    assert_eq!(status(&log).state, RunPhase::Completed);

    // A rerun replays it all: no executor call, no event.
    let logged = events(&log, "r").len();
    exec.clear_calls();
    assert_eq!(go(&log, &exec, &w, json!({})).await, outcome);
    assert_eq!(ran(&exec).len(), 0);
    assert_eq!(events(&log, "r").len(), logged);
}

#[tokio::test]
async fn a_rerun_of_a_passed_on_failure_goes_to_the_outer_try() {
    let (log, exec) = setup();
    exec.fail_always("b", "boom");
    let w = nested_guard();
    go(&log, &exec, &w, json!({})).await;
    // A crash right after the outer try recorded its first retry.
    let cut = cut_after(&events(&log, "r"), EventKind::ErrorCaught, OUTER);
    let (log, exec) = setup();
    exec.fail_always("b", "boom");
    append_all(&log, &cut);
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:oh"));
    // Attempt 0 is replayed whole (inner attempt 1 goes to the outer try, not to a retry of
    // its own); only outer attempt 1 runs.
    assert_eq!(
        ran(&exec),
        [
            inner_b(1, 0),
            inner_b(1, 1),
            format!("{OUTER}/catch/do/0/oh")
        ]
    );
    assert_eq!(caught(&log).len(), 4);
}

#[tokio::test]
async fn an_inner_try_with_nothing_left_and_no_outer_try_fails_the_run_at_the_step() {
    let (log, exec) = setup();
    exec.fail_always("b", "boom");
    // The `try` sits in a `for` pass, so the failure also passes by loop frames.
    let inner = try_in(
        8,
        "inner",
        &[step_at(14, "b", "p", "")],
        &retries_no_delay(1),
        &[],
        "",
    );
    let w = workflow(&[for_in(2, "loop", ROUNDS, "", &[inner])]);
    let outcome = go(&log, &exec, &w, items(&json!([1, 2]))).await;
    let step = "/do/0/loop/for/0/do/0/inner/try/1/do/0/b";
    assert_eq!(failed(&outcome), (step, "boom"));
    assert_eq!(caught_summary(&log).len(), 1);
    assert_eq!(count_kind(&log, EventKind::RunFailed), 1);
}

#[tokio::test]
async fn an_inner_retry_that_succeeds_leaves_the_outer_try_alone() {
    let (log, exec) = setup();
    exec.fail_first("b", 1, "boom");
    let inner = try_in(
        8,
        "inner",
        &[step_at(14, "b", "p", "")],
        &retries(1),
        &[],
        "",
    );
    let w = workflow(&[try_at("outer", &[inner], &retries(1), &[], "")]);
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:b"));
    let summary = caught_summary(&log);
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0].0, "/do/0/outer/try/0/do/0/inner");
}

#[tokio::test]
async fn a_loop_cap_reached_inside_a_try_is_not_caught() {
    let (log, exec) = setup();
    let looped = for_in(
        8,
        "loop",
        ROUNDS,
        "while: '${ true }'",
        &[step_at(14, "w", "p", "")],
    );
    let w = workflow(&[try_at("guard", &[looped], &retries(2), &[h("c")], "")]);
    let outcome = go(&log, &exec, &w, items(&json!([1, 2]))).await;
    assert_eq!(failed(&outcome).0, attempt(0, "0/loop"));
    assert!(failed(&outcome).1.starts_with("loop cap reached:"));
    assert_eq!(caught(&log).len(), 0);
    let kind = events(&log, "r")
        .into_iter()
        .find(|e| e.kind == EventKind::StepFailed)
        .unwrap()
        .payload["kind"]
        .clone();
    assert_eq!(kind, json!("loop_cap_reached"));
    assert_eq!(ran(&exec).len(), 2, "no retry of the loop");
}

#[tokio::test]
async fn a_try_inside_a_for_pass_retries_within_that_pass() {
    let (log, exec) = setup();
    exec.fail_first("work", 1, "boom");
    let guarded = [step_at(14, "work", "${ \"\\($round)\" }", "")];
    let inner = try_in(8, "guard", &guarded, &retries(1), &[], "");
    let w = workflow(&[for_in(2, "loop", ROUNDS, "", &[inner])]);
    let outcome = go(&log, &exec, &w, items(&json!([1, 2]))).await;
    assert_eq!(outcome, completed("out:work"));
    assert_eq!(
        ran(&exec),
        [
            "/do/0/loop/for/0/do/0/guard/try/0/do/0/work",
            "/do/0/loop/for/0/do/0/guard/try/1/do/0/work",
            "/do/0/loop/for/1/do/0/guard/try/0/do/0/work",
        ]
    );
    // The loop variable is intact in the retried attempt.
    assert_eq!(prompts_of(&exec, "work"), ["1", "1", "2"]);
}

#[tokio::test]
async fn a_for_inside_a_try_keeps_its_loop_variables_after_a_caught_failure() {
    let (log, exec) = setup();
    exec.fail_first("work", 1, "boom");
    let inner_loop = for_in(
        14,
        "each",
        "{ each: item, in: '${ [\"x\", \"y\"] }' }",
        "",
        &[step_at(20, "work", "${ \"\\($round)-\\($item)\" }", "")],
    );
    let guard = try_in(8, "guard", &[inner_loop], &retries(1), &[], "");
    let after = step_at(8, "after", "${ \"\\($round)\" }", "");
    let w = workflow(&[for_in(2, "loop", ROUNDS, "", &[guard, after])]);
    let outcome = go(&log, &exec, &w, items(&json!([1, 2]))).await;
    assert_eq!(outcome, completed("out:after"));
    // Attempt 0 fails on its first item; attempt 1 runs the inner loop from the start.
    assert_eq!(
        prompts_of(&exec, "work"),
        ["1-x", "1-x", "1-y", "2-x", "2-y"]
    );
    assert_eq!(prompts_of(&exec, "after"), ["1", "2"]);
}

// ---- what is caught, and how it is typed ----

#[tokio::test]
async fn a_permission_denied_failure_is_caught_and_typed() {
    let (log, exec) = setup();
    exec.fail_first("a", 1, "denied by policy");
    exec.fail_kind("a", StepErrorKind::PermissionDenied);
    let handler = step_at(10, "h", "${ $error.type }", "");
    let w = guard_task(&[g("a")], "", &[handler]);
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:h"));
    assert_eq!(
        prompts_of(&exec, "h"),
        [format!("{ERROR_TYPE}/authorization")]
    );
    let record = &caught(&log)[0].payload["error"];
    assert_eq!(record["type"], json!(format!("{ERROR_TYPE}/authorization")));
    assert_eq!(record["detail"], json!("denied by policy"));
}

#[tokio::test]
async fn a_broken_expression_in_the_body_is_caught_as_an_expression_error() {
    let (log, exec) = setup();
    let broken = step_at(8, "bad", "${ error(\"bad\") }", "");
    let w = guard_task(&[broken], "", &[h("c")]);
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:c"));
    let record = &caught(&log)[0].payload["error"];
    assert_eq!(record["type"], json!(format!("{ERROR_TYPE}/expression")));
    assert_eq!(record["instance"], json!(attempt(0, "0/bad")));
    assert!(
        record["detail"].as_str().unwrap().contains("`with.prompt`"),
        "{record}"
    );
    assert!(ran(&exec).iter().all(|p| !p.contains("/bad")));
}

#[tokio::test]
async fn a_cancelled_failure_is_caught_as_a_runtime_error() {
    let (log, exec) = setup();
    exec.fail_first("a", 1, "stopped");
    exec.fail_kind("a", StepErrorKind::Cancelled);
    let w = guard_task(&[g("a")], "", &[h("c")]);
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:c"));
    assert_eq!(
        caught(&log)[0].payload["error"]["type"],
        json!(format!("{ERROR_TYPE}/runtime"))
    );
}

#[tokio::test]
async fn the_context_exports_of_a_failed_attempt_stay() {
    let (log, exec) = setup();
    exec.fail_first("bad", 1, "boom");
    let export = "export:\n  as: '${ { n: (($context.n // 0) + 1) } }'";
    let guarded = [
        step_at(8, "ex", "p", export),
        step_at(8, "bad", "${ \"\\($context.n)\" }", ""),
    ];
    let w = guard_task(&guarded, &retries(1), &[]);
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:bad"));
    // Attempt 1 sees the export of attempt 0 and adds its own.
    assert_eq!(prompts_of(&exec, "bad"), ["1", "2"]);
}

// ---- container data flow ----

fn probe_prompt() -> &'static str {
    "${ \"in=\\(. | tojson) ctx=\\($context | tojson)\" }"
}

#[tokio::test]
async fn the_try_shapes_its_input_and_output_and_exports_to_the_context() {
    let (log, exec) = setup();
    exec.fail_first("p1", 1, "boom");
    let flow = "input:\n  from: '${ { n: .n } }'\noutput:\n  as: '${ { wrapped: ., seen: $input } }'\nexport:\n  as: '${ { ctx: .wrapped } }'";
    let guarded = [step_at(8, "p1", probe_prompt(), "")];
    let after = step_at(2, "after", probe_prompt(), "");
    let w = workflow(&[try_at("guard", &guarded, &retries(1), &[], flow), after]);
    let outcome = go(&log, &exec, &w, json!({ "n": 1, "m": 2 })).await;
    assert_eq!(outcome, completed("out:after"));
    // Every attempt receives the try's transformed input.
    let ctx = "{\"n\":1,\"m\":2}";
    assert_eq!(
        prompts_of(&exec, "p1"),
        vec![format!("in={{\"n\":1}} ctx={ctx}"); 2]
    );
    assert_eq!(
        prompts_of(&exec, "after"),
        ["in={\"wrapped\":\"out:p1\",\"seen\":{\"n\":1}} ctx={\"ctx\":\"out:p1\"}"]
    );
}

#[tokio::test]
async fn the_output_of_catch_do_is_the_output_of_the_try() {
    let (log, exec) = setup();
    exec.fail_always("a", "boom");
    exec.succeed("c", json!("recovered"));
    let flow = "output:\n  as: '${ { got: ., seen: $input } }'";
    let handler = step_at(10, "c", probe_prompt(), "");
    let w = workflow(&[try_at("guard", &[g("a")], "", &[handler], flow)]);
    let outcome = go(&log, &exec, &w, json!({ "n": 1 })).await;
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!({ "got": "recovered", "seen": { "n": 1 } })
        }
    );
    // `catch.do` starts from the try's input.
    assert_eq!(
        prompts_of(&exec, "c"),
        ["in={\"n\":1} ctx={\"n\":1}".to_owned()]
    );
}

// ---- replay ----

/// The events up to and including the first one of `kind` on `path`, as a crash right after it
/// would leave them.
fn cut_after(all: &[Event], kind: EventKind, path: &str) -> Vec<Event> {
    let end = all
        .iter()
        .position(|e| e.kind == kind && e.step_path.as_deref() == Some(path))
        .unwrap();
    all[..=end].to_vec()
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

/// A full run in which `b` fails once and the second attempt succeeds, and its workflow.
async fn flaky_run() -> (Workflow, Vec<Event>) {
    let (log, exec) = setup();
    exec.fail_first("b", 1, "boom");
    let w = guard_task(&[g("a"), g("b")], &retries(2), &[h("c")]);
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:b"));
    (w, events(&log, "r"))
}

#[tokio::test]
async fn rerunning_a_completed_run_with_caught_failures_executes_nothing() {
    let (log, exec) = setup();
    exec.fail_first("b", 1, "boom");
    let w = guard_task(&[g("a"), g("b")], &retries(2), &[h("c")]);
    let first = go(&log, &exec, &w, json!({})).await;
    let logged = events(&log, "r").len();
    exec.clear_calls();
    let again = go(&log, &exec, &w, json!({})).await;
    assert_eq!(first, again);
    assert_eq!(ran(&exec).len(), 0);
    assert_eq!(events(&log, "r").len(), logged);
}

#[tokio::test]
async fn a_rerun_interrupted_in_attempt_one_does_not_run_attempt_zero_again() {
    let (w, all) = flaky_run().await;
    let cut = cut_after(&all, EventKind::StepCompleted, &attempt(1, "0/a"));
    let (log, exec) = setup();
    append_all(&log, &cut);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(outcome, completed("out:b"));
    assert_eq!(ran(&exec), [attempt(1, "1/b")]);
    // No second record of the caught failure.
    assert_eq!(caught(&log).len(), 1);
    assert_eq!(count_at(&log, EventKind::StepFailed, &attempt(0, "1/b")), 1);
    assert_eq!(
        count_at(&log, EventKind::StepStarted, &attempt(0, "1/b")),
        1
    );
    assert_eq!(status(&log).state, RunPhase::Completed);
}

#[tokio::test]
async fn a_rerun_after_error_caught_raises_the_failure_again_without_running_the_step() {
    let (w, all) = flaky_run().await;
    let cut = cut_after(&all, EventKind::ErrorCaught, T);
    let (log, exec) = setup();
    append_all(&log, &cut);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(outcome, completed("out:b"));
    // Attempt 0 is replayed: `b` is not run again, and attempt 1 runs whole.
    assert_eq!(ran(&exec), [attempt(1, "0/a"), attempt(1, "1/b")]);
    assert_eq!(caught(&log).len(), 1);
    assert_eq!(count_at(&log, EventKind::StepFailed, &attempt(0, "1/b")), 1);
    assert_eq!(
        count_at(&log, EventKind::StepStarted, &attempt(0, "1/b")),
        1
    );
    assert_eq!(count_kind(&log, EventKind::RunFailed), 0);
}

#[tokio::test]
async fn a_rerun_after_a_caught_catch_do_failure_goes_straight_to_catch_do() {
    let (log, exec) = setup();
    exec.fail_always("a", "boom");
    let w = guard_task(&[g("a")], "", &[h("c")]);
    go(&log, &exec, &w, json!({})).await;
    let cut = cut_after(&events(&log, "r"), EventKind::ErrorCaught, T);

    let (log, exec) = setup();
    append_all(&log, &cut);
    exec.fail_always("a", "boom");
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:c"));
    assert_eq!(ran(&exec), [format!("{T}/catch/do/0/c")]);
    assert_eq!(caught(&log).len(), 1);
}

#[tokio::test]
async fn a_failure_without_error_caught_runs_again_on_a_rerun() {
    let (w, all) = flaky_run().await;
    // A crash after `step_failed` and before `error_caught`.
    let cut = cut_after(&all, EventKind::StepFailed, &attempt(0, "1/b"));
    let (log, exec) = setup();
    append_all(&log, &cut);
    let outcome = go(&log, &exec, &w, json!({})).await;
    // The step runs again as its second attempt, and this time succeeds: no catch at all.
    assert_eq!(outcome, completed("out:b"));
    assert_eq!(ran(&exec), [attempt(0, "1/b")]);
    assert_eq!(caught(&log).len(), 0);
    assert_eq!(
        count_at(&log, EventKind::StepStarted, &attempt(0, "1/b")),
        2
    );
}

// ---- parse guard ----

#[test]
fn the_workflows_above_parse() {
    // Guards the builders against drifting from the parser.
    let w = parse_workflow(&format!(
        "{HEAD}{}",
        try_at("guard", &[g("a")], &retries(1), &[h("c")], "")
    ));
    assert!(w.is_ok(), "{w:?}");
}

#[test]
fn the_engine_trait_is_in_scope() {
    // `Engine::preflight` accepts a try.
    let (log, exec) = setup();
    let w = guard_task(&[g("a")], &retries(1), &[h("c")]);
    assert!(LocalEngine::new(log, exec).preflight(&w).is_ok());
}

// ---- replay of retry delays and attempt numbers ----

/// `catch.retry` with `count` retries and a delay of one hour, which a test never waits out.
fn retries_long_delay(count: u64) -> String {
    format!("retry:\n  limit:\n    attempt:\n      count: {count}\n  delay: {{ hours: 1 }}\n")
}

/// The events up to and including the `nth` (0-based) `error_caught` on `path`.
fn cut_after_caught(all: &[Event], path: &str, nth: usize) -> Vec<Event> {
    let end = all
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == EventKind::ErrorCaught && e.step_path.as_deref() == Some(path))
        .map(|(i, _)| i)
        .nth(nth)
        .unwrap();
    all[..=end].to_vec()
}

#[tokio::test]
async fn a_rerun_cut_after_error_caught_runs_the_next_attempt_after_its_delay() {
    let w = guard_task(&[g("a"), g("b")], &retries(1), &[]);
    let (full, exec) = setup();
    exec.fail_first("b", 1, "boom");
    go(&full, &exec, &w, json!({})).await;
    let cut = cut_after(&events(&full, "r"), EventKind::ErrorCaught, T);

    let (log, exec) = setup();
    append_all(&log, &cut);
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:b"));
    // Attempt 0 is not run again; attempt 1 runs whole. The delay itself is not observable in
    // the log, so this pins the route around it.
    assert_eq!(ran(&exec), [attempt(1, "0/a"), attempt(1, "1/b")]);
    assert_eq!(caught(&log).len(), 1);
}

#[test]
fn a_rerun_cut_after_attempt_one_began_does_not_wait_the_delay_again() {
    // This runtime has no timer, so any wait in the engine panics at once.
    let timerless = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let timed = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let w = guard_task(&[g("a"), g("b")], &retries_long_delay(1), &[]);
    // The log is built by hand: with a one-hour delay a real run would take that long.
    let (log, exec) = setup();
    exec.fail_first("b", 1, "boom");
    let quick = guard_task(&[g("a"), g("b")], &retries(1), &[]);
    timed.block_on(go(&log, &exec, &quick, json!({})));
    let mut cut = crash_after_step(&events(&log, "r"), &attempt(1, "0/a"));
    // The log must name the workflow it is resumed with.
    cut[0].payload["workflow"] = serde_json::to_value(&w).unwrap();

    let (log, exec) = setup();
    append_all(&log, &cut);
    let outcome = timerless.block_on(go(&log, &exec, &w, json!({})));
    assert_eq!(outcome, completed("out:b"));
    assert_eq!(ran(&exec), [attempt(1, "1/b")]);
}

/// The events up to and including the completion of step `path`.
fn crash_after_step(all: &[Event], path: &str) -> Vec<Event> {
    cut_after(all, EventKind::StepCompleted, path)
}

#[tokio::test]
async fn attempt_ten_is_not_confused_with_attempt_one_on_replay() {
    let w = guard_task(&[g("a")], &retries(10), &[]);
    let (full, exec) = setup();
    exec.fail_first("a", 10, "boom");
    assert_eq!(go(&full, &exec, &w, json!({})).await, completed("out:a"));
    let all = events(&full, "r");
    assert_eq!(ran(&exec).len(), 11);
    assert_eq!(caught(&full).len(), 10);

    // Cut after the failure of attempt 1: attempts 2 to 10 still run, once each.
    let (log, exec) = setup();
    exec.fail_first("a", 8, "boom");
    append_all(&log, &cut_after_caught(&all, T, 1));
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:a"));
    let expected: Vec<String> = (2..=10).map(|k| attempt(k, "0/a")).collect();
    assert_eq!(ran(&exec), expected);
    assert_eq!(caught(&log).len(), 10);

    // A finished run replays to the same outcome with no call.
    exec.clear_calls();
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:a"));
    assert_eq!(ran(&exec).len(), 0);
    assert_eq!(caught(&log).len(), 10);
}

// ---- run-start validation inside nested lists ----

/// A task at list indent `indent` with the raw `body` lines under it.
fn raw_at(indent: usize, name: &str, body: &str) -> String {
    let pad = " ".repeat(indent);
    let mut text = format!("{pad}- {name}:\n");
    for line in body.lines() {
        writeln!(text, "{pad}    {line}").unwrap();
    }
    text
}

/// Run `w` and return the error; nothing may be logged or executed.
async fn refused(w: &Workflow) -> EngineError {
    let (log, exec) = setup();
    let err = LocalEngine::new(log.clone(), exec.clone())
        .run("r", w, items(&json!([1, 2])))
        .await
        .unwrap_err();
    assert_eq!(events(&log, "r"), Vec::<Event>::new(), "nothing is logged");
    assert_eq!(ran(&exec), Vec::<String>::new());
    err
}

const LISTEN: &str = "listen:\n  to:\n    one:\n      with:\n        type: example.com.approval";
const FORK: &str = "fork:\n  branches:\n    - left:\n        call: agent-session:1.0.0@default\n        with: { agent: a, prompt: p, cwd: /work }";

#[tokio::test]
async fn listen_and_fork_are_refused_in_for_try_and_catch_bodies() {
    for body in [LISTEN, FORK] {
        let in_for = workflow(&[for_in(2, "loop", ROUNDS, "", &[raw_at(8, "x", body)])]);
        let in_try = guard_task(&[raw_at(8, "x", body)], "", &[h("c")]);
        let in_catch = guard_task(&[g("a")], "", &[raw_at(10, "x", body)]);
        for w in [in_for, in_try, in_catch] {
            let err = refused(&w).await;
            assert!(
                matches!(&err, EngineError::NotExecutableYet { path, .. } if path.ends_with("/x")),
                "{body}: {err:?}"
            );
        }
    }
}

#[tokio::test]
async fn data_flow_keys_on_a_switch_in_a_for_body_are_refused() {
    for key in [
        "input:\n  from: '${ . }'",
        "output:\n  as: '${ . }'",
        "export:\n  as: '${ . }'",
    ] {
        let route = raw_at(
            8,
            "route",
            &format!("switch:\n  - c:\n      then: continue\n{key}"),
        );
        let w = workflow(&[for_in(2, "loop", ROUNDS, "", &[route])]);
        let err = refused(&w).await;
        assert!(
            matches!(&err, EngineError::NotExecutableYet { path, .. } if path.ends_with("/route")),
            "{key}: {err:?}"
        );
    }
}

#[tokio::test]
async fn a_backward_then_is_refused_in_a_for_body_and_in_catch_do() {
    let in_for = workflow(&[for_in(
        2,
        "loop",
        ROUNDS,
        "",
        &[step_at(8, "a", "p", ""), step_at(8, "b", "p", "then: a")],
    )]);
    let in_catch = guard_task(&[g("a")], "", &[h("c"), step_at(10, "d", "p", "then: c")]);
    for (w, task) in [(in_for, "b"), (in_catch, "d")] {
        let err = refused(&w).await;
        assert!(
            matches!(&err, EngineError::BackwardJump { path, .. } if path.ends_with(task)),
            "{task}: {err:?}"
        );
    }
}

#[tokio::test]
async fn a_retry_delay_that_cannot_be_slept_is_refused_before_the_run_starts() {
    let retry =
        "retry:\n  limit:\n    attempt:\n      count: 1\n  delay: { days: 18446744073709551615 }\n";
    let w = guard_task(&[g("a")], retry, &[]);
    let err = refused(&w).await;
    assert!(
        matches!(&err, EngineError::BadRetryDelay { path, .. } if path == T),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_wait_that_cannot_be_slept_is_refused_inside_a_try_body() {
    let pause = raw_at(8, "pause", "wait:\n  days: 18446744073709551615");
    let w = guard_task(&[pause], "", &[h("c")]);
    let err = refused(&w).await;
    assert!(
        matches!(&err, EngineError::BadWaitDuration { path, .. } if path.ends_with("/pause")),
        "{err:?}"
    );
}

// ---- a loop cap inside catch.do ----

#[tokio::test]
async fn a_loop_cap_reached_inside_catch_do_is_not_caught_by_an_outer_try() {
    let (log, exec) = setup();
    exec.fail_always("a", "boom");
    let capped = for_in(
        16,
        "loop",
        ROUNDS,
        "while: '${ true }'",
        &[step_at(22, "w", "p", "")],
    );
    let inner = try_in(8, "inner", &[step_at(14, "a", "p", "")], "", &[capped], "");
    let outer_handler = step_at(10, "oh", "p", "");
    let w = workflow(&[try_at(
        "outer",
        &[inner],
        &retries_no_delay(1),
        &[outer_handler],
        "",
    )]);
    let outcome = go(&log, &exec, &w, items(&json!([1, 2]))).await;
    let loop_path = "/do/0/outer/try/0/do/0/inner/catch/do/0/loop";
    assert_eq!(failed(&outcome).0, loop_path);
    assert!(failed(&outcome).1.starts_with("loop cap reached:"));
    // Only the inner `try` caught something (the failure of `a`); the cap went past both.
    assert_eq!(caught(&log).len(), 1);
    assert!(!ran(&exec).iter().any(|p| p.contains("/oh")));
    let kind = events(&log, "r")
        .into_iter()
        .find(|e| e.kind == EventKind::StepFailed && e.step_path.as_deref() == Some(loop_path))
        .unwrap()
        .payload["kind"]
        .clone();
    assert_eq!(kind, json!("loop_cap_reached"));
}

// ---- flow directives inside a try ----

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

fn skip(path: &str, reason: &str) -> (String, String) {
    (path.to_owned(), reason.to_owned())
}

#[tokio::test]
async fn then_exit_in_a_try_body_skips_the_rest_of_the_attempt_and_the_try_completes() {
    let (log, exec) = setup();
    let guarded = [step_at(8, "a", "p", "then: exit"), g("b")];
    let w = workflow(&[try_at("guard", &guarded, "", &[h("c")], ""), agent("after")]);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(outcome, completed("out:after"));
    assert_eq!(ran(&exec), [attempt(0, "0/a"), "/do/1/after".to_owned()]);
    assert_eq!(skips(&log), [skip(&attempt(0, "1/b"), "exited")]);
    assert_eq!(prompts_of(&exec, "after"), ["p"]);
    assert_eq!(caught(&log).len(), 0);
}

#[tokio::test]
async fn then_exit_in_a_try_body_gives_the_output_so_far() {
    let (log, exec) = setup();
    let guarded = [step_at(8, "a", "p", "then: exit"), g("b")];
    let w = guard_task(&guarded, "", &[h("c")]);
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:a"));
}

#[tokio::test]
async fn then_exit_in_catch_do_skips_the_rest_of_the_handler() {
    let (log, exec) = setup();
    exec.fail_always("a", "boom");
    let handler = [step_at(10, "c", "p", "then: exit"), h("d")];
    let w = workflow(&[try_at("guard", &[g("a")], "", &handler, ""), agent("after")]);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(outcome, completed("out:after"));
    assert_eq!(
        ran(&exec),
        [
            attempt(0, "0/a"),
            format!("{T}/catch/do/0/c"),
            "/do/1/after".to_owned()
        ]
    );
    assert_eq!(skips(&log), [skip(&format!("{T}/catch/do/1/d"), "exited")]);
}

#[tokio::test]
async fn then_end_in_a_try_body_ends_the_run() {
    let (log, exec) = setup();
    let guarded = [step_at(8, "a", "p", "then: end"), g("b")];
    let w = workflow(&[try_at("guard", &guarded, "", &[h("c")], ""), agent("after")]);
    let outcome = go(&log, &exec, &w, json!({})).await;
    assert_eq!(outcome, completed("out:a"));
    assert_eq!(ran(&exec), [attempt(0, "0/a")]);
    assert_eq!(
        skips(&log),
        [
            skip(&attempt(0, "1/b"), "ended"),
            skip("/do/1/after", "ended")
        ]
    );
}

// ---- failures of a container's own work inside a try ----

/// A `do` container inside a top-level try body whose own `output.as` always fails.
fn failing_output_do() -> String {
    format!(
        "        - inner:\n            do:\n{}            output:\n              as: '${{ error(\"bad\") }}'\n",
        step_at(14, "x", "p", "")
    )
}

fn failing_in_loop() -> String {
    for_in(8, "loop", ROUNDS, "", &[step_at(14, "w", "p", "")])
}

fn failing_while_loop() -> String {
    for_in(
        8,
        "loop",
        ROUNDS,
        "while: '${ error(\"bad\") }'",
        &[step_at(14, "w", "p", "")],
    )
}

/// Run `w`, check the container failure was caught and `catch.do` ran, then rerun: the same
/// output, no executor call and no new event.
async fn caught_and_replayed(w: &Workflow, input: Value, failed_path: &str) {
    let (log, exec) = setup();
    let outcome = go(&log, &exec, w, input.clone()).await;
    assert_eq!(outcome, completed("out:c"));
    assert_eq!(
        caught_summary(&log),
        [(T.to_owned(), 0, failed_path.to_owned(), "catch".to_owned())]
    );
    assert_eq!(ran(&exec).last().unwrap(), &format!("{T}/catch/do/0/c"));
    let logged = events(&log, "r").len();
    exec.clear_calls();
    assert_eq!(go(&log, &exec, w, input).await, outcome);
    assert_eq!(ran(&exec).len(), 0);
    assert_eq!(events(&log, "r").len(), logged);
}

#[tokio::test]
async fn a_failing_output_as_on_a_do_in_a_try_is_caught() {
    let w = guard_task(&[failing_output_do()], "", &[h("c")]);
    caught_and_replayed(&w, json!({}), &attempt(0, "0/inner")).await;
}

#[tokio::test]
async fn a_for_in_that_is_not_an_array_in_a_try_is_caught() {
    let w = guard_task(&[failing_in_loop()], "", &[h("c")]);
    caught_and_replayed(&w, items(&json!(5)), &attempt(0, "0/loop")).await;
}

#[tokio::test]
async fn a_failing_while_in_a_try_is_caught() {
    let w = guard_task(&[failing_while_loop()], "", &[h("c")]);
    caught_and_replayed(&w, items(&json!([1])), &attempt(0, "0/loop")).await;
}

// ---- interrupted runs ----

#[tokio::test]
async fn a_run_interrupted_inside_catch_do_resumes_with_the_next_step_and_the_error() {
    let handler = [h("h1"), step_at(10, "h2", ERROR_PROMPT, "")];
    let w = guard_task(&[g("a")], "", &handler);
    let (full, exec) = setup();
    exec.fail_always("a", "boom");
    assert_eq!(go(&full, &exec, &w, json!({})).await, completed("out:h2"));
    let cut = crash_after_step(&events(&full, "r"), &format!("{T}/catch/do/0/h1"));

    let (log, exec) = setup();
    exec.fail_always("a", "boom");
    append_all(&log, &cut);
    assert_eq!(go(&log, &exec, &w, json!({})).await, completed("out:h2"));
    assert_eq!(ran(&exec), [format!("{T}/catch/do/1/h2")]);
    // `$error` is bound again from the record.
    assert_eq!(
        prompts_of(&exec, "h2"),
        [format!("boom|{}", attempt(0, "0/a"))]
    );
    assert_eq!(caught(&log).len(), 1);
}

#[tokio::test]
async fn a_for_in_a_try_interrupted_at_a_pass_boundary_resumes_at_the_next_pass() {
    let looped = for_in(
        8,
        "loop",
        ROUNDS,
        "",
        &[step_at(14, "w", "${ \"\\($round)\" }", "")],
    );
    let w = guard_task(&[looped], &retries(1), &[h("c")]);
    let input = items(&json!([1, 2, 3]));
    let pass = |k: u32| attempt(0, &format!("0/loop/for/{k}/do/0/w"));
    let (full, exec) = setup();
    assert_eq!(
        go(&full, &exec, &w, input.clone()).await,
        completed("out:w")
    );
    let cut = crash_after_step(&events(&full, "r"), &pass(1));

    let (log, exec) = setup();
    append_all(&log, &cut);
    assert_eq!(go(&log, &exec, &w, input).await, completed("out:w"));
    assert_eq!(ran(&exec), [pass(2)]);
    assert_eq!(prompts_of(&exec, "w"), ["3"]);
    assert_eq!(caught(&log).len(), 0);
}
