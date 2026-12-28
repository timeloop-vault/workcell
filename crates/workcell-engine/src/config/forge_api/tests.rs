use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::config::{EngineConfig, EngineConfigError};

/// A config with every other loopback listener, and no forge API route yet.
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
        "agents": {}
    })
}

fn with_api() -> Value {
    let mut v = base();
    v["forge_api"] = json!({
        "port": 4100,
        "base_path": "/repos/acme/allowed.repo",
        "operations": [
            {"method": "post", "path": "/pulls"},
            {"method": "get", "path": "/pulls"},
            {"method": "get", "path": "/commits/{sha}/check-runs", "params": {"sha": "hex"}},
            {"method": "patch", "path": "/issues/{_n1}"},
            {"method": "put", "path": "/labels/{label}", "params": {"label": "name"}},
            {"method": "delete", "path": "/labels/{label}"}
        ]
    });
    v
}

fn load(value: &Value) -> Result<EngineConfig, EngineConfigError> {
    EngineConfig::from_json(&value.to_string())
}

fn refusal(value: &Value) -> ForgeApiError {
    match load(value) {
        Err(EngineConfigError::ForgeApi(err)) => err,
        other => panic!("{value}: {other:?}"),
    }
}

#[test]
fn the_route_is_optional_and_round_trips() {
    let config = load(&base()).unwrap();
    assert_eq!(config.forge_api, None);
    let text = config.to_json().unwrap();
    assert!(!text.contains("forge_api") && !text.contains("http_timeout"));

    for headers in [vec![], vec!["x-forge-api-version"]] {
        let mut v = with_api();
        if !headers.is_empty() {
            v["forge_api"]["headers"] = json!(headers);
        }
        let config = load(&v).unwrap();
        assert_eq!(config.forge_api.as_ref().unwrap().headers, headers);
        let written: Value = serde_json::from_str(&config.to_json().unwrap()).unwrap();
        // Equal to the input, so empty `params` and `headers` are not written.
        assert_eq!(written["forge_api"], v["forge_api"]);
        assert_eq!(load(&written).unwrap(), config);
    }
}

#[test]
fn segments_carry_the_kind_and_methods_and_kinds_have_their_wire_forms() {
    let operation = ForgeOperation {
        method: ForgeMethod::Get,
        path: "/a/{id}/{sha}".to_owned(),
        params: [("sha".to_owned(), ParamKind::Hex)].into(),
    };
    let placeholder = |name, kind| PathSegment::Placeholder { name, kind };
    assert_eq!(
        operation.segments().unwrap(),
        [
            PathSegment::Literal("a"),
            placeholder("id", ParamKind::Number),
            placeholder("sha", ParamKind::Hex),
        ]
    );
    let names = [
        ForgeMethod::Get,
        ForgeMethod::Post,
        ForgeMethod::Patch,
        ForgeMethod::Put,
        ForgeMethod::Delete,
    ]
    .map(ForgeMethod::wire_name);
    assert_eq!(names, ["GET", "POST", "PATCH", "PUT", "DELETE"]);
    assert_eq!(ParamKind::Number.pattern(), "[0-9]{1,20}");
    assert_eq!(ParamKind::Hex.pattern(), "[0-9a-f]{7,64}");
    assert_eq!(ParamKind::Name.pattern(), "[A-Za-z0-9._-]{1,128}");
}

#[test]
fn a_port_of_zero_or_of_another_listener_is_refused() {
    let mut v = with_api();
    v["forge_api"]["port"] = 0.into();
    assert_eq!(refusal(&v), ForgeApiError::PortZero);
    for (port, field) in [
        (4000, "sandbox.model_loopback_port"),
        (8080, "gateway.proxy_port"),
        (15021, "gateway.readiness"),
        (4101, "git_route.port"),
    ] {
        v["forge_api"]["port"] = port.into();
        assert_eq!(refusal(&v), ForgeApiError::PortClash { field });
    }
}

#[test]
fn the_route_without_a_sandbox_is_refused() {
    let mut v = with_api();
    v["sandbox"] = json!({"kind": "none"});
    assert_eq!(refusal(&v), ForgeApiError::NoSandbox);
}

const BAD_PATHS: [&str; 14] = [
    "", "/", "a", "/a/", "//a", "/a//b", "/.", "/a/..", "/a%2f", "/a?b", "/a#b", "/a b", "/é",
    "/a;b",
];

#[test]
fn a_bad_base_path_is_refused() {
    for path in BAD_PATHS.into_iter().chain(["/repos/{name}"]) {
        let mut v = with_api();
        v["forge_api"]["base_path"] = path.into();
        let value = path.to_owned();
        assert_eq!(refusal(&v), ForgeApiError::BasePath { value });
    }
}

#[test]
fn a_bad_operation_path_is_refused() {
    let placeholders = [
        "/{}", "/{1a}", "/{a-b}", "/a{b}", "/{b}c", "/{a", "/a}", "/{{a}}",
    ];
    for path in BAD_PATHS.into_iter().chain(placeholders) {
        let mut v = with_api();
        v["forge_api"]["operations"] = json!([{"method": "get", "path": path}]);
        let expected = ForgeApiError::OperationPath {
            method: ForgeMethod::Get,
            path: path.to_owned(),
        };
        assert_eq!(refusal(&v), expected);
    }
}

#[test]
fn bad_operation_lists_are_refused_and_named() {
    let cases = [
        (json!([]), "forge_api.operations must not be empty"),
        (
            json!([{"method": "get", "path": "/a/{n}/{n}"}]),
            "forge_api operation `GET /a/{n}/{n}`: the placeholder `n` appears twice",
        ),
        (
            json!([{"method": "get", "path": "/a/{n}", "params": {"m": "hex"}}]),
            "forge_api operation `GET /a/{n}`: params names `m`, not in the path",
        ),
        (
            json!([{"method": "get", "path": "/a"}, {"method": "get", "path": "/a"}]),
            "forge_api operation `GET /a` is listed twice",
        ),
        (
            json!([{"method": "put", "path": "/a/{n}"},
                {"method": "put", "path": "/a/{m}", "params": {"m": "name"}}]),
            "forge_api operation `PUT /a/{m}` is listed twice",
        ),
    ];
    for (operations, message) in cases {
        let mut v = with_api();
        v["forge_api"]["operations"] = operations;
        assert_eq!(refusal(&v).to_string(), message);
    }
}

#[test]
fn unknown_keys_methods_and_kinds_are_refused() {
    for operation in [
        json!({"method": "head", "path": "/a"}),
        json!({"method": "GET", "path": "/a"}),
        json!({"method": "get", "path": "/{a}", "params": {"a": "text"}}),
        json!({"method": "get", "path": "/a", "extra": 1}),
    ] {
        let mut v = with_api();
        v["forge_api"]["operations"] = json!([operation]);
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))), "{v}");
    }
    let mut v = with_api();
    v["forge_api"]["secret"] = "forge-api-token".into();
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
}

#[test]
fn the_http_timeout_has_a_default_and_is_not_zero() {
    let mut v = base();
    let config = load(&v).unwrap();
    assert_eq!(config.http_timeout(), Duration::from_secs(60));

    v["http_timeout_seconds"] = 90.into();
    let config = load(&v).unwrap();
    assert_eq!(config.http_timeout(), Duration::from_secs(90));
    let text = config.to_json().unwrap();
    assert_eq!(EngineConfig::from_json(&text).unwrap(), config);

    v["http_timeout_seconds"] = 0.into();
    assert!(matches!(load(&v), Err(EngineConfigError::ZeroHttpTimeout)));
}
