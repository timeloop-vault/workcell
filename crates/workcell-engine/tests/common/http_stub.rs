//! A scripted stub of the forge API route on loopback, and an engine that calls it. The stub
//! serves one connection at a time, in the order they were made. It closes first where it can,
//! so that `TIME_WAIT` stays on its claimed port and not on the client's ephemeral port.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::Receiver;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use workcell_engine::config::{ForgeApiConfig, HttpRoutes};
use workcell_engine::{EventLog, LocalEngine};
use workcell_testkit::claim_port;

use super::FakeExecutor;

/// A timeout that cannot fire.
const NEVER: Duration = Duration::from_hours(24);

/// The first line of the connection that stops the stub.
const STOP: &str = "STOP\r\n";

/// What the stub does with one connection, after it has read the request.
pub enum Reply {
    /// Never answer, and hold until the client closes.
    Hold,
    /// Write the bytes and close. With no bytes it closes without a reply.
    Close(Vec<u8>),
    /// Like `Close`, after a signal on the channel or after its sender is dropped.
    After(Receiver<()>, Vec<u8>),
}

/// The stub. [`Stub::finish`] tells what it got.
#[must_use]
pub struct Stub {
    port: u16,
    received: UnboundedReceiver<String>,
    server: JoinHandle<(Vec<String>, usize)>,
}

impl Stub {
    /// Serve `replies`, one for each expected connection.
    pub fn start(replies: Vec<Reply>) -> Self {
        let claim = claim_port();
        let port = claim.port();
        let listener = TcpListener::bind(claim.addr()).unwrap();
        let (sender, received) = unbounded_channel();
        let server = thread::spawn(move || {
            let _claim = claim;
            serve(&listener, replies, &sender)
        });
        Self {
            port,
            received,
            server,
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Wait until the stub has read the next request.
    pub async fn received(&mut self) -> String {
        self.received.recv().await.expect("the stub stopped")
    }

    /// Stop the stub and return the request of every connection, head and body. Call it when
    /// the client is done: the stopping connection is the last in the queue. It panics on a
    /// connection that had no scripted reply.
    pub fn finish(self) -> Vec<String> {
        let mut last = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        last.write_all(STOP.as_bytes()).unwrap();
        last.read_to_end(&mut Vec::new()).unwrap();
        let (requests, unscripted) = self.server.join().unwrap();
        assert_eq!(unscripted, 0, "unscripted connections: {requests:?}");
        requests
    }
}

fn serve(
    listener: &TcpListener,
    replies: Vec<Reply>,
    sender: &UnboundedSender<String>,
) -> (Vec<String>, usize) {
    let mut replies = replies.into_iter();
    let mut requests = Vec::new();
    let mut unscripted = 0;
    loop {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let request = read_request(&mut reader);
        if request == STOP {
            return (requests, unscripted);
        }
        requests.push(request.clone());
        // Nobody may be listening.
        let _ = sender.send(request);
        match replies.next() {
            Some(Reply::Hold) => {
                let _ = reader.read_to_end(&mut Vec::new());
            }
            // The client may close before it has taken all of an over-size reply.
            Some(Reply::Close(bytes)) => {
                let _ = reader.get_mut().write_all(&bytes);
            }
            Some(Reply::After(signal, bytes)) => {
                let _ = signal.recv();
                let _ = reader.get_mut().write_all(&bytes);
            }
            None => unscripted += 1,
        }
    }
}

/// The head up to the blank line and the body its `content-length` counts, or as much of them as
/// came before the client closed.
fn read_request(reader: &mut BufReader<TcpStream>) -> String {
    let mut request = String::new();
    let mut length = 0;
    loop {
        let start = request.len();
        if reader.read_line(&mut request).unwrap_or(0) == 0 {
            return request;
        }
        let line = &request[start..];
        if line == STOP && start == 0 {
            return request;
        }
        if let Some(value) = line.strip_prefix("content-length: ") {
            length = value.trim().parse().unwrap();
        }
        if line == "\r\n" {
            break;
        }
    }
    let mut body = Vec::new();
    let _ = reader.take(length).read_to_end(&mut body);
    request + &String::from_utf8_lossy(&body)
}

/// A response whose body ends when the stub closes, so the client cannot close before that.
pub fn response(status: u16, headers: &str, body: &[u8]) -> Vec<u8> {
    let head = format!("HTTP/1.1 {status} X\r\n{headers}\r\n");
    [head.as_bytes(), body].concat()
}

/// A route on `port` that allows every method on `/pulls` and `/pulls/{number}`.
pub fn api(port: u16) -> ForgeApiConfig {
    let operations: Vec<_> = ["get", "post", "patch", "put", "delete"]
        .iter()
        .flat_map(|method| {
            ["/pulls", "/pulls/{number}"].map(|path| json!({"method": method, "path": path}))
        })
        .collect();
    serde_json::from_value(json!({
        "port": port,
        "base_path": "/repos/acme/allowed",
        "operations": operations
    }))
    .unwrap()
}

/// The routes with [`api`] as `forge`.
pub fn routes(port: u16) -> HttpRoutes {
    HttpRoutes {
        forge: Some(api(port)),
        ..HttpRoutes::default()
    }
}

/// An engine whose HTTP steps go to `port`, with a default timeout that cannot fire.
pub fn engine(log: &EventLog, exec: &FakeExecutor, port: u16) -> LocalEngine<FakeExecutor> {
    LocalEngine::new(log.clone(), exec.clone()).with_http(routes(port), NEVER)
}
