use serde_json::{Value, json};

use super::*;
use crate::config::{EngineConfig, EngineConfigError};

/// A config with every other loopback listener, and one named endpoint, `build`.
fn base() -> Value {
    json!({
        "version": 1,
        "sessions_root": "/var/lib/workcell/sessions",
        "sandbox": {"kind": "srt", "command": "srt", "weaker_nested": false,
            "allowed_domains": [], "deny_read": [], "model_loopback_port": 4000},
        "gateway": {"command": "/usr/bin/agentgateway", "config": "/etc/gateway.yaml",
            "proxy_host": "proxy.workcell.internal", "proxy_port": 8080,
            "readiness": "127.0.0.1:15021"},
        "git_route": {"host": "git-route.workcell.internal", "port": 4101},
        "forge_api": {"port": 4100, "base_path": "/repos/acme/allowed",
            "operations": [{"method": "get", "path": "/pulls"}]},
        "agents": {},
        "endpoints": {"build": endpoint(4102)}
    })
}

fn endpoint(port: u16) -> Value {
    json!({
        "port": port,
        "base_path": "/acme/build",
        "operations": [{"method": "post", "path": "/jobs"}],
        "trust": "disposable"
    })
}

fn load(value: &Value) -> Result<EngineConfig, EngineConfigError> {
    EngineConfig::from_json(&value.to_string())
}

fn refusal(value: &Value) -> EndpointConfigError {
    match load(value) {
        Err(EngineConfigError::Endpoint(err)) => err,
        other => panic!("{value}: {other:?}"),
    }
}

fn route_error(error: ForgeApiError) -> EndpointConfigError {
    EndpointConfigError::Route {
        name: "build".to_owned(),
        error,
    }
}

#[test]
fn endpoints_round_trip_with_and_without_headers() {
    for (headers, trust) in [
        (vec![], "disposable"),
        (vec!["x-build-version"], "dedicated"),
        (vec![], "none"),
    ] {
        let mut v = base();
        v["endpoints"]["build"]["trust"] = trust.into();
        if !headers.is_empty() {
            v["endpoints"]["build"]["headers"] = json!(headers);
        }
        let config = load(&v).unwrap();
        assert_eq!(config.endpoints["build"].route.headers, headers);
        let written: Value = serde_json::from_str(&config.to_json().unwrap()).unwrap();
        // Equal to the input: one flat object, and no empty `headers`.
        assert_eq!(written["endpoints"], v["endpoints"]);
        assert_eq!(load(&written).unwrap(), config);
    }
}

#[test]
fn an_empty_map_is_not_written() {
    let mut absent = base();
    absent.as_object_mut().unwrap().remove("endpoints");
    let mut empty = base();
    empty["endpoints"] = json!({});
    for v in [absent, empty] {
        let config = load(&v).unwrap();
        assert!(config.endpoints.is_empty());
        assert!(!config.to_json().unwrap().contains("endpoints"));
    }
}

#[test]
fn names_are_checked() {
    let longest = format!("a{}", "b".repeat(31));
    for name in ["a", "build", "ci-2", "a-", "forge2", "httpd", &longest] {
        let mut v = base();
        v["endpoints"] = json!({ name: endpoint(4102) });
        assert!(load(&v).is_ok(), "{name}");
    }
    let too_long = format!("{longest}c");
    let refused = [
        "", "1a", "-a", "Build", "builD", "a_b", "a.b", "a:b", "é", "forge", "http", "https",
        &too_long,
    ];
    for name in refused {
        let mut v = base();
        v["endpoints"] = json!({ name: endpoint(4102) });
        let err = refusal(&v);
        let text = err.to_string();
        assert!(
            text.starts_with(&format!("endpoints name `{name}` is not valid")),
            "{text}"
        );
        assert!(!text.contains("forge_api"), "{text}");
        let name = name.to_owned();
        assert_eq!(err, EndpointConfigError::Name { name });
    }
}

#[test]
fn a_port_of_zero_or_of_another_listener_is_refused() {
    let mut v = base();
    v["endpoints"]["build"]["port"] = 0.into();
    let err = refusal(&v);
    assert_eq!(err.to_string(), "endpoints.build.port must not be 0");
    assert_eq!(err, route_error(ForgeApiError::PortZero));
    for (port, field) in [
        (4000, "sandbox.model_loopback_port"),
        (8080, "gateway.proxy_port"),
        (15021, "gateway.readiness"),
        (4101, "git_route.port"),
        (4100, "forge_api.port"),
    ] {
        v["endpoints"]["build"]["port"] = port.into();
        let err = refusal(&v);
        let message = format!("endpoints.build.port must differ from {field}");
        assert_eq!(err.to_string(), message);
        assert_eq!(err, route_error(ForgeApiError::PortClash { field }));
    }
    let mut v = base();
    v["endpoints"]["deploy"] = endpoint(4102);
    let err = refusal(&v);
    assert_eq!(
        err.to_string(),
        "endpoints.deploy.port must differ from endpoints.build.port"
    );
}

#[test]
fn an_endpoint_without_a_sandbox_is_refused() {
    let mut v = base();
    v["sandbox"] = json!({"kind": "none"});
    v.as_object_mut().unwrap().remove("forge_api");
    let err = refusal(&v);
    assert_eq!(
        err.to_string(),
        "endpoints.build is not allowed with sandbox kind `none`: every step could reach it"
    );
    assert_eq!(err, route_error(ForgeApiError::NoSandbox));
}

#[test]
fn a_bad_base_path_or_operation_is_refused_and_names_the_endpoint() {
    let cases = [
        (
            "base_path",
            json!("/acme/"),
            "endpoints.build.base_path `/acme/` must be",
        ),
        (
            "base_path",
            json!("/a/.."),
            "endpoints.build.base_path `/a/..` must be",
        ),
        (
            "operations",
            json!([]),
            "endpoints.build.operations must not be empty",
        ),
        (
            "operations",
            json!([{"method": "get", "path": "jobs"}]),
            "endpoints.build operation `GET jobs`: the path must be",
        ),
        (
            "operations",
            json!([{"method": "get", "path": "/a/{n}/{n}"}]),
            "endpoints.build operation `GET /a/{n}/{n}`: the placeholder `n` appears twice",
        ),
        (
            "operations",
            json!([{"method": "get", "path": "/a", "params": {"m": "hex"}}]),
            "endpoints.build operation `GET /a`: params names `m`, not in the path",
        ),
        (
            "operations",
            json!([{"method": "get", "path": "/a/{n}"}, {"method": "get", "path": "/a/{m}"}]),
            "endpoints.build operation `GET /a/{m}` is listed twice",
        ),
    ];
    for (key, value, message) in cases {
        let mut v = base();
        v["endpoints"]["build"][key] = value;
        let err = refusal(&v);
        assert!(matches!(&err, EndpointConfigError::Route { name, .. } if name == "build"));
        let text = err.to_string();
        assert!(text.starts_with(message), "{text}");
        assert!(!text.contains("forge_api"), "{text}");
    }
}

#[test]
fn a_missing_or_unknown_trust_and_unknown_fields_are_refused() {
    let mut missing = endpoint(4102);
    missing.as_object_mut().unwrap().remove("trust");
    let with = |key: &str, value: &str| {
        let mut entry = endpoint(4102);
        entry[key] = value.into();
        entry
    };
    for (entry, message) in [
        (missing, "missing field `trust`"),
        (with("trust", "personal"), "unknown variant `personal`"),
        (
            with("upstream", "https://ci.example.com"),
            "unknown field `upstream`",
        ),
        (with("secret", "build-token"), "unknown field `secret`"),
    ] {
        let mut v = base();
        v["endpoints"]["build"] = entry;
        match load(&v) {
            Err(EngineConfigError::Json(err)) => {
                assert!(err.to_string().contains(message), "{err}");
            }
            other => panic!("{v}: {other:?}"),
        }
    }
}
