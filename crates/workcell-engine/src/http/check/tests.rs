use serde_json::json;

use super::*;
use crate::parse_workflow;

const HEAD: &str = "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\ndo:\n";

const PULLS: &str = "method: get, endpoint: 'forge:/pulls'";

fn api() -> ForgeApiConfig {
    serde_json::from_value(json!({
        "port": 4100,
        "base_path": "/repos/acme/allowed",
        "headers": ["x-forge-api-version"],
        "operations": [
            {"method": "get", "path": "/pulls"},
            {"method": "get", "path": "/issues/{number}"}
        ]
    }))
    .unwrap()
}

fn check(tasks: &str, api: Option<&ForgeApiConfig>) -> Result<(), HttpCheckError> {
    let workflow = parse_workflow(&format!("{HEAD}{tasks}")).unwrap();
    check_http_calls(&workflow.tasks, "/do", api)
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
