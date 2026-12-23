//! Command steps in whole workflows, run by the engine with no sandbox. Agent steps use a stub
//! executor. The commands are `sh` scripts, so these tests run on Unix only.
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use workcell_engine::command::CommandRunner;
use workcell_engine::{
    Engine, Event, EventKind, EventLog, HarnessEnvironment, LocalEngine, NewEvent, RunOutcome,
    SandboxConfig, StepError, StepExecutor, StepOutput, StepRequest, Workflow, parse_workflow,
};

const HEAD: &str = "document:\n  dsl: 1.0.0\n  namespace: e\n  name: n\n  version: \"1\"\n";

/// A time limit no command of these tests can reach.
const NO_LIMIT: Duration = Duration::from_hours(24);

/// Records the prompts; fails one call when `fail_once` is set.
#[derive(Default)]
struct Stub {
    prompts: Mutex<Vec<String>>,
    fail_once: AtomicBool,
}

impl StepExecutor for &Stub {
    // The trait method is async; this stub has nothing to await.
    #[allow(clippy::unused_async_trait_impl)]
    async fn execute(&self, request: StepRequest) -> Result<StepOutput, StepError> {
        self.prompts
            .lock()
            .unwrap()
            .push(request.call.prompt.clone());
        let fail = self.fail_once.swap(false, Ordering::SeqCst);
        if fail {
            return Err(StepError::failed("boom"));
        }
        Ok(StepOutput {
            output: json!("agent done"),
        })
    }
}

/// One test's workspace, session root, log and stub, removed on drop.
struct Rig {
    dir: PathBuf,
    log: EventLog,
    stub: Stub,
    sandbox: SandboxConfig,
}

impl Rig {
    fn new(test: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "workcell-command-step-it-{test}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("work")).unwrap();
        Self {
            dir,
            log: EventLog::open_in_memory().unwrap(),
            stub: Stub::default(),
            sandbox: SandboxConfig::None {},
        }
    }

    async fn run(&self, workflow: &Workflow, input: Value) -> RunOutcome {
        let environment = HarnessEnvironment {
            sessions_root: self.dir.join("sessions"),
            sandbox: self.sandbox.clone(),
            harness_user: None,
        };
        let runner = CommandRunner::new(environment, NO_LIMIT);
        LocalEngine::new(self.log.clone(), &self.stub)
            .with_commands(runner, self.dir.join("work"))
            .run("r", workflow, input)
            .await
            .unwrap()
    }

    /// The output of a run that must complete.
    async fn output(&self, workflow: &Workflow, input: Value) -> Value {
        match self.run(workflow, input).await {
            RunOutcome::Completed { output } => output,
            other => panic!("{other:?}"),
        }
    }

    /// The failed step and message of a run that must fail.
    async fn failure(&self, workflow: &Workflow, input: Value) -> (String, String) {
        match self.run(workflow, input).await {
            RunOutcome::Failed { step_path, message } => (step_path, message),
            other => panic!("{other:?}"),
        }
    }

    /// A file in the workspace, empty when absent.
    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join("work").join(name)).unwrap_or_default()
    }

    fn events(&self, path: &str, kind: EventKind) -> Vec<Event> {
        let events = self.log.events("r").unwrap();
        events
            .into_iter()
            .filter(|e| e.step_path.as_deref() == Some(path) && e.kind == kind)
            .collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A workflow with the `do` list `tasks` and `tail` lines after it.
fn workflow(tasks: &str, tail: &str) -> Workflow {
    parse_workflow(&format!("{HEAD}do:\n{tasks}{tail}")).unwrap()
}

/// A command step with `extra` lines at the task's own body indent.
fn command(name: &str, script: &str, extra: &str) -> String {
    // A JSON string is a YAML double-quoted scalar.
    let script = serde_json::to_string(script).unwrap();
    format!("  - {name}:\n      run: {{ shell: {{ command: {script} }} }}\n{extra}")
}

const AGENT: &str = "  - ask:\n      call: agent-session:1.0.0@default\n      with: { agent: a, \
                     prompt: '${ \"after \\(.stdout)\" }', cwd: /work }\n";

#[tokio::test]
async fn a_later_step_reads_the_result_of_a_command_step() {
    let rig = Rig::new("result");
    let w = workflow(
        &format!(
            "{}{AGENT}  - both:\n      set: {{ code: '${{ $context.code }}', said: '${{ . }}' }}\n",
            command(
                "hello",
                "printf hi",
                "      export: { as: '${ { code: .code } }' }\n"
            )
        ),
        "",
    );
    assert_eq!(
        rig.output(&w, json!({})).await,
        json!({ "code": 0, "said": "agent done" })
    );
    assert_eq!(*rig.stub.prompts.lock().unwrap(), ["after hi"]);
    let done = rig.events("/do/0/hello", EventKind::StepCompleted);
    assert_eq!(done[0].payload["output"]["stdout"], "hi");
}

#[tokio::test]
async fn arguments_and_environment_from_the_input_arrive_verbatim() {
    let rig = Rig::new("values");
    let w = workflow(
        "  - show:\n      run:\n        shell:\n          command: 'printf \"%s|\" \"$1\" \"$2\" \
         \"$3\" \"$4\" \"$TEXT\" \"$COUNT\" \"$PLAIN\"'\n          arguments: ['${ \
         $workflow.input.text }', '${ $workflow.input.count }', '${ $workflow.input.flag }', \
         literal]\n          environment: { TEXT: '${ $workflow.input.text }', COUNT: '${ \
         $workflow.input.count }', PLAIN: a b }\n",
        "",
    );
    let text = "a  \"b\" 'c' $(touch ran) `touch ran`; $HOME";
    let out = rig
        .output(&w, json!({ "text": text, "count": 3, "flag": false }))
        .await;
    assert_eq!(
        out["stdout"],
        format!("{text}|3|false|literal|{text}|3|a b|")
    );
    assert!(!rig.dir.join("work").join("ran").exists());
    let started = rig.events("/do/0/show", EventKind::StepStarted);
    assert_eq!(started[0].payload["arguments"][0], text);
    assert_eq!(started[0].payload["environment"]["COUNT"], "3");
}

#[tokio::test]
async fn a_value_that_is_not_a_scalar_fails_the_step_before_the_command() {
    for (value, key, field) in [
        ("null", "arguments", "run.shell.arguments[1]"),
        ("[1]", "arguments", "run.shell.arguments[1]"),
        ("{}", "environment", "run.shell.environment.BAD"),
    ] {
        let rig = Rig::new("scalar");
        let entry = if key == "arguments" {
            "arguments: [ok, '${ $workflow.input.v }']"
        } else {
            "environment: { BAD: '${ $workflow.input.v }' }"
        };
        let w = workflow(
            &format!("  - a:\n      run: {{ shell: {{ command: 'touch ran', {entry} }} }}\n"),
            "",
        );
        let input = json!({ "v": serde_json::from_str::<Value>(value).unwrap() });
        let (path, message) = rig.failure(&w, input).await;
        assert_eq!(path, "/do/0/a");
        assert_eq!(
            message,
            format!("expression in `{field}` must yield a string, a number or a boolean")
        );
        let failed = rig.events("/do/0/a", EventKind::StepFailed);
        assert_eq!(failed[0].payload["kind"], "expression");
        assert!(!rig.dir.join("work").join("ran").exists());
    }
}

#[tokio::test]
async fn a_non_zero_exit_fails_the_run() {
    let rig = Rig::new("exit");
    let w = workflow(&command("a", "echo marker >&2; exit 3", ""), "");
    let (path, message) = rig.failure(&w, json!({})).await;
    assert_eq!(path, "/do/0/a");
    assert!(
        message.contains("code 3") && message.contains("marker"),
        "{message}"
    );
}

/// A `try` around one command, one retry, and a `catch.do` that keeps the error's title.
fn guarded(script: &str, extra: &str) -> Workflow {
    let script = serde_json::to_string(script).unwrap();
    workflow(
        &format!(
            "  - t:\n      try:\n        - a:\n            run: {{ shell: {{ command: {script} }} \
             }}\n{extra}      catch:\n        retry: {{ limit: {{ attempt: {{ count: 1 }} }} }}\n        \
             do:\n          - c: {{ set: {{ caught: '${{ $error.title }}' }} }}\n"
        ),
        "",
    )
}

#[tokio::test]
async fn try_retries_and_catches_a_failed_command() {
    let rig = Rig::new("retry");
    let second_time = "echo x >> log; test \"$(wc -l < log)\" -ge 2";
    let out = rig.output(&guarded(second_time, ""), json!({})).await;
    assert_eq!(out["code"], 0);
    assert_eq!(rig.file("log"), "x\nx\n");

    let rig = Rig::new("catch");
    let out = rig
        .output(&guarded("echo x >> log; exit 1", ""), json!({}))
        .await;
    assert_eq!(out, json!({ "caught": "Runtime Error" }));
    assert_eq!(rig.file("log"), "x\nx\n");
}

#[tokio::test]
async fn a_timeout_fails_the_step_and_is_caught() {
    let rig = Rig::new("timeout");
    let limit = "            timeout: { after: { milliseconds: 200 } }\n";
    let out = rig.output(&guarded("sleep 86400", limit), json!({})).await;
    assert_eq!(out, json!({ "caught": "Timeout Error" }));
}

#[tokio::test]
async fn a_non_zero_exit_can_be_a_result_that_an_if_reads() {
    let rig = Rig::new("as-result");
    let w = workflow(
        &format!(
            "{}  - red:\n      if: '${{ .code != 0 }}'\n      set: {{ saw: '${{ .code }}' }}\n",
            command("a", "exit 7", "      metadata: { nonZeroExit: result }\n")
        ),
        "",
    );
    assert_eq!(rig.output(&w, json!({})).await, json!({ "saw": 7 }));
}

#[tokio::test]
async fn an_interrupted_command_runs_again_as_the_next_attempt() {
    let rig = Rig::new("interrupted");
    let w = workflow(&command("a", "echo x >> log", ""), "");
    let started = json!({ "workflow": serde_json::to_value(&w).unwrap(), "input": {} });
    for (path, attempt, kind, payload) in [
        (None, None, EventKind::RunStarted, started),
        (Some("/do/0/a"), Some(1), EventKind::StepStarted, json!({})),
    ] {
        rig.log
            .append(&NewEvent {
                run_id: "r".to_owned(),
                step_path: path.map(str::to_owned),
                attempt,
                kind,
                payload,
            })
            .unwrap();
    }
    rig.output(&w, json!({})).await;
    assert_eq!(rig.file("log"), "x\n");
    let done = rig.events("/do/0/a", EventKind::StepCompleted);
    assert_eq!(done[0].attempt, Some(2));
}

#[tokio::test]
async fn a_completed_command_is_replayed_not_run_again() {
    let rig = Rig::new("replay");
    rig.stub.fail_once.store(true, Ordering::SeqCst);
    let w = workflow(
        &format!("{}{AGENT}", command("a", "echo x >> log; printf ran", "")),
        "",
    );
    assert_eq!(rig.failure(&w, json!({})).await.0, "/do/1/ask");
    rig.output(&w, json!({})).await;
    assert_eq!(rig.file("log"), "x\n");
    assert_eq!(
        *rig.stub.prompts.lock().unwrap(),
        ["after ran", "after ran"]
    );
}

#[tokio::test]
async fn a_caught_command_failure_is_not_run_again_on_a_rerun() {
    let rig = Rig::new("caught-replay");
    rig.stub.fail_once.store(true, Ordering::SeqCst);
    let w = workflow(
        "  - t:\n      try:\n        - a: { run: { shell: { command: 'echo x >> log; exit 1' } } \
         }\n      catch:\n        do:\n          - c:\n              call: \
         agent-session:1.0.0@default\n              with: { agent: a, prompt: p, cwd: /work }\n",
        "",
    );
    rig.failure(&w, json!({})).await;
    rig.output(&w, json!({})).await;
    assert_eq!(rig.file("log"), "x\n");
}

#[tokio::test]
async fn a_missing_workspace_is_created_before_the_first_step() {
    let rig = Rig::new("missing");
    std::fs::remove_dir(rig.dir.join("work")).unwrap();
    let w = workflow(&command("a", "echo x > made", ""), "");
    rig.output(&w, json!({})).await;
    assert_eq!(rig.file("made"), "x\n");
}

#[tokio::test]
async fn a_command_step_makes_a_commit_in_a_new_workspace() {
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: git is not on PATH");
        return;
    }
    let rig = Rig::new("real-git");
    std::fs::remove_dir(rig.dir.join("work")).unwrap();
    let script = "git init -q . && git -c user.name=Example -c user.email=user@example.com \
                  commit -q --allow-empty -m first && git log --format=%s && \
                  git config --get-all safe.directory";
    let w = workflow(&command("a", script, ""), "");
    let expected = format!("first\n{}\n", rig.dir.join("work").display());
    assert_eq!(rig.output(&w, json!({})).await["stdout"], expected);
}

#[tokio::test]
async fn output_that_grows_as_json_is_trimmed_to_fit_the_step_result() {
    for (script, stderr_too) in [
        ("head -c 300000 /dev/zero", false),
        (
            "head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2",
            true,
        ),
    ] {
        let rig = Rig::new("nul");
        let w = workflow(&command("a", script, ""), "");
        let result = rig.output(&w, json!({})).await;
        assert_eq!(result["code"], 0);
        assert_eq!(result["stdoutTruncated"], true);
        assert_eq!(result["stderrTruncated"], stderr_too);
        assert!(result["stdout"].as_str().unwrap().starts_with('\0'));
        let size = serde_json::to_vec(&result).unwrap().len();
        assert!(size < 1_048_576, "{size}");
    }
}
