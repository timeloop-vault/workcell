//! HTTP through `curl`, with the whole request in a config on stdin (`-K -`), so that no token is
//! ever in an argument. The only limit set here is the connect timeout a caller asks for; a real
//! hang is ended by [`crate::guard::HANG_GUARD`]. Check 3 makes its own requests and limits each
//! as a whole, because silence is a possible answer there and is judged as "no answer".

use std::io::Write as _;
use std::process::{Command, Stdio};

/// One request. It holds tokens, so it has no `Debug`.
#[derive(Clone, Default)]
pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    /// Connect directly, whatever the proxy variables say.
    pub no_proxy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// No variant carries anything of the request.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("the request holds a NUL byte or a header curl would not send as written")]
    BadRequest,
    #[error("cannot run curl: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("no answer (curl exit {0})")]
    NoAnswer(i32),
}

/// Sends the request.
///
/// # Errors
///
/// When curl cannot be run or gets no HTTP answer.
pub fn send(request: &Request) -> Result<Response, HttpError> {
    transfer(&config(request)?)
}

/// [`send`] for a port that may be silent: a connection that is not made within `seconds` is "no
/// answer". This function limits the connect only, not the wait for the response.
///
/// # Errors
///
/// As [`send`].
pub fn send_with_connect_timeout(request: &Request, seconds: u32) -> Result<Response, HttpError> {
    transfer(&limited_config(request, seconds)?)
}

/// [`send_with_connect_timeout`] with the URL's path sent as written: curl does not resolve `..`
/// or `%2e%2e` segments itself.
///
/// # Errors
///
/// As [`send`].
pub fn send_path_as_is(request: &Request, seconds: u32) -> Result<Response, HttpError> {
    transfer(&format!(
        "{}path-as-is\n",
        limited_config(request, seconds)?
    ))
}

fn limited_config(request: &Request, seconds: u32) -> Result<String, HttpError> {
    Ok(format!(
        "{}connect-timeout = \"{seconds}\"\n",
        config(request)?
    ))
}

fn transfer(config: &str) -> Result<Response, HttpError> {
    let mut child = Command::new("curl")
        // -q first: no .curlrc adds to the request.
        .args(["-q", "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // curl's messages can name the host.
        .stderr(Stdio::null())
        .spawn()?;
    // curl reads the whole config before it writes anything.
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(config.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(HttpError::NoAnswer(out.status.code().unwrap_or(-1)));
    }
    response(out.stdout).ok_or(HttpError::NoAnswer(0))
}

fn config(request: &Request) -> Result<String, HttpError> {
    let mut config = String::from("silent\nwrite-out = \"\\n%{http_code}\"\n");
    let mut line = |name: &str, value: &str| config_line(&mut config, name, value);
    line("request", &request.method)?;
    line("url", &request.url)?;
    if request.no_proxy {
        line("noproxy", "*")?;
    }
    for (name, value) in &request.headers {
        // `@file` would be read from disk, and a line break would add a header.
        if name.starts_with('@') || name.contains(['\r', '\n']) || value.contains(['\r', '\n']) {
            return Err(HttpError::BadRequest);
        }
        line("header", &format!("{name}: {value}"))?;
    }
    if let Some(body) = &request.body {
        // data-raw: a leading @ is not a file name.
        line("data-raw", body)?;
    }
    Ok(config)
}

/// Adds `name = "value"` to a curl config, quoted so that the value stays one value.
pub(crate) fn config_line(config: &mut String, name: &str, value: &str) -> Result<(), HttpError> {
    if value.contains('\0') {
        return Err(HttpError::BadRequest);
    }
    let value = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    *config = format!("{config}{name} = \"{value}\"\n");
    Ok(())
}

fn response(mut out: Vec<u8>) -> Option<Response> {
    let at = out.iter().rposition(|b| *b == b'\n')?;
    let status = std::str::from_utf8(&out[at + 1..]).ok()?.parse().ok()?;
    out.truncate(at);
    Some(Response { status, body: out })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_quotes_every_value() {
        let request = Request {
            method: "POST".into(),
            url: "http://example.com/v1".into(),
            headers: vec![("authorization".into(), "Bearer a\"b\\c".into())],
            body: Some("@x\n{}".into()),
            no_proxy: false,
        };
        assert_eq!(
            config(&request).unwrap(),
            "silent\nwrite-out = \"\\n%{http_code}\"\nrequest = \"POST\"\n\
             url = \"http://example.com/v1\"\n\
             header = \"authorization: Bearer a\\\"b\\\\c\"\ndata-raw = \"@x\\n{}\"\n"
        );
    }

    #[test]
    fn a_connect_timeout_is_the_only_limit_set_here() {
        let request = Request::default();
        let limited = limited_config(&request, 15).unwrap();
        assert_eq!(
            limited,
            config(&request).unwrap() + "connect-timeout = \"15\"\n"
        );
        assert!(!config(&request).unwrap().contains("timeout"));
        assert!(!limited.contains("max-time"));
    }

    #[test]
    fn injection_is_refused() {
        for header in [("a", "b\nurl = x"), ("@file", "b"), ("a", "\0")] {
            let request = Request {
                headers: vec![(header.0.into(), header.1.into())],
                ..Request::default()
            };
            assert!(config(&request).is_err(), "{header:?}");
        }
    }

    /// curl itself, against a listener made here: the request lines it receives.
    #[cfg(unix)]
    #[test]
    fn a_path_sent_as_is_keeps_its_dot_segments() {
        use std::io::{BufRead as _, BufReader, ErrorKind};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use workcell_testkit::claim_port;

        /// The request line of the one request `send` makes to a port of its own.
        fn request_line(path: &str, send: Send) -> String {
            let claim = claim_port();
            let listener = TcpListener::bind(claim.addr()).unwrap();
            let port = claim.port();
            listener.set_nonblocking(true).unwrap();
            // Set once curl is gone, so the server never waits for a client that will not come.
            let gone = AtomicBool::new(false);
            std::thread::scope(|scope| {
                let server = scope.spawn(|| {
                    let mut stream = loop {
                        let last_look = gone.load(Ordering::SeqCst);
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(e) if e.kind() == ErrorKind::WouldBlock && !last_look => {
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                            Err(e) => panic!("no request came: {e}"),
                        }
                    };
                    stream.set_nonblocking(false).unwrap();
                    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                    let head: Vec<String> = lines
                        .by_ref()
                        .map(Result::unwrap)
                        .take_while(|l| !l.is_empty())
                        .collect();
                    // No length: the answer ends at the close, so the server closes first and
                    // TIME_WAIT stays off curl's ephemeral port.
                    stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n")
                        .unwrap();
                    head[0].clone()
                });
                let request = Request {
                    method: "GET".into(),
                    url: format!("http://127.0.0.1:{port}{path}"),
                    no_proxy: true,
                    ..Request::default()
                };
                // A connect limit that cannot fire against a bound port.
                let answer = send(&request, 3600);
                gone.store(true, Ordering::SeqCst);
                assert_eq!(answer.unwrap().status, 404);
                server.join().unwrap()
            })
        }

        type Send = fn(&Request, u32) -> Result<Response, HttpError>;
        for path in ["/a/../b?x=1", "/a/%2e%2e/b"] {
            assert_eq!(
                request_line(path, send_path_as_is),
                format!("GET {path} HTTP/1.1")
            );
        }
        // Without it curl resolves the segments itself.
        assert_eq!(
            request_line("/a/../b", send_with_connect_timeout),
            "GET /b HTTP/1.1"
        );
    }

    #[test]
    fn status_is_the_last_line() {
        let parsed = response(b"a\nb\n401".to_vec()).unwrap();
        assert_eq!((parsed.status, parsed.body), (401, b"a\nb".to_vec()));
        assert!(response(b"no status".to_vec()).is_none());
    }
}
