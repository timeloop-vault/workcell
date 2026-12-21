use super::*;
use serde_json::json;

#[allow(
    clippy::needless_pass_by_value,
    reason = "call sites pass fresh values"
)]
fn eval(src: &str, dot: Value) -> Result<Value, ExprError> {
    evaluate(
        src,
        &dot,
        &[
            ("context", json!({ "k": 1 })),
            ("workflow", json!({ "input": { "ask": "build it" } })),
        ],
    )
}

const VARS: &[&str] = &["context", "workflow"];

#[test]
fn common_builtins_are_available() {
    let cases = [
        (r#""abc\n" | rtrimstr("\n")"#, json!("abc")),
        (r#""abc" | ltrimstr("a")"#, json!("bc")),
        (r#""abc" | startswith("ab")"#, json!(true)),
        (r#""abc" | endswith("bc")"#, json!(true)),
        (r#""abc" | contains("b")"#, json!(true)),
        (r#"{"a": 1} | tojson"#, json!("{\"a\":1}")),
        ("[range(3)]", json!([0, 1, 2])),
        ("true | not", json!(false)),
        (r#""ABC" | ascii_downcase"#, json!("abc")),
        ("12 | tostring", json!("12")),
        (r#""12" | tonumber"#, json!(12)),
        (r#"{"b": 1, "a": 2} | keys"#, json!(["a", "b"])),
        (r#"{"a": 1} | has("a")"#, json!(true)),
        ("[1] | type", json!("array")),
    ];
    for (src, expected) in cases {
        assert_eq!(eval(src, Value::Null).unwrap(), expected, "{src}");
        assert!(check(src, VARS).is_ok(), "{src}");
    }
}

#[test]
fn classify_literal_and_expression() {
    assert_eq!(classify("plain text"), Ok(Classified::Literal));
    assert_eq!(classify(""), Ok(Classified::Literal));
    assert_eq!(classify("cost $5 and {}"), Ok(Classified::Literal));
    assert_eq!(classify("${ .a }"), Ok(Classified::Expression(".a")));
    assert_eq!(classify("  ${.a}\n "), Ok(Classified::Expression(".a")));
    assert_eq!(
        classify("${\n  .a\n  | .b\n}"),
        Ok(Classified::Expression(".a\n  | .b"))
    );
    assert_eq!(
        classify("${ \"a ${x}\" }"),
        Ok(Classified::Expression("\"a ${x}\""))
    );
}

#[test]
fn classify_rejects_embedded() {
    for s in ["Hello ${ .a }", "${ .a } tail", "${}", "x ${"] {
        match classify(s) {
            Err(ExprError::Embedded { text }) => assert_eq!(text, s),
            other => panic!("{s:?}: {other:?}"),
        }
    }
    let msg = classify("Hello ${ .a }").unwrap_err().to_string();
    assert!(msg.contains("${ \"text \\(.field)\" }"), "{msg}");
}

#[test]
fn evaluates_expressions() {
    assert_eq!(eval(".a.b", json!({"a": {"b": 7}})), Ok(json!(7)));
    assert_eq!(
        eval("$workflow.input.ask", json!(null)),
        Ok(json!("build it"))
    );
    assert_eq!(eval("$context.k", json!(null)), Ok(json!(1)));
    assert_eq!(
        eval(r#""Refine: \(.ask)""#, json!({"ask": "x"})),
        Ok(json!("Refine: x"))
    );
    assert_eq!(eval(r#".x // "none""#, json!({})), Ok(json!("none")));
    assert_eq!(
        eval(r#"if .n > 1 then "a" else "b" end"#, json!({"n": 2})),
        Ok(json!("a"))
    );
    assert_eq!(eval("[range(3)]", json!(null)), Ok(json!([0, 1, 2])));
    assert_eq!(
        eval("$context + { plan: . }", json!("p")),
        Ok(json!({"k": 1, "plan": "p"}))
    );
    assert_eq!(
        eval(".text | fromjson", json!({"text": "{\"a\":[1,2]}"})),
        Ok(json!({"a": [1, 2]}))
    );
    assert_eq!(eval("tojson", json!({"a": 1})), Ok(json!("{\"a\":1}")));
    assert_eq!(eval("length", json!([1, 2, 3])), Ok(json!(3)));
    assert_eq!(
        eval("[.[] | select(. > 1)]", json!([1, 2, 3])),
        Ok(json!([2, 3]))
    );
    assert_eq!(eval("map(. * 2)", json!([1, 2])), Ok(json!([2, 4])));
    assert_eq!(eval(r#"join(", ")"#, json!(["a", "b"])), Ok(json!("a, b")));
    assert_eq!(eval("split(\",\")", json!("a,b")), Ok(json!(["a", "b"])));
    assert_eq!(
        eval("keys | sort", json!({"b": 1, "a": 2})),
        Ok(json!(["a", "b"]))
    );
    assert_eq!(eval("tostring", json!(1.5)), Ok(json!("1.5")));
    assert_eq!(eval("@sh", json!("a b")), Ok(json!("'a b'")));
}

#[test]
fn error_and_empty_and_first_value() {
    match eval(r#"error("ask is required")"#, json!({})) {
        Err(ExprError::Eval { message, .. }) => assert_eq!(message, "ask is required"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        eval("empty", json!(null)),
        Err(ExprError::NoValue { .. })
    ));
    assert_eq!(eval(".a, .b", json!({"a": 1, "b": 2})), Ok(json!(1)));
}

#[test]
fn runtime_messages_do_not_carry_data() {
    let secret = "super-secret-token";
    for src in [
        ".a + 1",
        ".a | .b",
        ".a | .[0]",
        "fromjson",
        "tonumber",
        "tobytes",
    ] {
        let err = eval(src, json!({"a": secret}));
        let msg = err.unwrap_err().to_string();
        assert!(!msg.contains(secret), "{src}: {msg}");
    }
    let err = eval("fromjson", json!(secret)).unwrap_err().to_string();
    assert!(!err.contains(secret), "{err}");
}

#[test]
fn check_accepts_valid_and_rejects_invalid() {
    assert_eq!(check(".a | map(.b)", VARS), Ok(()));
    assert_eq!(check("$context | $workflow", VARS), Ok(()));
    assert_eq!(check("$context", &["$context"]), Ok(()));
    assert!(matches!(
        check(".a |", VARS),
        Err(ExprError::Compile { .. })
    ));
    assert!(matches!(check("(.a", VARS), Err(ExprError::Compile { .. })));
    let msg = check("no_such_fn(1)", VARS).unwrap_err().to_string();
    assert!(msg.contains("no_such_fn/1"), "{msg}");
    let msg = check("$secrets.x", VARS).unwrap_err().to_string();
    assert!(msg.contains("$secrets"), "{msg}");
}

#[test]
fn check_rejects_outside_world() {
    let cases = [
        "env",
        "$ENV",
        "$ENV.HOME",
        "now",
        "input",
        "inputs",
        "halt",
        "halt(1)",
        "halt_error",
        "halt_error(1)",
        "debug",
        "debug(\"x\")",
        "stderr",
        "localtime",
        "gmtime",
        "mktime",
        "strftime(\"%Y\")",
        "todate",
        "fromdate",
        "test(\"a\")",
        "sub(\"a\"; \"b\")",
        "sqrt",
        "include \"x\"; .",
        "import \"x\" as x; .",
        "import \"x\" as $x; .",
        "module {}; .",
    ];
    for src in cases {
        assert!(
            matches!(check(src, VARS), Err(ExprError::Compile { .. })),
            "{src} should not compile: {:?}",
            check(src, VARS)
        );
    }
}

#[test]
fn import_is_refused_after_comment_or_newline() {
    for src in [
        "# note\nimport \"x\" as $x; .",
        "\nimport \"x\" as $x; .",
        "# note\ninclude \"x\"; .",
        "\n\ninclude \"x\"; .",
    ] {
        assert!(
            matches!(check(src, VARS), Err(ExprError::Compile { .. })),
            "{src:?} should not compile: {:?}",
            check(src, VARS)
        );
    }
}

#[test]
fn empty_expression_body_is_refused() {
    for src in ["${ }", "${}"] {
        let result = classify(src).and_then(|c| match c {
            Classified::Expression(body) => check(body, VARS),
            Classified::Literal => Ok(()),
        });
        assert!(result.is_err(), "{src}: {result:?}");
    }
}

#[test]
fn variable_order_is_kept() {
    let out = evaluate(
        "[$a, $b, $c]",
        &json!(null),
        &[("a", json!(1)), ("b", json!(2)), ("c", json!(3))],
    );
    assert_eq!(out, Ok(json!([1, 2, 3])));
}

#[test]
fn numbers_round_trip() {
    let v = json!({"i": 3, "neg": -7, "f": 1.5, "big": 9_007_199_254_740_993_i64, "u": u64::MAX});
    assert_eq!(eval(".", v.clone()), Ok(v));
    assert_eq!(eval(".i + 1", json!({"i": 3})), Ok(json!(4)));
    assert_eq!(eval(".f", json!({"f": 1.5})), Ok(json!(1.5)));
}

#[test]
fn resolve_value_mixes_literals_and_expressions() {
    let value = json!({
        "prompt": "${ \"Refine: \\(.ask)\" }",
        "fixed": "just text",
        "n": 5,
        "flag": true,
        "none": null,
        "list": ["a", "${ .ask }", { "deep": "${ $workflow.input.ask }" }],
        "${ .ask }": "keys stay"
    });
    let out = resolve_value(
        &value,
        &json!({"ask": "x"}),
        &[("workflow", json!({"input": {"ask": "y"}}))],
    )
    .unwrap();
    assert_eq!(
        out,
        json!({
            "prompt": "Refine: x",
            "fixed": "just text",
            "n": 5,
            "flag": true,
            "none": null,
            "list": ["a", "x", { "deep": "y" }],
            "${ .ask }": "keys stay"
        })
    );
}

#[test]
fn resolve_and_check_value_report_errors() {
    let embedded = json!({"a": ["x", "Hi ${ .a }"]});
    assert!(matches!(
        check_value(&embedded, VARS),
        Err(ExprError::Embedded { .. })
    ));
    assert!(matches!(
        resolve_value(&embedded, &json!({}), &[]),
        Err(ExprError::Embedded { .. })
    ));
    let bad = json!({"a": {"b": "${ $secrets }"}});
    assert!(matches!(
        check_value(&bad, VARS),
        Err(ExprError::Compile { .. })
    ));
    assert_eq!(
        check_value(&json!({"a": ["${ .x }", 1, "t"]}), VARS),
        Ok(())
    );
}

fn cond(text: &str, dot: &Value) -> Result<bool, ExprError> {
    evaluate_condition(
        text,
        dot,
        &[
            ("context", json!({ "k": 1 })),
            ("task", json!({ "name": "t" })),
            ("workflow", json!({})),
        ],
    )
}

#[test]
fn condition_true_and_false() {
    assert_eq!(cond("${ .a == 1 }", &json!({"a": 1})), Ok(true));
    assert_eq!(cond("${ .a == 1 }", &json!({"a": 2})), Ok(false));
    assert_eq!(cond("${ $context.k == 1 }", &json!({})), Ok(true));
}

#[test]
fn condition_refuses_other_json_types() {
    let cases = [
        ("${ null }", "null"),
        ("${ \"yes\" }", "string"),
        ("${ 1 }", "number"),
        ("${ {} }", "object"),
        ("${ [] }", "array"),
    ];
    for (text, got) in cases {
        match cond(text, &json!({})) {
            Err(e @ ExprError::NotBoolean { .. }) => {
                assert!(
                    e.to_string()
                        .contains(&format!("must evaluate to true or false, got {got}")),
                    "{e}"
                );
            }
            other => panic!("{text}: {other:?}"),
        }
    }
}

#[test]
fn condition_with_no_value_is_an_error() {
    assert!(matches!(
        cond("${ empty }", &json!({})),
        Err(ExprError::NoValue { .. })
    ));
}

#[test]
fn condition_must_be_an_expression() {
    assert!(matches!(
        cond("true", &json!({})),
        Err(ExprError::NotAnExpression { .. })
    ));
    assert!(matches!(
        check_condition("true"),
        Err(ExprError::NotAnExpression { .. })
    ));
    assert_eq!(check_condition("${ .a }"), Ok(()));
}

#[test]
fn condition_site_has_no_input_variable() {
    assert!(matches!(
        check_condition("${ $input }"),
        Err(ExprError::Compile { .. })
    ));
    assert!(matches!(
        check_condition("${ $output }"),
        Err(ExprError::Compile { .. })
    ));
    assert_eq!(
        check_condition("${ [$context, $task, $workflow] | length == 3 }"),
        Ok(())
    );
}

#[test]
fn extra_variables_extend_a_site() {
    let extra = vec!["$round".to_owned(), "$index".to_owned()];
    assert_eq!(
        check_condition_in("${ $round == $index }", Site::LoopWhile, &extra),
        Ok(())
    );
    assert!(matches!(
        check_condition_in("${ $round }", Site::LoopWhile, &[]),
        Err(ExprError::Compile { .. })
    ));
    assert!(matches!(
        check_condition_in("${ $other }", Site::Condition, &extra),
        Err(ExprError::Compile { .. })
    ));
    assert_eq!(
        scoped_vars(Site::WorkflowInput, &extra),
        ["$workflow", "$round", "$index"]
    );
}
