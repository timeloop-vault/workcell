use serde_json::{Value, json};

use super::*;
use crate::config::ForgeApiConfig;
use crate::model::{HttpMethod, HttpOutput, NonSuccess, OnResume};

fn routes(api: ForgeApiConfig) -> HttpRoutes {
    HttpRoutes {
        forge: Some(api),
        ..HttpRoutes::default()
    }
}

fn api() -> ForgeApiConfig {
    serde_json::from_value(json!({
        "port": 4100,
        "base_path": "/repos/acme/allowed",
        "operations": [
            {"method": "post", "path": "/issues/{number}/comments"},
            {"method": "post", "path": "/commits/{sha}", "params": {"sha": "hex"}},
            {"method": "post", "path": "/labels/{label}", "params": {"label": "name"}},
            {"method": "post", "path": "/a/{x}/{y}", "params": {"x": "name", "y": "name"}}
        ]
    }))
    .unwrap()
}

fn call(path: &str, values: &[(&str, Value)]) -> HttpCall {
    HttpCall {
        method: HttpMethod::Post,
        endpoint: "forge".to_owned(),
        path: path.to_owned(),
        path_values: values
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: None,
        output: HttpOutput::Content,
        timeout: None,
        non_success: NonSuccess::Fail,
        on_resume: OnResume::Hold,
    }
}

fn build(call: &HttpCall) -> Result<HttpRequest, RequestError> {
    HttpRequest::new(call, &routes(api()))
}

fn labels() -> HttpCall {
    call("/labels/{label}", &[("label", json!("bug"))])
}

#[test]
fn the_parts_of_a_request() {
    let mut call = call("/issues/{number}/comments", &[("number", json!(7))]);
    call.headers.insert("accept".to_owned(), "a/b".to_owned());
    call.query.insert("per_page".to_owned(), json!(100));
    call.query.insert("all".to_owned(), json!(true));
    call.body = Some(json!({"body": "hi"}));
    let request = build(&call).unwrap();
    assert_eq!(request.port(), 4100);
    assert_eq!(request.method(), ForgeMethod::Post);
    assert_eq!(request.path(), "/repos/acme/allowed/issues/7/comments");
    assert_eq!(
        request.target(),
        "/repos/acme/allowed/issues/7/comments?all=true&per_page=100"
    );
    assert_eq!(request.headers(), &call.headers);
    assert_eq!(request.body(), Some(r#"{"body":"hi"}"#));
}

#[test]
fn a_refused_call_builds_nothing() {
    assert_eq!(
        HttpRequest::new(&labels(), &HttpRoutes::default()),
        Err(RequestError::Refused(CallRefused::NoForgeApi))
    );
}

#[test]
fn a_request_has_the_port_and_base_path_of_its_own_endpoint() {
    let endpoint = |port: u16, base_path: &str| {
        let entry = json!({
            "port": port,
            "base_path": base_path,
            "operations": [
                {"method": "post", "path": "/labels/{label}", "params": {"label": "name"}}
            ],
            "trust": "none"
        });
        serde_json::from_value(entry).unwrap()
    };
    let routes = HttpRoutes {
        forge: Some(api()),
        endpoints: [
            ("build".to_owned(), endpoint(4102, "/acme/build")),
            ("deploy".to_owned(), endpoint(4103, "/acme/deploy")),
        ]
        .into(),
    };
    for (name, port, base_path) in [
        ("forge", 4100, "/repos/acme/allowed"),
        ("build", 4102, "/acme/build"),
        ("deploy", 4103, "/acme/deploy"),
    ] {
        let mut call = labels();
        call.endpoint = name.to_owned();
        let request = HttpRequest::new(&call, &routes).unwrap();
        assert_eq!(request.endpoint(), name);
        assert_eq!(request.port(), port);
        assert_eq!(request.path(), format!("{base_path}/labels/bug"));
    }
}

/// The matcher is written by hand for these patterns. A new pattern needs a new matcher.
#[test]
fn the_matcher_was_written_for_these_patterns() {
    assert_eq!(ParamKind::Number.pattern(), "[0-9]{1,20}");
    assert_eq!(ParamKind::Hex.pattern(), "[0-9a-f]{7,64}");
    assert_eq!(ParamKind::Name.pattern(), "[A-Za-z0-9._-]{1,128}");
}

const NUMBER: (&str, &str) = ("/issues/{number}/comments", "number");
const HEX: (&str, &str) = ("/commits/{sha}", "sha");
const NAME: (&str, &str) = ("/labels/{label}", "label");

#[test]
fn values_of_each_kind_are_accepted() {
    let cases = [
        (NUMBER, json!(0)),
        (NUMBER, json!(u64::MAX)),
        (NUMBER, json!("9".repeat(20))),
        (HEX, json!("0123abf")),
        (HEX, json!("f".repeat(64))),
        (HEX, json!(1_234_567)),
        (NAME, json!("Az0._-")),
        (NAME, json!("...")),
        (NAME, json!("n".repeat(128))),
        (NAME, json!(5)),
    ];
    for ((template, name), value) in cases {
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        let request = build(&call(template, &[(name, value)])).unwrap();
        let filled = template.replace(&format!("{{{name}}}"), &text);
        assert_eq!(request.path(), format!("/repos/acme/allowed{filled}"));
        assert_eq!(request.target(), request.path());
        assert_eq!(request.body(), None);
    }
}

#[test]
fn any_other_value_is_refused_without_being_printed() {
    let everywhere = [
        json!(""),
        json!("."),
        json!(".."),
        json!("a/b"),
        json!("%2e"),
        json!("12?x"),
        json!("1234567\n"),
        json!("{x}"),
        json!("é"),
        json!(-1),
        json!(1.5),
        json!(true),
        json!(null),
        json!({"a": 1}),
        json!([1]),
    ];
    let mut cases: Vec<_> = [NUMBER, HEX, NAME]
        .into_iter()
        .flat_map(|kind| everywhere.iter().map(move |value| (kind, value.clone())))
        .collect();
    cases.extend([
        (NUMBER, json!("9".repeat(21))),
        (NUMBER, json!("1a")),
        (HEX, json!("abcdef")),
        (HEX, json!("ABCDEF0")),
        (HEX, json!("f".repeat(65))),
        (NAME, json!("n".repeat(129))),
        (NAME, json!("a b")),
    ]);
    for ((template, name), value) in cases {
        let err = build(&call(template, &[(name, value.clone())])).unwrap_err();
        assert!(
            matches!(&err, RequestError::PathValue { name: at, .. } if at == name),
            "{value}: {err}"
        );
    }
    let err = build(&call(NAME.0, &[("label", json!("s3cret/x"))])).unwrap_err();
    assert_eq!(
        err.to_string(),
        "the value of `{label}` must be a string or whole number matching `[A-Za-z0-9._-]{1,128}`"
    );
    let missing = build(&call(NAME.0, &[])).unwrap_err();
    assert!(matches!(missing, RequestError::PathValue { .. }));
}

#[test]
fn a_value_cannot_introduce_a_placeholder() {
    let values = [("x", json!("{y}")), ("y", json!("z"))];
    let err = build(&call("/a/{x}/{y}", &values)).unwrap_err();
    assert!(matches!(err, RequestError::PathValue { name, .. } if name == "x"));
}

#[test]
fn query_names_and_values_are_percent_encoded() {
    let cases = [
        ("a&b=c", "a%26b%3Dc"),
        ("#1 +%", "%231%20%2B%25"),
        ("é/?", "%C3%A9%2F%3F"),
        ("\r\n", "%0D%0A"),
        ("Az0-._~", "Az0-._~"),
        ("", ""),
    ];
    for (text, encoded) in cases {
        let mut call = labels();
        call.query.insert(format!("n{text}"), json!(text));
        let request = build(&call).unwrap();
        let expected = format!("{}?n{encoded}={encoded}", request.path());
        assert_eq!(request.target(), expected, "{text:?}");
    }
    let mut call = labels();
    call.query.insert("n".to_owned(), json!(-1.5));
    assert!(build(&call).unwrap().target().ends_with("?n=-1.5"));
}

#[test]
fn other_query_values_are_refused() {
    for value in [json!(null), json!([1]), json!({"a": 1})] {
        let mut call = labels();
        call.query.insert("q".to_owned(), value);
        let name = "q".to_owned();
        assert_eq!(build(&call), Err(RequestError::QueryValue { name }));
    }
}

#[test]
fn the_body_is_json_up_to_the_limit() {
    let mut call = labels();
    call.body = Some(Value::Null);
    assert_eq!(build(&call).unwrap().body(), Some("null"));

    // The two quotes of a JSON string count.
    call.body = Some(json!("x".repeat(MAX_BODY_BYTES - 2)));
    let request = build(&call).unwrap();
    assert_eq!(request.body().unwrap().len(), MAX_BODY_BYTES);

    call.body = Some(json!("x".repeat(MAX_BODY_BYTES - 1)));
    let size = MAX_BODY_BYTES + 1;
    assert_eq!(build(&call), Err(RequestError::BodyTooLarge { size }));
}
