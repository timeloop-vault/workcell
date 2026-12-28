//! `call: http` (ADR-0040): what parses, what is refused and where, and the static checks.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use workcell_workflow::{
    Diagnostic, Duration, DurationParts, HttpCall, HttpMethod, HttpOutput, NonSuccess, OnResume,
    Problem, TaskKind, ValidateError, WorkflowError, check_workflow, parse_workflow, validate,
};

#[path = "http_call/refusals.rs"]
mod refusals;

/// The header of every document here; the task list starts on line 3.
const HEAD: &str = "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\ndo:\n";

/// A task `a` calling HTTP; `rest` is its other keys, from line 5, column 7.
fn task(rest: &str) -> String {
    format!("{HEAD}  - a:\n      call: http\n      {rest}\n")
}

/// The call of the first task.
fn call_of(yaml: &str) -> HttpCall {
    let workflow = parse_workflow(yaml).unwrap_or_else(|e| panic!("{yaml}\n{e}"));
    match &workflow.tasks[0].kind {
        TaskKind::Http(call) => call.clone(),
        other => panic!("{yaml}\nnot an http call: {other:?}"),
    }
}

/// What a `get` of `forge:/pulls` with nothing else parses to.
fn plain() -> HttpCall {
    HttpCall {
        method: HttpMethod::Get,
        endpoint: "forge".to_owned(),
        path: "/pulls".to_owned(),
        path_values: BTreeMap::new(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: None,
        output: HttpOutput::Content,
        timeout: None,
        non_success: NonSuccess::Fail,
        on_resume: OnResume::Hold,
    }
}

fn map<T: Clone>(entries: &[(&str, T)]) -> BTreeMap<String, T> {
    entries
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect()
}

#[test]
fn the_example_of_the_adr_parses_to_exactly_this_call() {
    let yaml = format!(
        "{HEAD}{}",
        "  - comment:
      call: http
      with:
        method: post
        endpoint: forge:/issues/{number}/comments
        query: { per_page: 100 }
        headers: { accept: application/vnd.github+json }
        body:
          body: ${ $context.intent.text }
        output: response
      metadata:
        path:
          number: ${ $context.pr.number }
        nonSuccess: result
      timeout: { after: PT30S }
"
    );
    let expected = HttpCall {
        method: HttpMethod::Post,
        path: "/issues/{number}/comments".to_owned(),
        path_values: map(&[("number", json!("${ $context.pr.number }"))]),
        query: map(&[("per_page", json!(100))]),
        headers: map(&[("accept", "application/vnd.github+json".to_owned())]),
        body: Some(json!({ "body": "${ $context.intent.text }" })),
        output: HttpOutput::Response,
        timeout: Some(Duration::Iso8601("PT30S".to_owned())),
        non_success: NonSuccess::Result,
        ..plain()
    };
    assert_eq!(call_of(&yaml), expected);
}

#[test]
fn a_minimal_get_has_every_default() {
    let yaml = task("with: { method: get, endpoint: 'forge:/pulls' }");
    assert_eq!(call_of(&yaml), plain());
}

#[test]
// One table of accepted forms; splitting it would only scatter the cases.
#[allow(clippy::too_many_lines)]
fn what_is_accepted() {
    let post = |with: &str| format!("with: {{ method: post, endpoint: 'forge:/pulls', {with} }}");
    let base = "with: { method: get, endpoint: 'forge:/pulls' }";
    let body = |value: Value| HttpCall {
        method: HttpMethod::Post,
        body: Some(value),
        ..plain()
    };
    let method = |method| HttpCall { method, ..plain() };
    let timeout = |timeout| HttpCall {
        timeout: Some(timeout),
        ..plain()
    };
    let cases: Vec<(String, HttpCall)> = vec![
        (base.replace("get", "post"), method(HttpMethod::Post)),
        (base.replace("get", "patch"), method(HttpMethod::Patch)),
        (base.replace("get", "put"), method(HttpMethod::Put)),
        (base.replace("get", "delete"), method(HttpMethod::Delete)),
        (
            format!("{base}\n      timeout: {{ after: PT1M30S }}"),
            timeout(Duration::Iso8601("PT1M30S".to_owned())),
        ),
        (
            format!("{base}\n      timeout: {{ after: {{ seconds: 30 }} }}"),
            timeout(Duration::Parts(DurationParts {
                seconds: Some(30),
                ..DurationParts::default()
            })),
        ),
        (
            format!(
                "{base}\n      timeout: {{ after: {{ days: 1, hours: 2, minutes: 3, seconds: 4, \
                 milliseconds: 5 }} }}"
            ),
            timeout(Duration::Parts(DurationParts {
                days: Some(1),
                hours: Some(2),
                minutes: Some(3),
                seconds: Some(4),
                milliseconds: Some(5),
            })),
        ),
        (
            "with: { method: get, endpoint: 'forge:/pulls', output: content }".to_owned(),
            plain(),
        ),
        (
            "with: { method: get, endpoint: 'forge:/pulls', output: response }\n      \
             metadata: { nonSuccess: result, onResume: rerun }"
                .to_owned(),
            HttpCall {
                output: HttpOutput::Response,
                non_success: NonSuccess::Result,
                on_resume: OnResume::Rerun,
                ..plain()
            },
        ),
        (
            "with: { method: get, endpoint: 'forge:/i/{n}' }\n      metadata: { path: { n: 7 } }"
                .to_owned(),
            HttpCall {
                path: "/i/{n}".to_owned(),
                path_values: map(&[("n", json!(7))]),
                ..plain()
            },
        ),
        (
            "with: { method: get, endpoint: 'forge:/pulls', headers: { Accept: a, \
             X-Forge-API-Version: '1' } }"
                .to_owned(),
            HttpCall {
                headers: map(&[
                    ("accept", "a".to_owned()),
                    ("x-forge-api-version", "1".to_owned()),
                ]),
                ..plain()
            },
        ),
        (
            "with: { method: get, endpoint: 'forge:/pulls', query: { s: open, e: '', n: 1.5, \
             b: false } }"
                .to_owned(),
            HttpCall {
                query: map(&[
                    ("s", json!("open")),
                    ("e", json!("")),
                    ("n", json!(1.5)),
                    ("b", json!(false)),
                ]),
                ..plain()
            },
        ),
        (
            "with: { method: get, endpoint: 'other:/x' }".to_owned(),
            HttpCall {
                endpoint: "other".to_owned(),
                path: "/x".to_owned(),
                ..plain()
            },
        ),
        (post("body: null"), body(Value::Null)),
        (post("body: text"), body(json!("text"))),
        (post("body: 3"), body(json!(3))),
        (post("body: true"), body(json!(true))),
        (
            post("body: [1, '${ $input }']"),
            body(json!([1, "${ $input }"])),
        ),
        (
            post("body: { a: { b: [ { c: null } ] } }"),
            body(json!({ "a": { "b": [ { "c": null } ] } })),
        ),
    ];
    for (rest, expected) in cases {
        assert_eq!(call_of(&task(&rest)), expected, "{rest}");
    }
}

#[test]
fn the_common_task_keys_work() {
    let yaml = task(
        "with: { method: get, endpoint: 'forge:/pulls' }\n      if: '${ true }'\n      \
         then: exit\n      input: { from: '${ . }' }\n      output: { as: '${ . }' }\n      \
         export: { as: '${ $context }' }",
    );
    assert_eq!(call_of(&yaml), plain());
    let workflow = parse_workflow(&yaml).unwrap();
    let task = &workflow.tasks[0];
    assert_eq!(task.condition.as_deref(), Some("${ true }"));
    assert!(task.then.is_some());
    assert_eq!(task.input_from, Some(json!("${ . }")));
    assert_eq!(task.output_as, Some(json!("${ . }")));
    assert_eq!(task.export_as, Some(json!("${ $context }")));
}

/// The three places where an expression may stand: field name, and a task that puts `$value`
/// (single quoted) there.
fn expression_places(value: &str) -> [(&'static str, String); 3] {
    let with = "with: { method: post, endpoint:";
    [
        (
            "metadata.path",
            format!("{with} 'forge:/i/{{n}}' }}, metadata: {{ path: {{ n: '{value}' }} }}"),
        ),
        (
            "with.query",
            format!("{with} 'forge:/p', query: {{ q: '{value}' }} }}"),
        ),
        (
            "with.body",
            format!("{with} 'forge:/p', body: {{ b: [ '{value}' ] }} }}"),
        ),
    ]
}

/// A document with the call `{ rest }` as task `a`: at the top, inside `for`, or inside
/// `catch.do`.
fn nested(place: &str, rest: &str) -> String {
    let call = format!("{{ a: {{ call: http, {rest} }} }}");
    let body = match place {
        "top" => call,
        "for" => format!("{{ f: {{ for: {{ each: item, in: '${{ [1] }}' }}, do: [ {call} ] }} }}"),
        "try" => format!(
            "{{ t: {{ try: [ {call} ], catch: {{ retry: {{ limit: {{ attempt: {{ count: 1 }} }} }} }} }} }}"
        ),
        "catch" => format!(
            "{{ t: {{ try: [ {{ s: {{ set: {{ x: 1 }} }} }} ], catch: {{ do: [ {call} ] }} }} }}"
        ),
        other => panic!("no place {other}"),
    };
    format!("{HEAD}  - {body}\n")
}

#[test]
fn the_runtime_variables_are_in_scope_in_every_expression_place() {
    let cases = [
        ("top", "$context"),
        ("top", "$input"),
        ("top", "$task"),
        ("top", "$workflow"),
        ("for", "$item"),
        ("for", "$index"),
        ("catch", "$error"),
    ];
    for (place, variable) in cases {
        for (field, rest) in expression_places(&format!("${{ {variable} }}")) {
            let yaml = nested(place, &rest);
            if let Err(error) = parse_workflow(&yaml) {
                panic!("{variable} in {field}: {error}");
            }
        }
    }
}

#[test]
fn a_bad_expression_is_refused_in_every_expression_place() {
    let embedded = "embedded expressions are not supported: \"a ${ 1 }\"; make the whole string an \
                    expression, for example `${ \"text \\(.field)\" }`";
    let cases = [
        ("${ $nope }", "invalid expression `$nope`: "),
        ("${ $output }", "invalid expression `$output`: "),
        ("${ $error }", "invalid expression `$error`: "),
        ("a ${ 1 }", embedded),
    ];
    for (value, reason) in cases {
        for (field, rest) in expression_places(value) {
            let yaml = nested("top", &rest);
            let error = parse_workflow(&yaml).expect_err(&yaml);
            assert!(
                matches!(&error, WorkflowError::BadExpression { .. }),
                "{value} in {field}: {error:?}"
            );
            let message = error.to_string();
            let expected = format!(": bad expression in `{field}` of a: {reason}");
            assert!(message.contains(&expected), "{value} in {field}: {message}");
            refused(&yaml, "", &format!("'{value}'"));
        }
    }
}

/// The error of `yaml`, which must cover `covered` where it follows `before`, inside task `a`.
fn refused(yaml: &str, before: &str, covered: &str) -> Box<Diagnostic> {
    let diagnostic = check_workflow(yaml).expect_err(yaml);
    let snippet = format!("{before}{covered}");
    let found: Vec<usize> = yaml.match_indices(&snippet).map(|(at, _)| at).collect();
    assert_eq!(found.len(), 1, "{snippet:?} must occur once in {yaml}");
    let offset = found[0] + before.len();
    let line_start = yaml[..offset].rfind('\n').map_or(0, |at| at + 1);
    let expected = (
        yaml[..offset].matches('\n').count() + 1,
        yaml[line_start..offset].chars().count() + 1,
    );
    let span = diagnostic.span.expect(yaml);
    let text = &yaml[span.start.offset..span.end.offset];
    assert_eq!(text, covered, "covered text: {diagnostic}\n{yaml}");
    let position = (span.start.line, span.start.column);
    assert_eq!(position, expected, "position: {diagnostic}\n{yaml}");
    diagnostic
}

/// Each nesting, with the step path and the task address of the call.
const NESTINGS: [(&str, &str, &str); 4] = [
    ("top", "/do/0/a", "/do/a"),
    ("for", "/do/0/f/for/0/do/0/a", "/do/f/do/a"),
    ("try", "/do/0/t/try/0/do/0/a", "/do/t/try/a"),
    ("catch", "/do/0/t/catch/do/0/a", "/do/t/catch/do/a"),
];

#[test]
fn a_valid_call_is_not_executable_yet() {
    for (place, path, address) in NESTINGS {
        let yaml = nested(place, "with: { method: get, endpoint: 'forge:/p' }");
        let diagnostic = refused(&yaml, "a: { ", "call");
        let expected = format!("{path}: `call: http` is not executable yet");
        let Problem::Static(error) = &diagnostic.problem else {
            panic!("{place}: {diagnostic}");
        };
        assert!(
            matches!(error, ValidateError::NotExecutableYet { .. }),
            "{place}: {error:?}"
        );
        assert_eq!(error.to_string(), expected, "{place}");
        let unlocated = validate(&parse_workflow(&yaml).unwrap()).unwrap_err();
        assert_eq!(unlocated.to_string(), expected, "{place}");
        let found = diagnostic.address.as_ref().map(ToString::to_string);
        assert_eq!(found.as_deref(), Some(address), "{place}");
    }
}

#[test]
fn a_bad_timeout_is_reported_before_the_call() {
    let cases = [
        ("PT0S", "`timeout.after` must be greater than zero"),
        (
            "{ days: 18446744073709551615 }",
            "`timeout.after` duration: duration is too long to represent",
        ),
    ];
    for (after, reason) in cases {
        for (place, path, _) in NESTINGS {
            let rest = format!(
                "with: {{ method: get, endpoint: 'forge:/p' }}, timeout: {{ after: {after} }}"
            );
            let diagnostic = refused(&nested(place, &rest), "after: ", after);
            let message = diagnostic.problem.to_string();
            assert_eq!(message, format!("{path}: {reason}"), "{place} {after}");
        }
    }
}
