//! Behaviour tests for `wait` tasks and for data flow (`input.from`, `output.as`, `export.as`) on
//! `do` containers. They go through the public API only.

mod common;

use std::fmt::Write as _;

use common::*;
use serde_json::{Value, json};
use workcell_engine::{
    Engine, EngineError, Event, EventKind, EventLog, LocalEngine, NewEvent, RunOutcome, Workflow,
    parse_workflow,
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
fn probe_at(indent: usize, name: &str, extra: &str) -> String {
    let body = format!(
        "call: agent-session:1.0.0@default\nwith:\n  agent: a\n  prompt: '${{ \"in=\\(. | \
         tojson) ctx=\\($context | tojson)\" }}'\n  cwd: /work\n{extra}"
    );
    task_at(indent, name, &body)
}

/// A `wait` of a few milliseconds, with `extra` task-level lines.
fn wait_at(indent: usize, name: &str, extra: &str) -> String {
    task_at(indent, name, &format!("wait:\n  milliseconds: 5\n{extra}"))
}

/// A `for` task with `children` (already built at indent + 8) and `extra` task-level lines.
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

// ---- observations ----

fn setup() -> (EventLog, FakeExecutor) {
    (EventLog::open_in_memory().unwrap(), FakeExecutor::new())
}

async fn go_in(log: &EventLog, exec: &FakeExecutor, w: &Workflow, input: Value) -> RunOutcome {
    LocalEngine::new(log.clone(), exec.clone())
        .run("r", w, input)
        .await
        .unwrap()
}

async fn go(log: &EventLog, exec: &FakeExecutor, w: &Workflow) -> RunOutcome {
    go_in(log, exec, w, json!({})).await
}

fn completed(output: Value) -> RunOutcome {
    RunOutcome::Completed { output }
}

fn ran(exec: &FakeExecutor) -> Vec<String> {
    exec.call_paths()
}

fn prompt_of(exec: &FakeExecutor, name: &str) -> String {
    exec.calls()
        .iter()
        .find(|c| c.name == name)
        .unwrap()
        .call
        .prompt
        .clone()
}

fn count(log: &EventLog, kind: EventKind, path: &str) -> usize {
    events(log, "r")
        .iter()
        .filter(|e| e.kind == kind && e.step_path.as_deref() == Some(path))
        .count()
}

fn payload_of(log: &EventLog, kind: EventKind, path: &str) -> Value {
    events(log, "r")
        .iter()
        .find(|e| e.kind == kind && e.step_path.as_deref() == Some(path))
        .unwrap()
        .payload
        .clone()
}

fn skipped(log: &EventLog) -> Vec<(String, String)> {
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

/// A log of run `r` holding only `prefix`, as if the process had stopped after the last event.
fn log_with(prefix: &[Event]) -> EventLog {
    let log = EventLog::open_in_memory().unwrap();
    for e in prefix {
        log.append(&NewEvent {
            run_id: e.run_id.clone(),
            step_path: e.step_path.clone(),
            attempt: e.attempt,
            kind: e.kind,
            payload: e.payload.clone(),
        })
        .unwrap();
    }
    log
}

/// Resume the run from every prefix of its finished log: each must end with the same outcome.
async fn every_prefix_replays_to(
    w: &Workflow,
    script: impl Fn(&FakeExecutor),
    full: &[Event],
    expected: &RunOutcome,
) {
    for end in 1..=full.len() {
        let log = log_with(&full[..end]);
        let exec = FakeExecutor::new();
        script(&exec);
        let outcome = go(&log, &exec, w).await;
        assert_eq!(&outcome, expected, "resumed after {end} events");
    }
}

// ---- wait ----

fn wait_workflow() -> Workflow {
    workflow(&[
        agent("one"),
        wait_at(2, "pause", ""),
        probe_at(2, "last", ""),
    ])
}

#[tokio::test]
async fn a_wait_runs_and_passes_its_input_through() {
    let (log, exec) = setup();
    exec.succeed("one", json!({"n": 1}));
    let outcome = go(&log, &exec, &wait_workflow()).await;
    assert_eq!(outcome, completed(json!("out:last")));
    assert_eq!(ran(&exec), ["/do/0/one", "/do/2/last"]);
    assert_eq!(prompt_of(&exec, "last"), r#"in={"n":1} ctx={}"#);
    let path = "/do/1/pause";
    assert_eq!(
        payload_of(&log, EventKind::StepStarted, path),
        json!({ "wait": { "milliseconds": 5 } })
    );
    assert_eq!(
        payload_of(&log, EventKind::StepCompleted, path),
        json!({ "output": {"n": 1} })
    );
}

#[tokio::test]
async fn a_wait_written_as_iso_8601_records_the_text() {
    let (log, exec) = setup();
    let body = "wait: PT0.005S";
    let w = workflow(&[task_at(2, "pause", body)]);
    assert_eq!(go(&log, &exec, &w).await, completed(json!({})));
    assert_eq!(
        payload_of(&log, EventKind::StepStarted, "/do/0/pause"),
        json!({ "wait": "PT0.005S" })
    );
}

#[tokio::test]
async fn a_wait_applies_its_data_flow_keys() {
    let (log, exec) = setup();
    exec.succeed("one", json!({"n": 1}));
    let extra = "input:\n  from: '${ { m: .n } }'\noutput:\n  as: '${ { out: .m } }'\n\
                 export:\n  as: '${ { saw: $input.m } }'";
    let w = workflow(&[
        agent("one"),
        wait_at(2, "pause", extra),
        probe_at(2, "last", ""),
    ]);
    go(&log, &exec, &w).await;
    assert_eq!(prompt_of(&exec, "last"), r#"in={"out":1} ctx={"saw":1}"#);
    // The recorded result is the transformed input, before `output.as`.
    assert_eq!(
        payload_of(&log, EventKind::StepCompleted, "/do/1/pause"),
        json!({ "output": {"m": 1} })
    );
}

#[tokio::test]
async fn a_finished_run_does_not_wait_again() {
    let (log, exec) = setup();
    let w = wait_workflow();
    let first = go(&log, &exec, &w).await;
    exec.clear_calls();
    let second = go(&log, &exec, &w).await;
    assert_eq!(first, second);
    assert_eq!(ran(&exec), Vec::<String>::new());
    assert_eq!(count(&log, EventKind::StepStarted, "/do/1/pause"), 1);
}

#[tokio::test]
async fn a_resumed_run_does_not_start_a_completed_wait_again() {
    let (log, exec) = setup();
    let w = wait_workflow();
    let expected = go(&log, &exec, &w).await;
    let full = events(&log, "r");
    let done = full
        .iter()
        .position(|e| {
            e.kind == EventKind::StepCompleted && e.step_path.as_deref() == Some("/do/1/pause")
        })
        .unwrap();

    // Stopped after the wait completed: it is replayed, the last step runs.
    let resumed = log_with(&full[..=done]);
    let exec = FakeExecutor::new();
    assert_eq!(go(&resumed, &exec, &w).await, expected);
    assert_eq!(count(&resumed, EventKind::StepStarted, "/do/1/pause"), 1);
    assert_eq!(ran(&exec), ["/do/2/last"]);

    // Stopped while the wait was sleeping: it starts over as a second attempt.
    let resumed = log_with(&full[..done]);
    let exec = FakeExecutor::new();
    assert_eq!(go(&resumed, &exec, &w).await, expected);
    assert_eq!(count(&resumed, EventKind::StepStarted, "/do/1/pause"), 2);

    every_prefix_replays_to(&w, |_| {}, &full, &expected).await;
}

#[tokio::test]
async fn a_wait_duration_that_cannot_be_slept_is_refused_before_the_run_starts() {
    let w = workflow(&[
        agent("one"),
        task_at(2, "pause", "wait:\n  days: 18446744073709551615"),
    ]);
    let (log, exec) = setup();
    let err = LocalEngine::new(log.clone(), exec.clone())
        .run("r", &w, json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::BadWaitDuration { path, .. } if path == "/do/1/pause"),
        "{err:?}"
    );
    assert_eq!(events(&log, "r"), Vec::<Event>::new());
    assert_eq!(ran(&exec), Vec::<String>::new());
}

// ---- do data flow ----

const SHAPED: &str = "input:\n  from: '${ { v: .n } }'\n\
                      output:\n  as: '${ { out: ., seen: $input.v } }'\n\
                      export:\n  as: '${ { got: .out } }'";

fn container_workflow() -> Workflow {
    let children = probe_at(10, "p", "") + &probe_at(10, "q", "");
    workflow(&[
        agent("one"),
        do_at(2, "grp", &children, SHAPED),
        probe_at(2, "last", ""),
    ])
}

#[tokio::test]
async fn a_do_shapes_its_input_its_output_and_the_context() {
    let (log, exec) = setup();
    exec.succeed("one", json!({"n": 1}));
    let outcome = go(&log, &exec, &container_workflow()).await;
    assert_eq!(
        ran(&exec),
        [
            "/do/0/one",
            "/do/1/grp/do/0/p",
            "/do/1/grp/do/1/q",
            "/do/2/last"
        ]
    );
    // The inner tasks see the shaped input; `$context` is not yet exported.
    assert_eq!(prompt_of(&exec, "p"), r#"in={"v":1} ctx={}"#);
    assert_eq!(prompt_of(&exec, "q"), r#"in="out:p" ctx={}"#);
    // The task after the container sees the shaped output and the updated context. `$input` in
    // `output.as` is the container's transformed input.
    assert_eq!(
        prompt_of(&exec, "last"),
        r#"in={"out":"out:q","seen":1} ctx={"got":"out:q"}"#
    );
    assert_eq!(outcome, completed(json!("out:last")));
    // Nothing is recorded on the container's own path.
    for e in events(&log, "r") {
        assert_ne!(e.step_path.as_deref(), Some("/do/1/grp"), "{e:?}");
    }
}

#[tokio::test]
async fn a_do_exposes_itself_as_task_while_its_flow_runs() {
    let (log, exec) = setup();
    let children = probe_at(10, "p", "");
    let extra = "output:\n  as: '${ { ref: $task.reference, name: $task.name } }'";
    let w = workflow(&[do_at(2, "grp", &children, extra), probe_at(2, "last", "")]);
    go(&log, &exec, &w).await;
    assert_eq!(
        prompt_of(&exec, "last"),
        r#"in={"ref":"/do/0/grp","name":"grp"} ctx={}"#
    );
}

#[tokio::test]
async fn a_do_where_nothing_ran_passes_its_input_through() {
    let (log, exec) = setup();
    exec.succeed("one", json!({"n": 1}));
    let children = probe_at(10, "p", "if: '${ false }'") + &probe_at(10, "q", "if: '${ false }'");
    let w = workflow(&[
        agent("one"),
        do_at(2, "grp", &children, "input:\n  from: '${ { v: .n } }'"),
        probe_at(2, "last", ""),
    ]);
    go(&log, &exec, &w).await;
    assert_eq!(ran(&exec), ["/do/0/one", "/do/2/last"]);
    assert_eq!(prompt_of(&exec, "last"), r#"in={"v":1} ctx={}"#);
    assert_eq!(
        skipped(&log),
        [
            ("/do/1/grp/do/0/p".to_owned(), "condition".to_owned()),
            ("/do/1/grp/do/1/q".to_owned(), "condition".to_owned()),
        ]
    );
}

#[tokio::test]
async fn output_as_and_export_as_still_apply_when_then_exit_leaves_the_do() {
    let (log, exec) = setup();
    let children = probe_at(10, "p", "then: exit") + &probe_at(10, "q", "");
    let extra = "output:\n  as: '${ { wrapped: . } }'\nexport:\n  as: '${ { got: .wrapped } }'";
    let w = workflow(&[do_at(2, "grp", &children, extra), probe_at(2, "last", "")]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(ran(&exec), ["/do/0/grp/do/0/p", "/do/1/last"]);
    assert_eq!(
        prompt_of(&exec, "last"),
        r#"in={"wrapped":"out:p"} ctx={"got":"out:p"}"#
    );
    assert_eq!(outcome, completed(json!("out:last")));
    assert_eq!(
        skipped(&log),
        [("/do/0/grp/do/1/q".to_owned(), "exited".to_owned())]
    );
}

#[tokio::test]
async fn the_own_then_of_a_do_applies_after_its_data_flow() {
    let (log, exec) = setup();
    let children = probe_at(10, "p", "");
    let extra = "output:\n  as: '${ { shaped: . } }'\nthen: end";
    let w = workflow(&[do_at(2, "grp", &children, extra), agent("never")]);
    let outcome = go(&log, &exec, &w).await;
    assert_eq!(outcome, completed(json!({"shaped": "out:p"})));
    assert_eq!(ran(&exec), ["/do/0/grp/do/0/p"]);
}

#[tokio::test]
async fn then_end_inside_a_do_skips_its_output_as_and_export_as() {
    let (log, exec) = setup();
    let children = probe_at(10, "p", "then: end") + &probe_at(10, "q", "");
    // Both expressions would fail the step if they ran: `keys` needs an object.
    let extra = "output:\n  as: '${ keys }'\nexport:\n  as: '${ keys }'";
    let w = workflow(&[do_at(2, "grp", &children, extra), agent("never")]);
    let outcome = go(&log, &exec, &w).await;
    // The run output is the inner task's own output, not shaped by the container.
    assert_eq!(outcome, completed(json!("out:p")));
    assert_eq!(ran(&exec), ["/do/0/grp/do/0/p"]);
    // Nothing failed and nothing is recorded on the container's path.
    assert_eq!(count(&log, EventKind::StepFailed, "/do/0/grp"), 0);
    for e in events(&log, "r") {
        assert_ne!(e.step_path.as_deref(), Some("/do/0/grp"), "{e:?}");
    }
}

#[tokio::test]
async fn then_end_inside_a_for_skips_its_output_as_and_export_as() {
    let (log, exec) = setup();
    let spec = "{ each: round, in: '${ .items }' }";
    let children = probe_at(10, "p", "then: end");
    let extra = "output:\n  as: '${ keys }'\nexport:\n  as: '${ keys }'";
    let w = workflow(&[for_in(2, "loop", spec, extra, &[children]), agent("never")]);
    let outcome = go_in(&log, &exec, &w, json!({"items": [1, 2]})).await;
    assert_eq!(outcome, completed(json!("out:p")));
    assert_eq!(ran(&exec).len(), 1);
    assert_eq!(count(&log, EventKind::StepFailed, "/do/0/loop"), 0);
}

#[tokio::test]
async fn container_flow_is_replayed_to_the_same_output() {
    let (log, exec) = setup();
    let script = |exec: &FakeExecutor| exec.succeed("one", json!({"n": 1}));
    script(&exec);
    let w = container_workflow();
    let expected = go(&log, &exec, &w).await;
    let full = events(&log, "r");
    every_prefix_replays_to(&w, script, &full, &expected).await;

    // Stopped inside the container: the inner tasks that finished are not run again, and the
    // last one still sees what the container's `input.from` made of the input.
    let at = full
        .iter()
        .position(|e| {
            e.kind == EventKind::StepCompleted && e.step_path.as_deref() == Some("/do/1/grp/do/0/p")
        })
        .unwrap();
    let resumed = log_with(&full[..=at]);
    let exec = FakeExecutor::new();
    script(&exec);
    assert_eq!(go(&resumed, &exec, &w).await, expected);
    assert_eq!(ran(&exec), ["/do/1/grp/do/1/q", "/do/2/last"]);
    assert_eq!(prompt_of(&exec, "q"), r#"in="out:p" ctx={}"#);
}

#[tokio::test]
async fn a_broken_input_from_fails_a_step_on_the_container_path() {
    let (log, exec) = setup();
    exec.succeed("one", json!({"n": 1}));
    let children = probe_at(10, "p", "");
    let w = workflow(&[
        agent("one"),
        do_at(2, "grp", &children, "input:\n  from: '${ .n | keys }'"),
    ]);
    let outcome = go(&log, &exec, &w).await;
    let RunOutcome::Failed { step_path, message } = outcome else {
        panic!("expected a failed run, got {outcome:?}");
    };
    assert_eq!(step_path, "/do/1/grp");
    assert!(message.contains("input.from"), "{message}");
    assert_eq!(ran(&exec), ["/do/0/one"]);
    assert_eq!(count(&log, EventKind::StepStarted, "/do/1/grp"), 1);
    assert_eq!(count(&log, EventKind::StepFailed, "/do/1/grp"), 1);
}

#[tokio::test]
async fn a_broken_output_as_fails_a_step_on_the_container_path() {
    let (log, exec) = setup();
    let children = probe_at(10, "p", "");
    let w = workflow(&[
        do_at(2, "grp", &children, "output:\n  as: '${ keys }'"),
        agent("never"),
    ]);
    let outcome = go(&log, &exec, &w).await;
    let RunOutcome::Failed { step_path, message } = outcome else {
        panic!("expected a failed run, got {outcome:?}");
    };
    assert_eq!(step_path, "/do/0/grp");
    assert!(message.contains("output.as"), "{message}");
    assert_eq!(ran(&exec), ["/do/0/grp/do/0/p"]);
    assert_eq!(count(&log, EventKind::StepFailed, "/do/0/grp"), 1);
}

#[tokio::test]
async fn data_flow_keys_on_a_switch_are_still_refused() {
    for key in [
        "input:\n  from: '${ . }'",
        "output:\n  as: '${ . }'",
        "export:\n  as: '${ . }'",
    ] {
        let body = format!("switch:\n  - c:\n      then: continue\n{key}");
        let w = parse_workflow(&format!("{HEAD}{}", task_at(2, "route", &body))).unwrap();
        let (log, exec) = setup();
        let err = LocalEngine::new(log.clone(), exec.clone())
            .run("r", &w, json!({}))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, EngineError::NotExecutableYet { path, .. } if path == "/do/0/route"),
            "{key}: {err:?}"
        );
        assert_eq!(events(&log, "r"), Vec::<Event>::new());
    }
}
