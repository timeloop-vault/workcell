//! The stub upstream of the API route tests. A test that uses it declares it with `#[path]`, so
//! the tests that need no stub do not compile it.

use std::io::Write;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use crate::support::{Request, read_request};

/// A stub upstream: it records each request, then writes `reply` and closes the connection, so
/// the gateway never has an idle connection to reuse.
pub struct Stub {
    pub port: u16,
    seen: Arc<Mutex<Vec<Request>>>,
    pub reply: Arc<Mutex<String>>,
}

/// A whole answer with `status`, `extra` header lines and a small JSON body that the model
/// listener accepts too.
pub fn reply(status: u16, extra: &str) -> String {
    let body = r#"{"id":"stub","type":"message","role":"assistant","model":"stub","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;
    format!(
        "HTTP/1.1 {status} X\r\n{extra}content-type: application/json\r\nconnection: close\r\n\
         content-length: {}\r\n\r\n{body}",
        body.len()
    )
}

impl Stub {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stub = Self {
            port: listener.local_addr().unwrap().port(),
            seen: Arc::default(),
            reply: Arc::new(Mutex::new(reply(200, ""))),
        };
        let (seen, answer) = (Arc::clone(&stub.seen), Arc::clone(&stub.reply));
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let (seen, answer) = (Arc::clone(&seen), Arc::clone(&answer));
                std::thread::spawn(move || {
                    let Some(request) = read_request(&mut stream) else {
                        return;
                    };
                    seen.lock().unwrap().push(request);
                    let answer = answer.lock().unwrap().clone();
                    stream.write_all(answer.as_bytes()).ok();
                });
            }
        });
        stub
    }

    /// What arrived since the last call.
    pub fn take(&self) -> Vec<Request> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

/// The method and target of each request.
pub fn lines(requests: &[Request]) -> Vec<(&str, &str)> {
    let line = requests.iter();
    line.map(|r| (r.method.as_str(), r.target.as_str()))
        .collect()
}
