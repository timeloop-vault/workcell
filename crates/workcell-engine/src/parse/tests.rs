use super::*;

const MINIMAL: &str = include_str!("../../tests/fixtures/minimal.yaml");
const FULL: &str = include_str!("../../tests/fixtures/full.yaml");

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
    })
}

fn task(name: &str, kind: TaskKind) -> Task {
    Task {
        name: name.into(),
        condition: None,
        then: None,
        kind,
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
    for key in ["use", "schedule", "input", "output", "timeout"] {
        let yaml = format!("{}{key}: {{}}\n", doc(&format!("  - a:\n      {STEP}\n")));
        outside_at(&yaml, &format!("/{key}"));
    }
}

#[test]
fn excluded_task_kinds() {
    for kind in ["emit", "raise", "run", "set"] {
        let yaml = doc(&format!("  - a:\n      {kind}: {{}}\n"));
        outside_at(&yaml, &format!("/do/0/a/{kind}"));
    }
}

#[test]
fn excluded_common_task_fields() {
    for field in ["input", "output", "export", "timeout", "metadata"] {
        let yaml = doc(&format!("  - a:\n      {STEP}\n      {field}: {{}}\n"));
        outside_at(&yaml, &format!("/do/0/a/{field}"));
    }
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
fn excluded_fork_and_for_and_catch_fields() {
    let yaml = doc(&format!(
        "  - a:\n      fork:\n        compete: true\n        branches:\n          - b:\n              {STEP}\n"
    ));
    outside_at(&yaml, "/do/0/a/fork/compete");

    let yaml = doc(&format!(
        "  - a:\n      for: {{ each: x, in: y }}\n      while: ${{ .x }}\n      do:\n        - b:\n            {STEP}\n"
    ));
    outside_at(&yaml, "/do/0/a/while");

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
            path: "".into(),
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
