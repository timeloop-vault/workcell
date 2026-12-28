use serde_json::{Value, json};
use workcell_engine::{ForgeMethod, HarnessKind, ParamKind};

use super::*;
use crate::error::ConfigError;
use crate::generate::{AGENTGATEWAY_CONFIG_PATH, ENGINE_JSON_PATH, generate_for};
use crate::validate::{SAMPLE, load};

/// Appended to the sample, which ends inside its `secrets` map.
const BASE: &str = "  api-token:\n    file: /run/secrets/example-api-token\n  git-basic:\n    \
                    file: /run/secrets/example-git-basic\n  git-alias:\n    \
                    file: /run//secrets/./example-git-basic\nmodel_proxy:\n  \
                    url: http://model-proxy.workcell.internal:4000\n  gateway:\n    \
                    provider: anthropic\n    secret: example-model-key\n";

const GIT: &str = "  git:\n    port: 4101\n    upstream: https://forge.example.com\n    \
                   repository: acme/allowed\n    secret: git-basic\n";

const API: &str = "  api:\n    port: 4102\n    upstream: https://api.example.com\n    \
                   base_path: /repos/acme\n    secret: api-token\n    headers: []\n    \
                   operations: [{method: get, path: \"/pulls\"}]\n";

/// The config with one piece of text replaced.
fn with(from: &str, to: &str) -> String {
    let yaml = format!("{SAMPLE}{BASE}forge:\n{GIT}{API}");
    assert!(yaml.contains(from), "{from}");
    yaml.replacen(from, to, 1)
}

fn refused(yaml: &str) -> ForgeApiSectionError {
    match load(yaml).unwrap_err() {
        ConfigError::ForgeApi(e) => e,
        other => panic!("expected a forge.api error, got {other:?}"),
    }
}

#[test]
fn forge_api_alone_is_valid_and_its_secret_and_port_stay_out_of_reach() {
    let config = load(&format!("{SAMPLE}{BASE}forge:\n{API}")).unwrap();
    let explicit = load(&format!(
        "{SAMPLE}{BASE}sandbox: {{kind: srt}}\nforge:\n{API}"
    ))
    .unwrap();
    let harnesses = [HarnessKind::ClaudeCode, HarnessKind::Opencode];
    for (config, harness) in [
        (&config, harnesses[0]),
        (&config, harnesses[1]),
        (&explicit, harnesses[0]),
    ] {
        let files = generate_for(config, harness).unwrap();
        let text = |path: &str| &files.iter().find(|f| f.path == path).unwrap().contents;
        let gateway: Value = serde_saphyr::from_str(text(AGENTGATEWAY_CONFIG_PATH)).unwrap();
        assert!(gateway["gateways"].get("git").is_none());
        assert_eq!(gateway["gateways"]["api"]["port"], json!(4102));
        assert_eq!(gateway["routes"].as_array().unwrap().len(), 1);
        let engine: Value = serde_json::from_str(text(ENGINE_JSON_PATH)).unwrap();
        // The whole section: no upstream and no secret.
        assert_eq!(
            engine["forge_api"],
            json!({"port": 4102, "base_path": "/repos/acme",
                   "operations": [{"method": "get", "path": "/pulls"}]})
        );
        let sandbox = &engine["sandbox"];
        assert_eq!(
            sandbox["deny_read"],
            json!([
                "/run/secrets/example-model-key",
                "/run/secrets/example-api-token"
            ])
        );
        assert_ne!(sandbox["model_loopback_port"], json!(4102));
        let domains = sandbox["allowed_domains"].to_string();
        assert!(!domains.contains("api.example.com"), "{domains}");
    }
}

#[test]
fn it_needs_a_gateway_a_sandbox_and_a_port_of_its_own() {
    let gateway = "  gateway:\n    provider: anthropic\n    secret: example-model-key\n";
    let no_gateway = with(gateway, "").replacen(GIT, "", 1);
    assert_eq!(refused(&no_gateway), ForgeApiSectionError::NeedsGateway);
    let none = with("forge:\n", "sandbox:\n  kind: none\nforge:\n");
    assert_eq!(refused(&none), ForgeApiSectionError::NoSandbox);
    let port = |port: &str| with("port: 4102", &format!("port: {port}"));
    assert_eq!(refused(&port("0")), ForgeApiSectionError::PortRange);
    for taken in ["4000", "4101", "15020", "15021"] {
        assert_eq!(refused(&port(taken)), ForgeApiSectionError::PortClash);
    }
    let egress = "    egress:\n      port: 4102\n      hosts: [example.com]\nforge:\n";
    let clash = refused(&with("forge:\n", egress));
    assert_eq!(clash, ForgeApiSectionError::PortClash);
    assert!(matches!(
        load(&with("forge:\n", "http_timeout_seconds: 0\nforge:\n")),
        Err(ConfigError::ZeroHttpTimeout)
    ));
}

#[test]
fn the_upstream_paths_and_operations_are_checked_without_echoing_a_url() {
    let upstream = refused(&with("https://api.example.com", "http://api.example.com"));
    assert_eq!(
        upstream,
        ForgeApiSectionError::Upstream(ForgeError::UpstreamNotHttps)
    );
    let url = "\"https://api.example.com/x\"";
    let base = with("base_path: /repos/acme", &format!("base_path: {url}"));
    assert_eq!(refused(&base), ForgeApiSectionError::BasePath);
    let path = with("\"/pulls\"", url);
    assert_eq!(refused(&path), ForgeApiSectionError::OperationUrl);
    for (from, to, message) in [
        (
            "[{method: get, path: \"/pulls\"}]",
            "[]",
            "forge.api is not valid: operations must not be empty",
        ),
        (
            "\"/pulls\"",
            "\"/{a}/{a}\"",
            "forge.api is not valid: operation `GET /{a}/{a}`: the placeholder `a` appears twice",
        ),
    ] {
        assert_eq!(load(&with(from, to)).unwrap_err().to_string(), message);
    }
}

#[test]
fn the_secret_is_a_file_of_its_own() {
    let use_secret = |name: &str| refused(&with("secret: api-token", &format!("secret: {name}")));
    let secret = |name: &str| name.to_string();
    assert_eq!(
        use_secret("gone"),
        ForgeApiSectionError::UnknownSecret {
            secret: secret("gone")
        }
    );
    assert_eq!(
        use_secret("example-git-token"),
        ForgeApiSectionError::SecretNotFile {
            secret: secret("example-git-token")
        }
    );
    let file = |path: &str| refused(&with("file: /run/secrets/example-api-token", path));
    let taken = |name: &str, section| ForgeApiSectionError::TakenSecret {
        secret: secret(name),
        section,
    };
    for name in ["git-basic", "git-alias"] {
        assert_eq!(use_secret(name), taken(name, "forge.git"));
    }
    let model = "model_proxy.gateway";
    assert_eq!(
        use_secret("example-model-key"),
        taken("example-model-key", model)
    );
    for (to, section) in [("git-basic", "forge.git"), ("model-key", model)] {
        let path = format!("file: /run/x/../secrets/./example-{to}");
        assert_eq!(file(&path), taken("api-token", section));
    }
    // The `..` on forge.git's side.
    let dotted = "file: /run/x/../secrets/example-api-token";
    assert_eq!(
        refused(&with("file: /run/secrets/example-git-basic", dotted)),
        taken("api-token", "forge.git")
    );
    assert_eq!(
        file("file: run/example-api-token"),
        ForgeApiSectionError::RelativeSecretFile {
            secret: secret("api-token")
        }
    );
    assert_eq!(
        file("file: \"/run/a\\nb\""),
        ForgeApiSectionError::SecretFileControlChar {
            secret: secret("api-token")
        }
    );
}

#[test]
fn headers_are_few_plain_unrepeated_and_not_reserved() {
    let headers = |list: &str| with("headers: []", &format!("headers: [{list}]"));
    assert!(load(&headers("x-a, x-b, x-c, x-d")).is_ok());
    let many = refused(&headers("a, b, c, d, e"));
    assert_eq!(many, ForgeApiSectionError::TooManyHeaders);
    for bad in ["X-A", "\"x a\"", "\"x:a\"", "\"\""] {
        let want = ForgeApiSectionError::HeaderName { index: 0 };
        assert_eq!(refused(&headers(bad)), want);
    }
    for name in [
        "authorization",
        "content-type",
        "content-length",
        "host",
        "user-agent",
        "cookie",
        "connection",
        "transfer-encoding",
        "forwarded",
        "proxy-authorization",
        "x-forwarded-for",
    ] {
        let want = ForgeApiSectionError::ReservedHeader { name: name.into() };
        assert_eq!(refused(&headers(name)), want);
    }
    for (list, name) in [("accept", "accept"), ("x-a, x-a", "x-a")] {
        let want = ForgeApiSectionError::RepeatedHeader { name: name.into() };
        assert_eq!(refused(&headers(list)), want);
    }
}

#[test]
fn a_regex_path_escapes_its_literals_and_an_exact_one_does_not() {
    let operation = |path: &str, params: &[(&str, ParamKind)]| ForgeOperation {
        method: ForgeMethod::Get,
        path: path.into(),
        params: params.iter().map(|(n, k)| ((*n).into(), *k)).collect(),
    };
    let named = operation("/a.b/{n}", &[("n", ParamKind::Name)]);
    assert_eq!(
        path_match("/v1.0", &named).unwrap(),
        PathMatch::regex(r"/v1\.0/a\.b/[A-Za-z0-9._-]{1,128}".into())
    );
    assert_eq!(
        path_match("/v1.0", &operation("/a.b", &[])).unwrap(),
        PathMatch::exact("/v1.0/a.b".into())
    );
    assert_eq!(escape_regex(r"a+(b)$"), r"a\+\(b\)\$");
}
