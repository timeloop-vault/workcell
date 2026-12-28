use serde_json::{Value, json};
use workcell_engine::HarnessKind;

use super::*;
use crate::error::ConfigError;
use crate::generate::{AGENTGATEWAY_CONFIG_PATH, ENGINE_JSON_PATH, GeneratedFile, generate_for};
use crate::validate::{SAMPLE, load};

/// Appended to the sample, which ends inside its `secrets` map.
const BASE: &str = "  api-token:\n    file: /run/secrets/example-api-token\n  api-alias:\n    \
                    file: /run//secrets/./example-api-token\n  git-basic:\n    \
                    file: /run/secrets/example-git-basic\n  git-alias:\n    \
                    file: /run/x/../secrets/example-git-basic\n  model-alias:\n    \
                    file: /run/secrets/./example-model-key\n  build-token:\n    \
                    file: /run/secrets/example-build-token\n  other-token:\n    \
                    file: /run/secrets/example-other-token\n  other-alias:\n    \
                    file: /run/secrets//example-other-token\nmodel_proxy:\n  \
                    url: http://model-proxy.workcell.internal:4000\n  gateway:\n    \
                    provider: anthropic\n    secret: example-model-key\n";

const GATEWAY: &str = "  gateway:\n    provider: anthropic\n    secret: example-model-key\n";

const FORGE: &str = "forge:\n  git:\n    port: 4101\n    upstream: https://forge.example.com\n    \
                     repository: acme/allowed\n    secret: git-basic\n  api:\n    port: 4102\n    \
                     upstream: https://api.example.com\n    base_path: /repos/acme\n    \
                     secret: api-token\n    operations: [{method: get, path: \"/pulls\"}]\n";

const BUILD: &str = "  build:\n    port: 4110\n    upstream: https://ci.example.com\n    \
                     base_path: /repos/ci\n    secret: build-token\n    headers: [x-ci-version]\n    \
                     environment: {trust: disposable}\n    \
                     operations: [{method: get, path: \"/runs\"}]\n";

const OTHER: &str = "  assets:\n    port: 4111\n    upstream: https://ci.example.com\n    \
                     base_path: /assets\n    secret: other-token\n    environment: none\n    \
                     operations: [{method: get, path: \"/list\"}]\n";

const ENVIRONMENT: &str = "environment: {trust: disposable}";

/// `forge.git`, `forge.api` and two endpoints, `assets` planned before `build`.
fn full() -> String {
    format!("{SAMPLE}{BASE}{FORGE}endpoints:\n{OTHER}{BUILD}")
}

/// [`full`] with one piece of the `build` endpoint replaced.
fn with(from: &str, to: &str) -> String {
    assert!(BUILD.contains(from), "{from}");
    full().replace(BUILD, &BUILD.replacen(from, to, 1))
}

/// Why `yaml` is refused, after a check that the message names the endpoint and quotes no URL or
/// secret file.
fn refused(yaml: &str) -> EndpointError {
    let error = load(yaml).unwrap_err();
    let message = error.to_string();
    assert!(
        message.starts_with("endpoints.build is not valid: "),
        "{message}"
    );
    assert_quotes_nothing(&message);
    match error {
        ConfigError::Endpoints(EndpointsError::Endpoint { problem, .. }) => problem,
        other => panic!("expected an endpoint error, got {other:?}"),
    }
}

fn assert_quotes_nothing(message: &str) {
    for text in ["://", "example.com", "/run/"] {
        assert!(!message.contains(text), "{message}");
    }
}

fn route(rule: ForgeApiSectionError) -> EndpointError {
    EndpointError::Route(rule)
}

#[test]
fn names_are_short_lower_case_and_not_reserved() {
    let named = |name: &str| full().replace("  build:\n", &format!("  {name}:\n"));
    let longest = "a".repeat(32);
    for good in ["a", &longest, "git", "api", "models", "a-1-"] {
        let config = load(&named(good)).unwrap();
        assert!(config.endpoints.contains_key(good), "{good}");
    }
    let too_long = "a".repeat(33);
    for bad in [
        "forge", "http", "https", &too_long, "Build", "1build", "-build", "a_b", "",
    ] {
        let error = load(&named(&format!("\"{bad}\""))).unwrap_err();
        let want = EndpointsError::Name {
            name: Some(bad.to_string()),
        };
        assert!(
            matches!(&error, ConfigError::Endpoints(e) if *e == want),
            "{bad}: {error:?}"
        );
    }
    let error = load(&named("\"https://ci.example.com\"")).unwrap_err();
    assert!(
        matches!(
            error,
            ConfigError::Endpoints(EndpointsError::Name { name: None })
        ),
        "{error:?}"
    );
    assert_quotes_nothing(&error.to_string());
    let twice = format!("{}{BUILD}", full());
    let error = load(&twice).unwrap_err();
    assert!(
        matches!(&error, ConfigError::DuplicateKey { key: Some(key) } if key == "build"),
        "{error:?}"
    );
}

#[test]
fn environment_is_none_or_a_trust_class() {
    for (text, want) in [
        ("environment: none", EndpointEnvironment::None),
        (ENVIRONMENT, EndpointEnvironment::Disposable),
        (
            "environment: {trust: dedicated}",
            EndpointEnvironment::Dedicated,
        ),
    ] {
        let config = load(&with(ENVIRONMENT, text)).unwrap();
        assert_eq!(config.endpoints["build"].environment, want, "{text}");
    }
    // These are refused while the YAML is read, so the error has a line, not the endpoint name.
    for (text, reason) in [
        ("labels: []", "unknown field"),
        ("", "missing field `environment`"),
        ("environment:", "disposable | dedicated"),
        ("environment: null", "disposable | dedicated"),
        ("environment: {}", ENVIRONMENT_SHAPE),
        (
            "environment: {trust: disposable, os: linux}",
            ENVIRONMENT_SHAPE,
        ),
        ("environment: personal", PERSONAL),
        ("environment: {trust: personal}", PERSONAL),
        ("environment: {trust: none}", ENVIRONMENT_SHAPE),
        ("environment: shared", ENVIRONMENT_SHAPE),
        ("environment: {trust: shared}", ENVIRONMENT_SHAPE),
        ("environment: disposable", ENVIRONMENT_SHAPE),
        // The refused value is never quoted: it could be a URL or a path.
        ("environment: https://ci.example.com", ENVIRONMENT_SHAPE),
        ("environment: {trust: /run/secrets/x}", ENVIRONMENT_SHAPE),
    ] {
        match load(&with(ENVIRONMENT, text)).unwrap_err() {
            ConfigError::Yaml { message, .. } => {
                assert!(message.contains(reason), "{text}: {message}");
                assert_quotes_nothing(&message);
            }
            other => panic!("{text}: {other:?}"),
        }
    }
}

#[test]
fn the_port_is_that_of_no_other_listener() {
    let port = |port: &str| with("port: 4110", &format!("port: {port}"));
    for taken in ["4000", "4101", "4102", "4111", "15020", "15021"] {
        assert_eq!(refused(&port(taken)), EndpointError::PortClash, "{taken}");
    }
    let egress = "    egress:\n      port: 4110\n      hosts: [example.com]\nforge:\n";
    let clash = refused(&full().replacen("forge:\n", egress, 1));
    assert_eq!(clash, EndpointError::PortClash);
    assert_eq!(refused(&port("0")), route(ForgeApiSectionError::PortRange));
}

#[test]
fn the_secret_is_a_file_that_no_other_section_uses() {
    let secret = |name: &str| refused(&with("secret: build-token", &format!("secret: {name}")));
    for (name, section) in [
        ("git-basic", "forge.git"),
        ("git-alias", "forge.git"),
        ("api-token", "forge.api"),
        ("api-alias", "forge.api"),
        ("example-model-key", "model_proxy.gateway"),
        ("model-alias", "model_proxy.gateway"),
        ("other-token", "endpoints.assets"),
        ("other-alias", "endpoints.assets"),
    ] {
        let want = EndpointError::TakenSecret {
            secret: name.to_string(),
            section: section.to_string(),
        };
        assert_eq!(secret(name), want);
    }
    let gone = ForgeApiSectionError::UnknownSecret {
        secret: "gone".into(),
    };
    assert_eq!(secret("gone"), route(gone));
    let env = ForgeApiSectionError::SecretNotFile {
        secret: "example-git-token".into(),
    };
    assert_eq!(secret("example-git-token"), route(env));
}

#[test]
fn an_endpoint_needs_a_gateway_and_a_sandbox() {
    let alone = format!("{SAMPLE}{BASE}endpoints:\n{BUILD}");
    assert!(load(&alone).is_ok());
    assert_eq!(
        refused(&alone.replace(GATEWAY, "")),
        route(ForgeApiSectionError::NeedsGateway)
    );
    assert_eq!(
        refused(&format!("{alone}sandbox:\n  kind: none\n")),
        route(ForgeApiSectionError::NoSandbox)
    );
}

#[test]
fn the_rules_of_forge_api_apply_to_an_endpoint() {
    for (from, to, rule) in [
        (
            "base_path: /repos/ci",
            "base_path: \"https://ci.example.com/x\"",
            ForgeApiSectionError::BasePath,
        ),
        (
            "\"/runs\"",
            "\"https://ci.example.com/x\"",
            ForgeApiSectionError::OperationUrl,
        ),
        (
            "[{method: get, path: \"/runs\"}]",
            "[]",
            ForgeApiSectionError::Operations("operations must not be empty".into()),
        ),
        (
            "[x-ci-version]",
            "[authorization]",
            ForgeApiSectionError::ReservedHeader {
                name: "authorization".into(),
            },
        ),
        (
            "https://ci.example.com",
            "http://ci.example.com",
            ForgeApiSectionError::Upstream(crate::error::ForgeError::UpstreamNotHttps),
        ),
    ] {
        assert_eq!(refused(&with(from, to)), route(rule), "{to}");
    }
}

fn generated(yaml: &str, harness: HarnessKind) -> Vec<GeneratedFile> {
    generate_for(&load(yaml).unwrap(), harness).unwrap()
}

fn text<'a>(files: &'a [GeneratedFile], path: &str) -> &'a str {
    &files.iter().find(|f| f.path == path).unwrap().contents
}

#[test]
fn engine_json_has_no_upstream_or_secret_and_the_endpoint_stays_out_of_reach() {
    for harness in [HarnessKind::ClaudeCode, HarnessKind::Opencode] {
        let files = generated(&full(), harness);
        let mut engine: Value = serde_json::from_str(text(&files, ENGINE_JSON_PATH)).unwrap();
        let endpoints = engine.as_object_mut().unwrap().remove("endpoints");
        assert_eq!(
            endpoints.unwrap(),
            json!({
                "assets": {"port": 4111, "base_path": "/assets",
                           "operations": [{"method": "get", "path": "/list"}],
                           "trust": "none"},
                "build": {"port": 4110, "base_path": "/repos/ci",
                          "operations": [{"method": "get", "path": "/runs"}],
                          "headers": ["x-ci-version"], "trust": "disposable"},
            })
        );
        let deny_read = engine["sandbox"]["deny_read"].as_array().unwrap();
        for file in ["example-build-token", "example-other-token"] {
            assert!(deny_read.contains(&json!(format!("/run/secrets/{file}"))));
        }
        // Nothing else, so no srt allow-list, names an endpoint's port or host.
        let rest = engine.to_string();
        for unwanted in ["4110", "4111", "ci.example.com"] {
            assert!(!rest.contains(unwanted), "{unwanted}: {rest}");
        }
        for file in files.iter().filter(|f| f.path != AGENTGATEWAY_CONFIG_PATH) {
            assert!(!file.contents.contains("ci.example.com"), "{}", file.path);
        }
    }
}

#[test]
fn endpoints_named_git_and_api_get_listeners_of_their_own() {
    let yaml = full()
        .replace("  assets:\n", "  git:\n")
        .replace("  build:\n", "  api:\n");
    let files = generated(&yaml, HarnessKind::ClaudeCode);
    let gateway: Value = serde_saphyr::from_str(text(&files, AGENTGATEWAY_CONFIG_PATH)).unwrap();
    for (listener, port) in [
        ("git", 4101),
        ("api", 4102),
        ("endpoint-git", 4111),
        ("endpoint-api", 4110),
    ] {
        assert_eq!(gateway["gateways"][listener]["port"], json!(port));
    }
    let routes: Vec<(&str, &str)> = gateway["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|route| {
            (
                route["name"].as_str().unwrap(),
                route["gateways"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        routes,
        [
            ("git-info-refs", "git"),
            ("git-upload-pack", "git"),
            ("git-receive-pack", "git"),
            ("api-0-get", "api"),
            ("endpoint-api-0-get", "endpoint-api"),
            ("endpoint-git-0-get", "endpoint-git"),
        ]
    );
}

#[test]
fn an_empty_map_changes_nothing() {
    let without = format!("{SAMPLE}{BASE}{FORGE}");
    let empty = format!("{without}endpoints: {{}}\n");
    for harness in [HarnessKind::ClaudeCode, HarnessKind::Opencode] {
        assert_eq!(generated(&without, harness), generated(&empty, harness));
    }
}

/// Slice 2 of ADR-0041 teaches the engine to load `endpoints` and changes this test.
#[test]
fn todays_engine_refuses_an_engine_json_with_endpoints() {
    let files = generated(&full(), HarnessKind::ClaudeCode);
    let error = EngineConfig::from_json(text(&files, ENGINE_JSON_PATH)).unwrap_err();
    assert!(
        error.to_string().contains("unknown field `endpoints`"),
        "{error}"
    );
}
