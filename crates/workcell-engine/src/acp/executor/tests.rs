use serde_json::json;

use super::*;
use crate::acp::harness::{ClaudeCode, Opencode};
use crate::acp::turn::Answer;
use crate::config::env_rules::OPENCODE_CONFIG_ENV;
use crate::model::{Document, SemVer};
use crate::policy::SetBy;
use crate::{Engine, EventLog, LocalEngine, RunOutcome};
use PermissionAction::{Allow, Ask, Deny};
use PermissionKind::{Edit, Execute, Read};

fn step(
    agent: &str,
    session: Option<&str>,
    perms: &[(PermissionKind, PermissionAction)],
) -> AgentSession {
    AgentSession {
        function_version: SemVer {
            major: 1,
            minor: 0,
            patch: 0,
        },
        agent: agent.to_owned(),
        prompt: "do it".to_owned(),
        cwd: "/work".to_owned(),
        session: session.map(str::to_owned),
        permissions: perms.iter().copied().collect(),
        result: None,
    }
}

fn workflow(calls: Vec<AgentSession>) -> Workflow {
    let tasks = calls
        .into_iter()
        .enumerate()
        .map(|(i, call)| Task {
            name: format!("s{i}"),
            condition: None,
            then: None,
            kind: TaskKind::AgentSession(call),
            input_from: None,
            output_as: None,
            export_as: None,
        })
        .collect();
    Workflow {
        document: Document {
            dsl: "1.0.0".to_owned(),
            namespace: "test".to_owned(),
            name: "w".to_owned(),
            version: "0.0.1".to_owned(),
            title: None,
            summary: None,
        },
        tasks,
        input_from: None,
        output_as: None,
    }
}

fn test_plan(harness: &str, spec: LaunchSpec, base: &[&str]) -> Plan {
    Plan {
        harness: harness.to_owned(),
        command: spec.command.clone(),
        args: spec.args.clone(),
        sandbox: "none",
        spec,
        env: ChildEnv {
            vars: BTreeMap::new(),
            base: base.iter().map(|n| (*n).to_owned()).collect(),
        },
        spawn_dir: PathBuf::from("/work"),
        cwd: PathBuf::from("/work"),
        prompt: "do it".to_owned(),
        session_id: None,
        harness_user: None,
        process_grace: None,
    }
}

/// Where the harness that exits abnormally gets the text it writes to stderr. Only the name
/// of a fixed variable is logged, so the text can reach the log only through stderr.
const MARKER_ENV: &str = "STDERR_MARKER";
const MARKER: &str = "text-only-on-stderr";

/// A shell that waits for the first line of the protocol, writes to stderr and exits with
/// status 3 when the variable it wrote holds the marker, and with status 1 otherwise. So the
/// status shows that the marker, not an unexpanded name, went to stderr.
struct ExitsAbnormally;

impl Harness for ExitsAbnormally {
    fn name(&self) -> &'static str {
        "exits-abnormally"
    }

    fn launch(&self) -> LaunchSpec {
        #[cfg(unix)]
        let spec = LaunchSpec::new("/bin/sh").args([
            "-c".to_owned(),
            format!(
                r#"read -r line; echo "${MARKER_ENV}" >&2; [ "${MARKER_ENV}" = {MARKER} ] && exit 3; exit 1"#
            ),
        ]);
        #[cfg(windows)]
        // No quotes inside the script: `cmd` does not read the escaping the spawn adds.
        let spec = LaunchSpec::new("cmd").args([
            "/d".to_owned(),
            "/c".to_owned(),
            format!(
                "set /p line= & echo %{MARKER_ENV}% 1>&2 & \
                 if %{MARKER_ENV}%=={MARKER} (exit 3) else (exit 1)"
            ),
        ]);
        spec.fixed(MARKER_ENV, MARKER)
    }
}

// With the real grace periods, a machine that stalls between the end of the harness's output
// and its exit makes the engine kill it, and the abnormal exit is then not reported. So this
// test sets periods that never run out, which only a unit test can do.
#[tokio::test]
async fn a_harness_that_exits_abnormally_is_reported_without_its_stderr() {
    let root = std::env::temp_dir().join(format!("workcell-executor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut agents = AgentTable::new();
    agents.insert(
        "coder".to_owned(),
        AgentDefinition::new(Arc::new(ExitsAbnormally)),
    );
    let mut executor = AcpExecutor::from_agents(
        agents,
        HarnessEnvironment {
            sessions_root: root.join("sessions"),
            sandbox: crate::config::SandboxConfig::None {},
            harness_user: None,
        },
    );
    executor.process_grace = Some(Duration::from_hours(24));
    let mut call = step("coder", None, &[]);
    call.cwd = root.to_string_lossy().into_owned();
    let log = EventLog::open_in_memory().unwrap();

    let outcome = LocalEngine::new(log.clone(), executor)
        .run("run-1", &workflow(vec![call]), json!({}))
        .await
        .unwrap();

    let RunOutcome::Failed { step_path, message } = outcome else {
        panic!("expected a failed run, got {outcome:?}");
    };
    assert_eq!(step_path, "/do/0/s0");
    assert!(message.contains("exited abnormally"), "{message}");
    // The positive control: without it the two checks below could pass with no marker at all.
    #[cfg(unix)]
    let marker_written = "exit status: 3";
    #[cfg(windows)]
    let marker_written = "exit code: 3";
    assert!(message.contains(marker_written), "{message}");
    assert!(!message.contains(MARKER), "stderr leaked: {message}");
    assert!(!format!("{:?}", log.events("run-1").unwrap()).contains(MARKER));
    let _ = std::fs::remove_dir_all(&root);
}

fn executor() -> AcpExecutor {
    let mut agents = AgentTable::new();
    agents.insert(
        "coder".to_owned(),
        AgentDefinition::new(Arc::new(ClaudeCode::new()))
            .permission(Read, Allow)
            .permission(Edit, Ask),
    );
    AcpExecutor::from_agents(
        agents,
        HarnessEnvironment {
            sessions_root: PathBuf::from("/sessions"),
            sandbox: crate::config::SandboxConfig::None {},
            harness_user: None,
        },
    )
}

#[test]
fn validate_accepts_a_valid_workflow() {
    let w = workflow(vec![
        step("coder", None, &[]),
        step(
            "coder",
            None,
            &[(Edit, Deny), (Read, Allow), (Execute, Deny)],
        ),
    ]);
    assert!(executor().validate(&w).is_ok());
}

#[test]
fn validate_rejects_an_unknown_agent() {
    let w = workflow(vec![step("nobody", None, &[])]);
    let err = executor().validate(&w).unwrap_err();
    assert!(err.message.contains("/do/0/s0"), "{err}");
    assert!(err.message.contains("`nobody`"), "{err}");
}

#[test]
fn validate_rejects_widening() {
    let w = workflow(vec![step("coder", None, &[(Edit, Allow)])]);
    let err = executor().validate(&w).unwrap_err();
    assert!(err.message.contains("widens"), "{err}");
    let w = workflow(vec![step("coder", None, &[(Execute, Ask)])]);
    assert!(executor().validate(&w).is_err());
}

#[test]
fn validate_rejects_the_session_field() {
    let w = workflow(vec![step("coder", Some("shared"), &[])]);
    let err = executor().validate(&w).unwrap_err();
    assert!(
        err.message.contains("`session` field is not supported yet"),
        "{err}"
    );
}

#[test]
fn validate_walks_nested_lists_and_names_the_path() {
    let inner = workflow(vec![step("nobody", None, &[])]).tasks;
    let mut w = workflow(vec![]);
    w.tasks = vec![Task {
        name: "group".to_owned(),
        condition: None,
        then: None,
        kind: TaskKind::Do(inner),
        input_from: None,
        output_as: None,
        export_as: None,
    }];
    let err = executor().validate(&w).unwrap_err();
    assert!(err.message.contains("/do/0/group/do/0/s0"), "{err}");
}

#[test]
fn session_started_payload_has_names_only() {
    let value_marker = "VALUE-MUST-NOT-APPEAR";
    let spec = LaunchSpec::new("fake")
        .pass_through("PASSED_NAME")
        .fixed("FIXED_NAME", value_marker);
    // Even with the value resolved in the environment, the payload builder never sees it.
    let env = spec.resolve_env(|_| Some(value_marker.to_owned()));
    assert!(env.values().any(|v| v == value_marker));
    let payload = session_started_payload(
        &test_plan("fake", spec, &["PATH"]),
        "sess-1",
        Capabilities {
            load_session: true,
            resume: false,
            close: true,
        },
        Attach::Loaded,
        &["resume"],
    )
    .encode()
    .unwrap();
    assert_eq!(payload["attach_failed"], json!(["resume"]));
    assert!(!payload.to_string().contains(value_marker));
    assert_eq!(payload["env_passthrough"], json!(["PASSED_NAME"]));
    assert_eq!(payload["env_fixed"], json!(["FIXED_NAME"]));
    assert_eq!(payload["env_base"], json!(["PATH"]));
    assert_eq!(payload["sandbox"], "none");
    assert_eq!(payload["attach"], "loaded");
    assert_eq!(payload["session_id"], "sess-1");
    assert_eq!(
        payload["capabilities"],
        json!({"load_session": true, "resume": false, "close": true})
    );
}

#[test]
fn opencode_config_value_is_not_logged() {
    let spec = Opencode::with_launch(LaunchSpec::new("opencode").args(["acp"]).fixed(
        OPENCODE_CONFIG_ENV,
        r#"{"permissions":[{"action":"*","resource":"*","effect":"ask"}]}"#,
    ))
    .launch();
    let payload = session_started_payload(
        &test_plan("opencode", spec, &[]),
        "s",
        Capabilities::default(),
        Attach::New,
        &[],
    )
    .encode()
    .unwrap();
    let text = payload.to_string();
    assert!(text.contains("OPENCODE_CONFIG_CONTENT"));
    assert!(!text.contains("effect"));
}

#[test]
fn decision_payload_adds_ask_fields_only_for_ask() {
    let plain = PermissionDecided {
        tool_call_id: "c1",
        kind: Some(kind_name(Read)),
        title: "Read a",
        action: Allow,
        set_by: SetBy::Agent,
        answer: Answer::AllowOnce,
        ask: None,
    }
    .encode()
    .unwrap();
    assert_eq!(
        plain,
        json!({"tool_call_id": "c1", "kind": "read", "title": "Read a", "action": "allow",
               "set_by": "agent", "answer": "allow_once"})
    );
    let asked = PermissionDecided {
        tool_call_id: "c2",
        kind: None,
        title: "Odd",
        action: Ask,
        set_by: SetBy::Default,
        answer: Answer::Cancelled,
        ask: Some(AskOutcome {
            approver: None,
            waited_ms: 12,
            timed_out: true,
        }),
    }
    .encode()
    .unwrap();
    assert_eq!(asked["kind"], Value::Null);
    assert_eq!(asked["approver"], Value::Null);
    assert_eq!(asked["waited_ms"], 12);
    assert_eq!(asked["timed_out"], true);
    assert_eq!(asked["answer"], "cancelled");
}

#[test]
fn finish_maps_a_record_to_a_step_result() {
    let harness = ClaudeCode::new();
    let record = |stop: &str, denied: Vec<DeniedRequest>| TurnRecord {
        stop_reason: stop.to_owned(),
        text: "hi".to_owned(),
        denied,
    };
    let ok = finish(&harness, &record("end_turn", vec![]), None).unwrap();
    assert_eq!(
        ok.output,
        json!({"stop_reason": "end_turn", "text": "hi", "denied": []})
    );
    let json_record = TurnRecord {
        text: "ok:\n```json\n{\"a\": 1}\n```".to_owned(),
        ..record("end_turn", vec![])
    };
    let parsed = finish(&harness, &json_record, Some(ResultFormat::Json)).unwrap();
    assert_eq!(parsed.output["json"], json!({"a": 1}));
    let err = finish(
        &harness,
        &record("end_turn", vec![]),
        Some(ResultFormat::Json),
    )
    .unwrap_err();
    assert_eq!(err.kind, crate::StepErrorKind::Failed);
    assert!(!err.message.contains("hi"), "{err}");
    let denied = vec![DeniedRequest {
        kind: Some("edit".to_owned()),
        title: "Edit a".to_owned(),
    }];
    let err = finish(&harness, &record("cancelled", denied), None).unwrap_err();
    assert_eq!(err.kind, crate::StepErrorKind::PermissionDenied);
    assert!(err.message.contains("denied 1 request(s) (kind: edit)"));
    assert!(!err.message.contains("Edit a"), "{err}");
    let err = finish(&harness, &record("cancelled", vec![]), None).unwrap_err();
    assert_eq!(err.kind, crate::StepErrorKind::Cancelled);
    let err = finish(&harness, &record("refusal", vec![]), None).unwrap_err();
    assert_eq!(err.kind, crate::StepErrorKind::Failed);
    assert!(err.message.contains("refusal"));
}
