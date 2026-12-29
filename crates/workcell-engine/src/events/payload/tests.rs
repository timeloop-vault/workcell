use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::config::EndpointTrust;
use crate::model::{FlowDirective, NonZeroExit, SandboxProfile, SemVer};

fn text<T: EventPayload>(payload: &T) -> String {
    payload.encode().unwrap().to_string()
}

#[test]
fn a_null_output_is_not_a_missing_one() {
    for payload in [json!({ "output": null }), json!({ "output": null, "x": 1 })] {
        assert_eq!(read::<RunCompleted>(&payload).output, Some(Value::Null));
        assert_eq!(read::<StepCompleted>(&payload).output, Some(Value::Null));
    }
    assert_eq!(read::<RunCompleted>(&json!({})).output, None);
    assert_eq!(read::<StepCompleted>(&json!({})).output, None);
    let started = read::<RunStarted>(&json!({ "workflow": null, "input": null }));
    assert_eq!(started.workflow, Some(Value::Null));
    assert_eq!(started.input, Some(Value::Null));
}

#[test]
fn missing_wrong_and_unknown_keys_read_as_no_field() {
    let started = read::<RunStarted>(&json!({ "other": 1 }));
    assert!(started.workflow.is_none() && started.input.is_none());

    for wrong in [
        json!({}),
        json!({ "step_path": 1, "message": [], "other": true }),
        json!({ "step_path": null, "message": null }),
    ] {
        let failed = read::<RunFailed>(&wrong);
        assert!(failed.step_path.is_none() && failed.message.is_none());
        assert!(read::<StepFailed>(&wrong).message.is_none());
        let caught = read::<ErrorCaught>(&wrong);
        assert!(caught.step_path.is_none() && caught.action.is_none());
    }

    let failed = read::<StepFailed>(&json!({ "kind": 3, "message": "m", "other": 1 }));
    assert!(failed.kind.is_none());
    assert_eq!(failed.message.as_deref(), Some("m"));
    let failed = read::<StepFailed>(&json!({ "kind": "timed_out" }));
    assert_eq!(failed.kind, Some(StepErrorKind::TimedOut));

    for wrong in [json!("bored"), json!(3), json!({ "jumped": null })] {
        let payload = json!({ "reason": wrong, "action": wrong, "kind": wrong });
        assert!(read::<StepSkipped>(&payload).reason.is_none());
        assert!(read::<ErrorCaught>(&payload).action.is_none());
        assert!(read::<StepFailed>(&payload).kind.is_none());
    }
    let action = read::<ErrorCaught>(&json!({ "action": { "retry": null } })).action;
    assert!(action.is_none());
}

#[test]
fn a_payload_that_is_not_an_object_has_no_fields() {
    for payload in [json!(null), json!(["a", "b", "c"]), json!("output")] {
        let started = read::<RunStarted>(&payload);
        assert!(started.workflow.is_none() && started.input.is_none());
        assert!(read::<RunCompleted>(&payload).output.is_none());
        let failed = read::<RunFailed>(&payload);
        assert!(failed.step_path.is_none() && failed.message.is_none());
        assert!(read::<StepCompleted>(&payload).output.is_none());
        assert!(read::<StepFailed>(&payload).message.is_none());
        assert!(read::<StepSkipped>(&payload).reason.is_none());
        let caught = read::<ErrorCaught>(&payload);
        assert!(caught.step_path.is_none() && caught.error.is_none() && caught.action.is_none());
        assert!(read::<ErrorObject>(&payload).detail.is_none());
        assert!(read::<SwitchDecision>(&payload).case.is_none());
    }
}

#[test]
fn run_failed_leaves_out_an_absent_step_path() {
    let mut failed = RunFailed {
        step_path: None,
        message: Some("m".to_owned()),
    };
    assert_eq!(text(&failed), r#"{"message":"m"}"#);
    failed.step_path = Some("/do/0/a".to_owned());
    assert_eq!(text(&failed), r#"{"step_path":"/do/0/a","message":"m"}"#);
}

#[test]
fn a_started_call_and_command_are_stored_as_they_are() {
    let call = AgentSession {
        function_version: SemVer {
            major: 1,
            minor: 0,
            patch: 0,
        },
        agent: "coder".to_owned(),
        prompt: "p".to_owned(),
        cwd: "/w".to_owned(),
        session: None,
        permissions: BTreeMap::new(),
        result: None,
    };
    assert_eq!(
        text(&StepStarted::AgentSession(&call)),
        serde_json::to_value(&call).unwrap().to_string()
    );
    let run = RunShell {
        command: "true".to_owned(),
        arguments: Vec::new(),
        environment: BTreeMap::new(),
        timeout: None,
        non_zero_exit: NonZeroExit::default(),
        profile: SandboxProfile::default(),
    };
    assert_eq!(
        text(&StepStarted::Command(&run)),
        serde_json::to_value(&run).unwrap().to_string()
    );
}

#[test]
fn the_other_started_payloads_have_one_key() {
    let condition = StepStarted::Condition { condition: "c" };
    assert_eq!(text(&condition), r#"{"if":"c"}"#);
    let container = StepStarted::Container { what: "input.from" };
    assert_eq!(text(&container), r#"{"do":"input.from"}"#);
    let wait = StepStarted::Wait {
        wait: json!("PT1S"),
    };
    assert_eq!(text(&wait), r#"{"wait":"PT1S"}"#);
    let value = json!({ "b": 1, "a": null });
    let set = StepStarted::Set { set: &value };
    assert_eq!(text(&set), r#"{"set":{"b":1,"a":null}}"#);
    let cases = [SwitchCase {
        name: "n".to_owned(),
        when: None,
        then: FlowDirective::End,
    }];
    let switch = StepStarted::Switch { switch: &cases };
    assert_eq!(
        text(&switch),
        format!(r#"{{"switch":{}}}"#, serde_json::to_value(&cases).unwrap())
    );
}

#[test]
fn a_started_loop_has_while_only_when_written() {
    let mut spec = ForTask {
        each: "item".to_owned(),
        in_: "${ . }".to_owned(),
        at: None,
        while_: None,
        tasks: Vec::new(),
    };
    let started = StepStarted::Loop {
        for_: ForStarted::from(&spec),
    };
    assert_eq!(
        text(&started),
        r#"{"for":{"each":"item","in":"${ . }","at":"index"}}"#
    );
    spec.at = Some("i".to_owned());
    spec.while_ = Some("w".to_owned());
    let started = StepStarted::Loop {
        for_: ForStarted::from(&spec),
    };
    assert_eq!(
        text(&started),
        r#"{"for":{"each":"item","in":"${ . }","at":"i","while":"w"}}"#
    );
}

#[test]
fn a_switch_decision_keeps_any_case_value() {
    let case = |payload: Value| read::<SwitchDecision>(&payload).case;
    assert_eq!(case(json!({})), None);
    assert_eq!(case(json!({ "case": null })), Some(Value::Null));
    assert_eq!(
        case(json!({ "case": "hit", "then": 1 })),
        Some(json!("hit"))
    );
    assert_eq!(case(json!({ "case": [1] })), Some(json!([1])));
    let none = SwitchDecision {
        case: None,
        then: Some("end".to_owned()),
    };
    assert_eq!(
        serde_json::to_value(none).unwrap().to_string(),
        r#"{"case":null,"then":"end"}"#
    );
}

#[test]
fn an_error_detail_is_read_only_when_it_is_text() {
    let detail = |payload: Value| read::<ErrorObject>(&payload).detail;
    assert_eq!(detail(json!({})), None);
    assert_eq!(detail(json!({ "detail": 3 })), None);
    assert_eq!(detail(json!({ "detail": null, "title": "t" })), None);
    let text = detail(json!({ "detail": "d", "type": 1 }));
    assert_eq!(text.as_deref(), Some("d"));
}

#[test]
fn a_skip_reason_is_stored_as_its_public_text() {
    for reason in [
        SkipReason::Condition,
        SkipReason::Jumped,
        SkipReason::Exited,
        SkipReason::Ended,
    ] {
        let payload = StepSkipped {
            reason: Some(reason),
        }
        .encode()
        .unwrap();
        assert_eq!(payload, json!({ "reason": reason.as_str() }));
        assert_eq!(read::<StepSkipped>(&payload).reason, Some(reason));
        assert_eq!(SkipReason::parse(reason.as_str()), Some(reason));
    }
}

#[test]
fn a_rerun_leaves_out_empty_endpoints() {
    let mut rerun = RunRerun {
        number: Some(1),
        endpoints: BTreeMap::new(),
    };
    assert_eq!(text(&rerun), r#"{"number":1}"#);
    rerun.number = Some(2);
    rerun
        .endpoints
        .insert("build".to_owned(), EndpointTrust::Dedicated);
    assert_eq!(
        text(&rerun),
        r#"{"number":2,"endpoints":{"build":"dedicated"}}"#
    );
}
