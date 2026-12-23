use super::*;
use serde_json::json;

const MINIMAL: &str = include_str!("../../tests/fixtures/minimal.yaml");
const FULL: &str = include_str!("../../tests/fixtures/full.yaml");
const DATAFLOW: &str = include_str!("../../tests/fixtures/dataflow.yaml");

fn agent(prompt: &str) -> TaskKind {
    TaskKind::AgentSession(AgentSession {
        function_version: SemVer {
            major: 1,
            minor: 0,
            patch: 0,
        },
        agent: "a".into(),
        prompt: prompt.into(),
        cwd: "/work".into(),
        session: None,
        permissions: BTreeMap::new(),
        result: None,
    })
}

fn task(name: &str, kind: TaskKind) -> Task {
    Task {
        name: name.into(),
        condition: None,
        then: None,
        kind,
        input_from: None,
        output_as: None,
        export_as: None,
    }
}

/// A valid document with `do_body` (already indented under `do:`) as the task list.
fn doc(do_body: &str) -> String {
    format!(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: t\n  version: 0.1.0\ndo:\n{do_body}"
    )
}

/// One valid single-line task body, used to fill task lists in rejection tests.
const STEP: &str = "wait: PT1S";

fn err(yaml: &str) -> WorkflowError {
    parse_workflow(yaml).expect_err("document should be rejected")
}

fn outside_at(yaml: &str, want_path: &str) {
    match err(yaml) {
        WorkflowError::OutsideSubset { path, .. } => assert_eq!(path, want_path),
        other => panic!("expected OutsideSubset at {want_path}, got {other:?}"),
    }
}

fn wrong_type_at(yaml: &str, want_path: &str) {
    match err(yaml) {
        WorkflowError::WrongType { path, .. } => assert_eq!(path, want_path),
        other => panic!("expected WrongType at {want_path}, got {other:?}"),
    }
}

fn unknown_at(yaml: &str, want_path: &str) {
    match err(yaml) {
        WorkflowError::UnknownField { path, .. } => assert_eq!(path, want_path),
        other => panic!("expected UnknownField at {want_path}, got {other:?}"),
    }
}

fn invalid_at(yaml: &str, want_path: &str) {
    match err(yaml) {
        WorkflowError::InvalidValue { path, .. } => assert_eq!(path, want_path),
        other => panic!("expected InvalidValue at {want_path}, got {other:?}"),
    }
}

#[test]
fn minimal_two_step_workflow() {
    let wf = parse_workflow(MINIMAL).unwrap();
    assert_eq!(wf.document.name, "two-steps");
    assert_eq!(wf.document.dsl, "1.0.0");
    assert_eq!(wf.tasks.len(), 2);
    assert_eq!(wf.tasks[0].name, "plan");
    let TaskKind::AgentSession(second) = &wf.tasks[1].kind else {
        panic!("not an agent step")
    };
    assert_eq!(second.agent, "builder");
    assert_eq!(second.session.as_deref(), Some("plan"));
    assert!(second.permissions.is_empty());
}

// One long expected-model literal; splitting it would hide the whole-document comparison.
#[allow(clippy::too_many_lines)]
#[test]
fn full_workflow_parses_to_expected_model() {
    let wf = parse_workflow(FULL).unwrap();
    assert_eq!(wf.document.title.as_deref(), Some("Every construct"));
    let names: Vec<&str> = wf.tasks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "review",
            "gate",
            "pause",
            "short-pause",
            "group",
            "parallel",
            "each-file",
            "route",
            "retrying"
        ]
    );

    let review = &wf.tasks[0];
    assert_eq!(review.condition.as_deref(), Some("${ .needs_review }"));
    assert_eq!(review.then, Some(FlowDirective::Task("gate".into())));
    let TaskKind::AgentSession(call) = &review.kind else {
        panic!()
    };
    assert_eq!(
        call.function_version,
        SemVer {
            major: 1,
            minor: 2,
            patch: 3
        }
    );
    assert_eq!(
        call.permissions,
        BTreeMap::from([
            (PermissionKind::Read, PermissionAction::Allow),
            (PermissionKind::Edit, PermissionAction::Deny),
            (PermissionKind::Execute, PermissionAction::Ask),
        ])
    );

    assert_eq!(
        wf.tasks[1].kind,
        TaskKind::Listen(Listen {
            event_type: "example.com.approval".into()
        })
    );
    assert_eq!(
        wf.tasks[2].kind,
        TaskKind::Wait(Duration::Iso8601("PT30S".into()))
    );
    assert_eq!(
        wf.tasks[3].kind,
        TaskKind::Wait(Duration::Parts(DurationParts {
            minutes: Some(1),
            seconds: Some(5),
            ..Default::default()
        }))
    );
    assert_eq!(
        wf.tasks[4].kind,
        TaskKind::Do(vec![task("inner", agent("p"))])
    );
    assert_eq!(
        wf.tasks[5].kind,
        TaskKind::Fork(vec![
            task("left", agent("p")),
            task(
                "right",
                TaskKind::Wait(Duration::Parts(DurationParts {
                    seconds: Some(1),
                    ..Default::default()
                }))
            ),
        ])
    );
    assert_eq!(
        wf.tasks[6].kind,
        TaskKind::For(ForTask {
            each: "file".into(),
            in_: "${ .files }".into(),
            at: Some("idx".into()),
            while_: None,
            tasks: vec![task("check", agent("p"))],
        })
    );
    assert_eq!(
        wf.tasks[7].kind,
        TaskKind::Switch(vec![
            SwitchCase {
                name: "failed".into(),
                when: Some("${ .failed }".into()),
                then: FlowDirective::Task("retrying".into()),
            },
            SwitchCase {
                name: "other".into(),
                when: None,
                then: FlowDirective::Continue
            },
        ])
    );
    let retrying = &wf.tasks[8];
    assert_eq!(retrying.then, Some(FlowDirective::Exit));
    assert_eq!(
        retrying.kind,
        TaskKind::Try(TryTask {
            tasks: vec![task("flaky", agent("p"))],
            catch: Catch {
                retry: Some(Retry {
                    attempts: 3,
                    delay: Some(Duration::Iso8601("PT5S".into()))
                }),
                tasks: Some(vec![task(
                    "give-up",
                    TaskKind::Wait(Duration::Parts(DurationParts {
                        milliseconds: Some(10),
                        ..Default::default()
                    }))
                )]),
            },
        })
    );
}

#[test]
fn model_serializes_to_json() {
    let wf = parse_workflow(MINIMAL).unwrap();
    let json = serde_json::to_value(&wf).unwrap();
    assert_eq!(json["document"]["name"], "two-steps");
    assert_eq!(json["tasks"][0]["name"], "plan");
}

/// The event log compares this JSON on resume: a workflow without data-flow keys must keep
/// serialising exactly like this.
#[test]
fn workflow_without_data_flow_keys_serializes_unchanged() {
    let wf = parse_workflow(MINIMAL).unwrap();
    let json = serde_json::to_string(&wf).unwrap();
    assert_eq!(
        json,
        r#"{"document":{"dsl":"1.0.0","namespace":"example","name":"two-steps","version":"0.1.0","title":null,"summary":null},"tasks":[{"name":"plan","condition":null,"then":null,"kind":{"AgentSession":{"function_version":{"major":1,"minor":0,"patch":0},"agent":"planner","prompt":"Write a plan for the task.","cwd":"/work","session":null,"permissions":{}}}},{"name":"build","condition":null,"then":null,"kind":{"AgentSession":{"function_version":{"major":1,"minor":0,"patch":0},"agent":"builder","prompt":"Carry out the plan.","cwd":"/work","session":"plan","permissions":{}}}}]}"#
    );
}

#[test]
fn yaml_one_dot_two_booleans_stay_strings() {
    let yaml = MINIMAL
        .replace("agent: planner", "agent: no")
        .replace("agent: builder", "agent: on");
    let wf = parse_workflow(&yaml).unwrap();
    let TaskKind::AgentSession(a) = &wf.tasks[0].kind else {
        panic!()
    };
    assert_eq!(a.agent, "no");
}

#[test]
fn yaml_syntax_error_keeps_location() {
    match err("document: [1\ndo: 2\n") {
        WorkflowError::Yaml { line, column, .. } => {
            assert_eq!(line, Some(2));
            assert!(column.is_some());
        }
        other => panic!("expected Yaml error, got {other:?}"),
    }
}

#[test]
fn duplicate_yaml_key_is_rejected() {
    match err(&doc(&format!(
        "  - a:\n      {STEP}\n      then: end\n      then: exit\n"
    ))) {
        WorkflowError::Yaml { message, line, .. } => {
            assert!(message.contains("duplicate"), "{message}");
            assert!(line.is_some());
        }
        other => panic!("expected Yaml error, got {other:?}"),
    }
}

#[test]
fn top_level_excluded_constructs() {
    for key in ["use", "schedule", "timeout"] {
        let yaml = format!("{}{key}: {{}}\n", doc(&format!("  - a:\n      {STEP}\n")));
        outside_at(&yaml, &format!("/{key}"));
    }
}

#[test]
fn excluded_task_kinds() {
    for kind in ["emit", "raise"] {
        let yaml = doc(&format!("  - a:\n      {kind}: {{}}\n"));
        outside_at(&yaml, &format!("/do/0/a/{kind}"));
    }
}

#[test]
fn excluded_common_task_fields() {
    for field in ["timeout", "metadata"] {
        let yaml = doc(&format!("  - a:\n      {STEP}\n      {field}: {{}}\n"));
        outside_at(&yaml, &format!("/do/0/a/{field}"));
    }
}

#[test]
fn an_agent_step_has_no_sandbox_profile_key() {
    let yaml = doc(&format!(
        "  - a:\n      {STEP}\n      metadata: {{ profile: forge-git }}\n"
    ));
    outside_at(&yaml, "/do/0/a/metadata");
}

#[test]
fn non_agent_calls_are_outside_the_subset() {
    for call in [
        "http",
        "grpc",
        "openapi",
        "asyncapi",
        "my-function:1.0.0@default",
    ] {
        let yaml = doc(&format!("  - a:\n      call: {call}\n      with: {{}}\n"));
        match err(&yaml) {
            WorkflowError::OutsideSubset { path, construct } => {
                assert_eq!(path, "/do/0/a/call");
                assert!(construct.contains(call), "{construct}");
            }
            other => panic!("expected OutsideSubset, got {other:?}"),
        }
    }
}

#[test]
fn bad_agent_session_call_names() {
    for call in [
        "agent-session",
        "agent-session:1.0@default",
        "agent-session:1.0.0",
        "agent-session:1.0.0@other",
        "agent-session:x.y.z@default",
    ] {
        let yaml = doc(&format!(
            "  - a:\n      call: {call}\n      with: {{ agent: a, prompt: p, cwd: /work }}\n"
        ));
        invalid_at(&yaml, "/do/0/a/call");
    }
}

#[test]
fn excluded_fork_and_catch_fields() {
    let yaml = doc(&format!(
        "  - a:\n      fork:\n        compete: true\n        branches:\n          - b:\n              {STEP}\n"
    ));
    outside_at(&yaml, "/do/0/a/fork/compete");

    let yaml = doc(&format!(
        "  - a:\n      try:\n        - b:\n            {STEP}\n      catch:\n        errors: {{}}\n"
    ));
    outside_at(&yaml, "/do/0/a/catch/errors");
}

#[test]
fn unknown_fields_name_their_path() {
    let top = format!("{}extra: 1\n", doc(&format!("  - a:\n      {STEP}\n")));
    unknown_at(&top, "/extra");
    unknown_at(
        &doc(&format!("  - a:\n      {STEP}\n      bogus: 1\n")),
        "/do/0/a/bogus",
    );
    unknown_at(
        &doc(
            "  - a:\n      call: agent-session:1.0.0@default\n      with: { agent: a, prompt: p, cwd: /work, model: x }\n",
        ),
        "/do/0/a/with/model",
    );
    let doc_field =
        "document:\n  dsl: 1.0.0\n  namespace: e\n  name: n\n  version: 1\n  owner: me\ndo: []\n";
    unknown_at(doc_field, "/document/owner");
}

#[test]
fn missing_required_fields() {
    let yaml = doc(
        "  - a:\n      call: agent-session:1.0.0@default\n      with: { agent: a, cwd: /work }\n",
    );
    assert_eq!(
        err(&yaml),
        WorkflowError::MissingField {
            path: "/do/0/a/with".into(),
            field: "prompt".into()
        }
    );
    let no_do = "document: { dsl: 1.0.0, namespace: e, name: n, version: v }\n";
    assert_eq!(
        err(no_do),
        WorkflowError::MissingField {
            path: String::new(),
            field: "do".into()
        }
    );
    let no_with = doc("  - a:\n      call: agent-session:1.0.0@default\n");
    assert_eq!(
        err(&no_with),
        WorkflowError::MissingField {
            path: "/do/0/a".into(),
            field: "with".into()
        }
    );
}

#[test]
fn wrong_types() {
    let yaml = doc(
        "  - a:\n      call: agent-session:1.0.0@default\n      with: { agent: a, prompt: 5, cwd: /work }\n",
    );
    assert_eq!(
        err(&yaml),
        WorkflowError::WrongType {
            path: "/do/0/a/with/prompt".into(),
            expected: "a string".into(),
            found: "a number".into()
        }
    );
    let not_list = "document: { dsl: 1.0.0, namespace: e, name: n, version: v }\ndo: 3\n";
    assert!(matches!(err(not_list), WorkflowError::WrongType { path, .. } if path == "/do"));
}

#[test]
fn empty_do_is_rejected() {
    let yaml = "document: { dsl: 1.0.0, namespace: e, name: n, version: v }\ndo: []\n";
    invalid_at(yaml, "/do");
    invalid_at(&doc("  - a:\n      do: []\n"), "/do/0/a/do");
}

#[test]
fn bad_dsl_version() {
    for dsl in ["2.0.0", "1.0", "latest", "0.8.0"] {
        let yaml = format!(
            "document: {{ dsl: '{dsl}', namespace: e, name: n, version: v }}\ndo:\n  - a:\n      {STEP}\n"
        );
        invalid_at(&yaml, "/document/dsl");
    }
}

#[test]
fn bad_then_target() {
    invalid_at(
        &doc(&format!("  - a:\n      {STEP}\n      then: nowhere\n")),
        "/do/0/a/then",
    );
    let switch = "  - s:\n      switch:\n        - c:\n            then: nowhere\n";
    invalid_at(&doc(switch), "/do/0/s/switch/0/c/then");
}

#[test]
fn then_target_must_be_in_the_same_list() {
    // `outer` exists in the top-level list but not in the nested one.
    let yaml = doc(&format!(
        "  - outer:\n      {STEP}\n  - g:\n      do:\n        - inner:\n            {STEP}\n            then: outer\n"
    ));
    invalid_at(&yaml, "/do/1/g/do/0/inner/then");
}

#[test]
fn duplicate_task_name() {
    let yaml = doc(&format!("  - a:\n      {STEP}\n  - a:\n      {STEP}\n"));
    assert_eq!(
        err(&yaml),
        WorkflowError::DuplicateName {
            path: "/do/1/a".into(),
            name: "a".into()
        }
    );
}

#[test]
fn same_name_in_different_lists_is_fine() {
    let yaml = doc(&format!(
        "  - a:\n      do:\n        - a:\n            {STEP}\n"
    ));
    assert!(parse_workflow(&yaml).is_ok());
}

#[test]
fn permissions_are_validated() {
    let with = |perm: &str| {
        doc(&format!(
            "  - a:\n      call: agent-session:1.0.0@default\n      with:\n        agent: a\n        prompt: p\n        cwd: /work\n        permissions: {{ {perm} }}\n"
        ))
    };
    invalid_at(
        &with("teleport: allow"),
        "/do/0/a/with/permissions/teleport",
    );
    invalid_at(&with("edit: maybe"), "/do/0/a/with/permissions/edit");
    assert!(parse_workflow(&with("edit: deny, other: allow")).is_ok());
}

#[test]
fn task_shape_errors() {
    invalid_at(&doc("  - a: {}\n"), "/do/0/a");
    invalid_at(&doc("  - { a: {wait: PT1S}, b: {wait: PT1S} }\n"), "/do/0");
    invalid_at(
        &doc("  - a:\n      call: agent-session:1.0.0@default\n      wait: PT1S\n"),
        "/do/0/a",
    );
}

#[test]
fn durations_are_validated() {
    invalid_at(&doc("  - a:\n      wait: 5 minutes\n"), "/do/0/a/wait");
    invalid_at(
        &doc("  - a:\n      wait: { seconds: -1 }\n"),
        "/do/0/a/wait/seconds",
    );
    invalid_at(&doc("  - a:\n      wait: {}\n"), "/do/0/a/wait");
    unknown_at(
        &doc("  - a:\n      wait: { weeks: 1 }\n"),
        "/do/0/a/wait/weeks",
    );
}

#[test]
fn iso_durations_follow_the_grammar() {
    for good in ["P1D", "PT30S", "P1DT2H", "PT0.5S", "P1Y2M3W4DT5H6M7.5S"] {
        let wf = parse_workflow(&doc(&format!("  - a:\n      wait: {good}\n"))).unwrap();
        assert_eq!(
            wf.tasks[0].kind,
            TaskKind::Wait(Duration::Iso8601(good.to_owned()))
        );
    }
    for bad in [
        "Pnonsense",
        "P1X",
        "P",
        "PT",
        "P1S",
        "PT1H1H",
        "P1D1Y",
        "PT1.H",
        "P1.5D",
        "PT1",
        "P1DT",
        "PT1S1M",
        "P-1D",
    ] {
        invalid_at(
            &doc(&format!("  - a:\n      wait: {bad}\n")),
            "/do/0/a/wait",
        );
    }
}

#[test]
fn semver_rejects_leading_zeros() {
    assert!(parse_semver("0.0.0").is_some());
    assert!(parse_semver("1.10.0").is_some());
    assert!(parse_semver("01.0.0").is_none());
    assert!(parse_semver("1.00.0").is_none());
    assert!(!is_dsl_1x("01.0.0"));
}

#[test]
fn dsl_suffixes_are_validated() {
    for good in ["1.0.0", "1.0.0-rc.1", "1.0.0+build-5", "1.0.0-a.b+c.d"] {
        assert!(is_dsl_1x(good), "{good}");
    }
    for bad in [
        "1.0.0-",
        "1.0.0+",
        "1.0.0+!!",
        "1.0.0-a..b",
        "1.0.0-a_b",
        "2.0.0-rc",
    ] {
        assert!(!is_dsl_1x(bad), "{bad}");
    }
}

#[test]
fn try_and_listen_restrictions() {
    let body = format!("        - b:\n            {STEP}\n");
    let retry = |count: &str| {
        doc(&format!(
            "  - a:\n      try:\n{body}      catch:\n        retry:\n          limit:\n            attempt:\n              count: {count}\n"
        ))
    };
    invalid_at(&retry("0"), "/do/0/a/catch/retry/limit/attempt/count");
    assert!(parse_workflow(&retry("2")).is_ok());
    invalid_at(
        &doc(&format!("  - a:\n      try:\n{body}      catch: {{}}\n")),
        "/do/0/a/catch",
    );
    outside_at(
        &doc("  - a:\n      listen:\n        to:\n          any: []\n"),
        "/do/0/a/listen/to/any",
    );
}

// ---- data flow and expressions ----

const AGENT_TASK: &str = "  - a:
      call: agent-session:1.0.0@default
      with:
        agent: x
        cwd: /w
";

/// An agent task whose `with` carries `prompt` and `extra` (already indented), plus task-level
/// lines in `task_extra`.
fn agent_doc(prompt: &str, with_extra: &str, task_extra: &str) -> String {
    doc(&format!(
        "{AGENT_TASK}        prompt: {prompt}\n{with_extra}{task_extra}"
    ))
}

fn bad_expression(yaml: &str) -> (String, String, String, crate::expr::ExprError) {
    match err(yaml) {
        WorkflowError::BadExpression {
            path,
            owner,
            field,
            source,
        } => (path, owner, field, *source),
        other => panic!("expected BadExpression, got {other:?}"),
    }
}

#[test]
fn dataflow_fixture_parses() {
    let wf = parse_workflow(DATAFLOW).unwrap();
    assert!(wf.input_from.is_some());
    assert_eq!(
        wf.output_as,
        Some(json!("${ { title: $context.plan.title, summary: .text } }"))
    );
    let plan = &wf.tasks[0];
    assert_eq!(
        plan.export_as,
        Some(json!("${ $context + { plan: .json } }"))
    );
    let TaskKind::AgentSession(a) = &plan.kind else {
        panic!()
    };
    assert_eq!(a.result, Some(ResultFormat::Json));
    assert_eq!(a.prompt, "${ \"Plan this: \\($workflow.input.ask)\" }");
    assert_eq!(wf.tasks[1].export_as, None);
}

#[test]
fn data_flow_object_forms_and_string_forms() {
    let yaml = agent_doc(
        "hi",
        "",
        "      input:\n        from: '${ .x }'\n      output:\n        as:\n          a: '${ .text }'\n          b: [ '${ $input }', literal ]\n      export:\n        as:\n          out: '${ $output.text }'\n",
    );
    let wf = parse_workflow(&yaml).unwrap();
    let t = &wf.tasks[0];
    assert_eq!(t.input_from, Some(json!("${ .x }")));
    assert_eq!(
        t.output_as,
        Some(json!({"a": "${ .text }", "b": ["${ $input }", "literal"]}))
    );
    assert_eq!(t.export_as, Some(json!({"out": "${ $output.text }"})));
}

#[test]
fn data_flow_keys_on_any_task_kind() {
    let yaml = doc(&format!(
        "  - a:\n      {STEP}\n      export:\n        as: '${{ $context }}'\n"
    ));
    assert!(parse_workflow(&yaml).unwrap().tasks[0].export_as.is_some());
}

#[test]
fn workflow_level_input_and_output() {
    let yaml = format!(
        "{}input:\n  from: '${{ $workflow.input }}'\noutput:\n  as: '${{ $context }}'\n",
        doc(&format!("  - a:\n      {STEP}\n"))
    );
    let wf = parse_workflow(&yaml).unwrap();
    assert_eq!(wf.input_from, Some(json!("${ $workflow.input }")));
    assert_eq!(wf.output_as, Some(json!("${ $context }")));
}

#[test]
fn prompt_and_cwd_may_be_expressions() {
    let yaml = doc("  - a:
      call: agent-session:1.0.0@default
      with:
        agent: x
        prompt: '${ \"p \\($input.ask)\" }'
        cwd: '${ $context.dir }'
        result: json
");
    let wf = parse_workflow(&yaml).unwrap();
    let TaskKind::AgentSession(a) = &wf.tasks[0].kind else {
        panic!()
    };
    assert_eq!(a.prompt, "${ \"p \\($input.ask)\" }");
    assert_eq!(a.cwd, "${ $context.dir }");
    assert_eq!(a.result, Some(ResultFormat::Json));
}

#[test]
fn schema_under_data_flow_keys_is_outside_the_subset() {
    let top = format!(
        "{}input:\n  schema: {{}}\n",
        doc(&format!("  - a:\n      {STEP}\n"))
    );
    outside_at(&top, "/input/schema");
    let task = doc(&format!(
        "  - a:\n      {STEP}\n      output:\n        schema: {{}}\n"
    ));
    outside_at(&task, "/do/0/a/output/schema");
}

#[test]
fn other_keys_under_data_flow_are_unknown() {
    let yaml = doc(&format!(
        "  - a:\n      {STEP}\n      export:\n        from: x\n"
    ));
    unknown_at(&yaml, "/do/0/a/export/from");
    let yaml = doc(&format!(
        "  - a:\n      {STEP}\n      input:\n        as: x\n"
    ));
    unknown_at(&yaml, "/do/0/a/input/as");
}

#[test]
fn bare_string_data_flow_value_is_refused() {
    let yaml = doc(&format!(
        "  - a:\n      {STEP}\n      output:\n        as: plain text\n"
    ));
    invalid_at(&yaml, "/do/0/a/output/as");
}

#[test]
fn scalar_data_flow_value_is_refused() {
    let yaml = doc(&format!(
        "  - a:\n      {STEP}\n      output:\n        as: 3\n"
    ));
    assert!(matches!(err(&yaml), WorkflowError::WrongType { .. }));
}

#[test]
fn embedded_expression_is_refused() {
    let yaml = agent_doc("'Refine: ${ .ask }'", "", "");
    let (path, owner, field, source) = bad_expression(&yaml);
    assert_eq!(path, "/do/0/a/with/prompt");
    assert_eq!(owner, "a");
    assert_eq!(field, "with.prompt");
    assert!(matches!(source, crate::expr::ExprError::Embedded { .. }));
    let yaml = agent_doc("hi", "        cwd2: x\n", "");
    unknown_at(&yaml, "/do/0/a/with/cwd2");
    // embedded inside a mapping value
    let yaml = agent_doc(
        "hi",
        "",
        "      output:\n        as:\n          k: 'x ${ .a }'\n",
    );
    let (_, _, field, source) = bad_expression(&yaml);
    assert_eq!(field, "output.as");
    assert!(matches!(source, crate::expr::ExprError::Embedded { .. }));
}

#[test]
fn expression_syntax_error_is_refused() {
    let yaml = agent_doc("'${ .a | }'", "", "");
    let (_, _, _, source) = bad_expression(&yaml);
    assert!(matches!(source, crate::expr::ExprError::Compile { .. }));
}

#[test]
fn unknown_function_is_refused() {
    let yaml = agent_doc("'${ no_such_function }'", "", "");
    let (_, _, _, source) = bad_expression(&yaml);
    assert!(source.to_string().contains("no_such_function"), "{source}");
}

#[test]
fn secrets_are_not_available_in_a_prompt() {
    let yaml = agent_doc("'${ $secrets.token }'", "", "");
    let (_, _, field, source) = bad_expression(&yaml);
    assert_eq!(field, "with.prompt");
    assert!(source.to_string().contains("secrets"), "{source}");
}

#[test]
fn variables_follow_the_site() {
    // `$output` only in export.as
    let yaml = agent_doc("hi", "", "      output:\n        as: '${ $output }'\n");
    let (_, _, field, _) = bad_expression(&yaml);
    assert_eq!(field, "output.as");
    let yaml = agent_doc("hi", "", "      export:\n        as: '${ $output }'\n");
    assert!(parse_workflow(&yaml).is_ok());
    // `$input` is not available in the workflow's input.from
    let yaml = format!(
        "{}input:\n  from: '${{ $input }}'\n",
        doc(&format!("  - a:\n      {STEP}\n"))
    );
    let (_, owner, field, _) = bad_expression(&yaml);
    assert_eq!((owner.as_str(), field.as_str()), ("workflow", "input.from"));
    // `$context` and `$input` are not available in a task's input.from; `$input` is
    // not either in the workflow's output.as
    let yaml = agent_doc("hi", "", "      input:\n        from: '${ $input }'\n");
    assert_eq!(bad_expression(&yaml).2, "input.from");
    let yaml = format!(
        "{}output:\n  as: '${{ $input }}'\n",
        doc(&format!("  - a:\n      {STEP}\n"))
    );
    assert_eq!(bad_expression(&yaml).2, "output.as");
}

#[test]
fn agent_session_and_permissions_must_be_literals() {
    let yaml = doc("  - a:
      call: agent-session:1.0.0@default
      with:
        agent: '${ .x }'
        prompt: hi
        cwd: /w
");
    invalid_at(&yaml, "/do/0/a/with/agent");
    let yaml = agent_doc("hi", "        session: '${ .s }'\n", "");
    invalid_at(&yaml, "/do/0/a/with/session");
    let yaml = agent_doc(
        "hi",
        "        permissions:\n          read: '${ .p }'\n",
        "",
    );
    invalid_at(&yaml, "/do/0/a/with/permissions/read");
}

#[test]
fn unknown_result_format_is_refused() {
    let yaml = agent_doc("hi", "        result: yaml\n", "");
    invalid_at(&yaml, "/do/0/a/with/result");
}

#[test]
fn task_condition_is_stored_as_written() {
    let yaml = doc(&format!("  - a:\n      {STEP}\n      if: ${{ .go }}\n"));
    let wf = parse_workflow(&yaml).unwrap();
    assert_eq!(wf.tasks[0].condition.as_deref(), Some("${ .go }"));
}

#[test]
fn set_with_an_object() {
    let yaml = doc("  - s:\n      set:\n        a: '${ $input }'\n        b: [1, literal]\n");
    let wf = parse_workflow(&yaml).unwrap();
    assert_eq!(
        wf.tasks[0].kind,
        TaskKind::Set(json!({"a": "${ $input }", "b": [1, "literal"]}))
    );
}

#[test]
fn set_with_an_expression_string() {
    let yaml = doc("  - s:\n      set: '${ { n: 1 } }'\n");
    let wf = parse_workflow(&yaml).unwrap();
    assert_eq!(wf.tasks[0].kind, TaskKind::Set(json!("${ { n: 1 } }")));
}

#[test]
fn set_with_a_bad_shape() {
    invalid_at(&doc("  - s:\n      set: plain\n"), "/do/0/s/set");
    assert!(matches!(
        err(&doc("  - s:\n      set: 3\n")),
        WorkflowError::WrongType { .. }
    ));
    let (path, _, _, _) = bad_expression(&doc("  - s:\n      set:\n        a: '${ $secrets }'\n"));
    assert_eq!(path, "/do/0/s/set");
}

#[test]
fn if_with_a_bad_expression() {
    let (path, owner, field, _) =
        bad_expression(&doc("  - s:\n      wait: PT1S\n      if: '${ ( }'\n"));
    assert_eq!(
        (path.as_str(), owner.as_str(), field.as_str()),
        ("/do/0/s/if", "s", "if")
    );
}

#[test]
fn if_must_be_an_expression() {
    let (path, _, _, e) = bad_expression(&doc("  - s:\n      wait: PT1S\n      if: 'true'\n"));
    assert_eq!(path, "/do/0/s/if");
    assert!(matches!(e, crate::expr::ExprError::NotAnExpression { .. }));
}

#[test]
fn a_yaml_boolean_or_a_plain_string_is_not_an_if() {
    let (path, _, _, e) = bad_expression(&doc("  - s:\n      wait: PT1S\n      if: \"false\"\n"));
    assert_eq!(path, "/do/0/s/if");
    assert!(matches!(e, crate::expr::ExprError::NotAnExpression { .. }));
    let yaml = doc("  - s:\n      wait: PT1S\n      if: true\n");
    let e = err(&yaml);
    assert!(
        matches!(&e, WorkflowError::WrongType { path, .. } if path == "/do/0/s/if"),
        "{e:?}"
    );
}

#[test]
fn if_cannot_use_the_input_variable() {
    let (_, _, _, e) = bad_expression(&doc("  - s:\n      wait: PT1S\n      if: '${ $input }'\n"));
    assert!(matches!(e, crate::expr::ExprError::Compile { .. }));
}

#[test]
fn when_with_an_undeclared_variable() {
    let yaml = doc(
        "  - s:\n      switch:\n        - c:\n            when: '${ $output }'\n            then: end\n",
    );
    let (path, _, field, _) = bad_expression(&yaml);
    assert_eq!(
        (path.as_str(), field.as_str()),
        ("/do/0/s/switch/0/c/when", "when")
    );
}

#[test]
fn when_and_if_valid() {
    let yaml = doc(
        "  - s:\n      if: '${ $context.k == 1 }'\n      switch:\n        - c:\n            when: '${ .a }'\n            then: end\n        - d:\n            then: exit\n",
    );
    parse_workflow(&yaml).unwrap();
}

#[test]
fn two_default_cases_are_refused() {
    let yaml = doc(
        "  - s:\n      switch:\n        - a:\n            then: end\n        - b:\n            then: exit\n",
    );
    invalid_at(&yaml, "/do/0/s/switch/1/b");
}

/// A `for` task `a` with `for_spec` (inline mapping), an optional `while` line and a body task
/// `b` whose extra lines are `body_extra`.
fn for_doc(for_spec: &str, while_line: &str, body: &str) -> String {
    doc(&format!(
        "  - a:\n      for: {for_spec}\n{while_line}      do:\n        - b:\n            {body}\n"
    ))
}

fn for_task_of(wf: &Workflow) -> &ForTask {
    match &wf.tasks[0].kind {
        TaskKind::For(f) => f,
        other => panic!("expected for, got {other:?}"),
    }
}

#[test]
fn while_parses_into_the_for_task() {
    let yaml = for_doc(
        "{ each: x, in: '${ .items }' }",
        "      while: ${ $x != null and $index < 3 and $context != null }\n",
        STEP,
    );
    let wf = parse_workflow(&yaml).unwrap();
    let f = for_task_of(&wf);
    assert_eq!(
        f.while_.as_deref(),
        Some("${ $x != null and $index < 3 and $context != null }")
    );
    assert_eq!(f.at_name(), "index");
    let wf = parse_workflow(&for_doc("{ each: x, in: '${ .y }' }", "", STEP)).unwrap();
    assert_eq!(for_task_of(&wf).while_, None);
}

#[test]
fn broken_while_is_refused() {
    let broken = |cond: &str| {
        let yaml = for_doc(
            "{ each: x, in: '${ .y }' }",
            &format!("      while: {cond}\n"),
            STEP,
        );
        bad_expression(&yaml)
    };
    let (path, owner, field, _) = broken("'${ .x | }'");
    assert_eq!(
        (path.as_str(), owner.as_str(), field.as_str()),
        ("/do/0/a/while", "a", "while")
    );
    // not a `${ }` expression
    assert!(matches!(
        broken("'true'").3,
        crate::expr::ExprError::NotAnExpression { .. }
    ));
    // unknown variable, and `$output` is not in scope in a `while`
    assert!(broken("'${ $nope }'").3.to_string().contains("nope"));
    assert!(broken("'${ $output }'").3.to_string().contains("output"));
    // the `each` name is not visible in the `for`'s own `if`
    let yaml = for_doc("{ each: x, in: '${ .y }' }", "      if: ${ $x }\n", STEP);
    assert_eq!(bad_expression(&yaml).2, "if");
}

#[test]
fn loop_variables_are_known_in_the_body_at_any_depth() {
    let body = "{ set: { v: '${ [$x, $i] }' }, if: '${ $x != null }', input: { from: '${ $i }' } }";
    let yaml = for_doc(
        "{ each: x, in: '${ .y }', at: i }",
        "      while: ${ $i < 2 }\n",
        body,
    );
    assert!(parse_workflow(&yaml).is_ok(), "{:?}", parse_workflow(&yaml));
    // default index name
    let yaml = for_doc(
        "{ each: x, in: '${ .y }' }",
        "",
        "{ set: { v: '${ $index }' } }",
    );
    assert!(parse_workflow(&yaml).is_ok());
    // two levels down, in a prompt too
    let yaml = doc("  - a:
      for: { each: x, in: '${ .y }' }
      do:
        - n:
            do:
              - c:
                  call: agent-session:1.0.0@default
                  with:
                    agent: a
                    prompt: '${ $x }'
                    cwd: /w
");
    assert!(parse_workflow(&yaml).is_ok());
}

#[test]
fn unknown_variable_in_a_loop_is_still_refused() {
    let yaml = for_doc(
        "{ each: x, in: '${ .y }' }",
        "",
        "{ set: { v: '${ $nope }' } }",
    );
    assert!(bad_expression(&yaml).3.to_string().contains("nope"));
    // loop variables do not leak past the loop
    let yaml = doc(&format!(
        "  - a:\n      for: {{ each: x, in: '${{ .y }}' }}\n      do:\n        - b:\n            {STEP}\n  - c:\n      set: {{ v: '${{ $x }}' }}\n"
    ));
    assert!(bad_expression(&yaml).3.to_string().contains('x'));
}

#[test]
fn inner_loops_may_shadow_outer_ones() {
    let yaml = doc("  - a:
      for: { each: x, in: '${ .y }', at: i }
      do:
        - b:
            for: { each: x, in: '${ .z }', at: i }
            while: ${ $x != $i }
            do:
              - c:
                  set: { v: '${ [$x, $i] }' }
");
    assert!(parse_workflow(&yaml).is_ok());
    // an outer name stays visible in the inner loop
    let yaml = doc("  - a:
      for: { each: x, in: '${ .y }' }
      do:
        - b:
            for: { each: w, in: '${ .y }' }
            do:
              - c:
                  set: { v: '${ [$x, $w, $index] }' }
");
    assert!(parse_workflow(&yaml).is_ok());
}

#[test]
fn loop_names_must_not_clash() {
    for builtin in ["context", "input", "output", "task", "workflow", "error"] {
        for spec in [
            format!("{{ each: {builtin}, in: '${{ .y }}' }}"),
            format!("{{ each: x, in: '${{ .y }}', at: {builtin} }}"),
        ] {
            match err(&for_doc(&spec, "", STEP)) {
                WorkflowError::LoopVariable {
                    path, task, name, ..
                } => {
                    assert_eq!((task.as_str(), name.as_str()), ("a", builtin));
                    assert!(path.starts_with("/do/0/a/for/"), "{path}");
                }
                other => panic!("expected LoopVariable for {builtin}, got {other:?}"),
            }
        }
    }
    match err(&for_doc("{ each: x, in: '${ .y }', at: x }", "", STEP)) {
        WorkflowError::LoopVariable { path, name, .. } => {
            assert_eq!((path.as_str(), name.as_str()), ("/do/0/a/for/at", "x"));
        }
        other => panic!("expected LoopVariable, got {other:?}"),
    }
    // each == the default `index`
    assert!(matches!(
        err(&for_doc("{ each: index, in: '${ .y }' }", "", STEP)),
        WorkflowError::LoopVariable { .. }
    ));
}

#[test]
fn error_is_known_inside_catch_do_only() {
    let handler = |inner: &str| {
        doc(&format!(
            "  - t:\n      try:\n        - b:\n            {STEP}\n      catch:\n        do:\n          - h:\n              {inner}\n"
        ))
    };
    assert!(parse_workflow(&handler("set: { e: '${ $error.detail }' }")).is_ok());
    // any depth
    let yaml = doc(&format!(
        "  - t:
      try:
        - b:
            {STEP}
      catch:
        do:
          - h:
              do:
                - i:
                    set: {{ e: '${{ $error }}' }}
"
    ));
    assert!(parse_workflow(&yaml).is_ok());
    // not in the guarded list
    let yaml = doc("  - t:
      try:
        - b:
            set: { e: '${ $error }' }
      catch:
        retry: { limit: { attempt: { count: 1 } } }
");
    assert!(bad_expression(&yaml).3.to_string().contains("error"));
    // not after the try
    let yaml = doc(&format!(
        "  - t:\n      try:\n        - b:\n            {STEP}\n      catch:\n        retry: {{ limit: {{ attempt: {{ count: 1 }} }} }}\n  - n:\n      set: {{ e: '${{ $error }}' }}\n"
    ));
    assert!(bad_expression(&yaml).3.to_string().contains("error"));
}

#[test]
fn loop_names_must_be_plain_identifiers() {
    for bad in ["a b", "a-b", "1a", "$a", "a.b", " a", "é"] {
        for spec in [
            format!("{{ each: '{bad}', in: '${{ .y }}' }}"),
            format!("{{ each: x, in: '${{ .y }}', at: '{bad}' }}"),
        ] {
            match err(&for_doc(&spec, "", STEP)) {
                WorkflowError::LoopVariable { name, reason, .. } => {
                    assert_eq!(name, bad);
                    assert!(reason.contains("identifier"), "{reason}");
                }
                other => panic!("expected LoopVariable for {bad:?}, got {other:?}"),
            }
        }
    }
    for good in ["a", "_", "_a1", "Round_2"] {
        let spec = format!("{{ each: {good}, in: '${{ .y }}', at: pos }}");
        assert!(parse_workflow(&for_doc(&spec, "", STEP)).is_ok(), "{good}");
    }
}

#[test]
fn an_empty_loop_name_is_refused() {
    for spec in [
        "{ each: '', in: '${ .y }' }",
        "{ each: x, in: '${ .y }', at: '' }",
    ] {
        assert!(parse_workflow(&for_doc(spec, "", STEP)).is_err(), "{spec}");
    }
}

// ---- run: shell ----

/// A document with one task `a`; `body` lines are its keys.
fn run_doc(body: &str) -> String {
    let mut yaml = String::from("  - a:\n");
    for line in body.lines() {
        yaml.push_str("      ");
        yaml.push_str(line);
        yaml.push('\n');
    }
    doc(&yaml)
}

/// A document with one `run: shell` task whose `shell` mapping is `shell`.
fn shell_doc(shell: &str) -> String {
    run_doc(&format!("run: {{ shell: {shell} }}"))
}

fn run_of(yaml: &str) -> RunShell {
    let wf = parse_workflow(yaml).unwrap();
    let TaskKind::Run(run) = &wf.tasks[0].kind else {
        panic!("expected a run task, got {:?}", wf.tasks[0].kind);
    };
    run.clone()
}

#[test]
fn a_minimal_run_task_takes_the_defaults() {
    assert_eq!(
        run_of(&shell_doc("{ command: 'cargo test && echo done' }")),
        RunShell {
            command: "cargo test && echo done".into(),
            arguments: vec![],
            environment: BTreeMap::new(),
            timeout: None,
            non_zero_exit: NonZeroExit::Fail,
            profile: SandboxProfile::Workspace,
        }
    );
    let empty = run_doc("run: { shell: { command: x } }\nmetadata: {}");
    assert_eq!(run_of(&empty).non_zero_exit, NonZeroExit::Fail);
    assert_eq!(run_of(&empty).profile, SandboxProfile::Workspace);
}

#[test]
fn a_run_task_names_its_sandbox_profile() {
    let run = "run: { shell: { command: x } }";
    for (metadata, non_zero_exit, profile) in [
        (
            "{ profile: workspace }",
            NonZeroExit::Fail,
            SandboxProfile::Workspace,
        ),
        (
            "{ profile: forge-git }",
            NonZeroExit::Fail,
            SandboxProfile::ForgeGit,
        ),
        (
            "{ nonZeroExit: result }",
            NonZeroExit::Result,
            SandboxProfile::Workspace,
        ),
        (
            "{ nonZeroExit: result, profile: forge-git }",
            NonZeroExit::Result,
            SandboxProfile::ForgeGit,
        ),
    ] {
        let parsed = run_of(&run_doc(&format!("{run}\nmetadata: {metadata}")));
        assert_eq!(parsed.non_zero_exit, non_zero_exit, "{metadata}");
        assert_eq!(parsed.profile, profile, "{metadata}");
    }
}

#[test]
fn bad_sandbox_profiles_are_refused() {
    let run = "run: { shell: { command: x } }";
    for value in ["agent", "Forge-Git", "''"] {
        let yaml = run_doc(&format!("{run}\nmetadata: {{ profile: {value} }}"));
        invalid_at(&yaml, "/do/0/a/metadata/profile");
    }
    for value in ["true", "[forge-git]", "null"] {
        let yaml = run_doc(&format!("{run}\nmetadata: {{ profile: {value} }}"));
        wrong_type_at(&yaml, "/do/0/a/metadata/profile");
    }
}

#[test]
fn a_stored_workflow_keeps_a_profile_only_when_it_is_not_the_default() {
    let stored = |metadata: &str| {
        let yaml = run_doc(&format!(
            "run: {{ shell: {{ command: x }} }}\nmetadata: {metadata}"
        ));
        serde_json::to_value(run_of(&yaml)).unwrap()
    };
    let forge = stored("{ profile: forge-git }");
    assert_eq!(forge["profile"], json!("forge-git"));
    assert_eq!(
        serde_json::from_value::<SandboxProfile>(forge["profile"].clone()).unwrap(),
        SandboxProfile::ForgeGit
    );
    // The same JSON as before the field existed, so a resume of an older run still matches.
    assert_eq!(stored("{ profile: workspace }").get("profile"), None);
}

#[test]
fn a_full_run_task_parses_to_the_model() {
    let yaml = run_doc(
        "run:
  shell:
    command: 'cargo test'
    arguments: ['${ .branch }', 'literal', '']
    environment:
      BRANCH: '${ $workflow.input.branch }'
      _mode2: fast
timeout:
  after: PT10M
metadata:
  nonZeroExit: result",
    );
    assert_eq!(
        run_of(&yaml),
        RunShell {
            command: "cargo test".into(),
            arguments: vec!["${ .branch }".into(), "literal".into(), String::new()],
            environment: BTreeMap::from([
                ("BRANCH".into(), "${ $workflow.input.branch }".into()),
                ("_mode2".into(), "fast".into()),
            ]),
            timeout: Some(Duration::Iso8601("PT10M".into())),
            non_zero_exit: NonZeroExit::Result,
            profile: SandboxProfile::Workspace,
        }
    );
    let explicit = run_doc(
        "run: { shell: { command: x } }
timeout: { after: { minutes: 2 } }
metadata: { nonZeroExit: fail }",
    );
    let run = run_of(&explicit);
    assert_eq!(run.non_zero_exit, NonZeroExit::Fail);
    assert_eq!(
        run.timeout,
        Some(Duration::Parts(DurationParts {
            minutes: Some(2),
            ..DurationParts::default()
        }))
    );
}

#[test]
fn a_run_task_takes_the_common_task_fields() {
    let yaml = run_doc(
        "run: { shell: { command: x } }\nif: '${ true }'\nthen: end\nexport: { as: '${ . }' }",
    );
    let wf = parse_workflow(&yaml).unwrap();
    assert_eq!(wf.tasks[0].then, Some(FlowDirective::End));
    assert!(wf.tasks[0].condition.is_some());
    assert!(wf.tasks[0].export_as.is_some());
}

#[test]
fn a_command_that_is_an_expression_is_refused() {
    for command in ["'${ .script }'", "'  ${ \"a\" }  '"] {
        let yaml = shell_doc(&format!("{{ command: {command} }}"));
        match err(&yaml) {
            WorkflowError::InvalidValue { path, reason } => {
                assert_eq!(path, "/do/0/a/run/shell/command");
                assert!(reason.contains("script text"), "{reason}");
            }
            other => panic!("expected InvalidValue, got {other:?}"),
        }
    }
}

#[test]
fn shell_variables_inside_a_command_are_plain_text() {
    for command in ["echo ${HOME}", "echo ${HOME} && ls", "${CARGO:-cargo} test"] {
        let run = run_of(&shell_doc(&format!("{{ command: '{command}' }}")));
        assert_eq!(run.command, command);
    }
}

#[test]
fn the_command_is_required_and_a_non_empty_string() {
    assert_eq!(
        err(&shell_doc("{}")),
        WorkflowError::MissingField {
            path: "/do/0/a/run/shell".into(),
            field: "command".into()
        }
    );
    invalid_at(&shell_doc("{ command: '' }"), "/do/0/a/run/shell/command");
    wrong_type_at(&shell_doc("{ command: [ls] }"), "/do/0/a/run/shell/command");
    assert_eq!(
        err(&run_doc("run: {}")),
        WorkflowError::MissingField {
            path: "/do/0/a/run".into(),
            field: "shell".into()
        }
    );
}

#[test]
fn arguments_and_environment_have_fixed_types() {
    for (shell, path) in [
        ("{ command: x, arguments: { -v: y } }", "arguments"),
        ("{ command: x, arguments: a }", "arguments"),
        ("{ command: x, arguments: [a, 1] }", "arguments/1"),
        ("{ command: x, environment: [a] }", "environment"),
        ("{ command: x, environment: { A: 1 } }", "environment/A"),
    ] {
        wrong_type_at(&shell_doc(shell), &format!("/do/0/a/run/shell/{path}"));
    }
}

#[test]
fn bad_environment_names_are_refused() {
    for name in ["1A", "A-B", "A B", "A=B", "\u{e9}", ""] {
        let yaml = shell_doc(&format!("{{ command: x, environment: {{ '{name}': v }} }}"));
        invalid_at(&yaml, &format!("/do/0/a/run/shell/environment/{name}"));
    }
}

#[test]
fn embedded_and_bad_expressions_in_arguments_and_environment_are_refused() {
    for (shell, path) in [
        (
            "{ command: x, environment: { A: 'b-${ .x }' } }",
            "environment/A",
        ),
        ("{ command: x, arguments: ['b-${ .x }'] }", "arguments/0"),
        ("{ command: x, arguments: ['${ $output }'] }", "arguments/0"),
        (
            "{ command: x, environment: { A: '${ $secrets }' } }",
            "environment/A",
        ),
    ] {
        match err(&shell_doc(shell)) {
            WorkflowError::BadExpression { path: at, .. } => {
                assert_eq!(at, format!("/do/0/a/run/shell/{path}"));
            }
            other => panic!("expected BadExpression, got {other:?}"),
        }
    }
}

#[test]
fn loop_variables_are_visible_to_a_run_task_in_a_for() {
    let yaml = doc("  - f:
      for: { each: item, in: '${ [1] }' }
      do:
        - a:
            run: { shell: { command: x, arguments: ['${ $item }'] } }
");
    parse_workflow(&yaml).unwrap();
}

#[test]
fn other_run_kinds_are_outside_the_subset() {
    for key in ["container", "script", "workflow", "await", "return"] {
        let yaml = run_doc(&format!("run: {{ {key}: {{}} }}"));
        outside_at(&yaml, &format!("/do/0/a/run/{key}"));
    }
}

#[test]
fn unknown_keys_of_a_run_task_name_their_path() {
    let shell = "shell: { command: x }";
    for (body, path) in [
        (format!("run: {{ {shell}, bogus: 1 }}"), "run/bogus"),
        (
            "run: { shell: { command: x, stdin: y } }".to_owned(),
            "run/shell/stdin",
        ),
        (
            format!("run: {{ {shell} }}\nmetadata: {{ nonzeroExit: fail }}"),
            "metadata/nonzeroExit",
        ),
        (
            format!("run: {{ {shell} }}\nmetadata: {{ Profile: forge-git }}"),
            "metadata/Profile",
        ),
        (
            format!("run: {{ {shell} }}\nmetadata: {{ profiles: forge-git }}"),
            "metadata/profiles",
        ),
        (
            format!("run: {{ {shell} }}\ntimeout: {{ before: PT1S }}"),
            "timeout/before",
        ),
        (format!("run: {{ {shell} }}\nbogus: 1"), "bogus"),
    ] {
        unknown_at(&run_doc(&body), &format!("/do/0/a/{path}"));
    }
}

#[test]
fn bad_run_metadata_values_are_refused() {
    let run = "run: { shell: { command: x } }";
    for metadata in ["{ nonZeroExit: ignore }", "{ nonZeroExit: Fail }"] {
        let yaml = run_doc(&format!("{run}\nmetadata: {metadata}"));
        invalid_at(&yaml, "/do/0/a/metadata/nonZeroExit");
    }
    let yaml = run_doc(&format!("{run}\nmetadata: {{ nonZeroExit: true }}"));
    wrong_type_at(&yaml, "/do/0/a/metadata/nonZeroExit");
}

#[test]
fn bad_run_timeouts_are_refused() {
    let run = "run: { shell: { command: x } }";
    let yaml = run_doc(&format!("{run}\ntimeout: {{ after: 10m }}"));
    invalid_at(&yaml, "/do/0/a/timeout/after");
    let yaml = run_doc(&format!("{run}\ntimeout: PT1S"));
    wrong_type_at(&yaml, "/do/0/a/timeout");
    assert_eq!(
        err(&run_doc(&format!("{run}\ntimeout: {{}}"))),
        WorkflowError::MissingField {
            path: "/do/0/a/timeout".into(),
            field: "after".into()
        }
    );
}

#[test]
fn timeout_and_metadata_are_still_outside_the_subset_on_other_tasks() {
    for field in ["timeout", "metadata"] {
        let yaml = run_doc(&format!(
            "call: agent-session:1.0.0@default\nwith: {{ agent: a, prompt: p, cwd: /work }}\n{field}: {{}}"
        ));
        outside_at(&yaml, &format!("/do/0/a/{field}"));
    }
}
