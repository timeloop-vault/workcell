//! The HTTP client of `call: http` against a stub server on loopback that reads and writes raw
//! bytes. Every wait ends on bytes or on a closed connection. The stub listens on a claimed port
//! and closes first where the case allows, so that `TIME_WAIT` stays off the client's ephemeral
//! ports: enough of those make every bind to port 0 on the machine fail.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use workcell_engine::config::{ForgeApiConfig, HttpRoutes};
use workcell_engine::http::{
    BodyProblem, HttpRequest, HttpResponse, MAX_BODY_BYTES, Outcome, SendError, send,
};
use workcell_engine::model::TaskKind;
use workcell_engine::parse_workflow;
use workcell_testkit::claim_port;

/// A timeout that cannot fire.
const NEVER: Duration = Duration::from_hours(24);

/// The first line of the connection that ends the stub's wait for a request.
const STOP: &str = "STOP\r\n";

/// What the stub does with the connection after its reply.
#[derive(Clone, Copy, PartialEq)]
enum Then {
    /// Read until the client closes. The client closes first.
    Hold,
    /// Close at once.
    Close,
}

/// What the stub saw.
struct Seen {
    /// The request head and body.
    request: String,
    /// What came after the request until the client closed; empty when the stub closed first.
    after: io::Result<Vec<u8>>,
}

fn routes(api: ForgeApiConfig) -> HttpRoutes {
    HttpRoutes {
        forge: Some(api),
        ..HttpRoutes::default()
    }
}

fn request(port: u16, method: &str, body: bool) -> HttpRequest {
    let body = if body { ", body: { a: 1 }" } else { "" };
    let yaml = format!(
        "document: {{ dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }}\n\
         do:\n  - a:\n      call: http\n      with: {{ method: {method}, \
         endpoint: 'forge:/pulls', query: {{ page: 2 }}, \
         headers: {{ accept: a/b }}{body} }}\n"
    );
    let workflow = parse_workflow(&yaml).unwrap();
    let TaskKind::Http(call) = &workflow.tasks[0].kind else {
        panic!("not an http call");
    };
    let api: ForgeApiConfig = serde_json::from_value(json!({
        "port": port,
        "base_path": "/repos/acme/allowed",
        "operations": [{"method": method, "path": "/pulls"}]
    }))
    .unwrap();
    HttpRequest::new(call, &routes(api)).unwrap()
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

/// The head up to the blank line, and the body its `content-length` counts.
fn read_request(reader: &mut BufReader<TcpStream>) -> String {
    let mut request = String::new();
    let mut length = 0;
    loop {
        let start = request.len();
        assert_ne!(reader.read_line(&mut request).unwrap(), 0, "no request");
        let line = &request[start..];
        assert!(start != 0 || line != STOP, "no request");
        if let Some(value) = line.strip_prefix("content-length: ") {
            length = value.trim().parse().unwrap();
        }
        if line == "\r\n" {
            break;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    request + std::str::from_utf8(&body).unwrap()
}

/// Send one request to a stub that answers with `reply`. It also checks that the client made
/// exactly one connection.
fn call(
    method: &str,
    body: bool,
    reply: &[u8],
    then: Then,
) -> (Result<HttpResponse, SendError>, Seen, u16) {
    let claim = claim_port();
    let listener = TcpListener::bind(claim.addr()).unwrap();
    let port = claim.port();
    let request = request(port, method, body);
    thread::scope(|scope| {
        let server = scope.spawn(|| {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let request = read_request(&mut reader);
            // The client may close before it has taken all of an over-size reply.
            let _ = reader.get_mut().write_all(reply);
            let mut rest = Vec::new();
            let after = match then {
                Then::Hold => reader.read_to_end(&mut rest).map(|_| rest),
                Then::Close => Ok(rest),
            };
            Seen { request, after }
        });
        // The runtime outlives the server's wait, so only `send` itself can close the connection.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = runtime.block_on(send(&request, NEVER));
        // A last connection of the test's own. It ends the stub's wait if the client never
        // connected, and it is the next one in the queue if the client connected only once.
        let mut last = TcpStream::connect(("127.0.0.1", port)).unwrap();
        last.write_all(STOP.as_bytes()).unwrap();
        let seen = server.join().unwrap();
        // The accepted stream is dropped at once, so it closes before `last` does.
        let (_, next) = listener.accept().unwrap();
        assert_eq!(next, last.local_addr().unwrap(), "a second connection");
        (result, seen, port)
    })
}

/// A `get` answered with `reply`, after which the stub closes. It closes first unless `reply` shows
/// its own end, as a `content-length` or a 204 does.
fn get(reply: &[u8]) -> Result<HttpResponse, SendError> {
    call("get", false, reply, Then::Close).0
}

/// A response whose body ends when the stub closes, so the client cannot close before that.
fn response(status: u16, headers: &str, body: &[u8]) -> Vec<u8> {
    let head = format!("HTTP/1.1 {status} X\r\n{headers}\r\n");
    [head.as_bytes(), body].concat()
}

/// A response with a `content-length`, so the client can tell its end without a close.
fn sized_response(status: u16, headers: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 {status} X\r\n{headers}content-length: {}\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

fn typed(status: u16, content_type: &str, body: &[u8]) -> Result<HttpResponse, SendError> {
    let headers = format!("content-type: {content_type}\r\n");
    get(&response(status, &headers, body))
}

fn failed(result: Result<HttpResponse, SendError>, outcome: Outcome) -> SendError {
    let error = result.unwrap_err();
    assert_eq!(error.outcome(), outcome, "{error}");
    error
}

fn assert_problem(
    result: Result<HttpResponse, SendError>,
    outcome: Outcome,
    expected: BodyProblem,
) {
    let error = failed(result, outcome);
    assert!(
        matches!(error, SendError::Body { problem, .. } if problem == expected),
        "{error:?}"
    );
}

#[test]
fn the_request_is_exactly_these_lines() {
    let reply = sized_response(200, "", b"");
    for (method, body, framing, text) in [
        ("get", false, "", ""),
        ("delete", false, "", ""),
        ("put", false, "content-length: 0\r\n", ""),
        (
            "post",
            true,
            "content-type: application/json\r\ncontent-length: 7\r\n",
            r#"{"a":1}"#,
        ),
    ] {
        let (result, seen, port) = call(method, body, &reply, Then::Hold);
        result.unwrap();
        let expected = format!(
            "{} /repos/acme/allowed/pulls?page=2 HTTP/1.1\r\naccept: a/b\r\n\
             host: 127.0.0.1:{port}\r\nuser-agent: workcell\r\n{framing}\r\n{text}",
            method.to_uppercase()
        );
        assert_eq!(seen.request, expected);
        // The client closed the connection, and sent nothing more on it.
        assert_eq!(seen.after.unwrap(), b"");
    }
}

#[test]
fn a_status_with_a_readable_body_is_a_response() {
    let ok = typed(200, "text/plain", b"hello").unwrap();
    assert_eq!((ok.status, ok.is_success()), (200, true));
    assert_eq!(ok.body, json!("hello"));
    assert_eq!(ok.error_excerpt(), None);

    let empty = get(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
    assert_eq!((empty.status, empty.body), (204, Value::Null));

    for status in [404, 500] {
        let got = typed(status, "application/json", br#"{"message": "no"}"#).unwrap();
        assert_eq!((got.status, got.is_success()), (status, false));
        assert_eq!(got.body, json!({"message": "no"}));
        assert_eq!(got.error_excerpt(), Some(r#"{"message": "no"}"#));
    }
}

#[test]
fn the_excerpt_is_cut_at_2_kib_on_a_character() {
    let start = "a".repeat(2047);
    let body = format!("{start}\u{e9}tail");
    let got = typed(500, "text/plain", body.as_bytes()).unwrap();
    assert_eq!(got.error_excerpt(), Some(start.as_str()));
    assert_eq!(got.body, json!(body));
}

#[test]
fn a_redirect_is_returned_and_not_followed() {
    let claim = claim_port();
    let elsewhere = TcpListener::bind(claim.addr()).unwrap();
    let location = format!("location: http://{}/\r\n", elsewhere.local_addr().unwrap());
    let got = get(&response(302, &location, b"")).unwrap();
    assert_eq!(got.status, 302);
    // A connection made during the call would be waiting by now.
    elsewhere.set_nonblocking(true).unwrap();
    let kind = elsewhere.accept().unwrap_err().kind();
    assert_eq!(kind, io::ErrorKind::WouldBlock);
}

#[test]
fn a_server_that_never_answers_times_out() {
    // It never accepts either: the kernel takes the connection and the request, and no more.
    let claim = claim_port();
    let listener = TcpListener::bind(claim.addr()).unwrap();
    let request = request(listener.local_addr().unwrap().port(), "post", true);
    let error = block_on(send(&request, Duration::from_millis(50))).unwrap_err();
    // How far 50 ms gets depends on the machine; the phases are tested with a chosen expiry in
    // `http/client/tests.rs`.
    assert!(error.is_timeout(), "{error}");
}

#[test]
fn a_server_that_sends_100_continue_without_end_times_out() {
    let claim = claim_port();
    let listener = TcpListener::bind(claim.addr()).unwrap();
    let port = claim.port();
    let request = request(port, "get", false);
    thread::scope(|scope| {
        scope.spawn(|| {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            while line != "\r\n" {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
            }
            let interim = b"HTTP/1.1 100 Continue\r\n\r\n".repeat(1000);
            while reader.get_mut().write_all(&interim).is_ok() {}
        });
        let error = block_on(send(&request, Duration::from_millis(50))).unwrap_err();
        assert!(error.is_timeout(), "{error}");
        // Ends the stub's wait if the call timed out before it connected.
        let last = TcpStream::connect(("127.0.0.1", port)).unwrap();
        last.shutdown(Shutdown::Write).unwrap();
    });
}

#[test]
fn an_interim_response_is_passed_over() {
    let reply = [
        &b"HTTP/1.1 100 Continue\r\n\r\n"[..],
        &response(200, "", b"done"),
    ]
    .concat();
    let got = get(&reply).unwrap();
    assert_eq!((got.status, got.body), (200, json!("done")));
}

#[test]
fn a_complete_response_and_a_close_at_once_is_a_success() {
    let reply = sized_response(200, "", b"done");
    let (result, ..) = call("post", true, &reply, Then::Close);
    let got = result.unwrap();
    assert_eq!((got.status, got.body), (200, json!("done")));
}

#[test]
fn a_refused_connection_is_not_sent() {
    let claim = claim_port();
    let request = request(claim.port(), "post", true);
    let sending = send(&request, NEVER);
    // A step runs on a runtime that may move it between threads.
    let _: &dyn Send = &sending;
    let error = failed(block_on(sending), Outcome::NotSent);
    assert!(matches!(error, SendError::Connect { .. }), "{error:?}");
    assert!(!error.is_timeout());
}

#[test]
fn a_request_that_http_cannot_carry_is_not_sent() {
    let yaml = format!(
        "document: {{ dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }}\n\
         do:\n  - a:\n      call: http\n      \
         with: {{ method: get, endpoint: 'forge:/pulls', query: {{ q: {} }} }}\n",
        "q".repeat(70_000)
    );
    let workflow = parse_workflow(&yaml).unwrap();
    let TaskKind::Http(http) = &workflow.tasks[0].kind else {
        panic!("not an http call");
    };
    let claim = claim_port();
    let api: ForgeApiConfig = serde_json::from_value(json!({
        "port": claim.port(),
        "base_path": "/repos/acme/allowed",
        "operations": [{"method": "get", "path": "/pulls"}]
    }))
    .unwrap();
    let request = HttpRequest::new(http, &routes(api)).unwrap();
    let error = failed(block_on(send(&request, NEVER)), Outcome::NotSent);
    assert!(matches!(error, SendError::BadRequest), "{error:?}");
}

#[test]
fn a_connection_cut_before_the_status_is_unknown_and_nothing_is_resent() {
    for (method, body) in [("post", true), ("get", false)] {
        for reply in [&b""[..], b"HTTP/1.1 2"] {
            let (result, ..) = call(method, body, reply, Then::Close);
            let error = failed(result, Outcome::Unknown);
            assert!(matches!(error, SendError::NoResponse(_)), "{error:?}");
        }
    }
}

#[test]
fn a_cut_body_is_unknown_for_a_success_and_answered_otherwise() {
    for (status, outcome) in [(200, Outcome::Unknown), (500, Outcome::Answered(500))] {
        let reply = format!("HTTP/1.1 {status} X\r\ncontent-length: 10\r\n\r\nsecret");
        let (result, ..) = call("post", true, reply.as_bytes(), Then::Close);
        let error = result.as_ref().unwrap_err().to_string();
        assert!(!error.contains("secret"), "{error}");
        assert_problem(result, outcome, BodyProblem::Cut);
    }
}

#[test]
fn a_body_may_be_1_mib_and_no_more() {
    let chunked = |status: u16, body: &[u8]| {
        let head = format!(
            "HTTP/1.1 {status} X\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n",
            body.len()
        );
        [head.as_bytes(), body, b"\r\n0\r\n\r\n"].concat()
    };
    let full = vec![b'a'; MAX_BODY_BYTES];
    let over = vec![b'a'; MAX_BODY_BYTES + 1];
    // Every reply is held open, so the client must end the call by itself.
    let held = |reply: &[u8]| call("get", false, reply, Then::Hold).0;
    for reply in [sized_response(200, "", &full), chunked(200, &full)] {
        let body = held(&reply).unwrap().body;
        assert_eq!(body.as_str().map(str::len), Some(MAX_BODY_BYTES));
    }
    for (reply, outcome) in [
        (sized_response(200, "", &over), Outcome::Unknown),
        (chunked(200, &over), Outcome::Unknown),
        (sized_response(500, "", &over), Outcome::Answered(500)),
        (chunked(500, &over), Outcome::Answered(500)),
    ] {
        assert_problem(held(&reply), outcome, BodyProblem::TooLarge);
    }
}

#[test]
fn the_content_type_says_how_the_body_is_read() {
    for content_type in [
        "application/json",
        "APPLICATION/JSON ; charset=utf-8",
        "application/vnd.github+json; charset=utf-8",
    ] {
        let got = typed(200, content_type, br#"{"a": [1]}"#).unwrap();
        assert_eq!(got.body, json!({"a": [1]}), "{content_type}");
        let empty = typed(200, content_type, b"").unwrap();
        assert_eq!(empty.body, Value::Null);
    }
    for content_type in ["text/json-seq", "application/jsonp"] {
        let got = typed(200, content_type, b"[1]").unwrap();
        assert_eq!(got.body, json!("[1]"), "{content_type}");
    }
    assert_eq!(get(&response(200, "", b"[1]")).unwrap().body, json!("[1]"));

    assert_problem(
        typed(200, "application/json", b"{"),
        Outcome::Unknown,
        BodyProblem::NotJson,
    );
    assert_problem(
        typed(404, "application/json", b"<html>"),
        Outcome::Answered(404),
        BodyProblem::NotJson,
    );
    assert_problem(
        typed(200, "text/plain", b"\xff"),
        Outcome::Unknown,
        BodyProblem::NotUtf8,
    );
}

#[test]
fn only_the_listed_response_headers_are_recorded() {
    let headers = "Content-Type: text/plain\r\nETag: \"x\"\r\nLast-Modified: then\r\n\
                   Link: <a>\r\nLink: <b>\r\nRetry-After: 5\r\nLocation: /x\r\n\
                   Set-Cookie: a=b\r\nX-Other: y\r\n";
    // Sized, to show that `content-length` is not recorded either.
    let got = get(&sized_response(200, headers, b"")).unwrap();
    let got: Vec<_> = got
        .headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("content-type", "text/plain"),
            ("etag", "\"x\""),
            ("last-modified", "then"),
            ("link", "<a>, <b>"),
            ("retry-after", "5"),
        ]
    );
}
