//! Integration tests for `AcpExecutor` through `LocalEngine` and a real `EventLog`, against the
//! scriptable fake ACP agent (`tests/fake_agent/fake_acp_agent.rs`).

mod common;

use std::time::Duration;

use common::fake::*;
use serde_json::{Value, json};
#[cfg(unix)]
use workcell_engine::command::CommandRunner;
use workcell_engine::executor::EmitFuture;
use workcell_engine::{
    Engine, EngineError, Event, EventKind, EventKind::*, EventLog, EventSink, NewEvent,
    PermissionAction::*, PermissionKind::*, RunOutcome, StepError, StepEvents, StepEventsError,
    StepExecutor, StepRequest, TaskKind, parse_workflow,
};

const RUN: &str = "r1";

fn long() -> Duration {
    Duration::from_secs(300)
}

fn completed(outcome: RunOutcome) -> Value {
    match outcome {
        RunOutcome::Completed { output } => output,
        other => panic!("expected a completed run, got {other:?}"),
    }
}

fn failed(outcome: RunOutcome) -> String {
    match outcome {
        RunOutcome::Failed { step_path, message } => {
            assert_eq!(step_path, STEP);
            message
        }
        other => panic!("expected a failed run, got {other:?}"),
    }
}

/// Check the fields of one `permission_decided` payload.
fn assert_decision(
    payload: &Value,
    id: &str,
    kind: Option<&str>,
    action: &str,
    set_by: &str,
    answer: &str,
) {
    assert_eq!(payload["tool_call_id"], id, "{payload}");
    assert_eq!(payload["kind"], json!(kind), "{payload}");
    assert_eq!(payload["action"], action, "{payload}");
    assert_eq!(payload["set_by"], set_by, "{payload}");
    assert_eq!(payload["answer"], answer, "{payload}");
}

/// The option id the fake was told was selected, or `None` when it was cancelled.
fn selected(answer: &Value) -> Option<&str> {
    match answer["answer"]["outcome"].as_str() {
        Some("selected") => answer["answer"]["option_id"].as_str(),
        Some("cancelled") => None,
        other => panic!("unexpected outcome {other:?}"),
    }
}

// a. Happy path ---------------------------------------------------------------------------------

#[tokio::test]
async fn happy_path_streams_text_and_logs_the_session() {
    let rig = Rig::new(
        "happy",
        json!({"close": true, "turn": [text("Hello, "), text("world")]}),
    );
    let outcome = rig
        .engine(&[])
        .run(RUN, &plain_workflow(), json!({}))
        .await
        .unwrap();
    let expected = json!({"stop_reason": "end_turn", "text": "Hello, world", "denied": []});
    assert_eq!(completed(outcome), expected);

    assert_eq!(
        rig.kinds(RUN),
        [
            RunStarted,
            StepStarted,
            SessionStarted,
            PromptSent,
            TurnEnded,
            StepCompleted,
            RunCompleted
        ]
    );
    let events = rig.events(RUN);
    for event in &events[1..=5] {
        assert_eq!(event.step_path.as_deref(), Some(STEP));
        assert_eq!(event.attempt, Some(1));
    }
    let started = &events[2].payload;
    assert_eq!(started["attach"], "new");
    assert_eq!(started["session_id"], "fake-session-1");
    assert_eq!(started["harness"], "fake");
    assert_eq!(started["cwd"], default_cwd().to_string_lossy().as_ref());
    assert_eq!(started["sandbox"], "none");
    assert_eq!(
        started["capabilities"],
        json!({"load_session": false, "resume": false, "close": true})
    );
    assert_eq!(
        events[3].payload,
        json!({"session_id": "fake-session-1", "prompt": "do the thing"})
    );
    assert_eq!(events[4].payload, expected);
    assert_eq!(events[5].payload, json!({"output": expected}));

    assert_eq!(
        rig.launch_events(0),
        ["initialize", "new_session", "prompt", "close"]
    );
    let journal = rig.launch_journal(0);
    assert_eq!(journal[2]["text"], "do the thing");
    assert_eq!(journal[2]["session"], "fake-session-1");
    assert_eq!(journal[3]["id"], "fake-session-1");
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn every_streamed_chunk_is_in_the_output_when_the_turn_ends() {
    let turn: Vec<Value> = (0..300).map(|n| text(&format!("{n},"))).collect();
    let rig = Rig::new("many-chunks", json!({"turn": turn}));
    let output = completed(
        rig.engine(&[])
            .run(RUN, &plain_workflow(), json!({}))
            .await
            .unwrap(),
    );
    let expected = (0..300).fold(String::new(), |mut text, n| {
        use std::fmt::Write as _;
        write!(text, "{n},").unwrap();
        text
    });
    assert_eq!(output["text"], expected);
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn result_json_adds_the_parsed_reply_beside_the_full_text() {
    let chunks = [
        "Here is the plan.\n",
        "```js",
        "on\n{\"issue\": 7, ",
        "\"labels\": [\"a\", \"b\"]}\n``",
        "`\nThat is all.",
    ];
    let turn: Vec<Value> = chunks.iter().map(|c| text(c)).collect();
    let rig = Rig::new("result-json", json!({"turn": turn}));
    let workflow = workflow_yaml(AGENT, "", "        result: json\n");
    let output = completed(
        rig.engine(&[])
            .run(RUN, &workflow, json!({}))
            .await
            .unwrap(),
    );
    assert_eq!(output["json"], json!({"issue": 7, "labels": ["a", "b"]}));
    assert_eq!(output["text"], chunks.concat());
    assert_eq!(output["stop_reason"], "end_turn");
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn result_json_fails_the_step_when_the_reply_has_no_json() {
    let rig = Rig::new(
        "result-json-bad",
        json!({"turn": [text("I could not decide, sorry. secret-words")]}),
    );
    let workflow = workflow_yaml(AGENT, "", "        result: json\n");
    let message = failed(
        rig.engine(&[])
            .run(RUN, &workflow, json!({}))
            .await
            .unwrap(),
    );
    assert!(
        message.contains("the agent's reply is not valid JSON (`result: json`)"),
        "{message}"
    );
    assert!(!message.contains("secret-words"), "{message}");
    rig.assert_all_exited(1).await;
}

// b. Policy -------------------------------------------------------------------------------------

#[tokio::test]
async fn policy_answers_by_option_kind_with_scrambled_ids() {
    let rig = Rig::new(
        "policy",
        json!({
            "on_reject": "continue",
            "turn": [
                scrambled_permission("p-read", Some("read"), "Read a"),
                scrambled_permission("p-edit", Some("edit"), "Edit a"),
                scrambled_permission("p-exec", Some("execute"), "Run a"),
                scrambled_permission("p-fetch", Some("fetch"), "Fetch a"),
                scrambled_permission("p-nokind", None, "Mystery"),
                scrambled_permission("p-switch", Some("switch_mode"), "Switch"),
                text("end"),
            ],
        }),
    );
    let outcome = rig
        .engine(&[(Read, Allow), (Edit, Deny), (Execute, Ask)])
        .run(RUN, &plain_workflow(), json!({}))
        .await
        .unwrap();
    let output = completed(outcome);
    assert_eq!(output["text"], "end");
    assert_eq!(output["denied"].as_array().unwrap().len(), 5);

    let d = rig.decisions(RUN);
    assert_eq!(d.len(), 6);
    assert_decision(
        &d[0],
        "p-read",
        Some("read"),
        "allow",
        "agent",
        "allow_once",
    );
    assert_decision(
        &d[1],
        "p-edit",
        Some("edit"),
        "deny",
        "agent",
        "reject_once",
    );
    assert_decision(
        &d[2],
        "p-exec",
        Some("execute"),
        "ask",
        "agent",
        "reject_once",
    );
    assert_decision(
        &d[3],
        "p-fetch",
        Some("fetch"),
        "deny",
        "default",
        "reject_once",
    );
    assert_decision(&d[4], "p-nokind", None, "deny", "default", "reject_once");
    assert_decision(&d[5], "p-switch", None, "deny", "default", "reject_once");
    assert_eq!(d[0]["title"], "Read a");
    // Only an `ask` carries the approver fields; with no approver it waited for nobody.
    assert!(d[0].get("approver").is_none() && d[1].get("approver").is_none());
    assert_eq!(d[2]["approver"], Value::Null);
    assert_eq!(d[2]["waited_ms"], 0);
    assert_eq!(d[2]["timed_out"], false);

    // The ids say nothing about their kind; the answer follows the kind.
    let answers = rig.answers(0);
    assert_eq!(answers.len(), 6);
    assert_eq!(selected(&answers[0]), Some("p-read-k2"));
    for (answer, id) in answers[1..]
        .iter()
        .zip(["p-edit", "p-exec", "p-fetch", "p-nokind", "p-switch"])
    {
        assert_eq!(answer["tool_call_id"], id);
        assert_eq!(selected(answer), Some(format!("{id}-b4").as_str()));
    }
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn step_permissions_narrow_the_agent_ceiling() {
    let rig = Rig::new(
        "narrow",
        json!({
            "on_reject": "continue",
            "turn": [
                scrambled_permission("n-read", Some("read"), "Read"),
                scrambled_permission("n-edit", Some("edit"), "Edit"),
                scrambled_permission("n-search", Some("search"), "Search"),
            ],
        }),
    );
    let workflow = workflow_yaml(AGENT, "edit: deny, read: ask", "");
    let outcome = rig
        .engine(&[(Read, Allow), (Edit, Allow), (Search, Allow)])
        .run(RUN, &workflow, json!({}))
        .await
        .unwrap();
    assert_eq!(completed(outcome)["denied"].as_array().unwrap().len(), 2);
    let d = rig.decisions(RUN);
    assert_decision(&d[0], "n-read", Some("read"), "ask", "step", "reject_once");
    assert_decision(&d[1], "n-edit", Some("edit"), "deny", "step", "reject_once");
    assert_decision(
        &d[2],
        "n-search",
        Some("search"),
        "allow",
        "agent",
        "allow_once",
    );
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn always_options_are_never_selected_and_no_reject_option_is_cancelled() {
    let rig = Rig::new(
        "options",
        json!({
            "on_reject": "continue",
            "turn": [
                permission("o1", Some("edit"), "only always",
                    &[("a1", "allow_always"), ("r1", "reject_always")]),
                permission("o2", Some("edit"), "no options", &[]),
                permission("o3", Some("edit"), "no allow once",
                    &[("a3", "allow_always"), ("r3", "reject_once")]),
                permission("o4", Some("read"), "deny with allow only", &[("a4", "allow_once")]),
                permission("o5", Some("edit"), "sane", &[("a5", "allow_once"), ("r5", "reject_once")]),
            ],
        }),
    );
    let outcome = rig
        .engine(&[(Edit, Allow), (Read, Deny)])
        .run(RUN, &plain_workflow(), json!({}))
        .await
        .unwrap();
    assert_eq!(completed(outcome)["denied"].as_array().unwrap().len(), 4);

    let d = rig.decisions(RUN);
    assert_decision(&d[0], "o1", Some("edit"), "allow", "agent", "cancelled");
    assert_decision(&d[1], "o2", Some("edit"), "allow", "agent", "cancelled");
    assert_decision(&d[2], "o3", Some("edit"), "allow", "agent", "reject_once");
    assert_decision(&d[3], "o4", Some("read"), "deny", "agent", "cancelled");
    assert_decision(&d[4], "o5", Some("edit"), "allow", "agent", "allow_once");

    let answers = rig.answers(0);
    assert_eq!(selected(&answers[0]), None);
    assert_eq!(selected(&answers[1]), None);
    assert_eq!(selected(&answers[2]), Some("r3"));
    assert_eq!(selected(&answers[3]), None);
    assert_eq!(selected(&answers[4]), Some("a5"));
    for answer in &answers {
        let kind = answer["answer"]["option_kind"].as_str().unwrap_or("");
        assert!(
            !kind.ends_with("_always"),
            "an always option was chosen: {answer}"
        );
    }
    rig.assert_all_exited(1).await;
}

// c. Ask ----------------------------------------------------------------------------------------

fn ask_scenario(on_reject: &str) -> Value {
    json!({
        "on_reject": on_reject,
        "turn": [scrambled_permission("ask1", Some("edit"), "Edit a"), text("after")],
    })
}

#[tokio::test]
async fn ask_approved_by_the_approver_selects_allow_once() {
    let rig = Rig::new("ask-yes", ask_scenario("cancel"));
    let approver = FixedApprover::new(true);
    let outcome = rig
        .engine_with(&[(Edit, Ask)], Some(approver.clone()), long())
        .run(RUN, &plain_workflow(), json!({}))
        .await
        .unwrap();
    let output = completed(outcome);
    assert_eq!(output["text"], "after");
    assert_eq!(output["denied"], json!([]));

    let d = rig.decisions(RUN);
    assert_decision(&d[0], "ask1", Some("edit"), "ask", "agent", "allow_once");
    assert_eq!(d[0]["approver"], "tester");
    assert_eq!(d[0]["timed_out"], false);
    assert!(d[0]["waited_ms"].is_u64());
    assert_eq!(selected(&rig.answers(0)[0]), Some("ask1-k2"));

    let asked = approver.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].run_id, RUN);
    assert_eq!(asked[0].step_path, STEP);
    assert_eq!(asked[0].kind, Some(Edit));
    assert_eq!(asked[0].title, "Edit a");
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn ask_denied_by_the_approver_selects_reject_once() {
    let rig = Rig::new("ask-no", ask_scenario("continue"));
    let outcome = rig
        .engine_with(&[(Edit, Ask)], Some(FixedApprover::new(false)), long())
        .run(RUN, &plain_workflow(), json!({}))
        .await
        .unwrap();
    assert_eq!(completed(outcome)["denied"].as_array().unwrap().len(), 1);
    let d = rig.decisions(RUN);
    assert_decision(&d[0], "ask1", Some("edit"), "ask", "agent", "reject_once");
    assert_eq!(d[0]["approver"], "tester");
    assert_eq!(d[0]["timed_out"], false);
    assert_eq!(selected(&rig.answers(0)[0]), Some("ask1-b4"));
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn ask_with_a_slow_approver_times_out_as_deny() {
    let rig = Rig::new("ask-slow", ask_scenario("continue"));
    let outcome = rig
        .engine_with(
            &[(Edit, Ask)],
            Some(std::sync::Arc::new(SilentApprover)),
            Duration::from_millis(150),
        )
        .run(RUN, &plain_workflow(), json!({}))
        .await
        .unwrap();
    assert_eq!(completed(outcome)["denied"].as_array().unwrap().len(), 1);
    let d = rig.decisions(RUN);
    assert_decision(&d[0], "ask1", Some("edit"), "ask", "agent", "reject_once");
    assert_eq!(d[0]["timed_out"], true);
    assert_eq!(d[0]["approver"], Value::Null);
    assert!(d[0]["waited_ms"].as_u64().unwrap() >= 100, "{}", d[0]);
    assert_eq!(selected(&rig.answers(0)[0]), Some("ask1-b4"));
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn ask_without_an_approver_denies_at_once() {
    let rig = Rig::new("ask-none", ask_scenario("continue"));
    let outcome = rig
        .engine(&[(Edit, Ask)])
        .run(RUN, &plain_workflow(), json!({}))
        .await
        .unwrap();
    assert_eq!(completed(outcome)["denied"].as_array().unwrap().len(), 1);
    let d = rig.decisions(RUN);
    assert_decision(&d[0], "ask1", Some("edit"), "ask", "agent", "reject_once");
    assert_eq!(d[0]["approver"], Value::Null);
    assert_eq!(d[0]["waited_ms"], 0);
    assert_eq!(d[0]["timed_out"], false);
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn updates_keep_flowing_while_an_ask_is_held() {
    let mut turn = scrambled_permission("held", Some("edit"), "Edit a");
    turn["while_waiting"] = json!([
        {"type": "tool_update", "id": "other", "kind": "read", "title": "Read b",
         "status": "in_progress"}
    ]);
    let rig = Rig::new("ask-held", json!({"turn": [turn, text("after")]}));
    // The approver says yes only after the executor logged the update that arrived while the
    // request was held. If updates stalled behind the request, this would time out.
    let approver = std::sync::Arc::new(GatedApprover {
        log: rig.log.clone(),
        run_id: RUN.to_owned(),
        kind: ToolCallUnasked,
    });
    let outcome = rig
        .engine_with(&[(Edit, Ask)], Some(approver), long())
        .run(RUN, &plain_workflow(), json!({}))
        .await
        .unwrap();
    assert_eq!(completed(outcome)["text"], "after");
    let kinds = rig.kinds(RUN);
    let unasked = kinds.iter().position(|k| *k == ToolCallUnasked).unwrap();
    let decided = kinds.iter().position(|k| *k == PermissionDecided).unwrap();
    assert!(unasked < decided, "{kinds:?}");
    assert_decision(
        &rig.decisions(RUN)[0],
        "held",
        Some("edit"),
        "ask",
        "agent",
        "allow_once",
    );
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn an_update_right_after_a_held_request_is_not_unasked() {
    // The agent sends the request and then an `in_progress` update for the same call without
    // waiting for the answer. The approver holds the request until an unrelated unasked call
    // ("marker", sent after) is logged, so the update is certainly handled while the ask is open.
    let mut turn = scrambled_permission("same", Some("edit"), "Edit a");
    turn["while_waiting"] = json!([
        {"type": "tool_update", "id": "same", "status": "in_progress"},
        {"type": "tool_update", "id": "marker", "kind": "read", "title": "Read m",
         "status": "in_progress"},
    ]);
    let rig = Rig::new("unasked-race", json!({"turn": [turn, text("after")]}));
    let approver = std::sync::Arc::new(GatedApprover {
        log: rig.log.clone(),
        run_id: RUN.to_owned(),
        kind: ToolCallUnasked,
    });
    let outcome = rig
        .engine_with(&[(Edit, Ask)], Some(approver), long())
        .run(RUN, &plain_workflow(), json!({}))
        .await
        .unwrap();
    assert_eq!(completed(outcome)["text"], "after");
    let unasked: Vec<Value> = rig
        .of_kind(RUN, ToolCallUnasked)
        .into_iter()
        .map(|e| e.payload["tool_call_id"].clone())
        .collect();
    assert_eq!(unasked, [json!("marker")]);
    rig.assert_all_exited(1).await;
}

// d. Deny effect --------------------------------------------------------------------------------

#[tokio::test]
async fn a_deny_that_cancels_the_turn_fails_the_step_as_permission_denied() {
    // The default `on_reject` ends the turn with `cancelled`, like opencode.
    let rig = Rig::new(
        "deny-cancel",
        json!({"turn": [scrambled_permission("d1", Some("edit"), "Edit a"), text("never sent")]}),
    );
    let outcome = rig
        .engine(&[(Edit, Deny)])
        .run(RUN, &plain_workflow(), json!({}))
        .await
        .unwrap();
    let message = failed(outcome);
    assert!(message.contains("denied 1 request"), "{message}");
    assert!(message.contains("(kind: edit)"), "{message}");
    assert!(!message.contains("Edit a"), "{message}");

    let failure = rig.of_kind(RUN, StepFailed).pop().unwrap();
    assert_eq!(failure.payload["kind"], "permission_denied");
    assert_eq!(rig.kinds(RUN).last(), Some(&RunFailed));
    let ended = rig.of_kind(RUN, TurnEnded).pop().unwrap();
    assert_eq!(ended.payload["stop_reason"], "cancelled");
    assert_eq!(ended.payload["text"], "");
    assert_eq!(
        ended.payload["denied"],
        json!([{"kind": "edit", "title": "Edit a"}])
    );
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn a_deny_where_the_agent_continues_completes_and_lists_the_denial() {
    let rig = Rig::new(
        "deny-continue",
        json!({
            "on_reject": "continue",
            "turn": [scrambled_permission("d1", Some("edit"), "Edit a"), text("went on")],
        }),
    );
    let outcome = rig
        .engine(&[(Edit, Deny)])
        .run(RUN, &plain_workflow(), json!({}))
        .await
        .unwrap();
    assert_eq!(
        completed(outcome),
        json!({
            "stop_reason": "end_turn",
            "text": "went on",
            "denied": [{"kind": "edit", "title": "Edit a"}],
        })
    );
    assert_eq!(rig.of_kind(RUN, StepFailed), Vec::<Event>::new());
    rig.assert_all_exited(1).await;
}

// e. Unasked tool calls -------------------------------------------------------------------------

#[tokio::test]
async fn an_unasked_tool_call_is_logged_once_and_an_asked_one_is_not() {
    let rig = Rig::new(
        "unasked",
        json!({"turn": [
            {"type": "tool_call", "id": "u1", "kind": "edit", "title": "Edit x",
             "status": "pending"},
            {"type": "tool_update", "id": "u1", "status": "in_progress"},
            {"type": "tool_update", "id": "u1", "status": "completed"},
            {"type": "tool_call", "id": "a1", "kind": "read", "title": "Read y",
             "status": "pending"},
            scrambled_permission("a1", Some("read"), "Read y"),
            {"type": "tool_update", "id": "a1", "status": "in_progress"},
            {"type": "tool_update", "id": "a1", "status": "completed"},
            {"type": "tool_update", "id": "b1", "status": "completed"},
            text("done"),
        ]}),
    );
    completed(
        rig.engine(&[(Read, Allow)])
            .run(RUN, &plain_workflow(), json!({}))
            .await
            .unwrap(),
    );
    let unasked: Vec<Value> = rig
        .of_kind(RUN, ToolCallUnasked)
        .into_iter()
        .map(|e| e.payload)
        .collect();
    assert_eq!(
        unasked,
        [
            json!({"tool_call_id": "u1", "kind": "edit", "title": "Edit x"}),
            json!({"tool_call_id": "b1", "kind": null, "title": ""}),
        ]
    );
    assert_decision(
        &rig.decisions(RUN)[0],
        "a1",
        Some("read"),
        "allow",
        "agent",
        "allow_once",
    );
    rig.assert_all_exited(1).await;
}

// e2. A log that fails ---------------------------------------------------------------------------

/// A sink that fails every `permission_decided` and keeps the rest.
struct FailingSink;

impl EventSink for FailingSink {
    fn emit(&self, kind: EventKind, _payload: Value) -> EmitFuture {
        let result = if kind == PermissionDecided {
            Err(StepEventsError::EngineOwnedKind(kind))
        } else {
            Ok(())
        };
        Box::pin(std::future::ready(result))
    }
}

async fn run_with_failing_sink(rig: &Rig) -> StepError {
    let workflow = plain_workflow();
    let TaskKind::AgentSession(call) = workflow.tasks[0].kind.clone() else {
        panic!("expected an agent step");
    };
    let request = StepRequest {
        run_id: RUN.to_owned(),
        step_path: STEP.to_owned(),
        name: "work".to_owned(),
        attempt: 1,
        call,
        run_input: json!({}),
        prior_outputs: std::collections::BTreeMap::default(),
        prior_events: Vec::new(),
        events: StepEvents::new(std::sync::Arc::new(FailingSink)),
    };
    rig.executor(&[(Edit, Allow)], None, long())
        .execute(request)
        .await
        .unwrap_err()
}

#[tokio::test]
async fn an_allow_that_cannot_be_logged_is_answered_reject_and_fails_the_step() {
    let rig = Rig::new(
        "log-fails",
        json!({"on_reject": "continue",
               "turn": [scrambled_permission("p1", Some("edit"), "Edit a"), text("went on")]}),
    );
    let error = run_with_failing_sink(&rig).await;
    assert!(
        error.message.contains("recording an ACP event failed"),
        "{error}"
    );
    let answers = rig.answers(0);
    assert_eq!(answers.len(), 1);
    // `p1-b4` is the reject_once option of the scrambled set.
    assert_eq!(selected(&answers[0]), Some("p1-b4"), "{answers:?}");
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn a_log_failure_is_kept_when_the_prompt_then_errors() {
    let rig = Rig::new(
        "log-fails-prompt-error",
        json!({"on_reject": "continue", "prompt_error": "boom",
               "turn": [permission("p1", Some("edit"), "Edit a",
                                   &[("only-allow", "allow_once")])]}),
    );
    let error = run_with_failing_sink(&rig).await;
    assert!(error.message.contains("boom"), "{error}");
    assert!(
        error.message.contains("recording an ACP event failed"),
        "{error}"
    );
    // No reject option was offered, so the answer is cancelled, never the allow option.
    let answers = rig.answers(0);
    assert_eq!(selected(&answers[0]), None, "{answers:?}");
    rig.assert_all_exited(1).await;
}

// f. Unknown messages ---------------------------------------------------------------------------

#[tokio::test]
async fn unknown_notifications_and_update_kinds_are_ignored() {
    let rig = Rig::new(
        "unknown",
        json!({"turn": [
            text("a"),
            {"type": "notification", "method": "_fake/extra", "params": {"x": 1}},
            {"type": "unknown_update"},
            {"type": "notification", "method": "fake/not_an_extension", "params": {}},
            text("b"),
        ]}),
    );
    let output = completed(
        rig.engine(&[])
            .run(RUN, &plain_workflow(), json!({}))
            .await
            .unwrap(),
    );
    assert_eq!(output["text"], "ab");
    assert_eq!(output["stop_reason"], "end_turn");
    // The fake really sent the odd messages.
    let sent = rig
        .launch_events(0)
        .iter()
        .filter(|ev| *ev == "sent_raw")
        .count();
    assert_eq!(sent, 3);
    rig.assert_all_exited(1).await;
}

// g. Resume -------------------------------------------------------------------------------------

/// Run once with `first` (which must fail), then again with `second`, same run id.
async fn fail_then_rerun(rig: &Rig, first: Value, second: Value) -> (String, Value) {
    let engine = rig.engine(&[]);
    rig.harness.set_scenario(first);
    let message = failed(engine.run(RUN, &plain_workflow(), json!({})).await.unwrap());
    rig.harness.set_scenario(second);
    let output = completed(engine.run(RUN, &plain_workflow(), json!({})).await.unwrap());
    (message, output)
}

/// The second `session_started` of the run.
fn second_session(rig: &Rig) -> Value {
    let started = rig.of_kind(RUN, SessionStarted);
    assert_eq!(started.len(), 2);
    assert_eq!(started[1].attempt, Some(2));
    started[1].payload.clone()
}

#[tokio::test]
async fn resume_reattaches_with_session_resume_and_resends_the_prompt() {
    let rig = Rig::new("resume", json!({}));
    // A turn that ends `cancelled` is not finished; it must reattach.
    let first = json!({"resume": true, "load_session": true, "stop_reason": "cancelled",
                       "turn": [text("first")]});
    let second = json!({"resume": true, "load_session": true, "turn": [text("second")]});
    let (message, output) = fail_then_rerun(&rig, first, second).await;
    assert!(message.contains("cancelled"), "{message}");
    assert_eq!(output["text"], "second");

    let session = second_session(&rig);
    assert_eq!(session["attach"], "resumed");
    assert_eq!(session["attach_failed"], json!([]));
    assert_eq!(session["session_id"], "fake-session-1");
    assert_eq!(
        rig.launch_events(0),
        ["initialize", "new_session", "prompt"]
    );
    assert_eq!(rig.launch_events(1), ["initialize", "resume", "prompt"]);
    let again = rig.launch_journal(1);
    assert_eq!(again[1]["id"], "fake-session-1");
    assert_eq!(again[2]["text"], "do the thing");
    assert_eq!(again[2]["session"], "fake-session-1");
    assert_eq!(rig.of_kind(RUN, PromptSent).len(), 2);
    rig.assert_all_exited(2).await;
}

#[tokio::test]
async fn load_reattaches_and_does_not_count_replayed_updates() {
    let rig = Rig::new("load", json!({}));
    let first = json!({"load_session": true, "prompt_error": "boom"});
    let second = json!({"load_session": true, "replay_updates": 3, "turn": [text("again")]});
    let (message, output) = fail_then_rerun(&rig, first, second).await;
    assert!(message.contains("ACP error"), "{message}");
    assert_eq!(output["text"], "again");
    assert_eq!(output["stop_reason"], "end_turn");

    let session = second_session(&rig);
    assert_eq!(session["attach"], "loaded");
    // Resume was not advertised, so it was not tried and is not listed.
    assert_eq!(session["attach_failed"], json!([]));
    assert_eq!(session["session_id"], "fake-session-1");
    assert_eq!(rig.launch_events(1), ["initialize", "load", "prompt"]);
    assert_eq!(rig.launch_journal(1)[1]["id"], "fake-session-1");
    assert_eq!(rig.launch_journal(1)[2]["text"], "do the thing");
    rig.assert_all_exited(2).await;
}

#[tokio::test]
async fn a_failing_resume_falls_back_to_load() {
    let rig = Rig::new("resume-fails", json!({}));
    let first = json!({"resume": true, "load_session": true, "stop_reason": "max_tokens"});
    let second = json!({"resume": true, "resume_fails": true, "load_session": true,
                        "replay_updates": 1, "turn": [text("later")]});
    let (message, output) = fail_then_rerun(&rig, first, second).await;
    assert!(message.contains("max_tokens"), "{message}");
    assert_eq!(output["text"], "later");
    let session = second_session(&rig);
    assert_eq!(session["attach"], "loaded");
    assert_eq!(session["attach_failed"], json!(["resume"]));
    assert_eq!(
        rig.launch_events(1),
        ["initialize", "resume", "load", "prompt"]
    );
    rig.assert_all_exited(2).await;
}

#[tokio::test]
async fn without_resume_or_load_a_new_session_is_started_and_the_prompt_resent() {
    let rig = Rig::new("neither", json!({}));
    let first = json!({"stop_reason": "refusal"});
    let second = json!({"turn": [text("fresh")]});
    let (message, output) = fail_then_rerun(&rig, first, second).await;
    assert!(message.contains("refusal"), "{message}");
    assert_eq!(output["text"], "fresh");
    let session = second_session(&rig);
    assert_eq!(session["attach"], "new");
    assert_eq!(session["attach_failed"], json!([]));
    assert_eq!(session["session_id"], "fake-session-2");
    assert_eq!(
        rig.launch_events(1),
        ["initialize", "new_session", "prompt"]
    );
    assert_eq!(rig.launch_journal(1)[2]["text"], "do the thing");
    rig.assert_all_exited(2).await;
}

#[tokio::test]
async fn when_resume_and_load_both_fail_a_new_session_is_started() {
    let rig = Rig::new("both-fail", json!({}));
    let first = json!({"resume": true, "load_session": true, "prompt_error": "boom"});
    let second = json!({"resume": true, "resume_fails": true, "load_session": true,
                        "load_fails": true, "turn": [text("fresh")]});
    let (_, output) = fail_then_rerun(&rig, first, second).await;
    assert_eq!(output["text"], "fresh");
    let session = second_session(&rig);
    assert_eq!(session["attach"], "new");
    assert_eq!(session["attach_failed"], json!(["resume", "load"]));
    assert_eq!(
        rig.launch_events(1),
        ["initialize", "resume", "load", "new_session", "prompt"]
    );
    rig.assert_all_exited(2).await;
}

// h. A logged finished turn ---------------------------------------------------------------------

/// Copy the events of `run` up to and including the first of `last`, into a new log.
fn copy_events_until(from: &Rig, run: &str, last: EventKind) -> EventLog {
    let log = EventLog::open_in_memory().unwrap();
    for event in from.events(run) {
        let stop = event.kind == last;
        log.append(&NewEvent {
            run_id: event.run_id,
            step_path: event.step_path,
            attempt: event.attempt,
            kind: event.kind,
            payload: event.payload,
        })
        .unwrap();
        if stop {
            break;
        }
    }
    log
}

#[tokio::test]
async fn a_logged_end_turn_completes_the_step_without_launching_a_harness() {
    let source = Rig::new("finished-src", json!({"turn": [text("done early")]}));
    let first = completed(
        source
            .engine(&[])
            .run(RUN, &plain_workflow(), json!({}))
            .await
            .unwrap(),
    );

    // The crash happened after `turn_ended` and before `step_completed`.
    let mut rig = Rig::new("finished", json!({"turn": [text("must not run")]}));
    rig.log = copy_events_until(&source, RUN, TurnEnded);
    let output = completed(
        rig.engine(&[])
            .run(RUN, &plain_workflow(), json!({}))
            .await
            .unwrap(),
    );
    assert_eq!(output, first);
    assert_eq!(output["text"], "done early");
    assert!(rig.journal().is_empty(), "{:?}", rig.journal());
    assert_eq!(rig.launches(), 0);

    let events = rig.events(RUN);
    let step_events: Vec<_> = events
        .iter()
        .filter(|e| e.kind.is_step_event())
        .map(|e| (e.kind, e.attempt))
        .collect();
    assert_eq!(
        step_events,
        [
            (StepStarted, Some(1)),
            (SessionStarted, Some(1)),
            (PromptSent, Some(1)),
            (TurnEnded, Some(1)),
            (StepStarted, Some(2)),
            (StepCompleted, Some(2)),
        ]
    );
    rig.assert_all_exited(0).await;
}

#[tokio::test]
async fn a_logged_turn_that_did_not_end_normally_is_not_treated_as_finished() {
    let source = Rig::new("not-finished-src", json!({"stop_reason": "refusal"}));
    failed(
        source
            .engine(&[])
            .run(RUN, &plain_workflow(), json!({}))
            .await
            .unwrap(),
    );
    assert_eq!(
        source.of_kind(RUN, TurnEnded)[0].payload["stop_reason"],
        "refusal"
    );

    let mut rig = Rig::new(
        "not-finished",
        json!({"load_session": true, "turn": [text("ok")]}),
    );
    rig.log = copy_events_until(&source, RUN, TurnEnded);
    let output = completed(
        rig.engine(&[])
            .run(RUN, &plain_workflow(), json!({}))
            .await
            .unwrap(),
    );
    assert_eq!(output["text"], "ok");
    // The fake in this rig never saw the stored session, so a load fails and a new one starts.
    assert_eq!(
        rig.launch_events(0),
        ["initialize", "load", "new_session", "prompt"]
    );
    rig.assert_all_exited(1).await;
}

// i. Validation ---------------------------------------------------------------------------------

async fn assert_rejected(rig: &Rig, workflow: &workcell_engine::Workflow, needle: &str) {
    let error = rig
        .engine(&[(Read, Allow), (Edit, Ask)])
        .run(RUN, workflow, json!({}))
        .await
        .unwrap_err();
    let EngineError::ExecutorRejected(step_error) = &error else {
        panic!("expected a rejected workflow, got {error:?}");
    };
    assert!(step_error.message.contains(needle), "{error}");
    assert!(rig.events(RUN).is_empty(), "something was logged");
    assert!(rig.journal().is_empty(), "a harness was launched");
}

#[tokio::test]
async fn an_unknown_agent_fails_before_anything_is_logged() {
    let rig = Rig::new("v-unknown", json!({}));
    assert_rejected(&rig, &workflow_yaml("nobody", "", ""), "`nobody`").await;
}

#[tokio::test]
async fn widening_step_permissions_fail_before_anything_is_logged() {
    let rig = Rig::new("v-widen", json!({}));
    assert_rejected(&rig, &workflow_yaml(AGENT, "edit: allow", ""), "widens").await;
    assert_rejected(&rig, &workflow_yaml(AGENT, "execute: ask", ""), "widens").await;
}

#[tokio::test]
async fn the_session_field_fails_before_anything_is_logged() {
    let rig = Rig::new("v-session", json!({}));
    let workflow = workflow_yaml(AGENT, "", "        session: shared\n");
    assert_rejected(&rig, &workflow, "`session` field is not supported yet").await;
}

/// A workflow whose task list is `tasks`, in YAML flow style. In it, `GOOD` and `BAD` stand for the
/// body of an agent step with a known and an unknown agent.
fn workflow_of(tasks: &str) -> workcell_engine::Workflow {
    let step = |agent: &str| {
        format!(
            "{{ call: 'agent-session:1.0.0@default', \
             with: {{ agent: {agent}, prompt: p, cwd: /work }} }}"
        )
    };
    let tasks = tasks
        .replace("GOOD", &step(AGENT))
        .replace("BAD", &step("nobody"));
    parse_workflow(&format!(
        "document: {{ dsl: 1.0.0, namespace: example, name: t, version: 0.1.0 }}\ndo: {tasks}\n"
    ))
    .unwrap()
}

#[tokio::test]
async fn a_bad_step_in_any_container_is_refused_at_run_start_with_its_path() {
    let rig = Rig::new("v-nested", json!({}));
    let cases = [
        (
            "[{ loop: { for: { each: x, in: '${ [1, 2] }' }, do: [{ a: GOOD }, { b: BAD }] } }]",
            "step `/do/0/loop/for/0/do/1/b`: ",
        ),
        (
            "[{ t: { try: [{ a: GOOD }, { b: BAD }], catch: { do: [{ c: GOOD }] } } }]",
            "step `/do/0/t/try/0/do/1/b`: ",
        ),
        (
            "[{ t: { try: [{ a: GOOD }], catch: { do: [{ b: GOOD }, { c: BAD }] } } }]",
            "step `/do/0/t/catch/do/1/c`: ",
        ),
        // Containers inside containers.
        (
            "[{ g: { do: [{ loop: { for: { each: x, in: '${ [1] }' }, do: [\
             { t: { try: [{ a: GOOD }], catch: { do: [{ b: BAD }] } } }] } }] } }]",
            "step `/do/0/g/do/0/loop/for/0/do/0/t/catch/do/0/b`: ",
        ),
    ];
    for (tasks, path) in cases {
        assert_rejected(&rig, &workflow_of(tasks), path).await;
    }
}

// j. Process hygiene ----------------------------------------------------------------------------

#[tokio::test]
async fn the_agent_process_ends_after_a_successful_step_with_or_without_close() {
    for (name, close) in [("hyg-close", true), ("hyg-noclose", false)] {
        let rig = Rig::new(name, json!({"close": close, "turn": [text("x")]}));
        completed(
            rig.engine(&[])
                .run(RUN, &plain_workflow(), json!({}))
                .await
                .unwrap(),
        );
        rig.assert_all_exited(1).await;
    }
}

#[tokio::test]
async fn the_agent_process_ends_after_a_failed_step() {
    // A protocol error from the prompt, and a turn that ends with a refusal.
    for (name, scenario) in [
        ("hyg-error", json!({"prompt_error": "boom"})),
        (
            "hyg-refusal",
            json!({"stop_reason": "refusal", "close": true}),
        ),
    ] {
        let rig = Rig::new(name, scenario);
        failed(
            rig.engine(&[])
                .run(RUN, &plain_workflow(), json!({}))
                .await
                .unwrap(),
        );
        rig.assert_all_exited(1).await;
    }
}

// k. Environment --------------------------------------------------------------------------------

/// Variables the operating system adds to every new process, whatever the parent passes. None on
/// Unix. Filled in from what a cleared-environment child actually sees on Windows.
const OS_INJECTED: &[&str] = &[];

/// The variables the engine sets to session paths on this platform (for a harness that adds none).
#[cfg(unix)]
const OWNED: &[&str] = &["HOME", "TMPDIR"];
#[cfg(windows)]
const OWNED: &[&str] = &["USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP"];

/// The session directory of the fake agent in run `RUN`.
fn session_root(rig: &Rig) -> std::path::PathBuf {
    rig.sessions_root().join(RUN).join(AGENT)
}

/// A path as the fake agent reports it: a string, compared as paths.
fn path_of(value: &Value) -> std::path::PathBuf {
    std::path::PathBuf::from(value.as_str().expect("a string path"))
}

#[tokio::test]
async fn the_harness_starts_with_a_cleared_environment() {
    // The marker is CARGO_MANIFEST_DIR: cargo sets it for every test run, it is not on any list
    // below, and setting a variable here would need `unsafe`. CARGO_PKG_NAME is set the same way
    // and is the variable that is passed through.
    let marker = "CARGO_MANIFEST_DIR";
    let passed = "CARGO_PKG_NAME";
    assert!(std::env::var_os(marker).is_some(), "cargo sets {marker}");
    assert!(std::env::var_os(passed).is_some(), "cargo sets {passed}");

    let rig = Rig::new("env-cleared", json!({"close": true, "turn": [text("x")]}));
    rig.harness.pass_through(passed);
    rig.harness.pass_through("WORKCELL_TEST_NOT_SET_ANYWHERE");
    rig.harness.fixed("WORKCELL_TEST_FIXED", "not-a-secret");
    completed(
        rig.engine(&[])
            .run(RUN, &plain_workflow(), json!({}))
            .await
            .unwrap(),
    );
    let seen = rig.launch_env(0);
    let has = |name: &str| seen.iter().any(|n| n.eq_ignore_ascii_case(name));
    assert!(!has(marker), "the engine's environment leaked: {seen:?}");
    assert!(has(passed), "{seen:?}");
    assert!(has("WORKCELL_TEST_FIXED"), "{seen:?}");
    assert!(!has("WORKCELL_TEST_NOT_SET_ANYWHERE"), "{seen:?}");

    // Every name the agent saw is passed through, fixed, base, or added by the OS.
    let mut allowed: Vec<&str> = vec![passed, "WORKCELL_TEST_FIXED"];
    allowed.extend(workcell_engine::acp::SESSION_BASE_ENV);
    allowed.extend(OWNED);
    allowed.extend(OS_INJECTED);
    for name in &seen {
        assert!(
            allowed.iter().any(|a| a.eq_ignore_ascii_case(name)),
            "unexpected variable `{name}` in the harness: {seen:?}"
        );
    }

    // The event names the base variables that were passed, and no values.
    let started = &rig.of_kind(RUN, SessionStarted)[0].payload;
    let expected_base: Vec<&str> = workcell_engine::acp::SESSION_BASE_ENV
        .iter()
        .copied()
        .filter(|name| std::env::var_os(name).is_some())
        .collect();
    assert_eq!(started["env_base"], json!(expected_base));
    assert_eq!(
        started["env_passthrough"],
        json!([passed, "WORKCELL_TEST_NOT_SET_ANYWHERE"])
    );
    assert_eq!(started["env_fixed"], json!(["WORKCELL_TEST_FIXED"]));
    let all = format!("{:?}", rig.events(RUN));
    assert!(!all.contains("not-a-secret"), "a value reached the log");
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn dropping_the_run_future_kills_the_harness() {
    let rig = Rig::new("drop-run", ask_scenario("continue"));
    let engine = rig.engine_with(
        &[(Edit, Ask)],
        Some(std::sync::Arc::new(SilentApprover)),
        long(),
    );
    let workflow = plain_workflow();
    let run = engine.run(RUN, &workflow, json!({}));
    let held = wait_for("the prompt to reach the harness", || {
        rig.journal()
            .iter()
            .any(|line| line["ev"] == "prompt")
            .then_some(())
    });
    // The harness is now waiting for an approval that never comes. Dropping `run` ends the step.
    tokio::select! {
        _ = run => panic!("the run cannot finish while the approval is pending"),
        () = held => {}
    }
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn a_harness_that_exits_abnormally_is_reported_without_its_stderr() {
    // An unknown scenario key makes the fake print to stderr and exit with status 1.
    let rig = Rig::new("exit-abnormal", json!({"no_such_key": true}));
    let message = failed(
        rig.engine(&[])
            .run(RUN, &plain_workflow(), json!({}))
            .await
            .unwrap(),
    );
    assert!(message.contains("exited abnormally"), "{message}");
    assert!(
        !message.contains("bad scenario"),
        "stderr leaked: {message}"
    );
    assert!(!format!("{:?}", rig.events(RUN)).contains("bad scenario"));
    rig.assert_all_exited(1).await;
}

// l. Session directory, files and working directory ----------------------------------------------

#[tokio::test]
async fn the_harness_runs_in_its_session_directory() {
    let rig = Rig::new("session-env", json!({"close": true, "turn": [text("x")]}));
    completed(
        rig.engine_keeping_sessions()
            .run(RUN, &plain_workflow(), json!({}))
            .await
            .unwrap(),
    );
    let session = session_root(&rig);
    let start = rig.launch_start(0);
    // The harness's home and temp variables point into the session directory ...
    assert_eq!(path_of(&start["home"]), session.join("home"));
    assert_eq!(path_of(&start["temp"]), session.join("tmp"));
    assert!(session.join("home").is_dir() && session.join("tmp").is_dir());
    // ... and are not the engine's own values.
    let own_home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    if let Some(own_home) = own_home {
        assert_ne!(path_of(&start["home"]).as_os_str(), own_home);
    }
    // The child runs in the step's working directory.
    assert_eq!(
        std::fs::canonicalize(path_of(&start["cwd"])).unwrap(),
        std::fs::canonicalize(default_cwd()).unwrap()
    );
    // A variable that only the engine's environment has is not passed on. Cargo sets it for
    // every test run; setting one here would need `unsafe`.
    let seen = rig.launch_env(0);
    assert!(!seen.iter().any(|n| n == "CARGO_MANIFEST_DIR"), "{seen:?}");
    // No harness file is declared, so nothing but the directories exists.
    assert!(!session.join("home").join(".claude").exists());
    assert_eq!(start["claude_config_dir"], Value::Null);
    assert_eq!(start["settings"], Value::Null);
    // The sandbox kind is recorded, and no srt settings are written for kind none.
    assert_eq!(
        rig.of_kind(RUN, SessionStarted)[0].payload["sandbox"],
        "none"
    );
    assert!(!session.join("srt-settings.json").exists());
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn a_declared_session_file_lands_in_the_home_and_not_in_the_working_directory() {
    let rig = Rig::new("session-file", json!({"close": true, "turn": [text("x")]}));
    rig.harness.use_claude_session();
    let work = rig.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let workflow = workflow_in(&work, AGENT, "", "");
    completed(
        rig.engine_keeping_sessions()
            .run(RUN, &workflow, json!({}))
            .await
            .unwrap(),
    );

    let home = session_root(&rig).join("home");
    let expected = "{\n  \"permissions\": {\n    \"ask\": [\n      \"*\"\n    ],\n    \
                    \"defaultMode\": \"default\"\n  }\n}\n";
    assert_eq!(
        std::fs::read_to_string(home.join(".claude").join("settings.json")).unwrap(),
        expected
    );
    let start = rig.launch_start(0);
    // The harness read the same bytes through the home it was given.
    assert_eq!(start["settings"], expected);
    assert_eq!(
        path_of(&start["claude_config_dir"]),
        home.join(".claude").as_path()
    );
    // The step's working directory is untouched.
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn two_steps_of_one_run_and_agent_share_a_session_directory() {
    let rig = Rig::new("session-reuse", json!({"close": true, "turn": [text("x")]}));
    let cwd = serde_json::to_string(&default_cwd().to_string_lossy()).unwrap();
    let text = format!(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: t\n  version: 0.1.0\n\
         do:\n  - first:\n      call: agent-session:1.0.0@default\n      with:\n        \
         agent: {AGENT}\n        prompt: one\n        cwd: {cwd}\n  \
         - second:\n      call: agent-session:1.0.0@default\n      with:\n        \
         agent: {AGENT}\n        prompt: two\n        cwd: {cwd}\n"
    );
    let workflow = workcell_engine::parse_workflow(&text).unwrap();
    completed(
        rig.engine_keeping_sessions()
            .run(RUN, &workflow, json!({}))
            .await
            .unwrap(),
    );
    assert_eq!(rig.launches(), 2);
    let (a, b) = (rig.launch_start(0), rig.launch_start(1));
    assert_eq!(a["home"], b["home"]);
    assert_eq!(a["temp"], b["temp"]);
    // One directory for the run, one for the agent.
    let runs: Vec<_> = std::fs::read_dir(rig.sessions_root()).unwrap().collect();
    assert_eq!(runs.len(), 1);
    rig.assert_all_exited(2).await;
}

#[tokio::test]
async fn a_completed_run_deletes_its_session_directory_and_a_failed_one_keeps_it() {
    let rig = Rig::new("session-cleanup", json!({}));
    let engine = rig.engine(&[]);
    let other = rig.sessions_root().join("other-run").join(AGENT);
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("keep"), "x").unwrap();

    // A failed run keeps its directory, so a retry can reattach to the stored session.
    rig.harness
        .set_scenario(json!({"close": true, "stop_reason": "cancelled", "turn": [text("first")]}));
    failed(engine.run(RUN, &plain_workflow(), json!({})).await.unwrap());
    assert!(session_root(&rig).join("home").is_dir());

    // The retry completes the run, and the engine deletes the run's directory only.
    rig.harness
        .set_scenario(json!({"close": true, "turn": [text("second")]}));
    completed(engine.run(RUN, &plain_workflow(), json!({})).await.unwrap());
    // Clean-up is best-effort and a just-exited child can hold a directory briefly on Windows.
    let gone = rig.sessions_root().join(RUN);
    for _ in 0..40 {
        if !gone.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!gone.exists());
    assert!(other.join("keep").is_file());

    // A repeat call for the completed run finds nothing to delete and still completes.
    completed(engine.run(RUN, &plain_workflow(), json!({})).await.unwrap());
    assert!(other.join("keep").is_file());
    rig.assert_all_exited(2).await;
}

#[tokio::test]
async fn an_unsafe_run_id_or_agent_name_fails_the_step_with_the_typed_error() {
    let rig = Rig::new(
        "session-unsafe",
        json!({"close": true, "turn": [text("x")]}),
    );
    // The run id becomes a path component.
    for bad in ["../escape", "a/b", ".."] {
        let outcome = rig
            .engine(&[])
            .run(bad, &plain_workflow(), json!({}))
            .await
            .unwrap();
        let RunOutcome::Failed { message, .. } = outcome else {
            panic!("expected a failed run for {bad:?}, got {outcome:?}");
        };
        assert!(message.contains("unsafe run id"), "{message}");
    }
    // So does the agent name; it is a valid agent in the table.
    let mut definition = workcell_engine::acp::AgentDefinition::new(rig.harness.clone());
    definition = definition.permission(Read, Allow);
    let mut agents = workcell_engine::acp::AgentTable::new();
    agents.insert("bad name".to_owned(), definition);
    let executor = workcell_engine::acp::AcpExecutor::from_agents(agents, rig.environment());
    let engine = workcell_engine::LocalEngine::new(rig.log.clone(), executor);
    let outcome = engine
        .run(RUN, &workflow_yaml("bad name", "", ""), json!({}))
        .await
        .unwrap();
    let RunOutcome::Failed { message, .. } = outcome else {
        panic!("expected a failed run, got {outcome:?}");
    };
    assert!(message.contains("unsafe agent name"), "{message}");
    // Nothing was launched and nothing was created outside the sessions root.
    assert_eq!(rig.launches(), 0);
    assert!(!rig.dir.join("escape").exists());
}

#[tokio::test]
async fn a_missing_working_directory_fails_the_launch_naming_the_path() {
    let rig = Rig::new(
        "session-no-cwd",
        json!({"close": true, "turn": [text("x")]}),
    );
    let missing = rig.dir.join("no-such-directory");
    let workflow = workflow_in(&missing, AGENT, "", "");
    let message = failed(
        rig.engine(&[])
            .run(RUN, &workflow, json!({}))
            .await
            .unwrap(),
    );
    assert!(message.contains("working directory"), "{message}");
    assert!(message.contains("no-such-directory"), "{message}");
    assert_eq!(rig.launches(), 0);
    assert!(!rig.sessions_root().exists());
}

#[tokio::test]
async fn a_relative_working_directory_fails_the_launch_naming_the_path() {
    let rig = Rig::new(
        "session-relative-cwd",
        json!({"close": true, "turn": [text("x")]}),
    );
    let workflow = workflow_in(std::path::Path::new("relative-work"), AGENT, "", "");
    let message = failed(
        rig.engine(&[])
            .run(RUN, &workflow, json!({}))
            .await
            .unwrap(),
    );
    assert!(message.contains("not absolute"), "{message}");
    assert!(message.contains("relative-work"), "{message}");
    assert_eq!(rig.launches(), 0);
    assert!(!rig.sessions_root().exists());
}

#[cfg(unix)]
#[tokio::test]
async fn the_allowed_domains_of_command_steps_do_not_change_an_agent_step() {
    let rig = Rig::new("command-domains", json!({"turn": [text("done")]}));
    rig.use_fake_srt(&["model.example.com"], &["/run/secrets/example"]);
    let workspace = rig.dir.join("work");
    std::fs::create_dir(&workspace).unwrap();
    let cwd = serde_json::to_string(&workspace.to_string_lossy()).unwrap();
    let workflow = parse_workflow(&format!(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: t\n  version: 0.1.0\n\
         do:\n  - build: {{ run: {{ shell: {{ command: 'true' }} }} }}\n  - work:\n      \
         call: agent-session:1.0.0@default\n      with: {{ agent: {AGENT}, prompt: go, \
         cwd: {cwd} }}\n"
    ))
    .unwrap();
    let mut settings = Vec::new();
    for (run_id, domains) in [
        ("without", vec![]),
        ("with", vec!["git.example.com".to_owned()]),
    ] {
        // A time limit the command cannot reach.
        let runner = CommandRunner::new(rig.environment(), Duration::from_hours(24))
            .with_allowed_domains(domains.clone());
        let outcome = rig
            .engine_keeping_sessions()
            .with_commands(runner, workspace.clone())
            .run(run_id, &workflow, json!({}))
            .await
            .unwrap();
        assert!(
            matches!(outcome, RunOutcome::Completed { .. }),
            "{outcome:?}"
        );
        let session = rig.sessions_root().join(run_id);
        let record = |name: &str| -> Value {
            let path = session.join(name).join("fake-srt-record.json");
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
        };
        assert_eq!(
            record("_command")["settings"]["network"]["allowedDomains"],
            json!(domains)
        );
        // Only the run id differs between the two runs' paths.
        let agent = record(AGENT)["settings"].to_string();
        settings.push(agent.replace(&format!("/{run_id}/"), "/RUN/"));
    }
    assert!(settings[0].contains("model.example.com"), "{}", settings[0]);
    assert_eq!(settings[0], settings[1]);
}
