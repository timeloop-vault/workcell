//! Runs the built `workcell serve` as a child process on `127.0.0.1` port 0 and talks plain
//! HTTP/1.1 to it, against the scriptable fake ACP agent of `workcell-engine`.
//!
//! Every server these tests start listens on loopback only. The non-loopback rule is checked
//! with a start-up that fails before it can listen. Each child is held by a guard that kills it
//! when the test ends, also on panic.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use workcell_engine::{EventKind, EventLog, NewEvent, parse_workflow};

/// How long a test waits for something that must happen.
const PATIENCE: Duration = Duration::from_secs(60);

const WORKFLOW_NAME: &str = "demo";

/// A unique directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

static COUNTER: AtomicU32 = AtomicU32::new(0);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "workcell-serve-it-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The fake ACP agent is a binary of `workcell-engine`, so Cargo does not hand its path to this
/// crate's tests. `cargo build --workspace` and `cargo test --workspace` put it next to `workcell`.
fn fake_agent() -> PathBuf {
    let exe = Path::new(env!("CARGO_BIN_EXE_workcell"));
    let path = exe
        .parent()
        .expect("the workcell binary has a directory")
        .join(format!("fake-acp-agent{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.is_file(),
        "the fake ACP agent is missing at {}: run `cargo build --workspace` (or `cargo test \
         --workspace`) so that it is built",
        path.display()
    );
    path
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string is valid JSON")
}

/// A world for one test: an engine config for the fake agent, one workflow `demo` with one
/// agent-session step, and a database path.
struct World {
    dir: TempDir,
}

impl World {
    fn new(tag: &str, scenario: &Value) -> Self {
        let dir = TempDir::new(tag);
        std::fs::create_dir_all(dir.path("workflows")).unwrap();
        std::fs::create_dir_all(dir.path("sessions")).unwrap();
        std::fs::create_dir_all(dir.path("agent")).unwrap();
        std::fs::write(dir.path("scenario.json"), scenario.to_string()).unwrap();
        let config = json!({
            "version": 1,
            "sessions_root": dir.path("sessions").to_string_lossy(),
            "sandbox": {"kind": "none"},
            "agents": {
                "coder": {
                    "harness": "claude-code",
                    "command": fake_agent().to_string_lossy(),
                    "args": [
                        dir.path("scenario.json").to_string_lossy(),
                        dir.path("agent").to_string_lossy()
                    ],
                    "env_passthrough": [],
                    "env_fixed": {},
                    "permissions": {}
                }
            }
        });
        std::fs::write(dir.path("engine.json"), config.to_string()).unwrap();
        std::fs::write(dir.path("workflows").join("demo.yaml"), workflow_text(&dir)).unwrap();
        Self { dir }
    }

    fn config(&self) -> PathBuf {
        self.dir.path("engine.json")
    }

    fn workflows(&self) -> PathBuf {
        self.dir.path("workflows")
    }

    fn db(&self) -> PathBuf {
        self.dir.path("log.sqlite3")
    }

    /// Start `serve` on `127.0.0.1:0` with this world's files.
    fn serve(&self) -> Server {
        Server::start(&[
            "--config",
            &self.config().to_string_lossy(),
            "--workflows",
            &self.workflows().to_string_lossy(),
            "--db",
            &self.db().to_string_lossy(),
            "--listen",
            "127.0.0.1:0",
        ])
    }

    /// How many times the fake agent was launched, from its journal.
    fn launches(&self) -> usize {
        let Ok(text) = std::fs::read_to_string(self.dir.path("agent").join("journal.jsonl")) else {
            return 0;
        };
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["ev"] == "start")
            .count()
    }
}

fn workflow_text(dir: &TempDir) -> String {
    format!(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: {WORKFLOW_NAME}\n  \
         version: 0.1.0\ndo:\n  - work:\n      call: agent-session:1.0.0@default\n      with:\n        \
         agent: coder\n        prompt: do the thing\n        cwd: {}\n",
        json_string(&dir.0.to_string_lossy())
    )
}

/// Lines a child wrote to stderr, with a way to wait for one.
#[derive(Default)]
struct Lines {
    lines: Mutex<Vec<String>>,
    changed: Condvar,
}

impl Lines {
    fn snapshot(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    /// Wait until a line contains `needle`.
    fn wait_for(&self, needle: &str) -> bool {
        let guard = self.lines.lock().unwrap();
        let (guard, result) = self
            .changed
            .wait_timeout_while(guard, PATIENCE, |lines| {
                !lines.iter().any(|line| line.contains(needle))
            })
            .unwrap();
        drop(guard);
        !result.timed_out()
    }
}

/// A running `workcell serve`, killed when dropped.
struct Server {
    child: Child,
    port: u16,
    addr: SocketAddr,
    stderr: Arc<Lines>,
}

impl Server {
    /// Spawn `workcell serve <args>` and wait for its `listening on` line.
    fn start(args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_workcell"))
            .arg("serve")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn workcell serve");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr_pipe = child.stderr.take().expect("piped stderr");
        let stderr = Arc::new(Lines::default());
        let sink = Arc::clone(&stderr);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr_pipe).lines().map_while(Result::ok) {
                sink.lines.lock().unwrap().push(line);
                sink.changed.notify_all();
            }
        });
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        // The guard exists from here on, so a panic below still kills the child.
        let mut server = Self {
            child,
            port: 0,
            addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            stderr,
        };
        let line = match lines.recv_timeout(PATIENCE) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => {
                panic!(
                    "no listening line in time; stderr: {:?}",
                    server.stderr_lines()
                )
            }
            Err(RecvTimeoutError::Disconnected) => {
                // The child closed its stdout; give the stderr reader a moment to catch up.
                let status = server.child.wait().expect("wait for the child");
                server.stderr.wait_for("error");
                panic!(
                    "the server exited ({status}); stderr: {:?}",
                    server.stderr_lines()
                )
            }
        };
        let url = line
            .strip_prefix("listening on http://")
            .unwrap_or_else(|| panic!("unexpected first line {line:?}"));
        server.addr = url.parse().expect("the listening address parses");
        server.port = server.addr.port();
        server
    }

    fn stderr_lines(&self) -> Vec<String> {
        self.stderr.snapshot()
    }

    /// Wait for the child to end by itself.
    fn wait_exit(&mut self, patience: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + patience;
        loop {
            if let Some(status) = self.child.try_wait().expect("poll the child") {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "serve did not exit; stderr {:?}",
                self.stderr_lines()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Kill exactly this child and wait for it.
    fn stop(mut self) {
        self.kill();
    }

    fn kill(&mut self) {
        // Ask serve to stop first (unix): it stops its gateway before it exits, so no fake
        // outlives the test holding its readiness port. SIGKILL alone orphaned the fake for up to
        // its lifetime limit.
        #[cfg(unix)]
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = Command::new("kill")
                .args(["-TERM", &self.child.id().to_string()])
                .status();
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn request(&self, method: &str, path: &str, body: Option<&str>) -> Reply {
        let mut stream = TcpStream::connect(self.addr).expect("connect to the server");
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        let body = body.unwrap_or_default();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.addr,
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("read the response");
        Reply::parse(&raw)
    }

    fn get(&self, path: &str) -> Reply {
        self.request("GET", path, None)
    }

    fn post_run(&self, body: &Value) -> Reply {
        self.request("POST", "/v1/runs", Some(&body.to_string()))
    }

    /// Poll the run until its state is one of `wanted`.
    fn wait_state(&self, run_id: &str, wanted: &[&str]) -> Value {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let reply = self.get(&format!("/v1/runs/{run_id}"));
            if reply.status == 200 {
                let body = reply.json();
                if wanted.iter().any(|w| body["state"] == *w) {
                    return body;
                }
            }
            assert!(
                Instant::now() < deadline,
                "run {run_id} did not reach {wanted:?}; last reply {} {}; stderr {:?}",
                reply.status,
                reply.body,
                self.stderr_lines()
            );
            // The API has no event to wait on; poll.
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Reply {
    fn parse(raw: &[u8]) -> Self {
        let text = String::from_utf8_lossy(raw);
        let (head, body) = text.split_once("\r\n\r\n").expect("a complete response");
        let mut lines = head.lines();
        let status = lines
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .expect("a status line");
        let headers = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
            .collect::<Vec<_>>();
        assert!(
            !headers
                .iter()
                .any(|(k, v)| k == "transfer-encoding" && v.contains("chunked")),
            "the test client does not decode chunked bodies"
        );
        Self {
            status,
            headers,
            body: body.to_owned(),
        }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
    }
}

fn hello() -> Value {
    json!({"close": true, "turn": [{"type": "text", "text": "Hello"}]})
}

fn kinds(db: &Path, run_id: &str) -> Vec<EventKind> {
    EventLog::open(db)
        .unwrap()
        .events(run_id)
        .unwrap()
        .iter()
        .map(|e| e.kind)
        .collect()
}

// Tests -----------------------------------------------------------------------------------------

#[test]
fn the_server_listens_on_127_0_0_1() {
    let world = World::new("listen", &hello());
    let server = world.serve();
    assert_eq!(server.addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_ne!(server.port, 0, "port 0 was replaced by the bound port");
    let reply = server.get("/v1/runs");
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json(), json!({"runs": []}));
}

#[test]
fn the_openapi_document_is_served() {
    let world = World::new("openapi", &hello());
    let server = world.serve();
    let reply = server.get("/openapi.json");
    assert_eq!(reply.status, 200);
    assert!(reply.json()["openapi"].as_str().unwrap().starts_with("3."));
    assert_eq!(server.get("/nope").status, 404);
    assert_eq!(server.get("/v1/runs/nope").status, 404);
}

#[test]
fn a_run_completes_end_to_end_and_the_log_holds_its_events() {
    let world = World::new("e2e", &hello());
    let server = world.serve();

    let started = server.post_run(&json!({
        "workflow": WORKFLOW_NAME, "run_id": "run-1", "input": {"task": "demo"}
    }));
    assert_eq!(started.status, 202, "{}", started.body);
    assert_eq!(started.header("location"), Some("/v1/runs/run-1"));
    assert_eq!(started.json()["run_id"], "run-1");

    let done = server.wait_state("run-1", &["completed", "failed"]);
    assert_eq!(done["state"], "completed", "{done}");
    assert_eq!(done["workflow"], WORKFLOW_NAME);
    assert_eq!(done["output"]["text"], "Hello");
    assert_eq!(done["output"]["stop_reason"], "end_turn");
    assert_eq!(done["steps"][0]["name"], "work");
    assert_eq!(done["steps"][0]["state"], "completed");

    let listed = server.get("/v1/runs").json();
    assert_eq!(listed["runs"][0]["run_id"], "run-1");
    assert_eq!(listed["runs"].as_array().unwrap().len(), 1);

    // A second start of a finished id is refused and runs nothing.
    let again = server.post_run(
        &json!({"workflow": WORKFLOW_NAME, "run_id": "run-1", "input": {"task": "demo"}}),
    );
    assert_eq!(again.status, 409, "{}", again.body);
    assert_eq!(again.json()["error"]["code"], "run_exists");
    assert_eq!(world.launches(), 1);

    let missing = server.post_run(&json!({"workflow": "nope"}));
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json()["error"]["code"], "workflow_not_found");

    server.stop();
    assert_eq!(
        kinds(&world.db(), "run-1"),
        [
            EventKind::RunStarted,
            EventKind::StepStarted,
            EventKind::SessionStarted,
            EventKind::PromptSent,
            EventKind::TurnEnded,
            EventKind::StepCompleted,
            EventKind::RunCompleted,
        ]
    );
}

#[test]
fn a_generated_run_id_is_used_for_status() {
    let world = World::new("generated", &hello());
    let server = world.serve();
    let started = server.post_run(&json!({"workflow": WORKFLOW_NAME}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run_id = started.json()["run_id"].as_str().unwrap().to_owned();
    assert_eq!(run_id.len(), 36);
    assert_eq!(
        server.wait_state(&run_id, &["completed", "failed"])["state"],
        "completed"
    );
}

#[test]
fn a_second_start_of_a_running_id_gets_409() {
    // The fake agent cannot hold a turn open, so the run may already be over at the second
    // start. Both cases are refused the same way: the id is active or already in the log.
    let world = World::new("twice", &hello());
    let server = world.serve();
    let body = json!({"workflow": WORKFLOW_NAME, "run_id": "same"});
    let first = server.post_run(&body);
    let second = server.post_run(&body);
    assert_eq!(first.status, 202, "{}", first.body);
    assert_eq!(second.status, 409, "{}", second.body);
    assert_eq!(second.json()["error"]["code"], "run_exists");
    assert_eq!(
        server.wait_state("same", &["completed", "failed"])["state"],
        "completed"
    );
    assert_eq!(world.launches(), 1);
}

#[test]
fn an_interrupted_run_is_resumed_at_the_next_start() {
    let world = World::new("resume", &hello());
    // What a server killed in the middle of the step leaves behind: the run started and the
    // first attempt of the step began. The fake agent cannot hold a turn open, so the log is
    // written through the engine's own EventLog instead.
    let workflow =
        parse_workflow(&std::fs::read_to_string(world.workflows().join("demo.yaml")).unwrap())
            .unwrap();
    let log = EventLog::open(world.db()).unwrap();
    let event = |step: Option<&str>, kind, payload| NewEvent {
        run_id: "seeded".to_owned(),
        step_path: step.map(str::to_owned),
        attempt: step.map(|_| 1),
        kind,
        payload,
    };
    log.append(&event(
        None,
        EventKind::RunStarted,
        json!({"workflow": serde_json::to_value(&workflow).unwrap(), "input": {"task": "demo"}}),
    ))
    .unwrap();
    log.append(&event(
        Some("/do/0/work"),
        EventKind::StepStarted,
        json!({}),
    ))
    .unwrap();
    drop(log);

    let server = world.serve();
    // The line is written before the listening line, but the reader thread may lag.
    assert!(
        server.stderr.wait_for("resumed run seeded"),
        "stderr: {:?}",
        server.stderr_lines()
    );
    let done = server.wait_state("seeded", &["completed", "failed"]);
    assert_eq!(done["state"], "completed", "{done}");
    assert_eq!(done["output"]["text"], "Hello");
    assert_eq!(done["steps"][0]["attempts"], 2);
    assert_eq!(world.launches(), 1);
    // The id stays taken.
    let again = server.post_run(
        &json!({"workflow": WORKFLOW_NAME, "run_id": "seeded", "input": {"task": "demo"}}),
    );
    assert_eq!(again.status, 409);
    server.stop();

    let all = kinds(&world.db(), "seeded");
    assert_eq!(
        all.iter().filter(|k| **k == EventKind::StepStarted).count(),
        2
    );
    assert_eq!(all.last(), Some(&EventKind::RunCompleted));

    // A third server on the same database has nothing left to resume.
    let third = world.serve();
    let status = third.get("/v1/runs/seeded");
    assert_eq!(status.json()["state"], "completed");
    assert!(
        !third
            .stderr_lines()
            .iter()
            .any(|l| l.contains("resumed run")),
        "stderr: {:?}",
        third.stderr_lines()
    );
    assert_eq!(world.launches(), 1, "a completed run must not run again");
}

#[test]
fn a_run_of_a_changed_workflow_is_failed_not_resumed() {
    let world = World::new("changed", &hello());
    let other =
        parse_workflow(&workflow_text(&world.dir).replace("do the thing", "do another thing"))
            .unwrap();
    let log = EventLog::open(world.db()).unwrap();
    log.append(&NewEvent {
        run_id: "old".to_owned(),
        step_path: None,
        attempt: None,
        kind: EventKind::RunStarted,
        payload: json!({"workflow": serde_json::to_value(&other).unwrap(), "input": null}),
    })
    .unwrap();
    drop(log);

    let server = world.serve();
    assert!(
        server.stderr.wait_for("could not resume run old"),
        "stderr: {:?}",
        server.stderr_lines()
    );
    let status = server.get("/v1/runs/old").json();
    assert_eq!(status["state"], "failed");
    assert!(
        status["error"]["message"]
            .as_str()
            .unwrap()
            .contains("changed")
    );
    assert_eq!(world.launches(), 0);
}

#[test]
fn a_missing_config_file_fails_at_start_up() {
    let world = World::new("noconfig", &hello());
    let output = Command::new(env!("CARGO_BIN_EXE_workcell"))
        .args(["serve", "--config"])
        .arg(world.dir.path("no-such-engine.json"))
        .arg("--workflows")
        .arg(world.workflows())
        .arg("--db")
        .arg(world.db())
        .args(["--listen", "127.0.0.1:0"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "nothing is listening");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot read engine config"), "{stderr}");
}

#[test]
fn an_unusable_workflows_directory_fails_at_start_up() {
    let world = World::new("badworkflows", &hello());
    std::fs::write(world.workflows().join("broken.yaml"), "document: [oops\n").unwrap();
    let run = |workflows: PathBuf| {
        Command::new(env!("CARGO_BIN_EXE_workcell"))
            .args(["serve", "--config"])
            .arg(world.config())
            .arg("--workflows")
            .arg(workflows)
            .arg("--db")
            .arg(world.db())
            .args(["--listen", "127.0.0.1:0"])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let broken = run(world.workflows());
    assert_eq!(broken.status.code(), Some(1));
    assert_eq!(broken.stdout, Vec::<u8>::new());
    assert!(String::from_utf8_lossy(&broken.stderr).contains("broken.yaml"));

    let missing = run(world.dir.path("no-such-dir"));
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(missing.stdout, Vec::<u8>::new());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("workflows directory"));
}

#[test]
fn a_non_loopback_address_without_the_override_exits_before_listening() {
    // The config path is deliberately missing: if the loopback check ever stopped running first,
    // start-up would still fail before a socket is opened, and the message below would differ.
    let dir = TempDir::new("nonloopback");
    let output = Command::new(env!("CARGO_BIN_EXE_workcell"))
        .args(["serve", "--listen", "0.0.0.0:0", "--config"])
        .arg(dir.path("no-such-engine.json"))
        .arg("--workflows")
        .arg(dir.path("no-such-dir"))
        .arg("--db")
        .arg(dir.path("log.sqlite3"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "it must not report listening");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("refusing to listen on 0.0.0.0:0"),
        "{stderr}"
    );
    assert!(stderr.contains("--allow-non-loopback"), "{stderr}");
}

/// The fake gateway is a binary of this crate, next to `workcell`; Cargo builds it for the tests.
fn fake_gateway() -> &'static str {
    env!("CARGO_BIN_EXE_fake-agentgateway")
}

/// What `add_gateway` set up.
struct Gw {
    /// Where the fake dumps its environment.
    dump: PathBuf,
    /// The readiness address; it is free again only when the fake process is gone.
    readiness: SocketAddr,
    /// Held for the test's duration: fake-gateway tests run one at a time. Declared last in the
    /// tests' locals' order so it is released after the `Server` that uses the fake is stopped.
    _serial: std::sync::MutexGuard<'static, ()>,
}

/// Why the fake-gateway tests are serialized and pick ports from a fixed range: serve refuses to
/// start when the readiness address already answers, and the old way (bind `127.0.0.1:0`, drop,
/// hand the port to the fake) raced with every other `127.0.0.1:0` bind in this binary (serve's
/// own listener, other tests' probes) and with a fake still alive from an earlier test. Ports here
/// come from below the OS ephemeral ranges, so `:0` binds never take them.
static GATEWAY_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn free_readiness_port() -> SocketAddr {
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
    // Spread processes (concurrent test runs) over the range, then walk until a bind works.
    let start = 20_000 + (std::process::id() % 8_000) as u16;
    loop {
        let step = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let offset = (u32::from(start - 20_000) + u32::from(step)) % 10_000;
        let port = 20_000 + u16::try_from(offset).unwrap_or(0);
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        if std::net::TcpListener::bind(addr).is_ok() {
            return addr;
        }
    }
}

impl Gw {
    fn seen(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(&self.dump).unwrap()).unwrap()
    }

    fn assert_gone(&self) {
        std::net::TcpListener::bind(self.readiness).expect("the gateway process is gone");
    }
}

fn add_gateway(world: &World, proxy_host: &str) -> Gw {
    add_gateway_with(world, proxy_host, &json!({}))
}

/// Adds a `gateway` section for the fake gateway to the world's engine config and writes its
/// behaviour file, with `extra` keys laid over the defaults. A stray fake from a killed `serve`
/// ends by itself after thirty seconds.
fn add_gateway_with(world: &World, proxy_host: &str, extra: &Value) -> Gw {
    let serial = GATEWAY_TESTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ready_addr = free_readiness_port();
    let readiness = ready_addr.to_string();
    let dump = world.dir.path("gateway-env.json");
    let behaviour = world.dir.path("gateway-behaviour.json");
    let mut body = json!({
        "readiness": readiness,
        "ready_after_ms": 300,
        "env_dump": dump.to_string_lossy(),
        "max_lifetime_ms": 30_000,
    });
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    std::fs::write(&behaviour, body.to_string()).unwrap();
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(world.config()).unwrap()).unwrap();
    config["gateway"] = json!({
        "command": fake_gateway(),
        "config": behaviour.to_string_lossy(),
        "proxy_host": proxy_host,
        "proxy_port": 4000,
        "readiness": readiness,
    });
    std::fs::write(world.config(), config.to_string()).unwrap();
    Gw {
        dump,
        readiness: ready_addr,
        _serial: serial,
    }
}

/// Runs `serve` for this world to its end and returns what it printed. For starts that fail, and
/// for a gateway that dies while serving; the fake's lifetime limit bounds a hang.
fn run_serve(world: &World) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_workcell"))
        .args(["serve", "--config"])
        .arg(world.config())
        .arg("--workflows")
        .arg(world.workflows())
        .arg("--db")
        .arg(world.db())
        .args(["--listen", "127.0.0.1:0"])
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn is_hex_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[test]
fn serve_starts_the_gateway_and_gives_it_a_session_key() {
    let world = World::new("gateway", &hello());
    let gateway = add_gateway(&world, "127.0.0.1");
    let server = world.serve();
    let seen = gateway.seen();
    assert!(is_hex_key(seen["session_key"].as_str().unwrap()), "{seen}");
    assert_eq!(server.get("/v1/runs").status, 200);
}

#[test]
fn the_gateway_gets_a_fresh_session_key_and_nothing_else_from_serve() {
    let mut keys = Vec::new();
    for tag in ["key-a", "key-b"] {
        let world = World::new(tag, &hello());
        let gateway = add_gateway(&world, "127.0.0.1");
        let _server = world.serve();
        let seen = gateway.seen();
        assert_eq!(seen["session_key_len"], 64, "{seen}");
        // Only the key, plus what the platform cannot start a process without.
        let names: Vec<String> = seen["env_names"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap().to_owned())
            .collect();
        assert!(names.iter().any(|n| n == "SESSION_KEY"), "{names:?}");
        for name in &names {
            assert!(
                name == "SESSION_KEY" || name.eq_ignore_ascii_case("SystemRoot"),
                "unexpected variable {name} in the gateway environment: {names:?}"
            );
        }
        keys.push(seen["session_key"].as_str().unwrap().to_owned());
    }
    assert!(keys.iter().all(|key| is_hex_key(key)), "{keys:?}");
    assert_ne!(keys[0], keys[1], "each start gets a fresh key");
}

#[test]
fn the_session_key_does_not_reach_the_harness() {
    let world = World::new("keyharness", &hello());
    let _gateway = add_gateway(&world, "127.0.0.1");
    let server = world.serve();
    let started = server.post_run(&json!({"workflow": WORKFLOW_NAME, "run_id": "r"}));
    assert_eq!(started.status, 202, "{}", started.body);
    let done = server.wait_state("r", &["completed", "failed"]);
    assert_eq!(done["state"], "completed", "{done}");
    let journal = std::fs::read_to_string(world.dir.path("agent").join("journal.jsonl")).unwrap();
    let start: Value = journal
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line["ev"] == "start")
        .expect("the agent journalled its start");
    let names = start["env"].as_array().unwrap();
    assert!(!names.is_empty(), "the agent reported its environment");
    assert!(
        !names.iter().any(|n| n == "SESSION_KEY"),
        "SESSION_KEY leaked into the harness: {names:?}"
    );
}

#[test]
fn serve_listens_only_once_the_gateway_is_ready() {
    let world = World::new("gatewayready", &hello());
    let gateway = add_gateway_with(&world, "127.0.0.1", &json!({"ready_after_ms": 1500}));
    let spawned = Instant::now();
    let server = world.serve();
    // The fake starts after serve does, so its 1.5 s of not-ready begin after `spawned`. A serve
    // that did not wait for it would be listening long before.
    assert!(
        spawned.elapsed() >= Duration::from_millis(1500),
        "listening after only {:?}",
        spawned.elapsed()
    );
    assert!(gateway.dump.exists());
    assert_eq!(server.get("/v1/runs").status, 200);
}

#[test]
fn a_gateway_that_exits_before_it_is_ready_stops_serve_before_listening() {
    let world = World::new("gatewayearly", &hello());
    let gateway = add_gateway_with(
        &world,
        "127.0.0.1",
        &json!({"ready_after_ms": 60_000, "exit_after_ms": 300}),
    );
    let output = run_serve(&world);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "nothing is listening");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("the gateway exited before it was ready"),
        "{stderr}"
    );
    gateway.assert_gone();
}

#[test]
fn a_gateway_that_dies_while_serving_stops_serve_with_status_1() {
    let world = World::new("gatewaydies", &hello());
    // Ready at once, then a crash a few seconds in: well after serve is up, with room for a slow
    // machine to get ready first.
    let gateway = add_gateway_with(
        &world,
        "127.0.0.1",
        &json!({"ready_after_ms": 0, "exit_after_ms": 4000}),
    );
    let mut server = world.serve();
    assert_eq!(server.get("/v1/runs").status, 200);
    // Nothing signals serve: it must end by itself.
    let status = server.wait_exit(PATIENCE);
    assert_eq!(status.code(), Some(1));
    assert!(
        server.stderr.wait_for("the gateway exited while serving"),
        "stderr: {:?}",
        server.stderr_lines()
    );
    gateway.assert_gone();
}

#[cfg(unix)]
#[test]
fn a_terminated_serve_stops_the_gateway_and_exits_cleanly() {
    let world = World::new("gatewayterm", &hello());
    let gateway = add_gateway(&world, "127.0.0.1");
    let mut server = world.serve();
    let pid = server.child.id().to_string();
    let sent = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("run kill");
    assert!(sent.success());
    let status = server.wait_exit(PATIENCE);
    assert_eq!(status.code(), Some(0), "{:?}", server.stderr_lines());
    // Serve returned only after it stopped the gateway.
    gateway.assert_gone();
}

/// A SIGTERM that arrives while the gateway is still starting (not yet ready, so serve is not
/// listening) must stop serve cleanly and take the gateway with it. Before the handlers were
/// installed up front, the default action killed serve and orphaned the gateway.
#[cfg(unix)]
#[test]
fn a_terminated_serve_that_is_still_waiting_for_the_gateway_stops_it_and_exits_cleanly() {
    let world = World::new("gatewaytermearly", &hello());
    let gateway = add_gateway_with(&world, "127.0.0.1", &json!({"ready_after_ms": 25_000}));
    let mut child = Command::new(env!("CARGO_BIN_EXE_workcell"))
        .args(["serve", "--config"])
        .arg(world.config())
        .arg("--workflows")
        .arg(world.workflows())
        .arg("--db")
        .arg(world.db())
        .args(["--listen", "127.0.0.1:0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn workcell serve");
    // The fake writes its dump first thing: it is running, and not ready for 25 s.
    let deadline = Instant::now() + PATIENCE;
    while !gateway.dump.exists() {
        assert!(Instant::now() < deadline, "the gateway never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let sent = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("run kill");
    assert!(sent.success());
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll serve") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("serve did not exit after SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0));
    gateway.assert_gone();
}

#[test]
fn something_already_on_the_readiness_address_refuses_to_start() {
    let world = World::new("gatewayinuse", &hello());
    let gateway = add_gateway(&world, "127.0.0.1");
    // A stale listener, such as a gateway of an earlier serve, holds the readiness port.
    let _stale = std::net::TcpListener::bind(gateway.readiness).expect("occupy the port");
    let output = run_serve(&world);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "nothing is listening");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("already listens"), "{stderr}");
    assert!(!gateway.dump.exists(), "the gateway must not have started");
}

#[test]
fn without_a_gateway_section_serve_starts_no_gateway() {
    // Every other test in this file runs with no `gateway` section and expects serve to listen
    // and serve runs, for example `a_run_completes_end_to_end_and_the_log_holds_its_events`. This
    // one pins that nothing in that path reports a gateway.
    let world = World::new("nogateway", &hello());
    let server = world.serve();
    assert_eq!(server.get("/v1/runs").status, 200);
    assert!(
        !server
            .stderr_lines()
            .iter()
            .any(|line| line.contains("gateway")),
        "stderr: {:?}",
        server.stderr_lines()
    );
}

#[test]
fn a_proxy_host_that_does_not_resolve_to_loopback_refuses_to_start() {
    let world = World::new("gatewayhost", &hello());
    let dump = add_gateway(&world, "workcell-test.invalid").dump;
    let output = Command::new(env!("CARGO_BIN_EXE_workcell"))
        .args(["serve", "--config"])
        .arg(world.config())
        .arg("--workflows")
        .arg(world.workflows())
        .arg("--db")
        .arg(world.db())
        .args(["--listen", "127.0.0.1:0"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "nothing is listening");
    assert!(!dump.exists(), "the gateway must not have been started");
}

#[test]
fn a_bad_command_line_exits_with_usage() {
    let output = Command::new(env!("CARGO_BIN_EXE_workcell"))
        .args(["serve", "--config", "only-this"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage: workcell serve"));
}
