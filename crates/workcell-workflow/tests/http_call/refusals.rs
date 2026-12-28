//! Every refusal of the parser for `call: http`: variant, message, covered text and position.

use workcell_workflow::Problem;

use super::{HEAD, refused, task};

struct Refusal {
    variant: &'static str,
    /// The keys of task `a` after `call: http`.
    rest: String,
    /// Text just before the covered text, and the covered text.
    at: (&'static str, &'static str),
    /// The display without the position.
    message: String,
}

fn refusal(
    variant: &'static str,
    rest: &str,
    at: (&'static str, &'static str),
    m: &str,
) -> Refusal {
    Refusal {
        variant,
        rest: rest.to_owned(),
        at,
        message: m.to_owned(),
    }
}

const INVALID: &str = "InvalidValue";
const OUTSIDE: &str = "OutsideSubset";
const UNKNOWN: &str = "UnknownField";
const MISSING: &str = "MissingField";
const WRONG: &str = "WrongType";

const LITERAL: &str = "must be a literal; expressions are not supported here";

fn check_refusals(cases: Vec<Refusal>) {
    for case in cases {
        let yaml = task(&case.rest);
        let diagnostic = refused(&yaml, case.at.0, case.at.1);
        let Problem::Workflow(error) = &diagnostic.problem else {
            panic!("{yaml}\nnot a parse error: {diagnostic}");
        };
        assert!(
            format!("{error:?}").starts_with(case.variant),
            "{yaml}\n{error:?}"
        );
        assert_eq!(error.to_string(), case.message, "{yaml}");
        let address = diagnostic.address.as_ref().map(ToString::to_string);
        assert_eq!(address.as_deref(), Some("/do/a"), "{yaml}");
    }
}

/// `with: { method: <method>, endpoint: 'forge:/p', <more> }`.
fn with(method: &str, more: &str) -> String {
    format!("with: {{ method: {method}, endpoint: 'forge:/p', {more} }}")
}

#[test]
fn an_expression_outside_values_is_refused() {
    let case = |rest: String, at, path: &str, reason: &str| {
        refusal(INVALID, &rest, at, &format!("/do/0/a/{path}: {reason}"))
    };
    let key = "a key must be a literal; only values may be expressions";
    check_refusals(vec![
        case(
            with("'${ 1 }'", "output: content"),
            ("method: ", "'${ 1 }'"),
            "with/method",
            LITERAL,
        ),
        case(
            "with: { method: get, endpoint: '${ 1 }' }".to_owned(),
            ("endpoint: ", "'${ 1 }'"),
            "with/endpoint",
            LITERAL,
        ),
        case(
            with("get", "headers: { accept: '${ 1 }' }"),
            ("accept: ", "'${ 1 }'"),
            "with/headers/accept",
            LITERAL,
        ),
        case(
            with("get", "headers: { '${ 1 }': a }"),
            ("{ ", "'${ 1 }'"),
            "with/headers/${ 1 }",
            "`${ 1 }` is not an HTTP header name",
        ),
        case(
            with("get", "query: { '${ 1 }': a }"),
            ("{ ", "'${ 1 }'"),
            "with/query/${ 1 }",
            "a query name must be a literal that is not empty",
        ),
        case(
            with("get", "query: { '': a }"),
            ("{ ", "''"),
            "with/query/",
            "a query name must be a literal that is not empty",
        ),
        case(
            with("post", "body: { a: { '${ 1 }': 2 } }"),
            ("{ ", "'${ 1 }'"),
            "with/body/a/${ 1 }",
            key,
        ),
        case(
            with("post", "body: { a: [ 0, { 'x${y': 2 } ] }"),
            ("{ ", "'x${y'"),
            "with/body/a/1/x${y",
            key,
        ),
    ]);
}

#[test]
fn keys_and_constructs_outside_the_step_are_refused() {
    let outside = |rest: String, at, path: &str, what: &str| {
        let message =
            format!("{path}: {what} is outside the Workcell workflow subset and is not supported");
        refusal(OUTSIDE, &rest, at, &message)
    };
    let unknown = |rest: String, at: (&'static str, &'static str), path: &str| {
        let message = format!("/do/0/a/{path}: unknown field `{}`", at.1);
        refusal(UNKNOWN, &rest, at, &message)
    };
    let missing = |rest: &str, at, path: &str, field: &str| {
        let message = format!("{path}: missing required field `{field}`");
        refusal(MISSING, rest, at, &message)
    };
    let ok = "with: { method: get, endpoint: 'forge:/p' }";
    check_refusals(vec![
        outside(
            "with: { method: get, endpoint: { uri: 'forge:/p' } }".to_owned(),
            ("get, ", "endpoint"),
            "/do/0/a/with/endpoint",
            "`endpoint` as a mapping",
        ),
        outside(
            with("get", "redirect: false"),
            ("", "redirect"),
            "/do/0/a/with/redirect",
            "`redirect`",
        ),
        outside(
            with("get", "output: raw"),
            ("output: ", "raw"),
            "/do/0/a/with/output",
            "`output: raw`",
        ),
        unknown(with("get", "extra: 1"), ("", "extra"), "with/extra"),
        unknown(
            format!("{ok}\n      metadata: {{ profile: forge-git }}"),
            ("{ ", "profile"),
            "metadata/profile",
        ),
        unknown(format!("{ok}\n      retry: 1"), ("", "retry"), "retry"),
        missing("if: '${ true }'", ("- ", "a"), "/do/0/a", "with"),
        missing(
            "with: { endpoint: 'forge:/p' }",
            ("", "with"),
            "/do/0/a/with",
            "method",
        ),
        missing(
            "with: { method: get }",
            ("", "with"),
            "/do/0/a/with",
            "endpoint",
        ),
    ]);
}

#[test]
fn methods_outputs_bodies_and_metadata_values_are_refused() {
    let invalid = |rest: String, at, path: &str, reason: &str| {
        refusal(INVALID, &rest, at, &format!("/do/0/a/{path}: {reason}"))
    };
    let method = |value: &'static str| {
        invalid(
            with(value, "output: content"),
            ("method: ", value),
            "with/method",
            &format!("unknown `method` value `{value}`; use get, post, patch, put or delete"),
        )
    };
    let no_body = |name: &str, value: &str| {
        invalid(
            with(name, &format!("body: {value}")),
            ("", "body"),
            "with/body",
            "a `get` or `delete` call takes no `body`",
        )
    };
    let metadata = |output: &str, metadata: &str| {
        format!("{}\n      metadata: {{ {metadata} }}", with("get", output))
    };
    let needs_response = |output: &str| {
        invalid(
            metadata(output, "nonSuccess: result"),
            ("nonSuccess: ", "result"),
            "metadata/nonSuccess",
            "`nonSuccess: result` needs `output: response`",
        )
    };
    let whole = "must not be one expression as a whole, because data may fill a field but never \
                 add one; write the fields out and use expressions as their values";
    check_refusals(vec![
        method("head"),
        method("GET"),
        method("Post"),
        invalid(
            with("post", "body: '${ $context }'"),
            ("body: ", "'${ $context }'"),
            "with/body",
            whole,
        ),
        invalid(
            with("put", "body: ' ${ {} } '"),
            ("body: ", "' ${ {} } '"),
            "with/body",
            whole,
        ),
        no_body("get", "{ a: 1 }"),
        no_body("delete", "{ a: 1 }"),
        no_body("get", "null"),
        no_body("delete", "null"),
        invalid(
            with("get", "output: all"),
            ("output: ", "all"),
            "with/output",
            "unknown `output` value `all`; use content or response",
        ),
        needs_response("output: content"),
        needs_response("query: {}"),
        invalid(
            metadata("output: response", "nonSuccess: fail"),
            ("nonSuccess: ", "fail"),
            "metadata/nonSuccess",
            "unknown `nonSuccess` value `fail`; use result, or leave the key out",
        ),
        invalid(
            metadata("output: response", "onResume: hold"),
            ("onResume: ", "hold"),
            "metadata/onResume",
            "unknown `onResume` value `hold`; use rerun, or leave the key out",
        ),
    ]);
}

#[test]
fn bad_endpoints_and_placeholders_are_refused() {
    let endpoint = |text: &'static str, reason: &str| {
        let quoted: &'static str = format!("'{text}'").leak();
        refusal(
            INVALID,
            &format!("with: {{ method: get, endpoint: {quoted} }}"),
            ("endpoint: ", quoted),
            &format!("/do/0/a/with/endpoint: {reason}"),
        )
    };
    let url = "must be an endpoint name and a path, such as `forge:/pulls`, never a URL";
    let name = |text: &'static str, name: &str| {
        endpoint(
            text,
            &format!(
                "`{name}` is not an endpoint name (a lower case letter, then lower case letters, \
                 digits, `+`, `-` or `.`)"
            ),
        )
    };
    let segment = |text: &'static str, segment: &str| {
        let template = text.strip_prefix("forge:").unwrap();
        endpoint(
            text,
            &format!(
                "bad path segment `{segment}` in `{template}`; a segment is letters, digits, `.`, \
                 `_` or `-` (not `.` or `..`), or one `{{name}}` placeholder"
            ),
        )
    };
    let entry = |rest: &str, at, path: &str, reason: &str| {
        refusal(INVALID, rest, at, &format!("/do/0/a/{path}: {reason}"))
    };
    check_refusals(vec![
        endpoint("https://example.com/pulls", url),
        endpoint("forge://pulls", url),
        endpoint(
            "/pulls",
            "`/pulls` is not `<endpoint name>:<path>`, such as `forge:/pulls`",
        ),
        name(":/pulls", ""),
        name("Forge:/pulls", "Forge"),
        name("1forge:/pulls", "1forge"),
        name("for_ge:/pulls", "for_ge"),
        endpoint("forge:pulls", "the path `pulls` must start with `/`"),
        segment("forge:/", ""),
        segment("forge:/a//b", ""),
        segment("forge:/pulls/", ""),
        segment("forge:/a/./b", "."),
        segment("forge:/a/..", ".."),
        segment("forge:/a%20b", "a%20b"),
        segment("forge:/a?x=1", "a?x=1"),
        segment("forge:/a#b", "a#b"),
        segment("forge:/{a}b", "{a}b"),
        segment("forge:/{}", "{}"),
        segment("forge:/{1a}", "{1a}"),
        segment("forge:/{a-b}", "{a-b}"),
        endpoint("forge:/{a}/x/{a}", "the placeholder `{a}` appears twice"),
        entry(
            "with: { method: get, endpoint: 'forge:/i/{n}' }",
            ("endpoint: ", "'forge:/i/{n}'"),
            "with/endpoint",
            "the placeholder `{n}` has no `metadata.path.n` entry",
        ),
        entry(
            "with: { method: get, endpoint: 'forge:/p' }\n      metadata: { path: { n: 1 } }",
            ("{ ", "n"),
            "metadata/path/n",
            "the endpoint path has no placeholder `{n}`",
        ),
    ]);
}

#[test]
fn bad_path_and_query_values_are_refused() {
    let path = |value: &'static str, variant, reason: &str| {
        refusal(
            variant,
            &format!(
                "with: {{ method: get, endpoint: 'forge:/i/{{n}}' }}\n      \
                 metadata: {{ path: {{ n: {value} }} }}"
            ),
            ("n: ", value),
            &format!("/do/0/a/metadata/path/n: {reason}"),
        )
    };
    let not_whole = "must be a non-negative whole number";
    let found =
        |kind: &str| format!("expected a string or a non-negative whole number, found {kind}");
    let query = |value: &'static str, kind: &str| {
        refusal(
            WRONG,
            &with("get", &format!("query: {{ q: {value} }}")),
            ("q: ", value),
            &format!(
                "/do/0/a/with/query/q: expected a string, a number or a boolean, found {kind}"
            ),
        )
    };
    check_refusals(vec![
        path("-1", INVALID, not_whole),
        path("1.5", INVALID, not_whole),
        path("null", WRONG, &found("null")),
        path("[1]", WRONG, &found("a list")),
        path("true", WRONG, &found("a boolean")),
        query("null", "null"),
        query("[1]", "a list"),
        query("{ a: 1 }", "a mapping"),
    ]);
}

#[test]
fn bad_headers_are_refused() {
    let header = |headers: &str, at, name: &str, reason: &str| {
        refusal(
            INVALID,
            &with("get", &format!("headers: {{ {headers} }}")),
            at,
            &format!("/do/0/a/with/headers/{name}: {reason}"),
        )
    };
    let engine = |name: &'static str, lower: &str| {
        header(
            &format!("{name}: a"),
            ("", name),
            name,
            &format!("the engine sets the `{lower}` header; a workflow may not"),
        )
    };
    let value = |value: &'static str| {
        header(
            &format!("accept: {value}"),
            ("accept: ", value),
            "accept",
            "a header value may hold only visible ASCII characters, spaces and tabs",
        )
    };
    check_refusals(vec![
        engine("Content-Type", "content-type"),
        engine("CONTENT-length", "content-length"),
        engine("Host", "host"),
        engine("User-Agent", "user-agent"),
        header(
            "Accept: a, accept: b",
            ("a, ", "accept"),
            "accept",
            "the header `accept` is set twice; header names ignore case",
        ),
        header(
            "'a b': c",
            ("{ ", "'a b'"),
            "a b",
            "`a b` is not an HTTP header name",
        ),
        header(
            "'a:': c",
            ("{ ", "'a:'"),
            "a:",
            "`a:` is not an HTTP header name",
        ),
        header(
            "accept: ''",
            ("accept: ", "''"),
            "accept",
            "must not be empty",
        ),
        value("caf\u{e9}"),
        value("\"a\\r\\nb: c\""),
        value("\"a\\nb\""),
        refusal(
            WRONG,
            &with("get", "headers: { accept: 1 }"),
            ("accept: ", "1"),
            "/do/0/a/with/headers/accept: expected a string, found a number",
        ),
    ]);
}

#[test]
fn neighbouring_constructs_stay_outside_the_subset() {
    let outside = "is outside the Workcell workflow subset and is not supported";
    let cases = [
        (
            "call: http:1.0.0@default".to_owned(),
            ("call: ", "http:1.0.0@default"),
            format!("/do/0/a/call: call `http:1.0.0@default` {outside}"),
        ),
        (
            "call: agent-session:1.0.0@default\n      timeout: { after: PT1S }".to_owned(),
            ("", "timeout"),
            format!("/do/0/a/timeout: `timeout` {outside}"),
        ),
        (
            "call: agent-session:1.0.0@default\n      metadata: { onResume: rerun }".to_owned(),
            ("", "metadata"),
            format!("/do/0/a/metadata: `metadata` {outside}"),
        ),
    ];
    for (keys, (before, covered), message) in cases {
        let yaml = format!("{HEAD}  - a:\n      {keys}\n");
        let diagnostic = refused(&yaml, before, covered);
        assert_eq!(diagnostic.problem.to_string(), message, "{yaml}");
    }
}
