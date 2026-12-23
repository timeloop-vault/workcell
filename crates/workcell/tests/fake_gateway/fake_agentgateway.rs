//! A stand-in for agentgateway, for the `workcell serve` tests only.
//!
//! Usage: `fake-agentgateway -f <behaviour.json>`. The behaviour file is JSON:
//!
//! ```json
//! {
//!   "readiness": "127.0.0.1:15021",
//!   "ready_after_ms": 0,
//!   "exit_after_ms": null,
//!   "exit_when_exists": null,
//!   "ready_when_exists": null,
//!   "refused_log": null,
//!   "ready_marker": null,
//!   "env_dump": "/path/to/dump.json",
//!   "max_lifetime_ms": null
//! }
//! ```
//!
//! `readiness` is where it serves `GET /healthz/ready` (503 until `ready_after_ms` has passed
//! and, when `ready_when_exists` is set, that file exists; then 200). Each 503 appends a line to
//! `refused_log`, and each 200 writes `ready_marker`, both before the answer is sent.
//! `exit_after_ms`, when set, makes it exit with status 3 after that long, to simulate a crash;
//! `exit_when_exists` does the same once that file exists. `env_dump`, when set, is written first: the names and values of its environment
//! variables and its arguments (test values only), the `SESSION_KEY` value and its length.
//!
//! The fake exits once its behaviour file is gone: removing the file is how a test ends a fake
//! that nothing else stopped. `max_lifetime_ms` (default twelve hours) is only a leak guard for a
//! test process that was itself killed and removed nothing; no test outcome depends on it.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = match args.as_slice() {
        [flag, path] if flag == "-f" => path,
        _ => {
            eprintln!("usage: fake-agentgateway -f <behaviour.json>");
            std::process::exit(2);
        }
    };
    let text = std::fs::read_to_string(path).expect("read the behaviour file");
    let behaviour: Value = serde_json::from_str(&text).expect("the behaviour file is JSON");
    let started = Instant::now();
    let millis = |key: &str| behaviour[key].as_u64().map(Duration::from_millis);

    if let Some(dump) = behaviour["env_dump"].as_str() {
        let (names, values): (Vec<String>, Vec<String>) = std::env::vars().unzip();
        let command_line: Vec<String> = std::env::args().collect();
        let key = std::env::var("SESSION_KEY").unwrap_or_default();
        let body = json!({
            "env_names": names,
            "env_values": values,
            "argv": command_line,
            "session_key": key,
            "session_key_len": key.len(),
        });
        std::fs::write(dump, body.to_string()).expect("write the env dump");
    }

    let addr = behaviour["readiness"].as_str().expect("readiness address");
    let listener = TcpListener::bind(addr).expect("bind the readiness address");
    listener
        .set_nonblocking(true)
        .expect("non-blocking listener");
    let ready_after = millis("ready_after_ms").unwrap_or_default();
    let exit_after = millis("exit_after_ms");
    let file = |key: &str| behaviour[key].as_str().map(Path::new);
    let exit_when = file("exit_when_exists");
    let ready_when = file("ready_when_exists");
    let refused_log = file("refused_log");
    let ready_marker = file("ready_marker");
    let lifetime = millis("max_lifetime_ms").unwrap_or(Duration::from_hours(12));
    eprintln!("fake-agentgateway: started");
    loop {
        let age = started.elapsed();
        if exit_after.is_some_and(|limit| age >= limit) || exit_when.is_some_and(Path::exists) {
            eprintln!("fake-agentgateway: crashing as scripted");
            std::process::exit(3);
        }
        if age >= lifetime || !Path::new(path).exists() {
            std::process::exit(0);
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                let mut buffer = [0u8; 1024];
                let _ = stream.read(&mut buffer);
                let ready = age >= ready_after && ready_when.is_none_or(Path::exists);
                let status = if ready {
                    if let Some(marker) = ready_marker {
                        std::fs::write(marker, "").expect("write the ready marker");
                    }
                    "200 OK"
                } else {
                    if let Some(log) = refused_log {
                        std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(log)
                            .and_then(|mut log| log.write_all(b"refused\n"))
                            .expect("record the refused probe");
                    }
                    "503 Service Unavailable"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}
