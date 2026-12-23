//! Helpers for tests that drive the scriptable fake ACP agent (`fake-acp-agent`) through
//! `AcpExecutor` and `LocalEngine`.
//!
//! Each `Rig` owns a temp state directory, an in-memory event log and a `Harness` that launches
//! the fake agent with a scenario. The fake writes a journal of what it received; the rig reads
//! it back.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use workcell_engine::acp::{
    AcpExecutor, AgentDefinition, AgentTable, Approval, ApprovalFuture, ApprovalRequest, Approver,
    ClaudeCode, Harness, HarnessEnvironment, LaunchSpec, SessionFile,
};
use workcell_engine::{
    Event, EventKind, EventLog, LocalEngine, PermissionAction, PermissionKind, SandboxConfig,
    StepError, StepExecutor, StepOutput, StepRequest, Workflow, parse_workflow,
};

/// The agent name the test workflows use.
pub const AGENT: &str = "coder";

/// The step's path in a workflow built by [`workflow_yaml`].
pub const STEP: &str = "/do/0/work";

/// An ask timeout that never fires, for tests whose approver answers or that drop the run.
pub const NEVER: Duration = Duration::MAX;

/// A harness that launches the fake agent with the current scenario.
pub struct FakeHarness {
    dir: PathBuf,
    scenario: Mutex<Value>,
    pass_through: Mutex<Vec<String>>,
    fixed: Mutex<Vec<(String, String)>>,
    claude_session: AtomicBool,
}

impl FakeHarness {
    /// Make this harness declare the session files and variables of Claude Code.
    pub fn use_claude_session(&self) {
        self.claude_session.store(true, Ordering::Relaxed);
    }

    fn scenario_path(&self) -> PathBuf {
        self.dir.join("scenario.json")
    }

    /// Add a name to the launch spec's pass-through list.
    pub fn pass_through(&self, name: &str) {
        self.pass_through.lock().unwrap().push(name.to_owned());
    }

    /// Add a fixed pair to the launch spec.
    pub fn fixed(&self, name: &str, value: &str) {
        self.fixed
            .lock()
            .unwrap()
            .push((name.to_owned(), value.to_owned()));
    }

    /// Replace the scenario that later launches use.
    pub fn set_scenario(&self, scenario: Value) {
        *self.scenario.lock().unwrap() = scenario;
    }
}

impl Harness for FakeHarness {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn launch(&self) -> LaunchSpec {
        let scenario = self.scenario.lock().unwrap().clone();
        fs::write(self.scenario_path(), scenario.to_string()).unwrap();
        let mut spec = LaunchSpec::new(env!("CARGO_BIN_EXE_fake-acp-agent")).args([
            self.scenario_path().to_string_lossy().into_owned(),
            self.dir.to_string_lossy().into_owned(),
        ]);
        for name in self.pass_through.lock().unwrap().iter() {
            spec = spec.pass_through(name);
        }
        for (name, value) in self.fixed.lock().unwrap().iter() {
            spec = spec.fixed(name, value);
        }
        spec
    }

    fn session_files(&self) -> Vec<SessionFile> {
        if self.claude_session.load(Ordering::Relaxed) {
            ClaudeCode::new().session_files()
        } else {
            Vec::new()
        }
    }

    fn session_env(&self, home: &Path) -> BTreeMap<String, String> {
        if self.claude_session.load(Ordering::Relaxed) {
            ClaudeCode::new().session_env(home)
        } else {
            BTreeMap::new()
        }
    }
}

/// An `AcpExecutor` that keeps its session directories after a run completes.
pub struct KeepSessions(pub AcpExecutor);

impl StepExecutor for KeepSessions {
    fn validate(&self, workflow: &Workflow) -> Result<(), StepError> {
        self.0.validate(workflow)
    }

    async fn execute(&self, request: StepRequest) -> Result<StepOutput, StepError> {
        self.0.execute(request).await
    }
}

/// One test's world: state directory, event log and fake harness.
pub struct Rig {
    pub dir: PathBuf,
    pub harness: Arc<FakeHarness>,
    pub log: EventLog,
    sandbox: Mutex<SandboxConfig>,
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

impl Rig {
    pub fn new(test: &str, scenario: Value) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "workcell-acp-it-{test}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let harness = Arc::new(FakeHarness {
            dir: dir.clone(),
            scenario: Mutex::new(scenario),
            pass_through: Mutex::default(),
            fixed: Mutex::default(),
            claude_session: AtomicBool::new(false),
        });
        Self {
            dir,
            harness,
            log: EventLog::open_in_memory().unwrap(),
            sandbox: Mutex::new(SandboxConfig::None {}),
        }
    }

    /// Wrap harnesses in the stand-in `fake-srt` program with these allowed domains and
    /// unreadable paths.
    pub fn use_fake_srt(&self, allowed_domains: &[&str], deny_read: &[&str]) {
        *self.sandbox.lock().unwrap() = SandboxConfig::Srt {
            command: env!("CARGO_BIN_EXE_fake-srt").to_owned(),
            weaker_nested: false,
            allowed_domains: allowed_domains.iter().map(|s| (*s).to_owned()).collect(),
            deny_read: deny_read.iter().map(|s| (*s).to_owned()).collect(),
            model_loopback_port: None,
        };
    }

    /// An executor with agent `coder` on the fake harness and the given ceiling.
    pub fn executor(
        &self,
        ceiling: &[(PermissionKind, PermissionAction)],
        approver: Option<Arc<dyn Approver>>,
        ask_timeout: Duration,
    ) -> AcpExecutor {
        let mut definition = AgentDefinition::new(self.harness.clone());
        for &(kind, action) in ceiling {
            definition = definition.permission(kind, action);
        }
        let mut agents = AgentTable::new();
        agents.insert(AGENT.to_owned(), definition);
        AcpExecutor::new(agents, self.environment(), approver, ask_timeout)
    }

    /// Where session directories go for this rig, and no sandbox.
    pub fn environment(&self) -> HarnessEnvironment {
        HarnessEnvironment {
            sessions_root: self.sessions_root(),
            sandbox: self.sandbox.lock().unwrap().clone(),
            harness_user: None,
        }
    }

    pub fn sessions_root(&self) -> PathBuf {
        self.dir.join("sessions")
    }

    /// An engine over this rig's log with no approver and an ask timeout that never fires.
    pub fn engine(
        &self,
        ceiling: &[(PermissionKind, PermissionAction)],
    ) -> LocalEngine<AcpExecutor> {
        self.engine_with(ceiling, None, NEVER)
    }

    /// An engine whose executor does not delete the run's session directories when the run
    /// completes, for tests that look into them afterwards.
    pub fn engine_keeping_sessions(&self) -> LocalEngine<KeepSessions> {
        LocalEngine::new(
            self.log.clone(),
            KeepSessions(self.executor(&[], None, NEVER)),
        )
    }

    pub fn engine_with(
        &self,
        ceiling: &[(PermissionKind, PermissionAction)],
        approver: Option<Arc<dyn Approver>>,
        ask_timeout: Duration,
    ) -> LocalEngine<AcpExecutor> {
        LocalEngine::new(
            self.log.clone(),
            self.executor(ceiling, approver, ask_timeout),
        )
    }

    /// Every journal line the fake agent wrote, across all launches.
    pub fn journal(&self) -> Vec<Value> {
        let Ok(bytes) = fs::read(self.dir.join("journal.jsonl")) else {
            return Vec::new();
        };
        // The fake may be appending right now: a line counts once its newline is there.
        bytes
            .split_inclusive(|&byte| byte == b'\n')
            .filter(|line| line.ends_with(b"\n"))
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect()
    }

    /// The names of the environment variables launch `n` (0-based) started with.
    pub fn launch_env(&self, n: usize) -> Vec<String> {
        let starts: Vec<Value> = self
            .journal()
            .into_iter()
            .filter(|line| line["ev"] == "start")
            .collect();
        serde_json::from_value(starts[n]["env"].clone()).unwrap()
    }

    /// The `start` journal line of launch `n` (0-based): the names and session values the fake
    /// started with.
    pub fn launch_start(&self, n: usize) -> Value {
        self.journal()
            .into_iter()
            .filter(|line| line["ev"] == "start")
            .nth(n)
            .unwrap()
    }

    /// The journal lines of launch `n` (0-based), without its `start` and `exit` lines.
    pub fn launch_journal(&self, n: usize) -> Vec<Value> {
        let mut launches: Vec<Vec<Value>> = Vec::new();
        for line in self.journal() {
            match line["ev"].as_str() {
                Some("start") => launches.push(Vec::new()),
                Some("exit") => {}
                _ => launches.last_mut().unwrap().push(line),
            }
        }
        launches.swap_remove(n)
    }

    /// The `ev` names of launch `n`, in order.
    pub fn launch_events(&self, n: usize) -> Vec<String> {
        self.launch_journal(n)
            .iter()
            .map(|line| line["ev"].as_str().unwrap().to_owned())
            .collect()
    }

    /// How many times the fake agent was launched.
    pub fn launches(&self) -> usize {
        self.journal()
            .iter()
            .filter(|line| line["ev"] == "start")
            .count()
    }

    /// Wait until every fake agent process launched so far has exited, and check that there were
    /// `expected` of them. The fake holds an exclusive lock on `alive-<pid>.lock` while it lives;
    /// the operating system drops it when the process ends, however it ends.
    pub async fn assert_all_exited(&self, expected: usize) {
        let locks: Vec<PathBuf> = fs::read_dir(&self.dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("alive-"))
                    && path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("lock"))
            })
            .collect();
        assert_eq!(locks.len(), expected, "fake agent launches: {locks:?}");
        for path in locks {
            let file = File::open(&path).unwrap();
            // The lock is the signal: this returns when the fake is gone. A fake that never
            // exits hangs the test, and `cargo test` names it.
            tokio::task::spawn_blocking(move || file.lock())
                .await
                .unwrap()
                .unwrap();
        }
    }

    /// Every logged event of a run.
    pub fn events(&self, run_id: &str) -> Vec<Event> {
        self.log.events(run_id).unwrap()
    }

    /// The kinds of every logged event of a run, in order.
    pub fn kinds(&self, run_id: &str) -> Vec<EventKind> {
        self.events(run_id).iter().map(|e| e.kind).collect()
    }

    /// The events of one kind, in order.
    pub fn of_kind(&self, run_id: &str, kind: EventKind) -> Vec<Event> {
        self.events(run_id)
            .into_iter()
            .filter(|e| e.kind == kind)
            .collect()
    }

    /// The payloads of the `permission_decided` events, in order.
    pub fn decisions(&self, run_id: &str) -> Vec<Value> {
        self.of_kind(run_id, EventKind::PermissionDecided)
            .into_iter()
            .map(|e| e.payload)
            .collect()
    }

    /// The `permission_answer` journal lines of launch `n`.
    pub fn answers(&self, n: usize) -> Vec<Value> {
        self.launch_journal(n)
            .into_iter()
            .filter(|line| line["ev"] == "permission_answer")
            .collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        // The fake may still be shutting down; failing to clean up must not fail the test.
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The working directory the default workflows use: one that exists everywhere.
pub fn default_cwd() -> PathBuf {
    std::env::temp_dir()
}

/// A one-step workflow that runs `agent` with `permissions` (a YAML flow mapping body such as
/// `edit: deny, read: ask`; empty for none) and `extra` lines under `with`, in [`default_cwd`].
pub fn workflow_yaml(agent: &str, permissions: &str, extra: &str) -> Workflow {
    workflow_in(&default_cwd(), agent, permissions, extra)
}

/// Like [`workflow_yaml`], with the step's working directory `cwd`.
pub fn workflow_in(cwd: &Path, agent: &str, permissions: &str, extra: &str) -> Workflow {
    // A JSON string is a valid double-quoted YAML scalar, so Windows backslashes survive.
    let cwd = serde_json::to_string(&cwd.to_string_lossy()).unwrap();
    let permissions = if permissions.is_empty() {
        String::new()
    } else {
        format!("        permissions: {{ {permissions} }}\n")
    };
    let text = format!(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: t\n  version: 0.1.0\n\
         do:\n  - work:\n      call: agent-session:1.0.0@default\n      with:\n        \
         agent: {agent}\n        prompt: do the thing\n        cwd: {cwd}\n{permissions}{extra}"
    );
    parse_workflow(&text).unwrap()
}

/// A workflow for agent `coder` with no step permissions.
pub fn plain_workflow() -> Workflow {
    workflow_yaml(AGENT, "", "")
}

/// A permission step for a scenario. `options` are `(id, kind)` pairs.
pub fn permission(id: &str, kind: Option<&str>, title: &str, options: &[(&str, &str)]) -> Value {
    let options: Vec<Value> = options
        .iter()
        .map(|(id, kind)| json!({"id": id, "kind": kind}))
        .collect();
    json!({"type": "permission", "id": id, "kind": kind, "title": title, "options": options})
}

/// A full option set in a scrambled order, with ids that say nothing about their kind.
pub fn scrambled(tag: &str) -> Vec<(String, &'static str)> {
    vec![
        (format!("{tag}-x9"), "reject_always"),
        (format!("{tag}-k2"), "allow_once"),
        (format!("{tag}-m7"), "allow_always"),
        (format!("{tag}-b4"), "reject_once"),
    ]
}

/// A permission step with the scrambled option set.
pub fn scrambled_permission(id: &str, kind: Option<&str>, title: &str) -> Value {
    let options = scrambled(id);
    let pairs: Vec<(&str, &str)> = options.iter().map(|(i, k)| (i.as_str(), *k)).collect();
    permission(id, kind, title, &pairs)
}

pub fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

/// Wait until `check` returns something, polling the event log or the journal. Used where no
/// event can be awaited directly. It has no time limit: if it never returns, the test hangs and
/// `cargo test` names it.
pub async fn wait_for<T>(mut check: impl FnMut() -> Option<T>) -> T {
    loop {
        if let Some(found) = check() {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// An approver that answers at once and records what it was asked.
pub struct FixedApprover {
    approved: bool,
    pub asked: Arc<Mutex<Vec<ApprovalRequest>>>,
}

impl FixedApprover {
    pub fn new(approved: bool) -> Arc<Self> {
        Arc::new(Self {
            approved,
            asked: Arc::default(),
        })
    }
}

impl Approver for FixedApprover {
    fn approve(&self, request: ApprovalRequest) -> ApprovalFuture {
        self.asked.lock().unwrap().push(request);
        let approved = self.approved;
        Box::pin(async move {
            Approval {
                approved,
                approver: "tester".to_owned(),
            }
        })
    }
}

/// An approver that never answers, so only the ask timeout ends the wait.
pub struct SilentApprover;

impl Approver for SilentApprover {
    fn approve(&self, _request: ApprovalRequest) -> ApprovalFuture {
        Box::pin(std::future::pending())
    }
}

/// An approver that approves only once the run's log holds an event of `kind`, so a test can tell
/// that the executor kept logging while the request was held.
pub struct GatedApprover {
    pub log: EventLog,
    pub run_id: String,
    pub kind: EventKind,
}

impl Approver for GatedApprover {
    fn approve(&self, _request: ApprovalRequest) -> ApprovalFuture {
        let log = self.log.clone();
        let run_id = self.run_id.clone();
        let kind = self.kind;
        Box::pin(async move {
            wait_for(|| {
                log.events(&run_id)
                    .unwrap()
                    .iter()
                    .any(|e| e.kind == kind)
                    .then_some(())
            })
            .await;
            Approval {
                approved: true,
                approver: "gated".to_owned(),
            }
        })
    }
}
