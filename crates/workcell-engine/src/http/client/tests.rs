//! The timeout in each phase. The expiry is a future here, so it happens in a chosen phase and no
//! clock decides the result. The rest of the client is tested in `tests/http_client.rs`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;

use serde_json::json;
use workcell_testkit::claim_port;

use super::*;
use crate::config::{ForgeApiConfig, HttpRoutes};
use crate::model::TaskKind;

/// The phase a new [`Progress`] is in.
const CONNECTING: u32 = 0;

fn routes(api: ForgeApiConfig) -> HttpRoutes {
    HttpRoutes {
        forge: Some(api),
        ..HttpRoutes::default()
    }
}

fn request(port: u16) -> HttpRequest {
    let yaml = "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\n\
                do:\n  - a:\n      call: http\n      \
                with: { method: get, endpoint: 'forge:/pulls' }\n";
    let workflow = crate::parse_workflow(yaml).unwrap();
    let TaskKind::Http(call) = &workflow.tasks[0].kind else {
        panic!("not an http call");
    };
    let api: ForgeApiConfig = serde_json::from_value(json!({
        "port": port,
        "base_path": "/repos/acme/allowed",
        "operations": [{"method": "get", "path": "/pulls"}]
    }))
    .unwrap();
    HttpRequest::new(call, &routes(api)).unwrap()
}

/// Run a call against a server that reads the request head, writes `reply` and then stays silent.
/// The timeout expires once the call has got as far as `phase`.
fn expire_at(phase: u32, reply: &'static str) -> SendError {
    let claim = claim_port();
    let listener = TcpListener::bind(claim.addr()).unwrap();
    let request = request(claim.port());
    let progress = Progress::default();
    thread::scope(|scope| {
        // In the phase before the connection there may be none to accept.
        if phase > CONNECTING {
            scope.spawn(|| {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while line != "\r\n" {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        return;
                    }
                }
                reader.get_mut().write_all(reply.as_bytes()).unwrap();
                // Held until the client closes.
                let _ = reader.read_to_end(&mut Vec::new());
            });
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime
            .block_on(send_until(&request, &progress, async {
                while progress.reached() < phase {
                    tokio::task::yield_now().await;
                }
            }))
            .unwrap_err()
    })
}

fn check(error: &SendError, outcome: Outcome) {
    assert_eq!(error.outcome(), outcome, "{error}");
    assert!(error.is_timeout(), "{error}");
}

#[test]
fn a_timeout_while_connecting_is_not_sent() {
    check(&expire_at(CONNECTING, ""), Outcome::NotSent);
}

#[test]
fn a_timeout_after_sending_began_is_unknown() {
    check(&expire_at(Progress::SENDING, ""), Outcome::Unknown);
}

#[test]
fn a_timeout_inside_the_body_of_a_success_is_unknown() {
    let reply = "HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\nabc";
    check(&expire_at(200, reply), Outcome::Unknown);
}

#[test]
fn a_timeout_inside_the_body_of_an_error_status_is_answered() {
    let reply = "HTTP/1.1 500 Oops\r\ncontent-length: 10\r\n\r\nabc";
    check(&expire_at(500, reply), Outcome::Answered(500));
}
