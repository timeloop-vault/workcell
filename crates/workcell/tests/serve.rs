//! Runs the built `workcell serve` as a child process on `127.0.0.1` port 0 and talks plain
//! HTTP/1.1 to it, against the scriptable fake ACP agent of `workcell-engine`.
//!
//! Every server these tests start listens on loopback only. The non-loopback rule is checked
//! with a start-up that fails before it can listen. Each child is held by a guard that kills it
//! when the test ends, also on panic.
//!
//! The tests set no time limits. They wait for a line, a file, an HTTP answer or the exit of a
//! process, and a wait also ends when `serve` exits. A hang is stopped by the CI job timeout.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use serde_json::{Value, json};
use workcell_engine::{EventKind, EventLog, NewEvent, parse_workflow};

/// The pause between two looks at something a test waits for. It cannot change a result.
const POLL: Duration = Duration::from_millis(50);

/// The fake gateway's behaviour file in a world's directory. The fake exits once it is gone.
const GATEWAY_BEHAVIOUR: &str = "gateway-behaviour.json";

const WORKFLOW_NAME: &str = "demo";

const TOKEN: &str = "test-token-not-a-real-secret-0123456789abcdef";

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
    engine_fake("fake-acp-agent")
}

/// One of the `workcell-engine` stand-in binaries, found the same way.
fn engine_fake(name: &str) -> PathBuf {
    let exe = Path::new(env!("CARGO_BIN_EXE_workcell"));
    let path = exe
        .parent()
        .expect("the workcell binary has a directory")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.is_file(),
        "the fake {name} is missing at {}: run `cargo build --workspace` (or `cargo test \
         --workspace`) so that it is built",
        path.display()
    );
    path
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string is valid JSON")
}

/// Read-held while a test spawns a process, write-held while one briefly listens on a readiness
/// address. On Unix a child forked in between has a copy of the listener until it execs, so the
/// address would still answer after the test dropped it. Every spawn in this file goes through
/// `spawn`. The same rule is in the unit tests of `src/serve/gateway.rs`.
static SPAWN_OR_LISTEN: RwLock<()> = RwLock::new(());

fn spawn(command: &mut Command) -> Child {
    let _no_listener = SPAWN_OR_LISTEN
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    command.spawn().expect("spawn a child process")
}

/// `Command::output`, with the spawn under the lock.
fn output(command: &mut Command) -> Output {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    spawn(command)
        .wait_with_output()
        .expect("wait for the child")
}

/// Sends SIGTERM to the process.
#[cfg(unix)]
fn terminate(pid: u32) -> std::process::ExitStatus {
    spawn(Command::new("kill").args(["-TERM", &pid.to_string()]))
        .wait()
        .expect("run kill")
}

/// Listens on `addr` and stops again. Works only when no process has the address.
fn listen_briefly(addr: SocketAddr) -> std::io::Result<()> {
    let _no_spawn = SPAWN_OR_LISTEN
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    std::net::TcpListener::bind(addr).map(drop)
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
        std::fs::write(dir.path("token"), format!("{TOKEN}\n")).unwrap();
        // serve refuses a token file that group or others can access.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path("token"), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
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

    fn token_file(&self) -> PathBuf {
        self.dir.path("token")
    }

    /// Start `serve` on `127.0.0.1:0` with this world's files.
    fn serve(&self) -> Server {
        let mut server = self.spawn_serve();
        server.await_listening();
        server
    }

    /// Like `serve`, but does not wait for the listening line.
    fn spawn_serve(&self) -> Server {
        let mut server = Server::spawn(&[
            "--config",
            &self.config().to_string_lossy(),
            "--workflows",
            &self.workflows().to_string_lossy(),
            "--db",
            &self.db().to_string_lossy(),
            "--auth-token-file",
            &self.token_file().to_string_lossy(),
            "--listen",
            "127.0.0.1:0",
        ]);
        server.gateway_behaviour = Some(self.dir.path(GATEWAY_BEHAVIOUR));
        server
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

/// The lines a child wrote to one of its pipes.
type Lines = Arc<Mutex<Vec<String>>>;

/// Collects the lines of `pipe` until it closes.
fn capture(pipe: impl Read + Send + 'static) -> (Lines, std::thread::JoinHandle<()>) {
    let lines = Lines::default();
    let sink = Arc::clone(&lines);
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            sink.lock().unwrap().push(line);
        }
    });
    (lines, reader)
}

/// One HTTP/1.1 connection to a server.
type Connection = BufReader<TcpStream>;

/// A running `workcell serve`, killed when dropped.
struct Server {
    child: Child,
    port: u16,
    addr: SocketAddr,
    /// The connection `request` keeps between requests. A connection per request leaves each one
    /// in `TIME_WAIT`, and polling then uses up ports that every process on the machine shares.
    connection: RefCell<Option<Connection>>,
    stdout: Lines,
    stderr: Lines,
    /// The threads reading the two pipes.
    readers: Vec<std::thread::JoinHandle<()>>,
    /// The behaviour file of the fake gateway this server may have started.
    gateway_behaviour: Option<PathBuf>,
}

impl Server {
    /// Spawn `workcell serve <args>`.
    fn spawn(args: &[&str]) -> Self {
        Self::spawn_in(None, args)
    }

    /// Spawn `workcell serve <args>` with `dir` as its working directory, else the test's.
    fn spawn_in(dir: Option<&Path>, args: &[&str]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_workcell"));
        if let Some(dir) = dir {
            command.current_dir(dir);
        }
        let mut child = spawn(
            command
                .arg("serve")
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        );
        let (stdout, stdout_reader) = capture(child.stdout.take().expect("piped stdout"));
        let (stderr, stderr_reader) = capture(child.stderr.take().expect("piped stderr"));
        // The guard exists from here on, so a panic below still kills the child.
        Self {
            child,
            port: 0,
            addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            connection: RefCell::new(None),
            stdout,
            stderr,
            readers: vec![stdout_reader, stderr_reader],
            gateway_behaviour: None,
        }
    }

    /// Wait for the `listening on` line and take the address from it. Panics when the server
    /// exits instead.
    fn await_listening(&mut self) {
        let line = loop {
            if let Some(line) = self.stdout.lock().unwrap().first() {
                break line.clone();
            }
            if let Some(status) = self.exited() {
                let (stdout, stderr) = self.drain();
                panic!(
                    "the server exited ({status}) before the test saw it listen; stdout: \
                     {stdout}; stderr: {stderr}"
                );
            }
            std::thread::sleep(POLL);
        };
        let url = line
            .strip_prefix("listening on http://")
            .unwrap_or_else(|| panic!("unexpected first line {line:?}"));
        self.addr = url.parse().expect("the listening address parses");
        self.port = self.addr.port();
    }

    /// Wait until the fake gateway has refused `count` readiness probes. Panics when the server
    /// listens or exits instead.
    fn await_refused_probes(&mut self, log: &Path, count: usize) {
        loop {
            let refused = std::fs::read_to_string(log).map_or(0, |text| text.lines().count());
            assert!(
                self.stdout.lock().unwrap().is_empty(),
                "listening before the gateway is ready"
            );
            if refused >= count {
                return;
            }
            assert!(
                self.exited().is_none(),
                "serve exited; stderr {:?}",
                self.stderr_lines()
            );
            std::thread::sleep(POLL);
        }
    }

    fn stderr_lines(&self) -> Vec<String> {
        self.stderr.lock().unwrap().clone()
    }

    fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().expect("poll the child")
    }

    /// Wait for the child to end by itself.
    fn wait_exit(&mut self) -> ExitStatus {
        self.child.wait().expect("wait for the child")
    }

    /// Everything the ended child wrote to stdout and stderr.
    fn drain(&mut self) -> (String, String) {
        // On Windows a fake gateway that outlived serve also holds serve's pipes: end it, or
        // they never close.
        if let Some(behaviour) = &self.gateway_behaviour {
            let _ = std::fs::remove_file(behaviour);
        }
        for reader in std::mem::take(&mut self.readers) {
            reader.join().expect("the reader thread ends");
        }
        (
            self.stdout.lock().unwrap().join("\n"),
            self.stderr.lock().unwrap().join("\n"),
        )
    }

    /// Kill exactly this child and wait for it.
    fn stop(mut self) {
        self.kill();
    }

    /// Stop the child and return everything it wrote to stdout and stderr.
    fn stop_and_capture(mut self) -> (String, String) {
        self.kill();
        self.drain()
    }

    /// A gateway it leaves behind is ended by the drop of its `Gw`.
    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// A request with the right token, on the kept connection.
    fn request(&self, method: &str, path: &str, body: Option<&str>) -> Reply {
        let authorization = format!("Authorization: Bearer {TOKEN}\r\n");
        self.exchange(&self.request_text(method, path, &authorization, body))
    }

    /// A request with exactly these `Authorization` header values, sent as written, on a
    /// connection of its own: the server may close one after a refusal.
    fn request_with(
        &self,
        method: &str,
        path: &str,
        authorization: &[&str],
        body: Option<&str>,
    ) -> Reply {
        let headers: String = std::iter::once("Connection: close\r\n".to_owned())
            .chain(
                authorization
                    .iter()
                    .map(|value| ["Authorization: ", value, "\r\n"].concat()),
            )
            .collect();
        let mut stream = TcpStream::connect(self.addr).expect("connect to the server");
        let request = self.request_text(method, path, &headers, body);
        stream.write_all(request.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("read the response");
        Reply::parse(&raw)
    }

    /// The bytes of a request. `headers` are whole lines, each ending in CRLF.
    fn request_text(&self, method: &str, path: &str, headers: &str, body: Option<&str>) -> String {
        let body = body.unwrap_or_default();
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\n\
             {headers}\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.addr,
            body.len()
        )
    }

    /// Sends `request` on the kept connection, else on a new one, and reads one response, which
    /// ends after its `Content-Length`. Nothing is sent twice: a server that reads a request and
    /// drops the connection fails the test.
    fn exchange(&self, request: &str) -> Reply {
        let mut connection = self.connection.borrow_mut().take().unwrap_or_else(|| {
            BufReader::new(TcpStream::connect(self.addr).expect("connect to the server"))
        });
        connection
            .get_mut()
            .write_all(request.as_bytes())
            .expect("send the request");
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let read = connection
                .read_until(b'\n', &mut head)
                .expect("read the response");
            assert!(read > 0, "the response ended in its head");
        }
        let mut reply = Reply::parse(&head);
        let length = reply
            .header("content-length")
            .and_then(|value| value.parse().ok())
            .expect("a Content-Length");
        let mut body = vec![0; length];
        connection.read_exact(&mut body).expect("read the response");
        reply.body = String::from_utf8_lossy(&body).into_owned();
        let close = reply
            .header("connection")
            .is_some_and(|value| value.eq_ignore_ascii_case("close"));
        if !close {
            assert!(
                connection.buffer().is_empty(),
                "the server sent more than Content-Length"
            );
            *self.connection.borrow_mut() = Some(connection);
        }
        reply
    }

    fn get(&self, path: &str) -> Reply {
        self.request("GET", path, None)
    }

    fn post_run(&self, body: &Value) -> Reply {
        self.request("POST", "/v1/runs", Some(&body.to_string()))
    }

    /// Poll the run until its first step, the agent session, has completed. Panics when the run
    /// stops running before that.
    fn wait_agent_step(&self, run_id: &str) -> Value {
        loop {
            let run = self.get(&format!("/v1/runs/{run_id}")).json();
            if run["steps"][0]["state"] == "completed" {
                return run;
            }
            assert!(
                run["state"] == "running",
                "the agent step did not complete: {run}; stderr {:?}",
                self.stderr_lines()
            );
            // The API has no event to wait on; poll.
            std::thread::sleep(POLL);
        }
    }

    /// Poll the run until its state is one of `wanted`. Panics when it is neither that nor still
    /// running.
    fn wait_state(&self, run_id: &str, wanted: &[&str]) -> Value {
        loop {
            let reply = self.get(&format!("/v1/runs/{run_id}"));
            assert_eq!(
                reply.status,
                200,
                "run {run_id}: {}; stderr {:?}",
                reply.body,
                self.stderr_lines()
            );
            let body = reply.json();
            if wanted.iter().any(|w| body["state"] == *w) {
                return body;
            }
            assert!(
                body["state"] == "running",
                "run {run_id} will not reach {wanted:?}: {body}; stderr {:?}",
                self.stderr_lines()
            );
            // The API has no event to wait on; poll.
            std::thread::sleep(POLL);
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
    let world = World::new("twice", &hello());
    // A long wait after the agent step keeps the run going until the server is stopped; nothing
    // waits for it to end.
    let workflow = workflow_text(&world.dir) + "  - hold:\n      wait: PT24H\n";
    std::fs::write(world.workflows().join("demo.yaml"), workflow).unwrap();
    let server = world.serve();
    let body = json!({"workflow": WORKFLOW_NAME, "run_id": "same"});
    let first = server.post_run(&body);
    assert_eq!(first.status, 202, "{}", first.body);
    let running = server.wait_agent_step("same");
    assert_eq!(running["state"], "running", "{running}");
    let second = server.post_run(&body);
    assert_eq!(second.status, 409, "{}", second.body);
    assert_eq!(second.json()["error"]["code"], "run_exists");
    assert_eq!(server.get("/v1/runs/same").json()["state"], "running");
    server.stop();
    assert_eq!(world.launches(), 1);
    let started = kinds(&world.db(), "same")
        .into_iter()
        .filter(|kind| *kind == EventKind::RunStarted)
        .count();
    assert_eq!(started, 1);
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
    let (_, stderr) = server.stop_and_capture();
    assert!(stderr.contains("resumed run seeded"), "stderr: {stderr}");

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
    // The whole of stderr, read after the server is gone.
    let (_, stderr) = third.stop_and_capture();
    assert!(!stderr.contains("resumed run"), "stderr: {stderr}");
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
    let status = server.get("/v1/runs/old").json();
    assert_eq!(status["state"], "failed");
    assert!(
        status["error"]["message"]
            .as_str()
            .unwrap()
            .contains("changed")
    );
    assert_eq!(world.launches(), 0);
    let (_, stderr) = server.stop_and_capture();
    assert!(
        stderr.contains("could not resume run old"),
        "stderr: {stderr}"
    );
}

#[test]
fn a_missing_config_file_fails_at_start_up() {
    let world = World::new("noconfig", &hello());
    let output = output(
        Command::new(env!("CARGO_BIN_EXE_workcell"))
            .args(["serve", "--config"])
            .arg(world.dir.path("no-such-engine.json"))
            .arg("--workflows")
            .arg(world.workflows())
            .arg("--db")
            .arg(world.db())
            .arg("--auth-token-file")
            .arg(world.token_file())
            .args(["--listen", "127.0.0.1:0"]),
    );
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
        output(
            Command::new(env!("CARGO_BIN_EXE_workcell"))
                .args(["serve", "--config"])
                .arg(world.config())
                .arg("--workflows")
                .arg(workflows)
                .arg("--db")
                .arg(world.db())
                .arg("--auth-token-file")
                .arg(world.token_file())
                .args(["--listen", "127.0.0.1:0"]),
        )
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
    let output = output(
        Command::new(env!("CARGO_BIN_EXE_workcell"))
            .args(["serve", "--listen", "0.0.0.0:0", "--config"])
            .arg(dir.path("no-such-engine.json"))
            .arg("--workflows")
            .arg(dir.path("no-such-dir"))
            .arg("--db")
            .arg(dir.path("log.sqlite3"))
            .arg("--auth-token-file")
            .arg(dir.path("no-such-token")),
    );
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
    /// The fake's behaviour file; removing it ends the fake.
    behaviour: PathBuf,
    /// Listens on the port below `readiness`. Whoever holds it owns the pair. Declare the `Gw`
    /// before the `Server` that uses the fake, so that the server is stopped first.
    _claim: std::net::TcpListener,
}

/// Claims a readiness address: the listener, and the address one port above it. The test cannot
/// listen on the address itself, because the fake must, so the claim is held on the neighbouring
/// port. A port that is only tried and dropped is not reserved, and a concurrent test run would
/// pick it too. The same scheme as `claim_ready_addr` in the unit tests of `src/serve/gateway.rs`,
/// which uses the range below this one. Both lie below the ephemeral ranges, so `:0` binds never
/// take these ports.
fn claim_ready_addr() -> (std::net::TcpListener, SocketAddr) {
    let at = |port: u16| SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    (20_000..30_000)
        .step_by(2)
        .find_map(|port| {
            let claim = std::net::TcpListener::bind(at(port)).ok()?;
            // Skip a pair whose second port is in use, for example by a stray fake. Windows lets
            // a test listen beside a program on 0.0.0.0, so look for an answer too.
            let addr = at(port + 1);
            listen_briefly(addr).ok()?;
            TcpStream::connect(addr).is_err().then_some((claim, addr))
        })
        .expect("a free pair of ports")
}

impl Gw {
    fn seen(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(&self.dump).unwrap()).unwrap()
    }

    fn assert_gone(&self) {
        listen_briefly(self.readiness).expect("the gateway process is gone");
    }
}

impl Drop for Gw {
    /// Ends a fake that `serve` did not stop, and waits until it has given up its address. One
    /// that has not bound it yet finds no behaviour file and ends by itself.
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.behaviour);
        while listen_briefly(self.readiness).is_err() {
            std::thread::sleep(POLL);
        }
    }
}

fn add_gateway(world: &World, proxy_host: &str) -> Gw {
    add_gateway_with(world, proxy_host, &json!({}))
}

/// Adds a `gateway` section for the fake gateway to the world's engine config and writes its
/// behaviour file, with `extra` keys laid over the defaults.
fn add_gateway_with(world: &World, proxy_host: &str, extra: &Value) -> Gw {
    let (claim, ready_addr) = claim_ready_addr();
    let readiness = ready_addr.to_string();
    let dump = world.dir.path("gateway-env.json");
    let behaviour = world.dir.path(GATEWAY_BEHAVIOUR);
    let mut body = json!({
        "readiness": readiness,
        "ready_after_ms": 300,
        "env_dump": dump.to_string_lossy(),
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
        behaviour,
        _claim: claim,
    }
}

/// For tests where `serve` must refuse before it launches the gateway: points the gateway command
/// at a file that does not exist, so that a launch is a spawn error with another message. The fake
/// itself could end before it wrote its dump, because its behaviour file is removed.
fn make_gateway_unlaunchable(world: &World) {
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(world.config()).unwrap()).unwrap();
    config["gateway"]["command"] = json!(world.dir.path("no-such-agentgateway").to_string_lossy());
    std::fs::write(world.config(), config.to_string()).unwrap();
}

/// Runs `serve` for this world to its end and returns what it printed. For starts that must fail:
/// a server that listens instead is killed, and the caller sees its listening line.
fn run_serve(world: &World) -> Output {
    run_to_end(world.spawn_serve())
}

/// [`run_serve`] for a server that was spawned some other way.
fn run_to_end(mut server: Server) -> Output {
    let status = loop {
        if let Some(status) = server.exited() {
            break status;
        }
        if !server.stdout.lock().unwrap().is_empty() {
            server.kill();
            break server.wait_exit();
        }
        std::thread::sleep(POLL);
    };
    let (stdout, stderr) = server.drain();
    Output {
        status,
        stdout: stdout.into_bytes(),
        stderr: stderr.into_bytes(),
    }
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
    let go = world.dir.path("gateway-go");
    let refused = world.dir.path("gateway-refused");
    let ready = world.dir.path("gateway-ready");
    let gateway = add_gateway_with(
        &world,
        "127.0.0.1",
        &json!({
            "ready_after_ms": 0,
            "ready_when_exists": go.to_string_lossy(),
            "refused_log": refused.to_string_lossy(),
            "ready_marker": ready.to_string_lossy(),
        }),
    );
    let mut server = world.spawn_serve();
    // The gateway is not ready until `go` exists. A second refused probe shows that serve got the
    // first answer and went on waiting. A serve that does not wait prints its line instead.
    server.await_refused_probes(&refused, 2);
    assert!(!ready.exists());
    std::fs::write(&go, "").unwrap();
    server.await_listening();
    assert!(ready.exists(), "listening without a 200 from the gateway");
    assert!(gateway.dump.exists());
    assert_eq!(server.get("/v1/runs").status, 200);
}

#[test]
fn a_gateway_that_exits_before_it_is_ready_stops_serve_before_listening() {
    let world = World::new("gatewayearly", &hello());
    // Never ready: nothing creates the file.
    let never = world.dir.path("gateway-go");
    let gateway = add_gateway_with(
        &world,
        "127.0.0.1",
        &json!({"ready_when_exists": never.to_string_lossy(), "exit_after_ms": 300}),
    );
    let output = run_serve(&world);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "nothing is listening");
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Status 3 is the scripted exit. A fake that could not bind its port exits with another.
    assert!(
        stderr.lines().any(
            |line| line.contains("the gateway exited before it was ready")
                && line.ends_with(": 3)")
        ),
        "{stderr}"
    );
    gateway.assert_gone();
}

#[test]
fn a_gateway_that_dies_while_serving_stops_serve_with_status_1() {
    let world = World::new("gatewaydies", &hello());
    let crash = world.dir.path("gateway-crash");
    // Ready at once; crashes when the test says so.
    let gateway = add_gateway_with(
        &world,
        "127.0.0.1",
        &json!({"ready_after_ms": 0, "exit_when_exists": crash.to_string_lossy()}),
    );
    let mut server = world.serve();
    assert_eq!(server.get("/v1/runs").status, 200);
    std::fs::write(&crash, "").unwrap();
    // Nothing signals serve: it must end by itself.
    let status = server.wait_exit();
    assert_eq!(status.code(), Some(1));
    gateway.assert_gone();
    let (_, stderr) = server.stop_and_capture();
    assert!(
        stderr.contains("the gateway exited while serving"),
        "stderr: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn a_terminated_serve_stops_the_gateway_and_exits_cleanly() {
    let world = World::new("gatewayterm", &hello());
    let gateway = add_gateway(&world, "127.0.0.1");
    let mut server = world.serve();
    assert!(terminate(server.child.id()).success());
    let status = server.wait_exit();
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
    // Never ready: nothing creates the file.
    let never = world.dir.path("gateway-go");
    let refused = world.dir.path("gateway-refused");
    let gateway = add_gateway_with(
        &world,
        "127.0.0.1",
        &json!({
            "ready_when_exists": never.to_string_lossy(),
            "refused_log": refused.to_string_lossy(),
        }),
    );
    let mut server = world.spawn_serve();
    // A refused probe: serve has started the gateway and is waiting for it.
    server.await_refused_probes(&refused, 1);
    assert!(terminate(server.child.id()).success());
    let status = server.wait_exit();
    assert_eq!(status.code(), Some(0), "{:?}", server.stderr_lines());
    gateway.assert_gone();
    let (stdout, _) = server.stop_and_capture();
    assert!(stdout.is_empty(), "it never listened: {stdout}");
}

#[test]
fn something_already_on_the_readiness_address_refuses_to_start() {
    let world = World::new("gatewayinuse", &hello());
    let gateway = add_gateway(&world, "127.0.0.1");
    make_gateway_unlaunchable(&world);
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
    // The whole of stderr, read after the server is gone.
    let (_, stderr) = server.stop_and_capture();
    assert!(!stderr.contains("gateway"), "stderr: {stderr}");
}

#[test]
fn a_proxy_host_that_does_not_resolve_to_loopback_refuses_to_start() {
    let world = World::new("gatewayhost", &hello());
    let gateway = add_gateway(&world, "workcell-test.invalid");
    make_gateway_unlaunchable(&world);
    let output = run_serve(&world);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "nothing is listening");
    // A failed lookup and an answer that is not loopback both name the host.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("the model proxy host workcell-test.invalid"),
        "{stderr}"
    );
    assert!(
        !gateway.dump.exists(),
        "the gateway must not have been started"
    );
}

#[test]
fn a_bad_command_line_exits_with_usage() {
    let output = output(Command::new(env!("CARGO_BIN_EXE_workcell")).args([
        "serve",
        "--config",
        "only-this",
    ]));
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage: workcell serve"));
}

// Authentication --------------------------------------------------------------------------------

/// Run `serve` on a token file it must refuse, and check that it says so without the content.
fn assert_token_file_refused(world: &World, case: &str) {
    let output = run_serve(world);
    assert_eq!(output.status.code(), Some(1), "{case}");
    assert!(output.stdout.is_empty(), "{case}: nothing is listening");
    // The token is loaded before the event log is opened and interrupted runs are resumed.
    assert!(!world.db().exists(), "{case}: the database was opened");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let path = world.token_file().display().to_string();
    assert!(stderr.contains("auth token file"), "{case}: {stderr}");
    assert!(stderr.contains(&path), "{case}: {stderr}");
    assert!(!stderr.contains("not-a-real"), "{case}: {stderr}");
}

#[test]
fn a_bad_token_file_stops_serve_before_it_listens() {
    let world = World::new("badtoken", &hello());
    // Overwriting keeps the owner-only mode the world gave the file.
    for (case, content) in [
        ("empty", String::new()),
        ("short", TOKEN[..31].to_owned()),
        ("long", TOKEN.repeat(12)),
        ("space", format!("{TOKEN} {TOKEN}\n")),
        ("two lines", format!("{TOKEN}\n{TOKEN}\n")),
    ] {
        std::fs::write(world.token_file(), content).unwrap();
        assert_token_file_refused(&world, case);
    }
    std::fs::remove_file(world.token_file()).unwrap();
    assert_token_file_refused(&world, "missing");
}

#[cfg(unix)]
#[test]
fn a_token_file_that_others_can_read_stops_serve_before_it_listens() {
    use std::os::unix::fs::PermissionsExt;
    let world = World::new("opentoken", &hello());
    std::fs::set_permissions(world.token_file(), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_token_file_refused(&world, "mode 0644");
}

#[test]
fn over_http_only_the_surrounding_whitespace_of_the_header_is_ignored() {
    let world = World::new("ows", &hello());
    let server = world.serve();
    // HTTP does not count whitespace around a field value as part of it (RFC 9110, 5.5): the
    // server trims it before the check, unlike the in-process router tests.
    for value in [format!("Bearer {TOKEN} "), format!("  Bearer {TOKEN}\t")] {
        let reply = server.request_with("GET", "/v1/runs", &[&value], None);
        assert_eq!(reply.status, 200, "{value:?}");
    }
    let good = format!("Bearer {TOKEN}");
    for values in [
        &["Bearer "][..],
        &[&format!("Bearer  {TOKEN}")],
        &[&good, "Bearer wrong"],
        &["Bearer wrong", &good],
    ] {
        let reply = server.request_with("GET", "/v1/runs", values, None);
        assert_eq!(reply.status, 401, "{values:?}");
    }
}

#[test]
fn neither_the_token_nor_a_wrong_candidate_shows_in_the_output_or_in_a_refusal() {
    const WRONG: &str = "wrong-candidate-not-a-real-secret-fedcba9876543210";
    let world = World::new("noleak", &hello());
    let server = world.serve();
    let mut replies = Vec::new();

    let started = server.post_run(&json!({"workflow": WORKFLOW_NAME, "run_id": "r"}));
    assert_eq!(started.status, 202, "{}", started.body);
    server.wait_state("r", &["completed", "failed"]);
    replies.push(started);
    for path in ["/v1/runs", "/v1/runs/r", "/openapi.json"] {
        replies.push(server.get(path));
    }

    let body = json!({"workflow": WORKFLOW_NAME}).to_string();
    let good = format!("Bearer {TOKEN}");
    let wrong = format!("Bearer {WRONG}");
    let basic = format!("Basic {WRONG}");
    let longer = format!("Bearer {TOKEN}x");
    for authorization in [
        &[][..],
        &[wrong.as_str()],
        &[basic.as_str()],
        &[WRONG],
        &[good.as_str(), wrong.as_str()],
        &[longer.as_str()],
    ] {
        for (method, path) in [
            ("POST", "/v1/runs"),
            ("GET", "/v1/runs/r"),
            ("GET", "/openapi.json"),
            ("GET", "/nope"),
            ("DELETE", "/v1/runs"),
        ] {
            let reply = server.request_with(method, path, authorization, Some(&body));
            assert_eq!(reply.status, 401, "{method} {path} {authorization:?}");
            assert_eq!(reply.header("www-authenticate"), Some("Bearer"));
            assert_eq!(reply.header("allow"), None, "{method} {path}");
            assert_eq!(
                reply.body,
                r#"{"error":{"code":"unauthorized","message":"missing or invalid credentials"}}"#
            );
            replies.push(reply);
        }
    }

    // Validation errors.
    for bad in ["{", r#"{"workflow":"nope"}"#] {
        let reply = server.request("POST", "/v1/runs", Some(bad));
        assert!(matches!(reply.status, 400 | 404), "{}", reply.body);
        replies.push(reply);
    }
    // An internal error: a run_started event without its workflow cannot be read.
    EventLog::open(world.db())
        .unwrap()
        .append(&NewEvent {
            run_id: "corrupt".to_owned(),
            step_path: None,
            attempt: None,
            kind: EventKind::RunStarted,
            payload: json!({}),
        })
        .unwrap();
    let reply = server.get("/v1/runs/corrupt");
    assert_eq!(reply.status, 500, "{}", reply.body);
    replies.push(reply);

    for reply in &replies {
        let response = format!("{:?}\n{}", reply.headers, reply.body);
        assert!(!response.contains(TOKEN), "{response}");
        assert!(!response.contains(WRONG), "{response}");
    }
    let (stdout, stderr) = server.stop_and_capture();
    assert!(stdout.starts_with("listening on http://"), "{stdout}");
    assert!(stderr.contains("internal error"), "{stderr}");
    // A loopback address gets no plain-HTTP warning.
    assert!(!stderr.contains("warning"), "{stderr}");
    for output in [&stdout, &stderr] {
        assert!(!output.contains(TOKEN), "{output}");
        assert!(!output.contains(WRONG), "{output}");
    }
}

#[test]
fn the_token_reaches_neither_the_harness_nor_the_gateway() {
    let world = World::new("tokenharness", &hello());
    // Put the stand-in `srt` in front of the agent: it records the arguments and the names and
    // values of the environment the harness is launched with, outside the session directory.
    let recorder = world.dir.path("recorder");
    std::fs::create_dir_all(&recorder).unwrap();
    std::fs::write(recorder.join("settings.json"), "{}").unwrap();
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(world.config()).unwrap()).unwrap();
    let coder = &mut config["agents"]["coder"];
    let mut args = vec![
        json!("--settings"),
        json!(recorder.join("settings.json").to_string_lossy()),
        json!("--"),
        coder["command"].clone(),
    ];
    args.extend(coder["args"].as_array().unwrap().clone());
    coder["args"] = json!(args);
    coder["command"] = json!(engine_fake("fake-srt").to_string_lossy());
    std::fs::write(world.config(), config.to_string()).unwrap();
    let gateway = add_gateway(&world, "127.0.0.1");

    let server = world.serve();
    let started = server.post_run(&json!({"workflow": WORKFLOW_NAME, "run_id": "r"}));
    assert_eq!(started.status, 202, "{}", started.body);
    let done = server.wait_state("r", &["completed", "failed"]);
    assert_eq!(done["state"], "completed", "{done}");

    let record = std::fs::read_to_string(recorder.join("fake-srt-record.json")).unwrap();
    let parsed: Value = serde_json::from_str(&record).unwrap();
    assert!(
        !parsed["env"].as_object().unwrap().is_empty(),
        "the harness environment was recorded"
    );
    assert!(!record.contains(TOKEN), "the token reached the harness");
    let seen = gateway.seen();
    for field in ["env_names", "env_values", "argv"] {
        let dumped = seen[field].as_array().unwrap();
        assert!(!dumped.is_empty(), "the gateway recorded its {field}");
        assert!(
            !seen[field].to_string().contains(TOKEN),
            "the token reached the gateway in {field}"
        );
    }
    assert!(
        !seen.to_string().contains(TOKEN),
        "the token reached the gateway"
    );
}

#[test]
fn under_srt_the_token_file_is_denied_to_the_harness() {
    const CONFIGURED: &str = "/run/secrets/example";
    let world = World::new("tokendeny", &hello());
    // On Unix the token file is a symlink, as a mounted secret is, so both forms are listed.
    #[cfg(unix)]
    {
        std::fs::rename(world.token_file(), world.dir.path("token-target")).unwrap();
        std::os::unix::fs::symlink(world.dir.path("token-target"), world.token_file()).unwrap();
    }
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(world.config()).unwrap()).unwrap();
    config["sandbox"] = json!({
        "kind": "srt",
        "command": engine_fake("fake-srt").to_string_lossy(),
        "weaker_nested": false,
        "allowed_domains": [],
        "deny_read": [CONFIGURED]
    });
    std::fs::write(world.config(), config.to_string()).unwrap();
    // The session directory, with the record in it, is removed when the run ends, so a wait after
    // the agent step keeps the run going while the record is read.
    let workflow = workflow_text(&world.dir) + "  - hold:\n      wait: PT24H\n";
    std::fs::write(world.workflows().join("demo.yaml"), workflow).unwrap();

    let server = world.serve();
    let started = server.post_run(&json!({"workflow": WORKFLOW_NAME, "run_id": "r"}));
    assert_eq!(started.status, 202, "{}", started.body);
    server.wait_agent_step("r");

    let absolute = std::path::absolute(world.token_file()).unwrap();
    let canonical = std::fs::canonicalize(world.token_file()).unwrap();
    let mut expected = vec![CONFIGURED.to_owned(), absolute.to_str().unwrap().to_owned()];
    if canonical != absolute {
        expected.push(canonical.to_str().unwrap().to_owned());
    }
    // What the stand-in `srt` was launched with, read back from its record.
    let record = find_file(&world.dir.path("sessions"), "fake-srt-record.json")
        .expect("the harness was launched through srt");
    let record: Value = serde_json::from_str(&std::fs::read_to_string(record).unwrap()).unwrap();
    assert_eq!(
        record["settings"]["filesystem"]["denyRead"],
        json!(expected)
    );
}

// The command is a `sh` script.
#[cfg(unix)]
#[test]
fn under_srt_the_token_file_is_denied_to_a_command_step() {
    let world = World::new("tokendenycmd", &hello());
    let workspace = world.dir.path("work");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(world.config()).unwrap()).unwrap();
    config["workspace"] = json!(workspace.to_string_lossy());
    // A time limit the command cannot reach.
    config["command_timeout_seconds"] = json!(24 * 60 * 60);
    config["sandbox"] = json!({
        "kind": "srt",
        "command": engine_fake("fake-srt").to_string_lossy(),
        "weaker_nested": false,
        "allowed_domains": [],
        "deny_read": []
    });
    std::fs::write(world.config(), config.to_string()).unwrap();
    // As above, the wait keeps the run, and so the command session directory, while it is read.
    let workflow = format!(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: {WORKFLOW_NAME}\n  \
         version: 0.1.0\ndo:\n  - build:\n      run: {{ shell: {{ command: \"true\" }} }}\n  \
         - hold:\n      wait: PT24H\n"
    );
    std::fs::write(world.workflows().join("demo.yaml"), workflow).unwrap();

    let server = world.serve();
    let started = server.post_run(&json!({"workflow": WORKFLOW_NAME, "run_id": "r"}));
    assert_eq!(started.status, 202, "{}", started.body);
    // A server that is gone fails the request, so the loop ends then too.
    loop {
        let run = server.get("/v1/runs/r").json();
        if run["steps"][0]["state"] == "completed" {
            break;
        }
        assert!(
            run["state"] != "failed",
            "the command step did not complete: {run}; stderr {:?}",
            server.stderr_lines()
        );
        // The API has no event to wait on; poll.
        std::thread::sleep(POLL);
    }

    let absolute = std::path::absolute(world.token_file()).unwrap();
    let canonical = std::fs::canonicalize(world.token_file()).unwrap();
    let mut expected = vec![absolute.to_str().unwrap().to_owned()];
    if canonical != absolute {
        expected.push(canonical.to_str().unwrap().to_owned());
    }
    let record = find_file(&world.dir.path("sessions"), "fake-srt-record.json")
        .expect("the command was run through srt");
    let record: Value = serde_json::from_str(&std::fs::read_to_string(record).unwrap()).unwrap();
    assert_eq!(
        record["settings"]["filesystem"]["denyRead"],
        json!(expected)
    );
}

// The workflows directory and the config files must lie outside what agents write (ADR-0037, D2).

/// Writes `changes` over the top-level keys of the world's engine config.
fn change_config(world: &World, changes: &Value) {
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(world.config()).unwrap()).unwrap();
    for (key, value) in changes.as_object().unwrap() {
        config[key] = value.clone();
    }
    std::fs::write(world.config(), config.to_string()).unwrap();
}

fn assert_refused_for_overlap(output: &Output, input: &str, dir: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "nothing is listening");
    assert!(stderr.contains("refusing to start"), "{stderr}");
    assert!(stderr.contains(&format!("the {input} ")), "{stderr}");
    assert!(stderr.contains(&format!("the {dir} ")), "{stderr}");
}

#[test]
fn serve_refuses_a_workflows_directory_inside_the_workspace_before_listening() {
    let world = World::new("overlapwf", &hello());
    let workspace = world.dir.path("work");
    let workflows = workspace.join("workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    change_config(&world, &json!({"workspace": workspace.to_string_lossy()}));
    let output = run_to_end(Server::spawn(&[
        "--config",
        &world.config().to_string_lossy(),
        "--workflows",
        &workflows.to_string_lossy(),
        "--db",
        &world.db().to_string_lossy(),
        "--auth-token-file",
        &world.token_file().to_string_lossy(),
        "--listen",
        "127.0.0.1:0",
    ]));
    assert_refused_for_overlap(&output, "workflows directory", "workspace");
    let stderr = String::from_utf8_lossy(&output.stderr);
    for path in [&workflows, &workspace] {
        assert!(stderr.contains(&*path.to_string_lossy()), "{stderr}");
    }
    assert!(!world.db().exists(), "refused before the event log");
}

#[test]
fn serve_refuses_relative_paths_that_resolve_inside_the_workspace() {
    let world = World::new("overlaprel", &hello());
    let workspace = world.dir.path("work");
    std::fs::create_dir_all(workspace.join("workflows")).unwrap();
    change_config(&world, &json!({"workspace": workspace.to_string_lossy()}));
    std::fs::copy(world.config(), workspace.join("engine.json")).unwrap();
    let run = |config: &str, workflows: &str| {
        run_to_end(Server::spawn_in(
            Some(&workspace),
            &[
                "--config",
                config,
                "--workflows",
                workflows,
                "--db",
                &world.db().to_string_lossy(),
                "--auth-token-file",
                &world.token_file().to_string_lossy(),
                "--listen",
                "127.0.0.1:0",
            ],
        ))
    };
    assert_refused_for_overlap(
        &run("../engine.json", "workflows"),
        "workflows directory",
        "workspace",
    );
    assert_refused_for_overlap(
        &run("engine.json", "../workflows"),
        "engine config file",
        "workspace",
    );
}

#[test]
fn serve_refuses_an_agent_command_inside_the_workspace_before_listening() {
    let world = World::new("overlapagent", &hello());
    let workspace = world.dir.path("work");
    std::fs::create_dir_all(&workspace).unwrap();
    let program = workspace.join("agent");
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(world.config()).unwrap()).unwrap();
    config["workspace"] = json!(workspace.to_string_lossy());
    config["agents"]["coder"]["command"] = json!(program.to_string_lossy());
    change_config(&world, &config);
    let output = run_serve(&world);
    assert_refused_for_overlap(&output, "command of agent coder", "workspace");
    let stderr = String::from_utf8_lossy(&output.stderr);
    for path in [&program, &workspace] {
        assert!(stderr.contains(&*path.to_string_lossy()), "{stderr}");
    }
    assert!(!world.db().exists(), "refused before the event log");
}

#[test]
fn serve_refuses_a_relative_entry_in_an_agents_fixed_path_before_listening() {
    let world = World::new("searchpath", &hello());
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(world.config()).unwrap()).unwrap();
    config["agents"]["coder"]["env_fixed"] = json!({"PATH": "bin"});
    change_config(&world, &config);
    let output = run_serve(&world);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "nothing is listening");
    assert!(
        stderr.contains(
            "refusing to start: the PATH of agent coder has the entry bin, which is not an \
             absolute path"
        ),
        "{stderr}"
    );
    assert!(!world.db().exists(), "refused before the event log");
}

/// A world whose one workflow has a `forge-git` command step, then a wait that keeps the run, and
/// so its session directory, while a test reads it.
fn forge_world(tag: &str) -> World {
    let world = World::new(tag, &hello());
    let workspace = world.dir.path("work");
    std::fs::create_dir_all(&workspace).unwrap();
    change_config(
        &world,
        &json!({
            "workspace": workspace.to_string_lossy(),
            // A time limit the command cannot reach.
            "command_timeout_seconds": 24 * 60 * 60,
            "sandbox": {
                "kind": "srt",
                "command": engine_fake("fake-srt").to_string_lossy(),
                "weaker_nested": false,
                "allowed_domains": [],
                "deny_read": []
            }
        }),
    );
    let workflow = format!(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: {WORKFLOW_NAME}\n  \
         version: 0.1.0\ndo:\n  - fetch:\n      run: {{ shell: {{ command: \"true\" }} }}\n      \
         metadata: {{ profile: forge-git }}\n  - hold:\n      wait: PT24H\n"
    );
    std::fs::write(world.workflows().join("demo.yaml"), workflow).unwrap();
    world
}

#[test]
fn a_forge_git_workflow_is_not_runnable_when_the_config_has_no_git_route() {
    let world = forge_world("noroute");
    let server = world.serve();
    let reply = server.post_run(&json!({"workflow": WORKFLOW_NAME, "run_id": "r"}));
    assert_eq!(reply.status, 422, "{}", reply.body);
    assert!(
        reply.body.contains("workflow_not_runnable"),
        "{}",
        reply.body
    );
    assert!(reply.body.contains("git_route"), "{}", reply.body);
}

/// The first file called `name` anywhere under `dir`.
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .find_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                find_file(&path, name)
            } else {
                (entry.file_name() == name).then_some(path)
            }
        })
}
