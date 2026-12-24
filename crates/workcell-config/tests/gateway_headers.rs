//! Live check that the generated header allowlist is active (ADR-0009).
//!
//! The generated agentgateway config is run by a real agentgateway in front of a stub HTTP
//! server, and the headers the stub receives are compared with what the allowlist promises. It
//! needs an agentgateway executable named by `AGENTGATEWAY_BIN`, so it is ignored by default and,
//! when asked for, fails without the variable. `just outside-tests` runs it, and so does CI. To
//! run it directly:
//!
//! `AGENTGATEWAY_BIN=/usr/local/bin/agentgateway cargo test -p workcell-config --test gateway_headers -- --ignored --nocapture`
//!
//! The readiness (15021) and stats (15020) ports are fixed in the generated config. The test
//! rewrites them, and every other port it hands to the gateway, to ports it has claimed, so it
//! does not collide with another gateway or test run. It has no time limits of its own.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use workcell_config::{AGENTGATEWAY_CONFIG_PATH, generate_for, load};
use workcell_engine::HarnessKind;

const FAKE_KEY: &str = "sk-test-not-a-real-key";
const OAUTH_BETA: &str = "oauth-2025-04-20";
const SESSION_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// The addresses the generator fixes. Unit tests in `src/gateway.rs` pin them.
const FIXED_READY: &str = "127.0.0.1:15021";
const FIXED_STATS: &str = "127.0.0.1:15020";

/// Headers the gateway or the HTTP stack adds on its own. They are not part of the allowlist
/// and are ignored. Any other header the stub receives that the variant does not expect fails.
const IGNORED: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "traceparent",
    "tracestate",
];

fn ignored(name: &str) -> bool {
    IGNORED.contains(&name) || name.starts_with("x-forwarded-")
}

type Headers = BTreeMap<String, Vec<String>>;

#[derive(Clone, Copy)]
enum Kind {
    ApiKey,
    Subscription,
    OpenAi,
}

struct Variant {
    name: &'static str,
    fixture: &'static str,
    harness: HarnessKind,
    secret: &'static str,
    kind: Kind,
}

struct Gateway(Child);

impl Drop for Gateway {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

/// A port that belongs to this test until this is dropped.
struct Port {
    number: u16,
    /// Listens on the port below `number`. Whoever holds it owns the pair.
    _claim: TcpListener,
}

/// Claims a port for the gateway. The test cannot listen on it, because the gateway must, so the
/// claim is held on the neighbouring port instead. The pairs lie below the ephemeral ranges, and
/// the scheme is that of `claim_ready_addr` in the `workcell` crate, so the two never pick the
/// same port.
fn claim_port() -> Port {
    let at = |port: u16| SocketAddr::from(([127, 0, 0, 1], port));
    (10_000..15_000)
        .step_by(2)
        .find_map(|port| {
            let claim = TcpListener::bind(at(port)).ok()?;
            // Skip a pair whose second port some other program uses. Windows lets a test listen
            // beside a program on 0.0.0.0, so look for an answer too.
            TcpListener::bind(at(port + 1)).ok()?;
            TcpStream::connect(at(port + 1)).is_err().then_some(Port {
                number: port + 1,
                _claim: claim,
            })
        })
        .expect("a free pair of ports")
}

/// Reads one HTTP request from `stream`: the lowercased headers (the request line is skipped)
/// and the body is drained by Content-Length.
fn read_request(stream: &mut TcpStream) -> Option<Headers> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut headers = Headers::new();
    for line in head.split("\r\n").skip(1).filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':')?;
        headers
            .entry(name.trim().to_ascii_lowercase())
            .or_default()
            .push(value.trim().to_owned());
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.first())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut have = buf.len() - end;
    while have < length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        have += n;
    }
    Some(headers)
}

/// Starts the stub upstream. Each request's headers are pushed to the returned list before the
/// answer is sent, so a client that has its answer can read them.
fn start_stub() -> (u16, Arc<Mutex<Vec<Headers>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let record = Arc::clone(&record);
            std::thread::spawn(move || {
                while let Some(headers) = read_request(&mut stream) {
                    record.lock().unwrap().push(headers);
                    let body = r#"{"id":"stub","type":"message","role":"assistant","model":"stub","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    if stream.write_all(reply.as_bytes()).is_err() {
                        break;
                    }
                }
            });
        }
    });
    (port, seen)
}

/// Sends one request with `headers` and returns the raw answer.
fn send(port: u16, path: &str, headers: &[(&str, &str)], body: &str) -> String {
    use std::fmt::Write as _;
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut req = format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
    for (n, v) in headers {
        write!(req, "{n}: {v}\r\n").unwrap();
    }
    write!(
        req,
        "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    stream.write_all(req.as_bytes()).unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).ok();
    String::from_utf8_lossy(&out).into_owned()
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

/// The ports the rendered config uses in place of the generated ones.
struct Ports {
    model: u16,
    ready: u16,
    stats: u16,
    stub: u16,
}

fn render(variant: &Variant, dir: &Path, ports: &Ports) -> PathBuf {
    let stub_port = ports.stub;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let yaml = fs::read_to_string(fixtures.join(variant.fixture).join("workcell.yaml")).unwrap();
    let files = generate_for(&load(&yaml).unwrap(), variant.harness).unwrap();
    let mut text = files
        .iter()
        .find(|f| f.path == AGENTGATEWAY_CONFIG_PATH)
        .expect("no agentgateway config generated")
        .contents
        .clone();
    let key_file = dir.join("model-key");
    fs::write(&key_file, FAKE_KEY).unwrap();
    // The generator emits fixed secret paths, ports and upstream URLs; point them at this
    // test's key file, claimed ports and stub.
    for fixed in [FIXED_READY, FIXED_STATS] {
        assert!(text.contains(fixed), "no {fixed} in the config:\n{text}");
    }
    let key_path = key_file.to_string_lossy().replace('\\', "/");
    for (from, to) in [
        (variant.secret.to_owned(), key_path),
        ("port: 4000".to_owned(), format!("port: {}", ports.model)),
        (FIXED_READY.to_owned(), format!("127.0.0.1:{}", ports.ready)),
        (FIXED_STATS.to_owned(), format!("127.0.0.1:{}", ports.stats)),
        (
            "https://api.example.com/v1".to_owned(),
            format!("http://127.0.0.1:{stub_port}/v1"),
        ),
        (
            "http://models.example.com:8000/v1".to_owned(),
            format!("http://127.0.0.1:{stub_port}/v1"),
        ),
    ] {
        text = text.replace(&from, &to);
    }
    assert!(
        !text.contains("example.com") && !text.contains("/run/secrets"),
        "unrewritten placeholder in the config:\n{text}"
    );
    assert!(
        !text.contains(FIXED_READY) && !text.contains(FIXED_STATS),
        "a fixed management address is left in the config:\n{text}"
    );
    let path = dir.join("config.yaml");
    fs::write(&path, text).unwrap();
    path
}

/// The client request carrying every header the test cares about.
const FULL: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("Accept", "application/json"),
    ("Anthropic-Version", "2024-01-01"),
    ("Anthropic-Beta", "client-beta-1"),
    ("User-Agent", "workcell-test/1.0"),
    ("X-Stainless-Foo", "dropped"),
    ("Cookie", "session=dropped"),
    ("Authorization", "Bearer client-supplied"),
    ("X-Api-Key", "client-supplied"),
    ("X-Random-Junk", "dropped"),
];

/// Names that must never reach the upstream with a client value, per the table in ADR-0009.
const DROPPED: &[&str] = &["x-stainless-foo", "cookie", "x-random-junk"];

/// What the stub must receive for each client request. The credential is the injected one.
fn expected(kind: Kind, case: usize) -> Headers {
    let cred: (&str, String) = match kind {
        Kind::ApiKey => ("x-api-key", FAKE_KEY.to_owned()),
        Kind::Subscription | Kind::OpenAi => ("authorization", format!("Bearer {FAKE_KEY}")),
    };
    let mut pairs: Vec<(&str, String)> = Vec::new();
    match (kind, case) {
        (Kind::OpenAi, 0) => {
            // The OpenAI keep list has no anthropic-* headers.
            pairs.push(("content-type", "application/json".into()));
            pairs.push(("accept", "application/json".into()));
            pairs.push(("user-agent", "workcell-test/1.0".into()));
        }
        (Kind::OpenAi, _) => pairs.push(("content-type", "application/json".into())),
        (_, 0) => {
            pairs.push(("content-type", "application/json".into()));
            pairs.push(("accept", "application/json".into()));
            pairs.push(("anthropic-version", "2024-01-01".into()));
            let beta = match kind {
                Kind::Subscription => format!("client-beta-1,{OAUTH_BETA}"),
                _ => "client-beta-1".into(),
            };
            pairs.push(("anthropic-beta", beta));
            pairs.push(("user-agent", "workcell-test/1.0".into()));
        }
        (_, _) => {
            // Minimal and no-content-type requests: the defaults are filled in.
            pairs.push(("content-type", "application/json".into()));
            pairs.push(("anthropic-version", "2023-06-01".into()));
            if matches!(kind, Kind::Subscription) {
                pairs.push(("anthropic-beta", OAUTH_BETA.into()));
            }
        }
    }
    let mut out = Headers::new();
    for (n, v) in pairs {
        out.entry(n.to_owned()).or_default().push(v);
    }
    out.entry(cred.0.to_owned()).or_default().push(cred.1);
    out
}

fn run_variant(bin: &str, variant: &Variant) {
    let tmp = TempDir(std::env::temp_dir().join(format!(
        "workcell-gwhdr-{}-{}",
        std::process::id(),
        variant.name
    )));
    fs::create_dir_all(&tmp.0).unwrap();
    let (stub_port, seen) = start_stub();
    // Held to the end of the variant; the gateway, declared later, is dropped first.
    let (model, ready, stats) = (claim_port(), claim_port(), claim_port());
    let model_port = model.number;
    let ports = Ports {
        model: model_port,
        ready: ready.number,
        stats: stats.number,
        stub: stub_port,
    };
    let config = render(variant, &tmp.0, &ports);
    // A file, not a pipe: the gateway never blocks on it and nothing has to drain it.
    let log = tmp.0.join("gateway.log");
    let output = fs::File::create(&log).unwrap();

    let mut gateway = Gateway(
        Command::new(bin)
            .arg("-f")
            .arg(&config)
            .env("SESSION_KEY", SESSION_KEY)
            .stdin(Stdio::null())
            .stdout(output.try_clone().unwrap())
            .stderr(output)
            .spawn()
            .expect("cannot start AGENTGATEWAY_BIN"),
    );
    wait_ready(&mut gateway, ready.number, &log);

    let (path, body) = match variant.kind {
        Kind::OpenAi => (
            "/v1/chat/completions",
            r#"{"model":"example-model","messages":[{"role":"user","content":"hi"}]}"#,
        ),
        _ => (
            "/v1/messages",
            r#"{"model":"claude-test","max_tokens":1,"messages":[{"role":"user","content":"hi"}]}"#,
        ),
    };
    let requests: [&[(&str, &str)]; 3] = [
        FULL,
        &[("Content-Type", "application/json")],
        &[("X-Random-Junk", "dropped")],
    ];
    for (case, client) in requests.iter().enumerate() {
        let before = seen.lock().unwrap().len();
        let answer = send(model_port, path, client, body);
        let got = {
            let all = seen.lock().unwrap();
            assert!(
                all.len() > before,
                "{} case {case}: the stub got no request; the gateway answered:\n{answer}",
                variant.name
            );
            all[before].clone()
        };
        let want = expected(variant.kind, case);
        let unexpected: Vec<_> = got
            .keys()
            .filter(|n| !ignored(n) && !want.contains_key(*n))
            .collect();
        assert!(
            unexpected.is_empty(),
            "{} case {case}: unexpected headers {unexpected:?}\nstub received: {got:#?}",
            variant.name
        );
        for (name, values) in &want {
            assert_eq!(
                got.get(name),
                Some(values),
                "{} case {case}: header {name}\nstub received: {got:#?}",
                variant.name
            );
        }
        for name in DROPPED {
            assert!(
                !got.contains_key(*name),
                "{} case {case}: {name} reached the upstream",
                variant.name
            );
        }
        // Client credentials never pass; only the injected one does.
        assert!(
            !format!("{got:?}").contains("client-supplied"),
            "{} case {case}: a client credential reached the upstream: {got:#?}",
            variant.name
        );
    }
}

#[test]
#[ignore = "needs a real agentgateway, named by AGENTGATEWAY_BIN; run with `just outside-tests`"]
fn the_header_allowlist_is_active_in_a_real_agentgateway() {
    let bin = std::env::var_os("AGENTGATEWAY_BIN")
        .expect("AGENTGATEWAY_BIN must name an agentgateway executable");
    let bin = bin.to_string_lossy().into_owned();
    let variants = [
        Variant {
            name: "anthropic-api-key",
            fixture: "gateway",
            harness: HarnessKind::ClaudeCode,
            secret: "/run/secrets/example-model-key",
            kind: Kind::ApiKey,
        },
        Variant {
            name: "anthropic-subscription",
            fixture: "gateway-subscription",
            harness: HarnessKind::ClaudeCode,
            secret: "/run/secrets/example-subscription-token",
            kind: Kind::Subscription,
        },
        Variant {
            name: "openai-compatible",
            fixture: "gateway-openai-compatible",
            harness: HarnessKind::Opencode,
            secret: "/run/secrets/example-model-key",
            kind: Kind::OpenAi,
        },
    ];
    for variant in &variants {
        run_variant(&bin, variant);
    }
}
