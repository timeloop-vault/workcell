//! Helpers shared by the control flow, loop, `try` / `catch` and wait tests: builders for tasks
//! with bodies, and observations of run `r`.

use std::fmt::Write as _;

use serde_json::{Value, json};
use workcell_engine::{
    Engine, EngineError, Event, EventKind, EventLog, LocalEngine, NewEvent, RunOutcome, RunStatus,
    Workflow,
};

use super::{FakeExecutor, events};

// ---- builders ----

/// A task at list indent `indent` whose body lines sit at the task's own indent plus 4.
pub fn task_at(indent: usize, name: &str, body: &str) -> String {
    let pad = " ".repeat(indent);
    let mut text = format!("{pad}- {name}:\n");
    for line in body.lines() {
        writeln!(text, "{pad}    {line}").unwrap();
    }
    text
}

/// A `do` task with `children` (built at indent + 8) and `extra` task-level lines.
pub fn do_at(indent: usize, name: &str, children: &str, extra: &str) -> String {
    let pad = " ".repeat(indent);
    let mut text = format!("{pad}- {name}:\n{pad}    do:\n{children}");
    for line in extra.lines() {
        writeln!(text, "{pad}    {line}").unwrap();
    }
    text
}

/// An agent step at list indent `indent` whose prompt is `prompt` (a plain string or a whole
/// `${ ... }` expression), with `extra` lines at the task's own indent plus 4.
pub fn step_at(indent: usize, name: &str, prompt: &str, extra: &str) -> String {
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

/// An agent step whose prompt shows the data flowing in and the context.
pub fn probe_at(indent: usize, name: &str, extra: &str) -> String {
    let body = format!(
        "call: agent-session:1.0.0@default\nwith:\n  agent: a\n  prompt: '${{ \"in=\\(. | \
         tojson) ctx=\\($context | tojson)\" }}'\n  cwd: /work\n{extra}"
    );
    task_at(indent, name, &body)
}

/// A `for` task at list indent `indent` with `extra` task-level lines. `children` are inserted as
/// given, so they must be built deeper than the `do` key, which sits at indent + 4.
pub fn for_in(indent: usize, name: &str, spec: &str, extra: &str, children: &[String]) -> String {
    let pad = " ".repeat(indent);
    let mut text = format!("{pad}- {name}:\n{pad}    for: {spec}\n");
    for line in extra.lines() {
        writeln!(text, "{pad}    {line}").unwrap();
    }
    writeln!(text, "{pad}    do:").unwrap();
    text.push_str(&children.concat());
    text
}

/// `for: each: round, in: .items`.
pub const ROUNDS: &str = "{ each: round, in: '${ .items }' }";

pub fn items(list: &Value) -> Value {
    json!({ "items": list })
}

// ---- runs and observations ----

pub fn setup() -> (EventLog, FakeExecutor) {
    (EventLog::open_in_memory().unwrap(), FakeExecutor::new())
}

/// Run `w` on `input` and return the error; nothing may be logged or executed.
pub async fn refused(w: &Workflow, input: Value) -> EngineError {
    let (log, exec) = setup();
    let err = LocalEngine::new(log.clone(), exec.clone())
        .run("r", w, input)
        .await
        .unwrap_err();
    assert_eq!(events(&log, "r"), Vec::<Event>::new(), "nothing is logged");
    assert_eq!(ran(&exec), Vec::<String>::new());
    err
}

/// Append copies of `events` to `log`.
pub fn append_all(log: &EventLog, events: &[Event]) {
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

/// The step path and message of a failed run.
pub fn failed(outcome: &RunOutcome) -> (&str, &str) {
    match outcome {
        RunOutcome::Failed { step_path, message } => (step_path, message),
        other => panic!("expected a failed run, got {other:?}"),
    }
}

/// The step paths of every call, in order.
pub fn ran(exec: &FakeExecutor) -> Vec<String> {
    exec.call_paths()
}

/// The resolved prompt of the first call of step `name`.
pub fn prompt_of(exec: &FakeExecutor, name: &str) -> String {
    exec.calls()
        .iter()
        .find(|c| c.name == name)
        .unwrap()
        .call
        .prompt
        .clone()
}

/// The resolved prompts of every call of step `name`, in order.
pub fn prompts_of(exec: &FakeExecutor, name: &str) -> Vec<String> {
    exec.calls()
        .into_iter()
        .filter(|c| c.name == name)
        .map(|c| c.call.prompt)
        .collect()
}

pub fn status(log: &EventLog) -> RunStatus {
    RunStatus::from_events("r", &events(log, "r")).unwrap()
}

/// How many events of `kind` the step at `path` has.
pub fn count(log: &EventLog, kind: EventKind, path: &str) -> usize {
    events(log, "r")
        .iter()
        .filter(|e| e.kind == kind && e.step_path.as_deref() == Some(path))
        .count()
}

/// `(path, reason)` of every skipped step, in log order.
pub fn skips(log: &EventLog) -> Vec<(String, String)> {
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

/// One entry of [`skips`].
pub fn pair(path: &str, reason: &str) -> (String, String) {
    (path.to_owned(), reason.to_owned())
}
