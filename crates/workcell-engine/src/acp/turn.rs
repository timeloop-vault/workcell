//! Pure parts of one ACP turn: the resume plan, the attach order, the permission option choice,
//! tool-kind mapping, tool call tracking and the turn outcome. Nothing here does I/O.

use std::collections::{HashMap, HashSet};

use agent_client_protocol::v1::schema::{
    PermissionOption, PermissionOptionId, PermissionOptionKind, RequestPermissionOutcome,
    SelectedPermissionOutcome, StopReason, ToolCallStatus, ToolKind,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::error::AcpError;
use crate::event_log::{Event, EventKind};
use crate::events::{SessionRef, read};
use crate::model::PermissionKind;

/// The lower-case name of a permission kind, as logged.
#[must_use]
pub fn kind_name(kind: PermissionKind) -> &'static str {
    match kind {
        PermissionKind::Read => "read",
        PermissionKind::Search => "search",
        PermissionKind::Edit => "edit",
        PermissionKind::Delete => "delete",
        PermissionKind::Move => "move",
        PermissionKind::Execute => "execute",
        PermissionKind::Fetch => "fetch",
        PermissionKind::Think => "think",
        PermissionKind::Other => "other",
    }
}

/// Map an ACP tool kind to a policy kind. A missing kind and kinds with no policy equivalent
/// (such as `switch_mode`) map to `None`, which the policy denies. An unknown wire kind is
/// deserialized by the protocol crate into its `Other` variant, so it follows the policy's `other`
/// rule.
#[must_use]
pub fn permission_kind(kind: Option<&ToolKind>) -> Option<PermissionKind> {
    Some(match kind? {
        ToolKind::Read => PermissionKind::Read,
        ToolKind::Edit => PermissionKind::Edit,
        ToolKind::Delete => PermissionKind::Delete,
        ToolKind::Move => PermissionKind::Move,
        ToolKind::Search => PermissionKind::Search,
        ToolKind::Execute => PermissionKind::Execute,
        ToolKind::Think => PermissionKind::Think,
        ToolKind::Fetch => PermissionKind::Fetch,
        ToolKind::Other => PermissionKind::Other,
        _ => return None,
    })
}

/// The `snake_case` name of a stop reason, as logged.
#[must_use]
pub fn stop_reason_name(stop_reason: &StopReason) -> String {
    match serde_json::to_value(stop_reason) {
        Ok(Value::String(name)) => name,
        _ => "unknown".to_owned(),
    }
}

/// A permission request that was answered with anything but allow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeniedRequest {
    /// The policy kind, lower case, or `None` when the request had no usable kind.
    pub kind: Option<String>,
    /// The tool call title.
    pub title: String,
}

/// What a finished turn produced. It is both the `turn_ended` payload and the step output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRecord {
    /// The ACP stop reason, `snake_case`.
    pub stop_reason: String,
    /// The agent's message text.
    pub text: String,
    /// The requests answered with anything but allow.
    pub denied: Vec<DeniedRequest>,
}

impl TurnRecord {
    /// The record as JSON.
    #[must_use]
    pub fn to_value(&self) -> Value {
        // A plain struct of strings always serializes.
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// The text of the last fenced code block whose info string is `json` (case-insensitive, spaces
/// around it ignored). A fence is three or more backticks and is closed by a line of at least as
/// many. An unterminated block does not count.
fn last_json_fence(text: &str) -> Option<String> {
    let mut found = None;
    // The open fence: its length and the body lines so far.
    let mut open: Option<(usize, bool, Vec<&str>)> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        let ticks = trimmed.chars().take_while(|c| *c == '`').count();
        match &mut open {
            None => {
                // CommonMark: a backtick fence's info string holds no backtick.
                if ticks >= 3 && !trimmed[ticks..].contains('`') {
                    let info = trimmed[ticks..].trim();
                    open = Some((ticks, info.eq_ignore_ascii_case("json"), Vec::new()));
                }
            }
            Some((len, is_json, body)) => {
                if ticks >= *len && trimmed[ticks..].trim().is_empty() {
                    if *is_json {
                        found = Some(body.join("\n"));
                    }
                    open = None;
                } else {
                    body.push(line);
                }
            }
        }
    }
    found
}

/// Extract the JSON an agent's reply carries: the last fenced `json` block, or else the whole text
/// trimmed. Any JSON value is accepted. The error message names the position of the failure and
/// never quotes the text.
pub fn extract_json(text: &str) -> Result<Value, String> {
    let source = last_json_fence(text);
    let source = source.as_deref().unwrap_or(text).trim();
    serde_json::from_str(source).map_err(|e| {
        let category = match e.classify() {
            serde_json::error::Category::Io => "io error",
            serde_json::error::Category::Syntax => "syntax error",
            serde_json::error::Category::Data => "data error",
            serde_json::error::Category::Eof => "unexpected end of input",
        };
        format!(
            "the agent's reply is not valid JSON (`result: json`): {category} at line {} column {}",
            e.line(),
            e.column()
        )
    })
}

/// What a step should do given how its turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    /// The turn finished normally.
    Completed,
    /// The turn was cancelled after the policy denied at least one request.
    PermissionDenied,
    /// The turn was cancelled with no denial.
    Cancelled,
    /// The turn ended in some other way. The text names it.
    Failed(String),
}

/// The default classification of a finished turn.
#[must_use]
pub fn classify_turn(stop_reason: &str, denied: &[DeniedRequest]) -> TurnOutcome {
    match stop_reason {
        "end_turn" => TurnOutcome::Completed,
        "cancelled" if !denied.is_empty() => TurnOutcome::PermissionDenied,
        "cancelled" => TurnOutcome::Cancelled,
        other => TurnOutcome::Failed(format!("the turn ended with stop reason `{other}`")),
    }
}

/// How the session was attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Attach {
    /// A new session.
    New,
    /// `session/resume` of a stored session.
    Resumed,
    /// `session/load` of a stored session.
    Loaded,
}

/// The session capabilities an agent advertised.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    /// `loadSession`.
    pub load_session: bool,
    /// `sessionCapabilities.resume`.
    pub resume: bool,
    /// `sessionCapabilities.close`.
    pub close: bool,
}

/// The attach methods to try, in order. A new session is always the last resort.
#[must_use]
pub fn attach_order(has_stored_session: bool, caps: Capabilities) -> Vec<Attach> {
    let mut order = Vec::new();
    if has_stored_session {
        if caps.resume {
            order.push(Attach::Resumed);
        }
        if caps.load_session {
            order.push(Attach::Loaded);
        }
    }
    order.push(Attach::New);
    order
}

/// What an earlier attempt's events say to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumePlan {
    /// A turn already ended with `end_turn`. Finish from its record; launch nothing, send
    /// nothing.
    Finished(TurnRecord),
    /// A session exists. Reattach to it and send the prompt again.
    Reattach {
        /// The stored session id.
        session_id: String,
    },
    /// Nothing to reuse.
    Fresh,
}

/// Read the resume plan from the step's earlier events. The latest `turn_ended` finishes the step
/// only when its stop reason is `end_turn`. Any other stop reason (cancelled, refusal, max
/// tokens, ...) means the work is unfinished, so the plan reattaches to the latest
/// `session_started` that carries a session id.
///
/// # Errors
///
/// [`AcpError::History`] when a stored `turn_ended` event cannot be read back as a turn record.
pub fn resume_plan(prior: &[Event]) -> Result<ResumePlan, AcpError> {
    let mut session_id = None;
    let mut turn = None;
    for event in prior {
        match event.kind {
            EventKind::SessionStarted => {
                if let Some(id) = read::<SessionRef>(&event.payload).session_id {
                    session_id = Some(id);
                }
            }
            EventKind::TurnEnded => {
                // The serde error is dropped on purpose: it can quote a stored value.
                let record =
                    serde_json::from_value::<TurnRecord>(event.payload.clone()).map_err(|_| {
                        AcpError::History {
                            kind: EventKind::TurnEnded.as_str(),
                        }
                    })?;
                turn = Some(record);
            }
            _ => {}
        }
    }
    Ok(match (turn, session_id) {
        (Some(record), _) if record.stop_reason == "end_turn" => ResumePlan::Finished(record),
        (_, Some(session_id)) => ResumePlan::Reattach { session_id },
        (_, None) => ResumePlan::Fresh,
    })
}

/// What was sent back for a permission request, as logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// The allow-once option was selected.
    AllowOnce,
    /// The reject-once option was selected.
    RejectOnce,
    /// The request was answered as cancelled.
    Cancelled,
}

/// The chosen answer and the option id behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// What the answer is.
    pub answer: Answer,
    /// The selected option, `None` for a cancelled answer.
    pub option_id: Option<PermissionOptionId>,
}

impl Selection {
    /// The ACP outcome to send.
    #[must_use]
    pub fn outcome(&self) -> RequestPermissionOutcome {
        match &self.option_id {
            Some(id) => {
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id.clone()))
            }
            None => RequestPermissionOutcome::Cancelled,
        }
    }

    /// True when the request was not allowed.
    #[must_use]
    pub fn is_denied(&self) -> bool {
        self.answer != Answer::AllowOnce
    }
}

fn option_of(options: &[PermissionOption], kind: PermissionOptionKind) -> Option<Selection> {
    let answer = match kind {
        PermissionOptionKind::AllowOnce => Answer::AllowOnce,
        PermissionOptionKind::RejectOnce => Answer::RejectOnce,
        _ => return None,
    };
    options.iter().find(|o| o.kind == kind).map(|o| Selection {
        answer,
        option_id: Some(o.option_id.clone()),
    })
}

/// Choose the answer to a permission request. The option is picked by its kind, never by id or
/// position. An "always" option is never chosen. Approval wants allow-once; if the request has
/// none, or when denying, it falls back to reject-once, then to a cancelled answer.
#[must_use]
pub fn select_option(options: &[PermissionOption], approve: bool) -> Selection {
    approve
        .then(|| option_of(options, PermissionOptionKind::AllowOnce))
        .flatten()
        .or_else(|| option_of(options, PermissionOptionKind::RejectOnce))
        .unwrap_or(Selection {
            answer: Answer::Cancelled,
            option_id: None,
        })
}

/// A tool call that ran without a permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnaskedCall {
    /// The tool call id.
    pub tool_call_id: String,
    /// The policy kind, if any.
    pub kind: Option<PermissionKind>,
    /// The tool call title.
    pub title: String,
}

#[derive(Debug, Default)]
struct ToolInfo {
    kind: Option<ToolKind>,
    title: String,
}

/// Follows tool calls seen in session updates and in permission requests.
///
/// An agent announces a tool call as pending and then asks for permission, so a call is reported
/// as unasked only once it is running or finished (`in_progress`, `completed`, `failed`) and no
/// permission request named it.
#[derive(Debug, Default)]
pub struct ToolTracker {
    calls: HashMap<String, ToolInfo>,
    asked: HashSet<String>,
    reported: HashSet<String>,
}

impl ToolTracker {
    /// Note a tool call announcement or update. Returns the call when it should be logged as
    /// unasked, once per call.
    pub fn observe(
        &mut self,
        id: &str,
        kind: Option<ToolKind>,
        title: Option<String>,
        status: Option<ToolCallStatus>,
    ) -> Option<UnaskedCall> {
        let info = self.calls.entry(id.to_owned()).or_default();
        if kind.is_some() {
            info.kind = kind;
        }
        if let Some(title) = title {
            info.title = title;
        }
        let running = matches!(
            status,
            Some(ToolCallStatus::InProgress | ToolCallStatus::Completed | ToolCallStatus::Failed)
        );
        if !running || self.asked.contains(id) || !self.reported.insert(id.to_owned()) {
            return None;
        }
        Some(UnaskedCall {
            tool_call_id: id.to_owned(),
            kind: permission_kind(info.kind.as_ref()),
            title: info.title.clone(),
        })
    }

    /// Note that a permission request named this call. Returns the title to log: the request's
    /// own, or the one an earlier update gave.
    pub fn mark_asked(&mut self, id: &str, title: Option<String>) -> String {
        self.asked.insert(id.to_owned());
        let info = self.calls.entry(id.to_owned()).or_default();
        if let Some(title) = title {
            info.title = title;
        }
        info.title.clone()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn event(seq: u64, kind: EventKind, payload: Value) -> Event {
        Event {
            seq,
            run_id: "r".to_owned(),
            step_path: Some("/do/0/a".to_owned()),
            attempt: Some(1),
            kind,
            payload,
            at: "2026-01-01T00:00:00.000Z".to_owned(),
        }
    }

    #[test]
    fn inline_backticks_do_not_open_a_fence() {
        let reply = "Use ```x``` here\n```json\n{\"a\":1}\n```";
        assert_eq!(extract_json(reply), Ok(json!({"a": 1})));
    }

    fn started(seq: u64, session_id: Option<&str>) -> Event {
        let payload = match session_id {
            Some(id) => json!({"session_id": id}),
            None => json!({}),
        };
        event(seq, EventKind::SessionStarted, payload)
    }

    fn ended(seq: u64, text: &str, stop: &str) -> Event {
        event(
            seq,
            EventKind::TurnEnded,
            json!({"stop_reason": stop, "text": text, "denied": []}),
        )
    }

    #[test]
    fn extracts_bare_json_text() {
        assert_eq!(extract_json("{\"a\": 1}").unwrap(), json!({"a": 1}));
        assert_eq!(extract_json("[1, 2]").unwrap(), json!([1, 2]));
        assert_eq!(extract_json("3").unwrap(), json!(3));
        assert_eq!(extract_json("\"x\"").unwrap(), json!("x"));
        assert_eq!(
            extract_json("  \n{\"a\": 1}\n\n ").unwrap(),
            json!({"a": 1})
        );
    }

    #[test]
    fn extracts_a_fenced_block_from_prose() {
        let text = "Here is the plan:\n```json\n{\"issue\": 7,\n \"ok\": true}\n```\nDone.";
        assert_eq!(extract_json(text).unwrap(), json!({"issue": 7, "ok": true}));
    }

    #[test]
    fn the_last_json_block_wins() {
        let text = "```json\n{\"n\": 1}\n```\nrevised:\n```json\n{\"n\": 2}\n```";
        assert_eq!(extract_json(text).unwrap(), json!({"n": 2}));
    }

    #[test]
    fn a_non_json_fence_is_ignored_and_the_whole_text_is_tried() {
        let text = "```python\n{\"n\": 1}\n```";
        let message = extract_json(text).unwrap_err();
        assert!(message.contains("not valid JSON"), "{message}");
        // A json block before a later non-json block still wins.
        let text = "```json\n{\"n\": 1}\n```\n```sh\nls\n```";
        assert_eq!(extract_json(text).unwrap(), json!({"n": 1}));
    }

    #[test]
    fn the_info_string_is_case_insensitive_and_spaces_are_ignored() {
        assert_eq!(extract_json("```JSON\n[1]\n```").unwrap(), json!([1]));
        assert_eq!(extract_json("```  json  \n[2]\n```").unwrap(), json!([2]));
    }

    #[test]
    fn a_longer_fence_closes_only_with_at_least_the_same_length() {
        let text = "````json\n{\"s\": \"```\\nnot a close\"}\n```\n{\"x\": 1}\n````";
        // The inner three-backtick line does not close a four-backtick fence.
        let body = last_json_fence(text).unwrap();
        assert!(body.contains("{\"x\": 1}"));
        let ok = "````json\n{\"a\": [1]}\n````";
        assert_eq!(extract_json(ok).unwrap(), json!({"a": [1]}));
    }

    #[test]
    fn an_unterminated_fence_falls_back_to_the_whole_text() {
        let text = "```json\n{\"a\": 1}";
        let message = extract_json(text).unwrap_err();
        assert!(message.contains("not valid JSON"), "{message}");
    }

    #[test]
    fn empty_text_fails_without_quoting_it() {
        let message = extract_json("").unwrap_err();
        assert!(
            message.contains("not valid JSON (`result: json`)"),
            "{message}"
        );
        assert!(message.contains("line 1 column 0"), "{message}");
        let message = extract_json("secret-words here").unwrap_err();
        assert!(!message.contains("secret"), "{message}");
    }

    #[test]
    fn plan_without_history_is_fresh() {
        assert_eq!(resume_plan(&[]).unwrap(), ResumePlan::Fresh);
        let other = event(1, EventKind::PromptSent, json!({"prompt": "x"}));
        assert_eq!(resume_plan(&[other]).unwrap(), ResumePlan::Fresh);
        assert_eq!(resume_plan(&[started(1, None)]).unwrap(), ResumePlan::Fresh);
    }

    #[test]
    fn plan_with_session_only_reattaches() {
        let plan = resume_plan(&[started(1, Some("s1"))]).unwrap();
        assert_eq!(
            plan,
            ResumePlan::Reattach {
                session_id: "s1".to_owned()
            }
        );
    }

    #[test]
    fn plan_with_ended_turn_finishes_from_the_log() {
        let plan = resume_plan(&[started(1, Some("s1")), ended(2, "done", "end_turn")]).unwrap();
        assert_eq!(
            plan,
            ResumePlan::Finished(TurnRecord {
                stop_reason: "end_turn".to_owned(),
                text: "done".to_owned(),
                denied: vec![],
            })
        );
    }

    #[test]
    fn plan_reattaches_when_the_latest_turn_did_not_end_normally() {
        for stop in [
            "cancelled",
            "refusal",
            "max_tokens",
            "max_turn_requests",
            "weird",
        ] {
            let plan = resume_plan(&[started(1, Some("s1")), ended(2, "half", stop)]).unwrap();
            assert_eq!(
                plan,
                ResumePlan::Reattach {
                    session_id: "s1".to_owned()
                },
                "{stop}"
            );
        }
        // Without a stored session there is nothing to reattach to.
        let plan = resume_plan(&[ended(1, "half", "cancelled")]).unwrap();
        assert_eq!(plan, ResumePlan::Fresh);
        // The latest turn decides: an earlier `end_turn` does not outvote a later failure.
        let plan = resume_plan(&[
            started(1, Some("a")),
            ended(2, "first", "end_turn"),
            started(3, Some("b")),
            ended(4, "second", "cancelled"),
        ])
        .unwrap();
        assert_eq!(
            plan,
            ResumePlan::Reattach {
                session_id: "b".to_owned()
            }
        );
    }

    #[test]
    fn plan_over_several_attempts_uses_the_latest_of_each() {
        let plan = resume_plan(&[
            started(1, Some("old")),
            started(2, Some("new")),
            started(3, None),
        ])
        .unwrap();
        assert_eq!(
            plan,
            ResumePlan::Reattach {
                session_id: "new".to_owned()
            }
        );
        let plan = resume_plan(&[
            started(1, Some("a")),
            ended(2, "first", "cancelled"),
            started(3, Some("a")),
            ended(4, "second", "end_turn"),
        ])
        .unwrap();
        let ResumePlan::Finished(record) = plan else {
            panic!("expected a finished plan");
        };
        assert_eq!(record.text, "second");
    }

    #[test]
    fn plan_rejects_an_unreadable_turn_record() {
        let bad = event(
            1,
            EventKind::TurnEnded,
            json!({"text": 3, "stop_reason": "secret-title"}),
        );
        let error = resume_plan(&[bad]).unwrap_err();
        assert!(matches!(error, AcpError::History { .. }));
        let message = error.to_string();
        assert!(message.contains("turn_ended"));
        assert!(message.contains("unreadable"));
        assert!(!message.contains("secret-title"));
        assert!(!message.contains("invalid type"));
    }

    #[test]
    fn attach_order_follows_capabilities() {
        let all = Capabilities {
            load_session: true,
            resume: true,
            close: false,
        };
        assert_eq!(
            attach_order(true, all),
            [Attach::Resumed, Attach::Loaded, Attach::New]
        );
        let load_only = Capabilities {
            load_session: true,
            ..Capabilities::default()
        };
        assert_eq!(attach_order(true, load_only), [Attach::Loaded, Attach::New]);
        assert_eq!(attach_order(true, Capabilities::default()), [Attach::New]);
        assert_eq!(attach_order(false, all), [Attach::New]);
    }

    fn option(id: &str, kind: PermissionOptionKind) -> PermissionOption {
        PermissionOption::new(id.to_owned(), id.to_owned(), kind)
    }

    fn full() -> Vec<PermissionOption> {
        vec![
            option("aa", PermissionOptionKind::AllowAlways),
            option("ao", PermissionOptionKind::AllowOnce),
            option("ra", PermissionOptionKind::RejectAlways),
            option("ro", PermissionOptionKind::RejectOnce),
        ]
    }

    fn chosen(selection: &Selection) -> Option<&str> {
        selection.option_id.as_ref().map(|id| &*id.0)
    }

    #[test]
    fn full_option_set_picks_the_once_options_by_kind() {
        let allow = select_option(&full(), true);
        assert_eq!(
            (allow.answer, chosen(&allow)),
            (Answer::AllowOnce, Some("ao"))
        );
        let deny = select_option(&full(), false);
        assert_eq!(
            (deny.answer, chosen(&deny)),
            (Answer::RejectOnce, Some("ro"))
        );
        // Position does not matter.
        let mut reversed = full();
        reversed.reverse();
        assert_eq!(chosen(&select_option(&reversed, true)), Some("ao"));
        assert_eq!(chosen(&select_option(&reversed, false)), Some("ro"));
    }

    #[test]
    fn missing_allow_once_falls_back_to_reject_once_then_cancelled() {
        let no_allow = vec![
            option("aa", PermissionOptionKind::AllowAlways),
            option("ro", PermissionOptionKind::RejectOnce),
        ];
        let s = select_option(&no_allow, true);
        assert_eq!((s.answer, chosen(&s)), (Answer::RejectOnce, Some("ro")));
        assert!(s.is_denied());

        let only_always = vec![
            option("aa", PermissionOptionKind::AllowAlways),
            option("ra", PermissionOptionKind::RejectAlways),
        ];
        for approve in [true, false] {
            let s = select_option(&only_always, approve);
            assert_eq!((s.answer, s.option_id.clone()), (Answer::Cancelled, None));
            assert_eq!(s.outcome(), RequestPermissionOutcome::Cancelled);
        }
    }

    #[test]
    fn empty_options_answer_cancelled() {
        for approve in [true, false] {
            assert_eq!(select_option(&[], approve).answer, Answer::Cancelled);
        }
    }

    #[test]
    fn deny_without_reject_once_never_picks_allow() {
        let only_allow = vec![
            option("ao", PermissionOptionKind::AllowOnce),
            option("aa", PermissionOptionKind::AllowAlways),
        ];
        assert_eq!(select_option(&only_allow, false).answer, Answer::Cancelled);
    }

    #[test]
    fn selection_becomes_a_selected_outcome() {
        let outcome = select_option(&full(), true).outcome();
        assert_eq!(
            outcome,
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("ao"))
        );
    }

    fn denied(kind: &str) -> DeniedRequest {
        DeniedRequest {
            kind: Some(kind.to_owned()),
            title: "t".to_owned(),
        }
    }

    #[test]
    fn classification_covers_every_stop_reason() {
        let none: [DeniedRequest; 0] = [];
        let some = [denied("edit")];
        assert_eq!(classify_turn("end_turn", &none), TurnOutcome::Completed);
        // A denial does not change a normal end of turn.
        assert_eq!(classify_turn("end_turn", &some), TurnOutcome::Completed);
        assert_eq!(classify_turn("cancelled", &none), TurnOutcome::Cancelled);
        assert_eq!(
            classify_turn("cancelled", &some),
            TurnOutcome::PermissionDenied
        );
        for reason in ["max_tokens", "max_turn_requests", "refusal", "weird"] {
            for denies in [&none[..], &some[..]] {
                let TurnOutcome::Failed(message) = classify_turn(reason, denies) else {
                    panic!("{reason} should fail");
                };
                assert!(message.contains(reason));
            }
        }
    }

    #[test]
    fn stop_reasons_have_snake_case_names() {
        assert_eq!(stop_reason_name(&StopReason::EndTurn), "end_turn");
        assert_eq!(stop_reason_name(&StopReason::Cancelled), "cancelled");
        assert_eq!(stop_reason_name(&StopReason::MaxTokens), "max_tokens");
        assert_eq!(
            stop_reason_name(&StopReason::MaxTurnRequests),
            "max_turn_requests"
        );
        assert_eq!(stop_reason_name(&StopReason::Refusal), "refusal");
    }

    #[test]
    fn tool_kinds_map_to_policy_kinds() {
        use PermissionKind as P;
        let cases = [
            (ToolKind::Read, P::Read),
            (ToolKind::Edit, P::Edit),
            (ToolKind::Delete, P::Delete),
            (ToolKind::Move, P::Move),
            (ToolKind::Search, P::Search),
            (ToolKind::Execute, P::Execute),
            (ToolKind::Think, P::Think),
            (ToolKind::Fetch, P::Fetch),
            (ToolKind::Other, P::Other),
        ];
        for (tool, expected) in cases {
            assert_eq!(permission_kind(Some(&tool)), Some(expected));
            assert_eq!(kind_name(expected), format!("{expected:?}").to_lowercase());
        }
        assert_eq!(permission_kind(None), None);
        assert_eq!(permission_kind(Some(&ToolKind::SwitchMode)), None);
    }

    #[test]
    fn unknown_wire_kinds_become_other() {
        let kind: ToolKind = serde_json::from_value(json!("brand_new_kind")).unwrap();
        assert_eq!(permission_kind(Some(&kind)), Some(PermissionKind::Other));
    }

    #[test]
    fn tracker_reports_an_unasked_call_once_it_runs() {
        let mut t = ToolTracker::default();
        let pending = t.observe(
            "c1",
            Some(ToolKind::Edit),
            Some("Edit a".to_owned()),
            Some(ToolCallStatus::Pending),
        );
        assert_eq!(pending, None);
        let running = t.observe("c1", None, None, Some(ToolCallStatus::InProgress));
        assert_eq!(
            running,
            Some(UnaskedCall {
                tool_call_id: "c1".to_owned(),
                kind: Some(PermissionKind::Edit),
                title: "Edit a".to_owned(),
            })
        );
        // Logged once only.
        assert_eq!(
            t.observe("c1", None, None, Some(ToolCallStatus::Completed)),
            None
        );
    }

    #[test]
    fn tracker_skips_asked_calls() {
        let mut t = ToolTracker::default();
        t.observe("c1", Some(ToolKind::Read), Some("Read".to_owned()), None);
        assert_eq!(t.mark_asked("c1", None), "Read");
        assert_eq!(t.mark_asked("c1", Some("Read b".to_owned())), "Read b");
        assert_eq!(
            t.observe("c1", None, None, Some(ToolCallStatus::InProgress)),
            None
        );
    }

    #[test]
    fn tracker_without_kind_reports_none() {
        let mut t = ToolTracker::default();
        let call = t
            .observe("c9", None, None, Some(ToolCallStatus::Completed))
            .unwrap();
        assert_eq!(call.kind, None);
        assert_eq!(call.title, "");
    }
}
