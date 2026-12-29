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

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use workcell_config::{AGENTGATEWAY_CONFIG_PATH, generate_for, load};
use workcell_engine::HarnessKind;
use workcell_testkit::{TempDir, claim_port};

use support::{FIXED_READY, FIXED_STATS, agentgateway_bin, read_request, send, start_gateway};

const FAKE_KEY: &str = "sk-test-not-a-real-key";
const OAUTH_BETA: &str = "oauth-2025-04-20";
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

/// Starts the stub upstream. Each request's headers are pushed to the returned list before the
/// answer is sent, so a client that has its answer can read them. It answers one request per
/// connection and closes first, so no `TIME_WAIT` is left on an ephemeral port.
fn start_stub() -> (u16, Arc<Mutex<Vec<Headers>>>) {
    let claim = claim_port();
    let port = claim.port();
    let listener = TcpListener::bind(claim.addr()).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    std::thread::spawn(move || {
        // Held as long as the listener.
        let _claim = claim;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let record = Arc::clone(&record);
            std::thread::spawn(move || {
                let Some(request) = read_request(&mut stream) else {
                    return;
                };
                let mut headers = Headers::new();
                for (name, value) in request.headers {
                    headers.entry(name).or_default().push(value);
                }
                record.lock().unwrap().push(headers);
                let body = r#"{"id":"stub","type":"message","role":"assistant","model":"stub","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}"
                );
                stream.write_all(reply.as_bytes()).ok();
            });
        }
    });
    (port, seen)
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
    let tmp = TempDir::new(&format!("workcell-gwhdr-{}", variant.name));
    let (stub_port, seen) = start_stub();
    // Held to the end of the variant; the gateway, declared later, is dropped first.
    let (model, ready, stats) = (claim_port(), claim_port(), claim_port());
    let model_port = model.port();
    let ports = Ports {
        model: model_port,
        ready: ready.port(),
        stats: stats.port(),
        stub: stub_port,
    };
    let config = render(variant, tmp.path(), &ports);
    let _gateway = start_gateway(bin, &config, &tmp.join("gateway.log"), ready.port());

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
        let (_, answer) = send(model_port, "POST", path, client, body);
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
    let bin = agentgateway_bin();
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
