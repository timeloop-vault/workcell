//! What the tests that run a real agentgateway share: the executable, the process, its
//! readiness, and the raw HTTP on both sides of it.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use workcell_testkit::spawning;

const SESSION_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// The addresses the generator fixes. Unit tests in `src/gateway.rs` pin them.
pub const FIXED_READY: &str = "127.0.0.1:15021";
pub const FIXED_STATS: &str = "127.0.0.1:15020";

/// A running agentgateway, killed when dropped.
pub struct Gateway(Child);

impl Drop for Gateway {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// The executable named by `AGENTGATEWAY_BIN`; the test fails without it.
pub fn agentgateway_bin() -> String {
    let bin = std::env::var_os("AGENTGATEWAY_BIN")
        .expect("AGENTGATEWAY_BIN must name an agentgateway executable");
    bin.to_string_lossy().into_owned()
}

/// Starts `bin` on `config`, writing to `log`, and waits until it is ready on `ready_port`.
pub fn start_gateway(bin: &str, config: &Path, log: &Path, ready_port: u16) -> Gateway {
    // A file, not a pipe: the gateway never blocks on it and nothing has to drain it.
    let output = fs::File::create(log).unwrap();
    let child = {
        // A child forked while a port is being claimed would hold that listener until its exec.
        let _no_listener = spawning();
        Command::new(bin)
            .arg("-f")
            .arg(config)
            .env("SESSION_KEY", SESSION_KEY)
            .stdin(Stdio::null())
            .stdout(output.try_clone().unwrap())
            .stderr(output)
            .spawn()
            .expect("cannot start AGENTGATEWAY_BIN")
    };
    let mut gateway = Gateway(child);
    wait_ready(&mut gateway, ready_port, log);
    gateway
}

/// Waits until the gateway answers 200 on its readiness port. Fails only when the gateway exits
/// first, with what it wrote to `log`.
fn wait_ready(child: &mut Gateway, port: u16, log: &Path) {
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            let output = fs::read(log).unwrap_or_default();
            panic!(
                "agentgateway exited before it was ready on port {port}: {status}\n{}",
                String::from_utf8_lossy(&output)
            );
        }
        if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) {
            s.write_all(b"GET /healthz/ready HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
                .ok();
            let mut out = String::new();
            s.read_to_string(&mut out).ok();
            if out.starts_with("HTTP/1.1 200") {
                return;
            }
        }
        // Only spaces out the polls; it cannot change the result.
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A request as a stub received it.
#[derive(Debug)]
// Each test crate compiles this module, and `gateway_headers` reads only the headers.
#[allow(dead_code)]
pub struct Request {
    pub method: String,
    pub target: String,
    /// Names in lower case, duplicates kept.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    #[allow(dead_code)] // As on the struct.
    pub fn values(&self, name: &str) -> Vec<&str> {
        let of_name = self.headers.iter().filter(|(n, _)| n == name);
        of_name.map(|(_, v)| v.as_str()).collect()
    }
}

/// Reads one request; the body by `Content-Length`, which every client here sends.
pub fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        let n = stream.read(&mut chunk).ok().filter(|n| *n > 0)?;
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = head.split("\r\n").filter(|l| !l.is_empty());
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?.to_owned(), first.next()?.to_owned());
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(n, v)| (n.to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let mut body = buf.split_off(end);
    let length = headers.iter().find(|(n, _)| n == "content-length");
    let length: usize = length.and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    while body.len() < length {
        let n = stream.read(&mut chunk).ok().filter(|n| *n > 0)?;
        body.extend_from_slice(&chunk[..n]);
    }
    Some(Request {
        method,
        target,
        headers,
        body,
    })
}

/// Sends one request as raw bytes and reads the answer to the end of the connection: its status
/// and its whole text. A body adds `Content-Length`.
pub fn send(
    port: u16,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    use std::fmt::Write as _;
    let mut request = format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
    for (name, value) in headers {
        write!(request, "{name}: {value}\r\n").unwrap();
    }
    if !body.is_empty() {
        write!(request, "Content-Length: {}\r\n", body.len()).unwrap();
    }
    write!(request, "Connection: close\r\n\r\n{body}").unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).ok();
    let answer = String::from_utf8_lossy(&answer).into_owned();
    let status = answer.split(' ').nth(1).and_then(|s| s.parse().ok());
    (status.unwrap_or(0), answer)
}
