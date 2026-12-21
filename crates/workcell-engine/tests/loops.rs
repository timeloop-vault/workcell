//! Behaviour tests for `for` loops: passes with their number in the step path, loop variables,
//! `while`, the loop cap, flow directives inside a pass, container data flow and replay. They go
//! through the public API only.

mod common;

use std::fmt::Write as _;

use common::*;
use serde_json::{Value, json};
use workcell_engine::{
    Engine, Event, EventKind, EventLog, LocalEngine, RunOutcome, RunPhase, RunStatus, Workflow,
    parse_workflow,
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

/// A body step with a plain prompt, at the indent of a loop body.
fn body(name: &str, extra: &str) -> String {
    step_at(8, name, "p", extra)
}

/// A top-level `for` task: `spec` is the `for` mapping, `extra` are task-level lines (such as
/// `while`).
fn for_at(name: &str, spec: &str, extra: &str, children: &[String]) -> String {
    let mut text = format!("  - {name}:\n      for: {spec}\n");
    for line in extra.lines() {
        writeln!(text, "      {line}").unwrap();
    }
    text.push_str("      do:\n");
    text.push_str(&children.concat());
    text
}

/// `for: each: round, in: .items`.
const ROUNDS: &str = "{ each: round, in: '${ .items }' }";

fn items(list: &Value) -> Value {
    json!({ "items": list })
}

fn setup() -> (EventLog, FakeExecutor) {
    (EventLog::open_in_memory().unwrap(), FakeExecutor::new())
}

async fn go(log: &EventLog, exec: &FakeExecutor, w: &Workflow, input: Value) -> RunOutcome {
    LocalEngine::new(log.clone(), exec.clone())
        .run("r", w, input)
        .await
        .unwrap()
}

fn completed(output: Value) -> RunOutcome {
    RunOutcome::Completed { output }
}

fn ran(exec: &FakeExecutor) -> Vec<String> {
    exec.call_paths()
}

/// The resolved prompts of every call of step `name`, in order.
fn prompts_of(exec: &FakeExecutor, name: &str) -> Vec<String> {
    exec.calls()
        .into_iter()
        .filter(|c| c.name == name)
        .map(|c| c.call.prompt)
        .collect()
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

fn pair(path: &str, reason: &str) -> (String, String) {
    (path.to_owned(), reason.to_owned())
}

fn status(log: &EventLog) -> RunStatus {
    RunStatus::from_events("r", &events(log, "r")).unwrap()
}

fn kinds_at(log: &EventLog, path: &str) -> Vec<EventKind> {
    events(log, "r")
        .iter()
        .filter(|e| e.step_path.as_deref() == Some(path))
        .map(|e| e.kind)
        .collect()
}

fn failed(outcome: &RunOutcome) -> (&str, &str) {
    match outcome {
        RunOutcome::Failed { step_path, message } => (step_path, message),
        other => panic!("expected a failed run, got {other:?}"),
    }
}

const PASS: &str = "/do/0/loop/for";

// ---- variables and paths ----

#[tokio::test]
async fn each_and_index_are_visible_in_a_task_of_every_pass() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "",
        &[step_at(8, "show", "${ \"\\($round)@\\($index)\" }", "")],
    )]);
    let outcome = go(&log, &exec, &w, items(&json!(["x", "y", "z"]))).await;
    assert_eq!(outcome, completed(json!("out:show")));
    assert_eq!(prompts_of(&exec, "show"), ["x@0", "y@1", "z@2"]);
}

#[tokio::test]
async fn at_names_the_index_variable() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        "{ each: round, in: '${ .items }', at: n }",
        "",
        &[step_at(8, "show", "${ \"\\($round)@\\($n)\" }", "")],
    )]);
    go(&log, &exec, &w, items(&json!(["x", "y"]))).await;
    assert_eq!(prompts_of(&exec, "show"), ["x@0", "y@1"]);
}

#[tokio::test]
async fn each_pass_has_its_own_step_paths() {
    let (log, exec) = setup();
    exec.succeed("before", items(&json!([1, 2])));
    let w = workflow(&[
        agent("before"),
        for_at(
            "work-loop",
            ROUNDS,
            "",
            &[body("build", ""), body("test", "")],
        ),
    ]);
    go(&log, &exec, &w, items(&json!([1, 2]))).await;
    assert_eq!(
        ran(&exec),
        [
            "/do/0/before",
            "/do/1/work-loop/for/0/do/0/build",
            "/do/1/work-loop/for/0/do/1/test",
            "/do/1/work-loop/for/1/do/0/build",
            "/do/1/work-loop/for/1/do/1/test",
        ]
    );
    // The loop itself writes no record on the normal path.
    assert_eq!(kinds_at(&log, "/do/1/work-loop"), Vec::<EventKind>::new());
    assert_eq!(status(&log).state, RunPhase::Completed);
}

#[tokio::test]
async fn a_pass_gets_the_previous_pass_output_and_the_loop_output_is_the_last() {
    let (log, exec) = setup();
    exec.succeed("last", json!("tail"));
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "",
        &[
            step_at(8, "head", "${ \"in=\\(. | tojson)\" }", ""),
            body("last", ""),
        ],
    )]);
    let outcome = go(&log, &exec, &w, items(&json!([1, 2, 3]))).await;
    assert_eq!(outcome, completed(json!("tail")));
    assert_eq!(
        prompts_of(&exec, "head"),
        [r#"in={"items":[1,2,3]}"#, r#"in="tail""#, r#"in="tail""#,]
    );
}

#[tokio::test]
async fn context_is_carried_across_passes() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "",
        &[
            body(
                "bump",
                "export:\n  as: '${ { n: (($context.n // 0) + 1) } }'",
            ),
            step_at(8, "seen", "${ \"n=\\($context.n)\" }", ""),
        ],
    )]);
    go(&log, &exec, &w, items(&json!([1, 2, 3]))).await;
    assert_eq!(prompts_of(&exec, "seen"), ["n=1", "n=2", "n=3"]);
}

#[tokio::test]
async fn nested_loops_shadow_and_restore_the_outer_variables() {
    let (log, exec) = setup();
    let inner = format!(
        "        - inner:\n            for: {{ each: x, in: '${{ [10, 20] }}' }}\n            do:\n{}",
        step_at(14, "deep", "${ \"\\($x)/\\($index)\" }", "")
    );
    let w = workflow(&[for_at(
        "loop",
        "{ each: x, in: '${ .items }' }",
        "",
        &[inner, step_at(8, "after", "${ \"\\($x)/\\($index)\" }", "")],
    )]);
    go(&log, &exec, &w, items(&json!([1, 2]))).await;
    assert_eq!(prompts_of(&exec, "deep"), ["10/0", "20/1", "10/0", "20/1"]);
    assert_eq!(prompts_of(&exec, "after"), ["1/0", "2/1"]);
    assert_eq!(
        ran(&exec)[..2],
        [
            format!("{PASS}/0/do/0/inner/for/0/do/0/deep"),
            format!("{PASS}/0/do/0/inner/for/1/do/0/deep"),
        ]
    );
}

#[tokio::test]
async fn the_loop_variables_are_gone_after_the_loop() {
    // The parser refuses `$round` outside the loop, so check the engine side with the loop's own
    // `output.as`, which runs after the last pass: only `$input` is bound there.
    let (log, exec) = setup();
    let w = workflow(&[
        for_at(
            "loop",
            ROUNDS,
            "output:\n  as: '${ { out: ., seen: $input.items } }'",
            &[body("one", "")],
        ),
        step_at(2, "after", "${ . | tojson }", ""),
    ]);
    go(&log, &exec, &w, items(&json!([1]))).await;
    assert_eq!(
        prompts_of(&exec, "after"),
        [r#"{"out":"out:one","seen":[1]}"#]
    );
}

// ---- while and the cap ----

#[tokio::test]
async fn a_while_that_is_false_before_the_first_pass_runs_no_pass() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "while: '${ $index > 0 }'",
        &[body("never", "")],
    )]);
    let input = items(&json!([1, 2]));
    let outcome = go(&log, &exec, &w, input.clone()).await;
    assert_eq!(outcome, completed(input));
    assert_eq!(ran(&exec), Vec::<String>::new());
    assert!(events(&log, "r").iter().all(|e| e.step_path.is_none()));
}

#[tokio::test]
async fn a_while_that_turns_false_ends_the_loop_early_and_normally() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "while: '${ $index < 2 }'",
        &[body("work", "")],
    )]);
    let outcome = go(&log, &exec, &w, items(&json!([1, 2, 3, 4]))).await;
    assert_eq!(outcome, completed(json!("out:work")));
    assert_eq!(
        ran(&exec),
        [format!("{PASS}/0/do/0/work"), format!("{PASS}/1/do/0/work")]
    );
    // Later items get no records at all.
    assert!(
        events(&log, "r")
            .iter()
            .all(|e| !e.step_path.as_deref().unwrap_or("").contains("/for/2/"))
    );
    assert_eq!(status(&log).state, RunPhase::Completed);
}

#[tokio::test]
async fn the_list_running_out_with_while_still_true_fails_the_run() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "while: '${ $index < 100 }'",
        &[body("work", "")],
    )]);
    let outcome = go(&log, &exec, &w, items(&json!([1, 2, 3]))).await;
    let (path, message) = failed(&outcome);
    assert_eq!(path, "/do/0/loop");
    assert!(message.starts_with("loop cap reached:"), "{message}");
    assert!(
        message.contains("/do/0/loop") && message.contains("3 passes"),
        "{message}"
    );
    assert_eq!(ran(&exec).len(), 3);
    assert_eq!(
        kinds_at(&log, "/do/0/loop"),
        [EventKind::StepStarted, EventKind::StepFailed]
    );
    let all = events(&log, "r");
    let started = all
        .iter()
        .find(|e| e.kind == EventKind::StepStarted && e.step_path.as_deref() == Some("/do/0/loop"))
        .unwrap();
    assert!(started.payload.get("for").is_some(), "{}", started.payload);
    let failure = all
        .iter()
        .find(|e| e.kind == EventKind::StepFailed && e.step_path.as_deref() == Some("/do/0/loop"))
        .unwrap();
    assert_eq!(failure.payload["kind"], "loop_cap_reached");
    assert_eq!(status(&log).state, RunPhase::Failed);
}

#[tokio::test]
async fn without_a_while_the_end_of_the_list_is_a_normal_end() {
    let (log, exec) = setup();
    let w = workflow(&[for_at("loop", ROUNDS, "", &[body("work", "")])]);
    let outcome = go(&log, &exec, &w, items(&json!([1, 2]))).await;
    assert_eq!(outcome, completed(json!("out:work")));
}

#[tokio::test]
async fn an_empty_list_never_hits_the_cap() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "while: '${ true }'",
        &[body("work", "")],
    )]);
    let input = items(&json!([]));
    let outcome = go(&log, &exec, &w, input.clone()).await;
    assert_eq!(outcome, completed(input));
    assert_eq!(ran(&exec), Vec::<String>::new());
}

#[tokio::test]
async fn an_in_that_is_not_an_array_fails_the_loop_step() {
    let (log, exec) = setup();
    let w = workflow(&[for_at("loop", ROUNDS, "", &[body("work", "")])]);
    let outcome = go(&log, &exec, &w, items(&json!(5))).await;
    let (path, message) = failed(&outcome);
    assert_eq!(path, "/do/0/loop");
    assert!(message.contains("for.in"), "{message}");
    assert_eq!(ran(&exec), Vec::<String>::new());
    assert_eq!(
        kinds_at(&log, "/do/0/loop"),
        [EventKind::StepStarted, EventKind::StepFailed]
    );
}

#[tokio::test]
async fn a_broken_while_fails_the_loop_step() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "while: '${ $round }'",
        &[body("work", "")],
    )]);
    let outcome = go(&log, &exec, &w, items(&json!([1]))).await;
    let (path, message) = failed(&outcome);
    assert_eq!(path, "/do/0/loop");
    assert!(message.contains("while"), "{message}");
}

// ---- flow directives inside a pass ----

#[tokio::test]
async fn then_exit_ends_only_the_pass() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "",
        &[body("a", "then: exit"), body("b", "")],
    )]);
    let outcome = go(&log, &exec, &w, items(&json!([1, 2, 3]))).await;
    assert_eq!(outcome, completed(json!("out:a")));
    assert_eq!(ran(&exec).len(), 3);
    assert_eq!(
        skips(&log),
        [
            pair(&format!("{PASS}/0/do/1/b"), "exited"),
            pair(&format!("{PASS}/1/do/1/b"), "exited"),
            pair(&format!("{PASS}/2/do/1/b"), "exited"),
        ]
    );
}

#[tokio::test]
async fn then_end_inside_a_pass_ends_the_run() {
    let (log, exec) = setup();
    let w = workflow(&[
        for_at("loop", ROUNDS, "", &[body("a", "then: end"), body("b", "")]),
        agent("after"),
    ]);
    let outcome = go(&log, &exec, &w, items(&json!([1, 2, 3]))).await;
    assert_eq!(outcome, completed(json!("out:a")));
    assert_eq!(ran(&exec), [format!("{PASS}/0/do/0/a")]);
    assert_eq!(
        skips(&log),
        [
            pair(&format!("{PASS}/0/do/1/b"), "ended"),
            pair("/do/1/after", "ended"),
        ]
    );
}

#[tokio::test]
async fn a_forward_then_inside_a_pass_jumps_within_the_pass() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "",
        &[body("a", "then: c"), body("b", ""), body("c", "")],
    )]);
    go(&log, &exec, &w, items(&json!([1, 2]))).await;
    assert_eq!(
        skips(&log),
        [
            pair(&format!("{PASS}/0/do/1/b"), "jumped"),
            pair(&format!("{PASS}/1/do/1/b"), "jumped"),
        ]
    );
}

#[tokio::test]
async fn an_if_skip_is_recorded_per_pass() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "",
        &[body("gated", "if: '${ $index == 1 }'")],
    )]);
    go(&log, &exec, &w, items(&json!([1, 2, 3]))).await;
    assert_eq!(ran(&exec), [format!("{PASS}/1/do/0/gated")]);
    assert_eq!(
        skips(&log),
        [
            pair(&format!("{PASS}/0/do/0/gated"), "condition"),
            pair(&format!("{PASS}/2/do/0/gated"), "condition"),
        ]
    );
}

// ---- data flow on the loop ----

#[tokio::test]
async fn the_loop_applies_input_output_export_and_then() {
    let (log, exec) = setup();
    let w = workflow(&[
        for_at(
            "loop",
            ROUNDS,
            "input:\n  from: '${ { items: [7, 8], tag: \"t\" } }'\n\
             output:\n  as: '${ { out: ., tag: $input.tag } }'\n\
             export:\n  as: '${ { last: . } }'\nthen: end",
            &[step_at(8, "one", "${ \"\\($round)\" }", "")],
        ),
        agent("after"),
    ]);
    let outcome = go(&log, &exec, &w, items(&json!([1]))).await;
    // `in` reads the loop input, which `input.from` shaped.
    assert_eq!(prompts_of(&exec, "one"), ["7", "8"]);
    assert_eq!(outcome, completed(json!({ "out": "out:one", "tag": "t" })));
    assert_eq!(skips(&log), [pair("/do/1/after", "ended")]);
}

// ---- replay ----

/// The events of a finished run up to and including the completion of `path`, as a crash after
/// that step would leave them.
fn crash_after(all: &[Event], path: &str) -> Vec<Event> {
    let end = all
        .iter()
        .position(|e| e.kind == EventKind::StepCompleted && e.step_path.as_deref() == Some(path))
        .unwrap();
    all[..=end].to_vec()
}

fn append_all(log: &EventLog, events: &[Event]) {
    for e in events {
        log.append(&workcell_engine::NewEvent {
            run_id: e.run_id.clone(),
            step_path: e.step_path.clone(),
            attempt: e.attempt,
            kind: e.kind,
            payload: e.payload.clone(),
        })
        .unwrap();
    }
}

#[tokio::test]
async fn a_rerun_mid_loop_executes_only_the_missing_steps() {
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "",
        &[body("first", ""), body("second", "")],
    )]);
    let input = items(&json!([1, 2, 3]));
    let (full, exec) = setup();
    go(&full, &exec, &w, input.clone()).await;
    let cut = crash_after(&events(&full, "r"), &format!("{PASS}/1/do/0/first"));

    let (log, exec) = setup();
    append_all(&log, &cut);
    let outcome = go(&log, &exec, &w, input).await;
    assert_eq!(outcome, completed(json!("out:second")));
    assert_eq!(
        ran(&exec),
        [
            format!("{PASS}/1/do/1/second"),
            format!("{PASS}/2/do/0/first"),
            format!("{PASS}/2/do/1/second"),
        ]
    );
    assert_eq!(status(&log).state, RunPhase::Completed);
}

#[tokio::test]
async fn a_rerun_after_the_cap_fails_again_without_running_a_step() {
    let (log, exec) = setup();
    let w = workflow(&[for_at(
        "loop",
        ROUNDS,
        "while: '${ true }'",
        &[body("work", "")],
    )]);
    let input = items(&json!([1, 2]));
    let first = go(&log, &exec, &w, input.clone()).await;
    assert_eq!(ran(&exec).len(), 2);
    exec.clear_calls();
    let again = go(&log, &exec, &w, input).await;
    assert_eq!(first, again);
    assert_eq!(failed(&again).0, "/do/0/loop");
    assert_eq!(ran(&exec), Vec::<String>::new());
}

#[test]
fn the_workflow_with_a_for_parses() {
    // Guards the builders above against drifting from the parser.
    let w = parse_workflow(&format!(
        "{HEAD}{}",
        for_at("loop", ROUNDS, "while: '${ true }'", &[body("a", "")])
    ));
    assert!(w.is_ok(), "{w:?}");
}
