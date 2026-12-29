//! `workcell serve` hands the engine config's `forge_api` and `endpoints` to the engine: a
//! `call: http` run reaches a stub of the route it names, and a run that names a route the config
//! does not have is refused. Waits end on a line, a request or an HTTP answer, never on a time
//! limit.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::{Value, json};
use workcell_testkit::{PortClaim, TempDir, claim_port, spawning};

const TOKEN: &str = "test-token-not-a-real-secret-0123456789abcdef";

/// A stub of the route: it answers every request with `ok` and hands on the request line. It
/// closes first, so that `TIME_WAIT` stays on its claimed port.
fn stub() -> (u16, Receiver<String>) {
    let claim = claim_port();
    let port = claim.port();
    let listener = TcpListener::bind(claim.addr()).unwrap();
    let (sender, requests) = channel();
    std::thread::spawn(move || {
        let _claim = claim;
        for stream in listener.incoming() {
            let mut reader = BufReader::new(stream.unwrap());
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") && reader.read_line(&mut head).unwrap() > 0 {}
            sender
                .send(head.lines().next().unwrap().to_owned())
                .unwrap();
            let reply = b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\nok";
            reader.get_mut().write_all(reply).unwrap();
        }
    });
    (port, requests)
}

/// A running `serve`, killed on drop.
struct Server {
    child: Child,
    addr: String,
    /// The claim on the port it listens on, dropped after `drop` has killed the child.
    _claim: PortClaim,
    _dir: TempDir,
}

impl Server {
    fn start(tag: &str, forge_port: Option<u16>) -> Self {
        Self::start_with(tag, forge_port, None, "forge:/pulls")
    }

    /// `serve` with a workflow that gets `call`. `build_port` adds the named endpoint `build`.
    fn start_with(tag: &str, forge_port: Option<u16>, build_port: Option<u16>, call: &str) -> Self {
        let dir = TempDir::new(tag);
        for name in ["workflows", "sessions"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
        }
        // `forge_api` needs srt. No step here launches it, so any program will do.
        let mut config = json!({
            "version": 1,
            "sessions_root": dir.join("sessions").to_string_lossy(),
            "sandbox": {"kind": "srt", "command": env!("CARGO_BIN_EXE_workcell"),
                        "weaker_nested": false, "allowed_domains": [], "deny_read": []},
            "agents": {}
        });
        if let Some(port) = forge_port {
            config["forge_api"] = json!({
                "port": port,
                "base_path": "/repos/acme/allowed",
                "operations": [{"method": "get", "path": "/pulls"}]
            });
        }
        if let Some(port) = build_port {
            config["endpoints"] = json!({"build": {
                "port": port,
                "base_path": "/repos/acme/ci-definitions",
                "operations": [{"method": "get", "path": "/pulls"}],
                "trust": "disposable"
            }});
        }
        std::fs::write(dir.join("engine.json"), config.to_string()).unwrap();
        let workflow = format!(
            "document: {{ dsl: 1.0.0, namespace: example, name: demo, version: 0.1.0 }}\n\
             do:\n  - list:\n      call: http\n      \
             with: {{ method: get, endpoint: '{call}' }}\n      \
             timeout: {{ after: PT24H }}\n"
        );
        std::fs::write(dir.join("workflows").join("demo.yaml"), workflow).unwrap();
        std::fs::write(dir.join("token"), TOKEN).unwrap();
        // serve refuses a token file that group or others can access.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let private = std::fs::Permissions::from_mode(0o600);
            std::fs::set_permissions(dir.join("token"), private).unwrap();
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_workcell"));
        let claim = claim_port();
        let listen = claim.addr().to_string();
        command.arg("serve").args(["--listen", &listen]);
        for (flag, name) in [
            ("--config", "engine.json"),
            ("--workflows", "workflows"),
            ("--db", "log.sqlite3"),
            ("--auth-token-file", "token"),
        ] {
            command.arg(flag).arg(dir.join(name));
        }
        command.stdout(Stdio::piped());
        let child = {
            let _no_listener = spawning();
            command.spawn().expect("spawn serve")
        };
        let mut server = Self {
            child,
            addr: String::new(),
            _claim: claim,
            _dir: dir,
        };
        let mut line = String::new();
        let stdout = server.child.stdout.as_mut().expect("piped stdout");
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let addr = line.trim().strip_prefix("listening on http://");
        addr.expect("serve listens").clone_into(&mut server.addr);
        server
    }

    /// The status and body of one request.
    fn request(&self, method: &str, path: &str, body: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(&self.addr).unwrap();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {TOKEN}\r\n\
             Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            self.addr,
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").expect("a whole response");
        (head[9..12].parse().unwrap(), body.to_owned())
    }

    fn post_run(&self) -> (u16, String) {
        let body = json!({"workflow": "demo", "run_id": "r"}).to_string();
        self.request("POST", "/v1/runs", &body)
    }

    /// The run once it has left the state `running`.
    fn finished_run(&self) -> Value {
        loop {
            let (_, body) = self.request("GET", "/v1/runs/r", "");
            let run: Value = serde_json::from_str(&body).unwrap();
            if run["state"] != "running" {
                return run;
            }
            // The API has no event to wait on; poll.
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn an_http_step_of_a_served_run_calls_the_configured_route_once() {
    let (port, requests) = stub();
    let server = Server::start("serve-http", Some(port));
    let (status, body) = server.post_run();
    assert_eq!(status, 202, "{body}");
    let run = server.finished_run();
    assert_eq!(run["state"], "completed", "{run}");
    assert_eq!(run["output"], "ok");
    let sent: Vec<String> = requests.try_iter().collect();
    assert_eq!(sent, ["GET /repos/acme/allowed/pulls HTTP/1.1"]);
}

#[test]
fn an_http_workflow_is_not_runnable_when_the_config_has_no_forge_api() {
    let server = Server::start("serve-no-http", None);
    let (status, body) = server.post_run();
    assert_eq!(status, 422, "{body}");
    for part in ["workflow_not_runnable", "/do/0/list", "forge_api"] {
        assert!(body.contains(part), "{body}");
    }
}

#[test]
fn an_http_step_of_a_served_run_calls_a_named_endpoint_once() {
    let (port, requests) = stub();
    let server = Server::start_with("serve-endpoint", None, Some(port), "build:/pulls");
    let (status, body) = server.post_run();
    assert_eq!(status, 202, "{body}");
    let run = server.finished_run();
    assert_eq!(run["state"], "completed", "{run}");
    assert_eq!(run["output"], "ok");
    let sent: Vec<String> = requests.try_iter().collect();
    assert_eq!(sent, ["GET /repos/acme/ci-definitions/pulls HTTP/1.1"]);
    assert_eq!(
        run["endpoints"],
        json!([{"name": "build", "trust": ["disposable"]}])
    );
}

#[test]
fn an_http_workflow_is_not_runnable_when_the_config_lacks_the_named_endpoint() {
    let (port, _requests) = stub();
    let server = Server::start_with("serve-no-endpoint", None, Some(port), "deploy:/pulls");
    let (status, body) = server.post_run();
    assert_eq!(status, 422, "{body}");
    for part in ["workflow_not_runnable", "/do/0/list", "deploy"] {
        assert!(body.contains(part), "{body}");
    }
}
