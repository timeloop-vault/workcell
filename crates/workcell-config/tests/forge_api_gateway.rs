//! The generated forge API route, measured in a real agentgateway (ADR-0040 section 7).
//!
//! The config generated from [`WORKCELL_YAML`] is run in front of three stub HTTP servers: the
//! model, the git forge and the forge API. The ports, secret files and upstream hosts are
//! rewritten to the test's own, and `backendTLS` is dropped because the stubs speak plain HTTP,
//! so the TLS hop to a forge is NOT covered here.
//!
//! The tests need an agentgateway executable named by `AGENTGATEWAY_BIN`, so they are ignored by
//! default and, when asked for, fail without the variable. `just outside-tests` runs them, and so
//! does CI. They have no time limits of their own. "A stub saw nothing" is asserted once the
//! client has its whole answer: the gateway answers only after its upstream did, and a stub
//! records a request before it answers.

mod support;

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use workcell_config::{AGENTGATEWAY_CONFIG_PATH, generate_for, load};
use workcell_engine::HarnessKind;
use workcell_testkit::{PortClaim, TempDir, claim_port};

use support::{
    FIXED_READY, FIXED_STATS, Gateway, Request, agentgateway_bin, read_request, send, start_gateway,
};

const WORKCELL_YAML: &str = r#"
version: 1
harness: claude-code
agents:
  coder:
    permissions:
      read: allow
secrets:
  model-key: { file: /run/secrets/model-key }
  git-basic: { file: /run/secrets/git-basic }
  api-token: { file: /run/secrets/api-token }
model_proxy:
  url: http://model-proxy.workcell.internal:4000
  gateway:
    provider: anthropic
    secret: model-key
    upstream: https://models.example.com/v1
forge:
  git:
    port: 4101
    upstream: https://git.example.com
    repository: acme/allowed
    secret: git-basic
    push: true
  api:
    port: 4102
    upstream: https://api.example.com
    base_path: /repos/acme/allowed.repo
    secret: api-token
    headers: [x-forge-api-version]
    operations:
      - { method: post, path: "/pulls" }
      - { method: post, path: "/issues/{number}/comments" }
      - { method: get, path: "/commits/{sha}/check-runs", params: { sha: hex } }
      - { method: patch, path: "/labels/{name}", params: { name: name } }
"#;

const MODEL_KEY: &str = "sk-test-not-a-real-key";
const GIT_BASIC: &str = "fake-git-basic-not-real";
const API_TOKEN: &str = "fake-api-token-not-real";

/// The base path of the API routes.
const B: &str = "/repos/acme/allowed.repo";

/// One listed request per generated API route, in the order of the operations.
const LISTED: [(&str, &str); 4] = [
    ("POST", "/repos/acme/allowed.repo/pulls"),
    ("POST", "/repos/acme/allowed.repo/issues/1/comments"),
    ("GET", "/repos/acme/allowed.repo/commits/0123abc/check-runs"),
    ("PATCH", "/repos/acme/allowed.repo/labels/bug"),
];

/// A stub upstream: it records each request, then writes `reply` and closes the connection, so
/// the gateway never has an idle connection to reuse.
struct Stub {
    port: u16,
    seen: Arc<Mutex<Vec<Request>>>,
    reply: Arc<Mutex<String>>,
}

/// A whole answer with `status`, `extra` header lines and a small JSON body that the model
/// listener accepts too.
fn reply(status: u16, extra: &str) -> String {
    let body = r#"{"id":"stub","type":"message","role":"assistant","model":"stub","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;
    format!(
        "HTTP/1.1 {status} X\r\n{extra}content-type: application/json\r\nconnection: close\r\n\
         content-length: {}\r\n\r\n{body}",
        body.len()
    )
}

impl Stub {
    fn start() -> Self {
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
    fn take(&self) -> Vec<Request> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

/// The gateway on the rewritten config, with its stubs and listener ports. The fields drop in
/// this order, so the gateway is gone before its ports are released.
struct Bed {
    _gateway: Gateway,
    models: Stub,
    git: Stub,
    api: Stub,
    model_port: PortClaim,
    git_port: PortClaim,
    api_port: PortClaim,
    _management: [PortClaim; 2],
    _tmp: TempDir,
}

impl Bed {
    fn start() -> Self {
        let bin = agentgateway_bin();
        let tmp = TempDir::new("workcell-gwapi");
        let (models, git, api) = (Stub::start(), Stub::start(), Stub::start());
        let (model_port, git_port, api_port) = (claim_port(), claim_port(), claim_port());
        let (ready, stats) = (claim_port(), claim_port());

        let files = generate_for(&load(WORKCELL_YAML).unwrap(), HarnessKind::ClaudeCode).unwrap();
        let generated = files.iter().find(|f| f.path == AGENTGATEWAY_CONFIG_PATH);
        let mut text = generated.expect("no agentgateway config").contents.clone();
        let mut rewrite = |from: &str, to: &str| {
            assert!(text.contains(from), "no `{from}` in the config:\n{text}");
            text = text.replace(from, to);
        };
        for (name, value) in [
            ("model-key", MODEL_KEY),
            ("git-basic", GIT_BASIC),
            ("api-token", API_TOKEN),
        ] {
            let file = tmp.join(name);
            fs::write(&file, value).unwrap();
            let path = file.to_string_lossy().replace('\\', "/");
            rewrite(&format!("/run/secrets/{name}"), &path);
        }
        for (from, to) in [
            (4000, model_port.port()),
            (4101, git_port.port()),
            (4102, api_port.port()),
        ] {
            rewrite(&format!("port: {from}"), &format!("port: {to}"));
        }
        rewrite(FIXED_READY, &format!("127.0.0.1:{}", ready.port()));
        rewrite(FIXED_STATS, &format!("127.0.0.1:{}", stats.port()));
        for (host, stub) in [("git.example.com", &git), ("api.example.com", &api)] {
            let tls = format!("    backendTLS:\n      hostname: {host}\n");
            rewrite(&tls, "");
            // By name, not by address: the gateway then sends the upstream's name as `Host`, as
            // it does for a forge. With an address it passes the client's `Host` on.
            let to = format!("host: localhost:{}", stub.port);
            rewrite(&format!("host: {host}:443"), &to);
        }
        let to = format!("http://127.0.0.1:{}/v1", models.port);
        rewrite("https://models.example.com/v1", &to);
        for left in ["example.com", "/run/secrets", "backendTLS"] {
            assert!(!text.contains(left), "`{left}` is left in:\n{text}");
        }
        // A route that LISTED does not know would go unchecked.
        assert_eq!(text.matches("- name: api-").count(), LISTED.len(), "{text}");

        let config = tmp.join("config.yaml");
        fs::write(&config, text).unwrap();
        Self {
            _gateway: start_gateway(&bin, &config, &tmp.join("gateway.log"), ready.port()),
            models,
            git,
            api,
            model_port,
            git_port,
            api_port,
            _management: [ready, stats],
            _tmp: tmp,
        }
    }

    /// Sends one request to the API listener and returns the status and what the stub got.
    fn call(&self, method: &str, target: &str, headers: &[(&str, &str)]) -> (u16, Vec<Request>) {
        let body = if method == "GET" { "" } else { "{}" };
        let (status, _) = send(self.api_port.port(), method, target, headers, body);
        (status, self.api.take())
    }
}

/// The method and target of each request.
fn lines(requests: &[Request]) -> Vec<(&str, &str)> {
    let line = requests.iter();
    line.map(|r| (r.method.as_str(), r.target.as_str()))
        .collect()
}

#[test]
#[ignore = "needs a real agentgateway, named by AGENTGATEWAY_BIN; run with `just outside-tests`"]
fn only_listed_requests_reach_the_forge_each_in_its_clean_form() {
    let bed = Bed::start();

    let long_number = format!("{B}/issues/{}/comments", "9".repeat(20));
    let long_hex = format!("{B}/commits/{}/check-runs", "f".repeat(64));
    let name = format!("{B}/labels/a.b_c-D9");
    let extra = [
        ("POST", long_number.as_str()),
        ("GET", long_hex.as_str()),
        ("PATCH", name.as_str()),
    ];
    for (method, target) in LISTED.into_iter().chain(extra) {
        let (status, got) = bed.call(method, target, &[]);
        assert_eq!(status, 200, "{method} {target}");
        assert_eq!(lines(&got), [(method, target)]);
        let body: &[u8] = if method == "GET" { b"" } else { b"{}" };
        assert_eq!(got[0].body, body, "{method} {target}");
    }

    let refused = |method: &str, target: &str, expected: u16| {
        let (status, got) = bed.call(method, target, &[]);
        assert_eq!(status, expected, "{method} {target}");
        assert!(
            got.is_empty(),
            "{method} {target} reached the forge: {got:?}"
        );
    };
    for (method, path) in LISTED {
        for other in ["GET", "POST", "PATCH", "PUT", "DELETE"] {
            if other != method {
                refused(other, path, 404);
            }
        }
        let (parent, _) = path.rsplit_once('/').unwrap();
        // To a free name, text after it is just a longer name.
        if method != "PATCH" {
            refused(method, &format!("{path}after"), 404);
        }
        for target in [
            format!("{path}/extra"),
            parent.to_owned(),
            format!("{path}/"),
            format!("/before{path}"),
            path.replace("allowed.repo", "allowedXrepo"),
            format!("{path}%0A"),
            format!("{path};"),
        ] {
            refused(method, &target, 404);
        }
        for bad in ["/acme%2f", "/acme%5c", "/acme%00"] {
            refused(method, &path.replace("/acme/", bad), 400);
        }
    }
    let commits = |sha: &str| format!("{B}/commits/{sha}/check-runs");
    refused("GET", &commits("0123ABC"), 404);
    let digits = "1".repeat(21);
    refused("POST", &format!("{B}/issues/{digits}/comments"), 404);
    refused("PATCH", &format!("{B}/labels/."), 404);
    refused("PATCH", &format!("{B}/labels/.."), 404);
    refused("PATCH", &format!("{B}/labels/{}", "a".repeat(129)), 404);
    refused("POST", &format!("{B}/issues/abc/comments"), 404);
    refused("GET", &commits(&"f".repeat(6)), 404);
    refused("GET", &commits(&"f".repeat(65)), 404);
    // Traversal out of the listed paths.
    refused("POST", &format!("{B}/pulls/../secret"), 404);
    refused("POST", &format!("{B}/../other/pulls"), 404);
    refused("POST", &format!("{B}/%2e%2e/other/pulls"), 404);

    // The gateway cleans a path before it matches it, and forwards the clean one.
    let pulls = format!("{B}/pulls");
    for target in [
        format!("{B}/x/../pulls"),
        format!("{B}/x/%2e%2e/pulls"),
        format!("{B}//pulls"),
        format!("{B}/%70ulls"),
        format!("{B}\\pulls"),
    ] {
        let (status, got) = bed.call("POST", &target, &[]);
        assert_eq!(status, 200, "{target}");
        assert_eq!(lines(&got), [("POST", pulls.as_str())], "{target}");
    }

    // A route does not bound the query: an exact and a regex one pass an unlisted query on.
    let query = "per_page=100&unlisted=1&a=%2F&b=..%2f&x=//y&z=/../w&x&x=1";
    for (method, path) in [LISTED[0], LISTED[2]] {
        let target = format!("{path}?{query}");
        let (status, got) = bed.call(method, &target, &[]);
        assert_eq!(status, 200, "{target}");
        assert_eq!(lines(&got), [(method, target.as_str())]);
    }
}

/// This guards the CEL expression of the allow-list, which fails open: with an error in it every
/// client header goes upstream, and `--validate-only` does not see it.
#[test]
#[ignore = "needs a real agentgateway, named by AGENTGATEWAY_BIN; run with `just outside-tests`"]
fn every_api_route_passes_on_only_the_allowed_headers() {
    let bed = Bed::start();
    let allowed = [
        ("content-type", "application/vnd.test+json"),
        ("user-agent", "workcell-test/1.0"),
        ("accept", "application/vnd.test"),
        ("x-forge-api-version", "2022-11-28"),
    ];
    let dropped = [
        ("cookie", "session=dropped"),
        ("x-api-key", "client-supplied"),
        ("x-junk", "dropped"),
        ("forwarded", "for=192.0.2.7"),
        ("x-forwarded-for", "192.0.2.7"),
        ("proxy-authorization", "Basic ZmFrZQ=="),
    ];
    for (method, path) in LISTED {
        // With every optional header, and with none (so a GET has no content type).
        for optional in [&allowed[..], &[]] {
            let sent: Vec<_> = optional.iter().chain(&dropped).copied().collect();
            let (status, got) = bed.call(method, path, &sent);
            assert_eq!(status, 200, "{method} {path}");
            let [request] = &got[..] else {
                panic!("{method} {path}: {got:?}");
            };
            let mut want: Vec<(&str, &str)> = optional.to_vec();
            let bearer = format!("Bearer {API_TOKEN}");
            want.push(("authorization", &bearer));
            want.push(("host", "localhost"));
            if method != "GET" {
                want.push(("content-length", "2"));
            }
            let mut have: Vec<(&str, &str)> = request
                .headers
                .iter()
                .map(|(n, v)| (n.as_str(), v.as_str()))
                .collect();
            want.sort_unstable();
            have.sort_unstable();
            assert_eq!(have, want, "{method} {path}");
        }
    }
}

#[test]
#[ignore = "needs a real agentgateway, named by AGENTGATEWAY_BIN; run with `just outside-tests`"]
fn a_client_authorization_is_replaced_by_the_one_bearer_token() {
    let bed = Bed::start();
    let one = ("Authorization", "Bearer client-supplied");
    let two = ("authorization", "Basic client-supplied");
    for (method, path) in LISTED {
        for sent in [&[][..], &[one], &[one, two]] {
            let (status, got) = bed.call(method, path, sent);
            assert_eq!(status, 200, "{method} {path}");
            let bearer = format!("Bearer {API_TOKEN}");
            assert_eq!(got.len(), 1, "{method} {path}");
            assert_eq!(got[0].values("authorization"), [bearer], "{sent:?}");
        }
    }
}

#[test]
#[ignore = "needs a real agentgateway, named by AGENTGATEWAY_BIN; run with `just outside-tests`"]
fn a_redirect_comes_back_unchanged_and_is_not_followed() {
    let bed = Bed::start();
    // At the git stub, so a followed redirect would show there.
    let location = format!("http://127.0.0.1:{}/elsewhere?a=1", bed.git.port);
    for status in [301, 302, 307, 308] {
        *bed.api.reply.lock().unwrap() = reply(status, &format!("location: {location}\r\n"));
        for (method, path) in [LISTED[0], LISTED[2]] {
            let body = if method == "GET" { "" } else { "{}" };
            let (got, answer) = send(bed.api_port.port(), method, path, &[], body);
            assert_eq!(got, status, "{method} {path}");
            let line = format!("\r\nlocation: {location}\r\n");
            assert!(answer.contains(&line), "{answer}");
            assert_eq!(lines(&bed.api.take()), [(method, path)]);
            assert!(bed.git.take().is_empty(), "the redirect was followed");
        }
    }
}

#[test]
#[ignore = "needs a real agentgateway, named by AGENTGATEWAY_BIN; run with `just outside-tests`"]
fn a_failed_request_is_not_sent_again() {
    let bed = Bed::start();
    let cut = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 100\r\n\r\nabc";
    let retry = "retry-after: 0\r\n";
    for answer in [
        String::new(),
        cut.to_owned(),
        reply(500, ""),
        reply(502, ""),
        reply(503, retry),
        reply(429, retry),
    ] {
        bed.api.reply.lock().unwrap().clone_from(&answer);
        for (method, path) in [LISTED[0], LISTED[2]] {
            let (_, got) = bed.call(method, path, &[]);
            assert_eq!(lines(&got), [(method, path)], "stub answer: {answer:?}");
        }
    }
}

#[test]
#[ignore = "needs a real agentgateway, named by AGENTGATEWAY_BIN; run with `just outside-tests`"]
fn each_listener_serves_its_own_paths_with_its_own_credential() {
    let bed = Bed::start();
    let git_requests = [
        ("GET", "/acme/allowed.git/info/refs?service=git-upload-pack"),
        ("POST", "/acme/allowed.git/git-upload-pack"),
        ("POST", "/acme/allowed.git/git-receive-pack"),
    ];
    let basic = format!("Basic {GIT_BASIC}");
    let bearer = format!("Bearer {API_TOKEN}");
    let listeners = [
        (&bed.git_port, &bed.git, &git_requests[..], &basic),
        (&bed.api_port, &bed.api, &LISTED[..], &bearer),
    ];
    for (port, stub, own, credential) in listeners {
        for (method, path) in own {
            let (status, _) = send(port.port(), method, path, &[], "{}");
            assert_eq!(status, 200, "{method} {path}");
            let got = stub.take();
            assert_eq!(lines(&got), [(*method, *path)]);
            assert_eq!(got[0].values("authorization"), [credential.as_str()]);
            assert!(got[0].values("x-api-key").is_empty(), "{got:?}");
        }
        let others = git_requests.iter().chain(&LISTED);
        for (method, path) in others.filter(|r| !own.contains(r)) {
            let (status, _) = send(port.port(), method, path, &[], "{}");
            assert_eq!(status, 404, "{method} {path}");
        }
        for stub in [&bed.models, &bed.git, &bed.api] {
            assert!(stub.take().is_empty());
        }
    }

    let model_port = bed.model_port.port();
    let json = [("content-type", "application/json")];
    for (method, path) in git_requests.iter().chain(&LISTED) {
        send(model_port, method, path, &json, "{}");
        for stub in [&bed.git, &bed.api] {
            assert!(stub.take().is_empty(), "{method} {path} reached a forge");
        }
    }
    bed.models.take();
    // The model listener works, and injects only its own key.
    let body = r#"{"model":"m","max_tokens":1,"messages":[{"role":"user","content":"hi"}]}"#;
    let (status, answer) = send(model_port, "POST", "/v1/messages", &json, body);
    assert_eq!(status, 200, "{answer}");
    let got = bed.models.take();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].values("x-api-key"), [MODEL_KEY]);
    assert!(got[0].values("authorization").is_empty(), "{got:?}");
}
