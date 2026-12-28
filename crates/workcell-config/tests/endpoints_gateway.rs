//! The API listeners of `forge.api` and two named endpoints, measured in a real agentgateway
//! (ADR-0041 section 3): none serves the paths or carries the credential of another.
//!
//! The endpoints `build` and `deploy` have the same base path and one identical operation, so the
//! paths alone cannot keep them apart. The config generated from [`WORKCELL_YAML`] is rewritten
//! as in `forge_api_gateway`: the stubs speak plain HTTP, so the TLS hop is NOT covered here.
//!
//! The tests need an agentgateway executable named by `AGENTGATEWAY_BIN`, so they are ignored by
//! default and, when asked for, fail without the variable. `just outside-tests` runs them, and so
//! does CI. They have no time limits of their own.

#[path = "support/stub.rs"]
mod stub;
mod support;

use std::fs;

use workcell_config::{AGENTGATEWAY_CONFIG_PATH, generate_for, load};
use workcell_engine::HarnessKind;
use workcell_testkit::{PortClaim, TempDir, claim_port};

use stub::{Stub, lines};
use support::{FIXED_READY, FIXED_STATS, Gateway, agentgateway_bin, send, start_gateway};

const WORKCELL_YAML: &str = r#"
version: 1
harness: claude-code
agents:
  coder:
    permissions:
      read: allow
secrets:
  model-key: { file: /run/secrets/model-key }
  forge-token: { file: /run/secrets/forge-token }
  build-token: { file: /run/secrets/build-token }
  deploy-token: { file: /run/secrets/deploy-token }
model_proxy:
  url: http://model-proxy.workcell.internal:4000
  gateway:
    provider: anthropic
    secret: model-key
    upstream: https://models.example.com/v1
forge:
  api:
    port: 4102
    upstream: https://forge.example.com
    base_path: /repos/acme/product
    secret: forge-token
    headers: [x-forge-api-version]
    operations:
      - { method: post, path: "/pulls" }
endpoints:
  build:
    port: 4110
    upstream: https://build.example.com
    base_path: /repos/acme/ci
    secret: build-token
    headers: [x-build-api-version]
    environment: { trust: disposable }
    operations:
      - { method: get, path: "/runs/{run}" }
      - { method: post, path: "/runs/{run}/cancel" }
  deploy:
    port: 4111
    upstream: https://deploy.example.com
    base_path: /repos/acme/ci
    secret: deploy-token
    headers: [x-deploy-api-version]
    environment: none
    operations:
      - { method: get, path: "/runs/{run}" }
      - { method: get, path: "/runs/{run}/jobs" }
"#;

const MODEL_KEY: &str = "sk-test-not-a-real-key";

/// What one API section of [`WORKCELL_YAML`] says, with one request per operation.
struct Section {
    route: &'static str,
    port: u16,
    host: &'static str,
    secret: &'static str,
    token: &'static str,
    header: &'static str,
    listed: &'static [(&'static str, &'static str)],
}

const SECTIONS: [Section; 3] = [
    Section {
        route: "api",
        port: 4102,
        host: "forge.example.com",
        secret: "forge-token",
        token: "fake-forge-token-not-real",
        header: "x-forge-api-version",
        listed: &[("POST", "/repos/acme/product/pulls")],
    },
    Section {
        route: "endpoint-build",
        port: 4110,
        host: "build.example.com",
        secret: "build-token",
        token: "fake-build-token-not-real",
        header: "x-build-api-version",
        listed: &[
            ("GET", "/repos/acme/ci/runs/7"),
            ("POST", "/repos/acme/ci/runs/7/cancel"),
        ],
    },
    Section {
        route: "endpoint-deploy",
        port: 4111,
        host: "deploy.example.com",
        secret: "deploy-token",
        token: "fake-deploy-token-not-real",
        header: "x-deploy-api-version",
        listed: &[
            ("GET", "/repos/acme/ci/runs/7"),
            ("GET", "/repos/acme/ci/runs/7/jobs"),
        ],
    },
];

/// The gateway on the rewritten config, with one stub and listener port per section of
/// [`SECTIONS`]. The fields drop in this order, so the gateway is gone before its ports are
/// released.
struct Bed {
    _gateway: Gateway,
    models: Stub,
    apis: [(Stub, PortClaim); 3],
    _claims: [PortClaim; 3],
    _tmp: TempDir,
}

impl Bed {
    fn start() -> Self {
        let bin = agentgateway_bin();
        let tmp = TempDir::new("workcell-gwendpoints");
        let models = Stub::start();
        let apis = SECTIONS.map(|_| (Stub::start(), claim_port()));
        let [model_port, ready, stats] = [claim_port(), claim_port(), claim_port()];

        let files = generate_for(&load(WORKCELL_YAML).unwrap(), HarnessKind::ClaudeCode).unwrap();
        let generated = files.iter().find(|f| f.path == AGENTGATEWAY_CONFIG_PATH);
        let mut text = generated.expect("no agentgateway config").contents.clone();
        let mut rewrite = |from: &str, to: &str| {
            assert!(text.contains(from), "no `{from}` in the config:\n{text}");
            text = text.replace(from, to);
        };
        let secrets = SECTIONS.iter().map(|s| (s.secret, s.token));
        for (name, value) in secrets.chain([("model-key", MODEL_KEY)]) {
            let file = tmp.join(name);
            fs::write(&file, value).unwrap();
            let path = file.to_string_lossy().replace('\\', "/");
            rewrite(&format!("/run/secrets/{name}"), &path);
        }
        rewrite("port: 4000", &format!("port: {}", model_port.port()));
        for (section, (stub, port)) in SECTIONS.iter().zip(&apis) {
            let from = format!("port: {}", section.port);
            rewrite(&from, &format!("port: {}", port.port()));
            let tls = format!("    backendTLS:\n      hostname: {}\n", section.host);
            rewrite(&tls, "");
            let from = format!("host: {}:443", section.host);
            rewrite(&from, &format!("host: localhost:{}", stub.port));
        }
        rewrite(FIXED_READY, &format!("127.0.0.1:{}", ready.port()));
        rewrite(FIXED_STATS, &format!("127.0.0.1:{}", stats.port()));
        let to = format!("http://127.0.0.1:{}/v1", models.port);
        rewrite("https://models.example.com/v1", &to);
        for left in ["example.com", "/run/secrets", "backendTLS"] {
            assert!(!text.contains(left), "`{left}` is left in:\n{text}");
        }
        // A route that SECTIONS does not know would go unchecked.
        for section in &SECTIONS {
            let name = format!("- name: {}-", section.route);
            let routes = text.matches(&name).count();
            assert_eq!(routes, section.listed.len(), "{name}\n{text}");
        }

        let config = tmp.join("config.yaml");
        fs::write(&config, text).unwrap();
        Self {
            _gateway: start_gateway(&bin, &config, &tmp.join("gateway.log"), ready.port()),
            models,
            apis,
            _claims: [model_port, ready, stats],
            _tmp: tmp,
        }
    }

    /// Each section with its stub and its listener port.
    fn listeners(&self) -> impl Iterator<Item = (&Section, &Stub, u16)> {
        let apis = SECTIONS.iter().zip(&self.apis);
        apis.map(|(section, (stub, port))| (section, stub, port.port()))
    }

    fn assert_no_stub_saw_anything(&self, sent: &str) {
        for stub in self.listeners().map(|l| l.1).chain([&self.models]) {
            let got = stub.take();
            assert!(got.is_empty(), "{sent} reached an upstream: {got:?}");
        }
    }

    /// Sends a listed request to the listener `port` and checks that `stub` alone got it, with
    /// the token of `section` as its only credential.
    fn assert_served(
        &self,
        (section, stub, port): (&Section, &Stub, u16),
        (method, path): (&str, &str),
        headers: &[(&str, &str)],
    ) {
        let sent = format!("{} {method} {path} {headers:?}", section.route);
        let body = if method == "GET" { "" } else { "{}" };
        let (status, _) = send(port, method, path, headers, body);
        assert_eq!(status, 200, "{sent}");
        let got = stub.take();
        assert_eq!(lines(&got), [(method, path)], "{sent}");
        let bearer = format!("Bearer {}", section.token);
        assert_eq!(got[0].values("authorization"), [bearer], "{sent}");
        let text = format!("{got:?}");
        for other in SECTIONS.iter().filter(|s| s.route != section.route) {
            assert!(!text.contains(other.token), "{sent}: {text}");
        }
        assert!(!text.contains(MODEL_KEY), "{sent}: {text}");
        self.assert_no_stub_saw_anything(&sent);
    }
}

#[test]
#[ignore = "needs a real agentgateway, named by AGENTGATEWAY_BIN; run with `just outside-tests`"]
fn an_api_listener_sends_only_its_own_token_to_only_its_own_upstream() {
    let bed = Bed::start();
    for listener in bed.listeners() {
        let section = listener.0;
        for &request in section.listed {
            bed.assert_served(listener, request, &[]);
            // Another listener's token, and two headers at once.
            for other in SECTIONS.iter().filter(|s| s.route != section.route) {
                let bearer = format!("Bearer {}", other.token);
                let one = [("authorization", bearer.as_str())];
                bed.assert_served(listener, request, &one);
                let two = [one[0], ("Authorization", "Basic client-supplied")];
                bed.assert_served(listener, request, &two);
            }
        }
    }
}

#[test]
#[ignore = "needs a real agentgateway, named by AGENTGATEWAY_BIN; run with `just outside-tests`"]
fn an_api_listener_refuses_what_only_the_other_listeners_list() {
    let bed = Bed::start();
    let mut refused = 0;
    for (section, _, port) in bed.listeners() {
        for other in &SECTIONS {
            let unlisted = other.listed.iter().filter(|r| !section.listed.contains(r));
            for (method, path) in unlisted {
                let sent = format!("{} {method} {path}", section.route);
                let (status, _) = send(port, method, path, &[], "{}");
                assert_eq!(status, 404, "{sent}");
                bed.assert_no_stub_saw_anything(&sent);
                refused += 1;
            }
        }
    }
    // `api` refuses 4; `build` and `deploy` each the pulls and the other's own operation.
    assert_eq!(refused, 8);
}

#[test]
#[ignore = "needs a real agentgateway, named by AGENTGATEWAY_BIN; run with `just outside-tests`"]
fn endpoints_with_one_base_path_keep_their_own_upstream_and_token() {
    let bed = Bed::start();
    let [_, build, deploy] = bed.listeners().collect::<Vec<_>>()[..] else {
        panic!("three sections");
    };
    let shared = build.0.listed[0];
    assert_eq!(shared, deploy.0.listed[0]);
    // In turn and back again, so an answer cannot come from the order.
    for listener in [build, deploy, build] {
        bed.assert_served(listener, shared, &[]);
    }
    for (own, other) in [(build, deploy), (deploy, build)] {
        let (method, path) = own.0.listed[1];
        bed.assert_served(own, (method, path), &[]);
        let (status, _) = send(other.2, method, path, &[], "{}");
        assert_eq!(status, 404, "{} {method} {path}", other.0.route);
        bed.assert_no_stub_saw_anything(path);
    }
}

#[test]
#[ignore = "needs a real agentgateway, named by AGENTGATEWAY_BIN; run with `just outside-tests`"]
fn an_api_listener_passes_on_its_own_custom_header_and_no_other() {
    let bed = Bed::start();
    let headers = SECTIONS.each_ref().map(|s| (s.header, s.route));
    for (section, stub, port) in bed.listeners() {
        for &(method, path) in section.listed {
            let body = if method == "GET" { "" } else { "{}" };
            let (status, _) = send(port, method, path, &headers, body);
            assert_eq!(status, 200, "{} {method} {path}", section.route);
            let got = stub.take();
            assert_eq!(got.len(), 1, "{got:?}");
            for (name, value) in headers {
                let want: &[&str] = if name == section.header {
                    &[value]
                } else {
                    &[]
                };
                assert_eq!(got[0].values(name), want, "{} {name}", section.route);
            }
        }
    }
}
