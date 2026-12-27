use serde_json::{Value, json};

use super::super::read;
use super::*;
use crate::acp::DeniedRequest;

fn text<T: EventPayload>(payload: &T) -> String {
    payload.encode().unwrap().to_string()
}

fn session(id: &str) -> SessionRef {
    SessionRef {
        session_id: Some(id.to_owned()),
    }
}

fn session_started(args: &[String]) -> SessionStarted<'_> {
    SessionStarted {
        harness: "h",
        command: "c",
        args,
        env_passthrough: &[],
        env_fixed: vec!["F"],
        env_base: &[],
        sandbox: "none",
        cwd: "/w".into(),
        session: session("s1"),
        capabilities: Capabilities {
            load_session: true,
            resume: false,
            close: true,
        },
        attach: Attach::New,
        attach_failed: &["resume"],
    }
}

#[test]
fn session_started_has_its_keys_in_order() {
    let args = ["acp".to_owned()];
    assert_eq!(
        text(&session_started(&args)),
        r#"{"harness":"h","command":"c","args":["acp"],"env_passthrough":[],"env_fixed":["F"],"env_base":[],"sandbox":"none","cwd":"/w","session_id":"s1","capabilities":{"load_session":true,"resume":false,"close":true},"attach":"new","attach_failed":["resume"]}"#
    );
}

#[test]
fn prompt_sent_turn_ended_and_unasked_have_their_keys_in_order() {
    let prompt = PromptSent {
        session: session("s1"),
        prompt: "p",
    };
    assert_eq!(text(&prompt), r#"{"session_id":"s1","prompt":"p"}"#);
    let turn = TurnRecord {
        stop_reason: "end_turn".to_owned(),
        text: "t".to_owned(),
        denied: vec![DeniedRequest {
            kind: None,
            title: "x".to_owned(),
        }],
    };
    assert_eq!(
        text(&turn),
        r#"{"stop_reason":"end_turn","text":"t","denied":[{"kind":null,"title":"x"}]}"#
    );
    let mut unasked = ToolCallUnasked {
        tool_call_id: "c1",
        kind: None,
        title: "T",
    };
    assert_eq!(
        text(&unasked),
        r#"{"tool_call_id":"c1","kind":null,"title":"T"}"#
    );
    unasked.kind = Some("read");
    assert_eq!(
        text(&unasked),
        r#"{"tool_call_id":"c1","kind":"read","title":"T"}"#
    );
}

#[test]
fn permission_decided_has_ask_keys_only_after_an_ask() {
    let mut decided = PermissionDecided {
        tool_call_id: "c1",
        kind: Some("read"),
        title: "T",
        action: PermissionAction::Allow,
        set_by: SetBy::Agent,
        answer: Answer::AllowOnce,
        ask: None,
    };
    assert_eq!(
        text(&decided),
        r#"{"tool_call_id":"c1","kind":"read","title":"T","action":"allow","set_by":"agent","answer":"allow_once"}"#
    );
    decided.kind = None;
    decided.action = PermissionAction::Ask;
    decided.set_by = SetBy::Default;
    decided.answer = Answer::Cancelled;
    decided.ask = Some(AskOutcome {
        approver: None,
        waited_ms: 12,
        timed_out: true,
    });
    assert_eq!(
        text(&decided),
        r#"{"tool_call_id":"c1","kind":null,"title":"T","action":"ask","set_by":"default","answer":"cancelled","approver":null,"waited_ms":12,"timed_out":true}"#
    );
    decided.ask = Some(AskOutcome {
        approver: Some("a"),
        waited_ms: 0,
        timed_out: false,
    });
    assert!(text(&decided).ends_with(r#""approver":"a","waited_ms":0,"timed_out":false}"#));
}

#[test]
fn a_session_ref_is_read_only_from_text_in_an_object() {
    let id = |payload: Value| read::<SessionRef>(&payload).session_id;
    for payload in [
        json!({}),
        json!({ "session_id": 1 }),
        json!({ "session_id": null }),
        json!({ "session_id": ["s"] }),
        json!(null),
        json!(["s"]),
        json!("s"),
    ] {
        assert_eq!(id(payload), None);
    }
}

#[test]
fn a_session_ref_reads_back_from_the_events_that_carry_it() {
    let started = session_started(&[]).encode().unwrap();
    let sent = PromptSent {
        session: session("s2"),
        prompt: "p",
    }
    .encode()
    .unwrap();
    assert_eq!(
        read::<SessionRef>(&started).session_id.as_deref(),
        Some("s1")
    );
    assert_eq!(read::<SessionRef>(&sent).session_id.as_deref(), Some("s2"));
}
