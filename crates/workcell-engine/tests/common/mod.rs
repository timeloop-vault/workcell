//! Shared helpers: a scriptable fake executor and small workflow builders.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use workcell_engine::{
    Event, EventKind, EventLog, StepError, StepExecutor, StepOutput, StepRequest, Workflow,
    parse_workflow,
};

#[derive(Default)]
struct Script {
    outputs: BTreeMap<String, Value>,
    /// Remaining failures per step name, with the message to fail with.
    failures: BTreeMap<String, (u32, String)>,
    calls: Vec<StepRequest>,
}

/// Records every request. Cloning shares the script and the record.
#[derive(Clone, Default)]
pub struct FakeExecutor {
    script: Arc<Mutex<Script>>,
}

impl FakeExecutor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Make step `name` succeed with `output`. Unscripted steps output `"out:<name>"`.
    pub fn succeed(&self, name: &str, output: Value) {
        self.script
            .lock()
            .unwrap()
            .outputs
            .insert(name.to_owned(), output);
    }

    /// Make the first `times` attempts of step `name` fail with `message`.
    pub fn fail_first(&self, name: &str, times: u32, message: &str) {
        self.script
            .lock()
            .unwrap()
            .failures
            .insert(name.to_owned(), (times, message.to_owned()));
    }

    /// Make step `name` always fail.
    pub fn fail_always(&self, name: &str, message: &str) {
        self.fail_first(name, u32::MAX, message);
    }

    pub fn calls(&self) -> Vec<StepRequest> {
        self.script.lock().unwrap().calls.clone()
    }

    pub fn call_names(&self) -> Vec<String> {
        self.calls().into_iter().map(|c| c.name).collect()
    }

    pub fn call_paths(&self) -> Vec<String> {
        self.calls().into_iter().map(|c| c.step_path).collect()
    }

    pub fn clear_calls(&self) {
        self.script.lock().unwrap().calls.clear();
    }
}

impl StepExecutor for FakeExecutor {
    async fn execute(&self, request: StepRequest) -> Result<StepOutput, StepError> {
        let mut script = self.script.lock().unwrap();
        script.calls.push(request.clone());
        if let Some((left, message)) = script.failures.get_mut(&request.name)
            && *left > 0
        {
            *left -= 1;
            return Err(StepError {
                message: message.clone(),
            });
        }
        let output = script
            .outputs
            .get(&request.name)
            .cloned()
            .unwrap_or_else(|| json!(format!("out:{}", request.name)));
        Ok(StepOutput { output })
    }
}

pub const HEAD: &str = "document:\n  dsl: 1.0.0\n  namespace: example\n  name: t\n  \
                        version: 0.1.0\ndo:\n";

/// An agent step at list indent `indent` (number of spaces before the dash), with `extra` lines
/// appended at the task's own indent plus 4.
pub fn agent_at(indent: usize, name: &str, extra: &str) -> String {
    let pad = " ".repeat(indent);
    let mut text = format!(
        "{pad}- {name}:\n{pad}    call: agent-session:1.0.0@default\n\
         {pad}    with: {{ agent: a, prompt: p, cwd: /work }}\n"
    );
    for line in extra.lines() {
        text.push_str(&format!("{pad}    {line}\n"));
    }
    text
}

/// A top-level agent step.
pub fn agent(name: &str) -> String {
    agent_at(2, name, "")
}

/// Parse a workflow made of the given top-level task YAML snippets.
pub fn workflow(tasks: &[String]) -> Workflow {
    parse_workflow(&format!("{HEAD}{}", tasks.concat())).unwrap()
}

/// A workflow of top-level agent steps with the given names.
pub fn steps(names: &[&str]) -> Workflow {
    workflow(&names.iter().map(|n| agent(n)).collect::<Vec<_>>())
}

pub fn fixture(name: &str) -> Workflow {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    parse_workflow(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// `(kind, step_path, attempt)` of every event of a run.
pub fn shape(log: &EventLog, run_id: &str) -> Vec<(EventKind, Option<String>, Option<u32>)> {
    log.events(run_id)
        .unwrap()
        .into_iter()
        .map(|e| (e.kind, e.step_path, e.attempt))
        .collect()
}

pub fn events(log: &EventLog, run_id: &str) -> Vec<Event> {
    log.events(run_id).unwrap()
}

pub fn run_ev(kind: EventKind) -> (EventKind, Option<String>, Option<u32>) {
    (kind, None, None)
}

pub fn step_ev(
    kind: EventKind,
    path: &str,
    attempt: u32,
) -> (EventKind, Option<String>, Option<u32>) {
    (kind, Some(path.to_owned()), Some(attempt))
}

/// A unique temp database path; removed on drop.
pub struct TempDb(pub PathBuf);

impl TempDb {
    pub fn new(test: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "workcell-engine-it-{test}-{}.sqlite3",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        Self(path)
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
