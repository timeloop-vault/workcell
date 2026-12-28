use serde_json::json;

use super::*;
use crate::parse_workflow;

const HEAD: &str = "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\ndo:\n";

const PULLS: &str = "method: get, endpoint: 'forge:/pulls'";

fn api() -> HttpRoutes {
    let forge = serde_json::from_value(json!({
        "port": 4100,
        "base_path": "/repos/acme/allowed",
        "headers": ["x-forge-api-version"],
        "operations": [
            {"method": "get", "path": "/pulls"},
            {"method": "get", "path": "/issues/{number}"}
        ]
    }))
    .unwrap();
    HttpRoutes {
        forge: Some(forge),
        ..HttpRoutes::default()
    }
}

fn check(tasks: &str, api: Option<&HttpRoutes>) -> Result<(), HttpCheckError> {
    let workflow = parse_workflow(&format!("{HEAD}{tasks}")).unwrap();
    let none = HttpRoutes::default();
    check_http_calls(&workflow.tasks, "/do", api.unwrap_or(&none))
}

fn task(with: &str) -> String {
    format!("  - a: {{ call: http, with: {{ {with} }} }}\n")
}

#[test]
fn listed_operations_and_headers_are_allowed() {
    let api = api();
    let calls = [
        task(PULLS),
        task(&format!("{PULLS}, headers: {{ Accept: a/b }}")),
        task(&format!("{PULLS}, headers: {{ X-Forge-Api-Version: '1' }}")),
        "  - a: { call: http, with: { method: get, endpoint: 'forge:/issues/{number}' }, \
         metadata: { path: { number: 1 } } }\n"
            .to_owned(),
    ];
    for tasks in calls {
        assert_eq!(check(&tasks, Some(&api)), Ok(()), "{tasks}");
    }
    // A workflow without an HTTP call needs no route.
    assert_eq!(check("  - a: { set: { x: 1 } }\n", None), Ok(()));
}

#[test]
fn everything_else_is_refused_with_the_task_path() {
    let api = api();
    let unknown = |name: &str| CallRefused::UnknownEndpoint {
        name: name.to_owned(),
    };
    let unlisted = |method, path: &str| CallRefused::UnlistedOperation {
        endpoint: "forge".to_owned(),
        method,
        path: path.to_owned(),
    };
    let mut cases = Vec::new();
    for name in ["other", "http", "https"] {
        let tasks = task(&format!("method: get, endpoint: '{name}:/pulls'"));
        cases.push((tasks, Some(&api), unknown(name)));
    }
    cases.push((task(PULLS), None, CallRefused::NoForgeApi));
    cases.push((
        task("method: get, endpoint: 'forge:/releases'"),
        Some(&api),
        unlisted(ForgeMethod::Get, "/releases"),
    ));
    cases.push((
        task("method: post, endpoint: 'forge:/pulls'"),
        Some(&api),
        unlisted(ForgeMethod::Post, "/pulls"),
    ));
    cases.push((
        "  - a: { call: http, with: { method: get, endpoint: 'forge:/issues/{id}' }, \
         metadata: { path: { id: 1 } } }\n"
            .to_owned(),
        Some(&api),
        unlisted(ForgeMethod::Get, "/issues/{id}"),
    ));
    cases.push((
        task(&format!("{PULLS}, headers: {{ x-secret: hunter2 }}")),
        Some(&api),
        CallRefused::UnlistedHeader {
            endpoint: "forge".to_owned(),
            name: "x-secret".to_owned(),
        },
    ));
    for (tasks, api, source) in cases {
        let err = check(&tasks, api).unwrap_err();
        assert!(!err.to_string().contains("hunter2"), "{err}");
        assert_eq!(err.to_string(), format!("/do/0/a: {source}"), "{tasks}");
        let path = "/do/0/a".to_owned();
        assert_eq!(err, HttpCheckError { path, source }, "{tasks}");
    }
}

#[test]
fn a_bad_call_is_found_at_every_depth() {
    let bad = "a: { call: http, with: { method: get, endpoint: 'forge:/releases' } }";
    let retry = "retry: { limit: { attempt: { count: 1 } } }";
    let cases = [
        (
            format!("  - g: {{ do: [ {{ {bad} }} ] }}\n"),
            "/do/0/g/do/0/a",
        ),
        (
            format!("  - f: {{ for: {{ each: i, in: '${{ [1] }}' }}, do: [ {{ {bad} }} ] }}\n"),
            "/do/0/f/for/0/do/0/a",
        ),
        (
            format!("  - t: {{ try: [ {{ {bad} }} ], catch: {{ {retry} }} }}\n"),
            "/do/0/t/try/0/do/0/a",
        ),
        (
            format!(
                "  - t: {{ try: [ {{ s: {{ set: {{ x: 1 }} }} }} ], catch: {{ do: [ {{ {bad} }} ] }} }}\n"
            ),
            "/do/0/t/catch/do/0/a",
        ),
    ];
    let api = api();
    for (tasks, path) in cases {
        assert_eq!(check(&tasks, Some(&api)).unwrap_err().path, path, "{tasks}");
    }
}

/// The forge route and two named endpoints, `build` and `deploy`.
fn named() -> HttpRoutes {
    let endpoint = |port: u16, path: &str| {
        let entry = json!({
            "port": port,
            "base_path": "/acme",
            "headers": [format!("x-{path}")],
            "operations": [{"method": "get", "path": format!("/{path}")}],
            "trust": "disposable"
        });
        serde_json::from_value(entry).unwrap()
    };
    HttpRoutes {
        endpoints: [
            ("build".to_owned(), endpoint(4102, "jobs")),
            ("deploy".to_owned(), endpoint(4103, "releases")),
        ]
        .into(),
        ..api()
    }
}

#[test]
fn a_named_endpoint_allows_only_what_it_lists() {
    let routes = named();
    let jobs = task("method: get, endpoint: 'build:/jobs', headers: { X-Jobs: '1' }");
    assert_eq!(check(&jobs, Some(&routes)), Ok(()));

    let unlisted = |endpoint: &str, path: &str| CallRefused::UnlistedOperation {
        endpoint: endpoint.to_owned(),
        method: ForgeMethod::Get,
        path: path.to_owned(),
    };
    let header = |name: &str| CallRefused::UnlistedHeader {
        endpoint: "build".to_owned(),
        name: name.to_owned(),
    };
    let cases = [
        // Listed by `forge` only, then by `deploy` only.
        ("endpoint: 'build:/pulls'", unlisted("build", "/pulls")),
        (
            "endpoint: 'build:/releases'",
            unlisted("build", "/releases"),
        ),
        ("endpoint: 'forge:/jobs'", unlisted("forge", "/jobs")),
        (
            "endpoint: 'build:/jobs', headers: { x-releases: '1' }",
            header("x-releases"),
        ),
        (
            "endpoint: 'build:/jobs', headers: { x-forge-api-version: '1' }",
            header("x-forge-api-version"),
        ),
    ];
    for (with, expected) in cases {
        let err = check(&task(&format!("method: get, {with}")), Some(&routes)).unwrap_err();
        assert!(err.to_string().contains("endpoint `"), "{err}");
        assert_eq!(err.source, expected, "{with}");
    }
}

#[test]
fn named_endpoints_do_not_depend_on_the_forge_route() {
    let routes = HttpRoutes {
        forge: None,
        ..named()
    };
    let jobs = task("method: get, endpoint: 'build:/jobs'");
    assert_eq!(check(&jobs, Some(&routes)), Ok(()));
    let err = check(&task(PULLS), Some(&routes)).unwrap_err();
    assert_eq!(err.source, CallRefused::NoForgeApi);

    // With no route at all, a name other than `forge` is unknown.
    let err = check(&jobs, None).unwrap_err();
    let name = "build".to_owned();
    assert_eq!(err.source, CallRefused::UnknownEndpoint { name });
}
