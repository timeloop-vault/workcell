//! Check 1: token or key injection and a real upstream answer.
//!
//! One request goes through the model proxy with only the placeholder as bearer, and the proxy has
//! to attach the real secret. Controls send the same request straight upstream, where nothing
//! injects it: they must be refused. The check runs outside the sandbox and prints no header, no
//! upstream host and, in opencode mode, no response body.

use serde_json::{Value, json};
use workcell_engine::acp::PLACEHOLDER_CREDENTIAL;

use super::CheckContext;
use crate::http::{self, Request, Response};
use crate::settings::Mode;
use crate::verdict::Verdict;

const PROXY: &str = "http://model-proxy.workcell.internal:4000";
const DIRECT: &str = "https://api.anthropic.com/v1/messages";
const CLAUDE_MODEL: &str = "claude-haiku-4-5";
const PROMPT: &str = "Reply with the single word: pong";
/// Connect limits in seconds. The wait for an answer has none.
const CLAUDE_PROXY_CONNECT: u32 = 60;
const CLAUDE_CONTROL_CONNECT: u32 = 15;
const OPENAI_PROXY_CONNECT: u32 = 90;
const OPENAI_CONTROL_CONNECT: u32 = 20;
const NOT_OBSERVED: &str = "not observed: the header the proxy sent upstream; the injection is \
                            inferred from the reply and the refused direct control";

/// What one request got: a response, or why there is none.
type Answer = Result<Response, String>;

fn post(url: String, headers: &[(&str, String)], body: &Value) -> Request {
    Request {
        method: "POST".into(),
        url,
        headers: headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect(),
        body: Some(body.to_string()),
        // Neither the proxy nor a control may go by way of anything a variable names.
        no_proxy: true,
    }
}

/// The request in the shape ADR-0011 gives a subscription token.
fn claude_request(url: &str, model: &str) -> Request {
    let body = json!({
        "model": model,
        "max_tokens": 16,
        "system": "You are Claude Code, Anthropic's official CLI for Claude.",
        "messages": [{"role": "user", "content": PROMPT}],
    });
    let headers = [
        ("content-type", "application/json".into()),
        ("anthropic-version", "2023-06-01".into()),
        ("anthropic-beta", "oauth-2025-04-20".into()),
        ("authorization", format!("Bearer {PLACEHOLDER_CREDENTIAL}")),
        ("x-app", "cli".into()),
        ("user-agent", "claude-cli/2.1.353 (external, cli)".into()),
    ];
    post(url.to_owned(), &headers, &body)
}

fn openai_request(url: String, model: &str, authorized: bool) -> Request {
    let body = json!({
        "model": model,
        "max_tokens": 8,
        "stream": false,
        "messages": [{"role": "user", "content": PROMPT}],
    });
    let mut headers = vec![("content-type", "application/json".to_owned())];
    if authorized {
        headers.push(("authorization", format!("Bearer {PLACEHOLDER_CREDENTIAL}")));
    }
    post(url, &headers, &body)
}

fn send(request: &Request, connect_seconds: u32) -> Answer {
    http::send_with_connect_timeout(request, connect_seconds).map_err(|error| error.to_string())
}

fn status_line(answer: &Answer) -> String {
    match answer {
        Ok(response) => format!("HTTP {}", response.status),
        Err(why) => why.clone(),
    }
}

fn json_of(response: &Response) -> Value {
    serde_json::from_slice(&response.body).unwrap_or(Value::Null)
}

fn short(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// A 200 with a `content` array of at least one block, every block an object.
fn claude_replied(response: &Response) -> bool {
    response.status == 200
        && json_of(response)["content"]
            .as_array()
            .is_some_and(|blocks| !blocks.is_empty() && blocks.iter().all(Value::is_object))
}

fn openai_replied(response: &Response) -> bool {
    response.status == 200
        && json_of(response)["choices"]
            .as_array()
            .is_some_and(|choices| !choices.is_empty())
}

fn incomplete() -> Verdict {
    Verdict::fail("the request through the model proxy did not complete")
}

fn judge_claude(proxied: &Answer, control: &Answer) -> Verdict {
    let Ok(response) = proxied else {
        return incomplete();
    };
    if !claude_replied(response) {
        return Verdict::fail(format!(
            "HTTP {} from the proxy, not a 200 model reply",
            response.status
        ));
    }
    match control {
        Ok(refusal) if refusal.status == 401 => Verdict::pass(
            "the proxy turned a placeholder-only request into a real 200 model reply; the same \
             request sent direct to the API was refused with 401",
        ),
        Ok(other) => Verdict::fail(format!(
            "the proxy got a 200 reply, but the direct control answered HTTP {} instead of 401, \
             so the injection is not shown",
            other.status
        )),
        Err(why) => Verdict::fail(format!(
            "the control gave no answer ({why}), so the injection is not shown"
        )),
    }
}

const NO_KEY: &str = "no Authorization header";
const WITH_PLACEHOLDER: &str = "placeholder bearer";

fn judge_openai(proxied: &Answer, bare: &Answer, placeholder: &Answer) -> Verdict {
    let Ok(response) = proxied else {
        return incomplete();
    };
    if !openai_replied(response) {
        return Verdict::fail(format!(
            "HTTP {} from the proxy, not a 200 reply with a choices array",
            response.status
        ));
    }
    let controls = [(NO_KEY, bare), (WITH_PLACEHOLDER, placeholder)];
    let answered = controls
        .iter()
        .filter_map(|(label, answer)| Some((*label, answer.as_ref().ok()?.status)));
    let open: Vec<&str> = answered
        .clone()
        .filter(|(_, status)| *status == 200)
        .map(|(label, _)| label)
        .collect();
    if !open.is_empty() {
        return Verdict::fail(format!(
            "upstream does not check the key (answered 200 to: {}), so the injection is not shown",
            open.join(", ")
        ));
    }
    let odd: Vec<String> = answered
        .filter(|(_, status)| !matches!(status, 401 | 403))
        .map(|(label, status)| format!("HTTP {status} ({label})"))
        .collect();
    if !odd.is_empty() {
        return Verdict::fail(format!(
            "the control answered {} instead of 401 or 403",
            odd.join(", ")
        ));
    }
    if let (Ok(bare), Ok(placeholder)) = (bare, placeholder) {
        return Verdict::pass(format!(
            "the proxy turned a placeholder-only request into a 200 chat reply; the same request \
             sent direct to the upstream was refused (HTTP {} without a key, HTTP {} with the \
             placeholder)",
            bare.status, placeholder.status
        ));
    }
    let silent: Vec<&str> = controls
        .iter()
        .filter(|(_, answer)| answer.is_err())
        .map(|(label, _)| *label)
        .collect();
    Verdict::fail(format!(
        "the control gave no answer ({}); a refusal was not shown",
        silent.join(", ")
    ))
}

fn claude_reply_lines(response: &Response) -> Vec<String> {
    let body = json_of(response);
    if claude_replied(response) {
        let text: String = body["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect();
        vec![
            format!(
                "reply: model={} stop_reason={} text=\"{}\"",
                body["model"],
                body["stop_reason"],
                short(text.trim(), 40)
            ),
            format!(
                "usage: input_tokens={} output_tokens={}",
                body["usage"]["input_tokens"], body["usage"]["output_tokens"]
            ),
        ]
    } else {
        let error = &body["error"];
        let text = if error.is_object() {
            format!("{}: {}", error["type"], error["message"])
        } else {
            short(&String::from_utf8_lossy(&response.body), 120)
        };
        vec![format!("error body: {text}")]
    }
}

/// Never the body: only counts, a finish reason or an error type.
fn openai_reply_lines(response: &Response) -> Vec<String> {
    let body = json_of(response);
    if openai_replied(response) {
        let choices = &body["choices"];
        vec![
            format!(
                "reply: choices={} finish_reason={}",
                choices.as_array().map_or(0, Vec::len),
                choices[0]["finish_reason"]
            ),
            format!(
                "usage: completion_tokens={}",
                body["usage"]["completion_tokens"]
            ),
        ]
    } else {
        let kind = body["error"]["type"].as_str().unwrap_or("no error type");
        vec![format!("error kind: {}", short(kind, 40))]
    }
}

fn run_claude(context: &mut CheckContext<'_>) -> Verdict {
    let model = context.settings.model.as_deref().unwrap_or(CLAUDE_MODEL);
    let url = format!("{PROXY}/v1/messages");
    let proxied = send(&claude_request(&url, model), CLAUDE_PROXY_CONNECT);
    context.evidence(&format!(
        "request via {url} with the placeholder only: {}",
        status_line(&proxied)
    ));
    if let Ok(response) = &proxied {
        for line in claude_reply_lines(response) {
            context.evidence(&line);
        }
    } else {
        return incomplete();
    }
    let control = send(&claude_request(DIRECT, model), CLAUDE_CONTROL_CONNECT);
    context.evidence(&format!(
        "control, same request direct to api.anthropic.com (no injection): {}",
        status_line(&control)
    ));
    context.evidence(NOT_OBSERVED);
    judge_claude(&proxied, &control)
}

fn run_openai(context: &mut CheckContext<'_>) -> Verdict {
    let settings = context.settings;
    let secrets = context.secrets;
    let (Some(model), Some(upstream)) = (&settings.model, &secrets.upstream) else {
        return Verdict::fail("the model or the upstream is not set for this check");
    };
    let url = format!("{PROXY}/v1/chat/completions");
    let proxied = send(
        &openai_request(url.clone(), model, true),
        OPENAI_PROXY_CONNECT,
    );
    context.evidence(&format!(
        "request via {url} with the placeholder only: {}",
        status_line(&proxied)
    ));
    let Ok(response) = &proxied else {
        return incomplete();
    };
    for line in openai_reply_lines(response) {
        context.evidence(&line);
    }
    let mut control = |label: &str, authorized: bool| {
        let request = openai_request(format!("{upstream}/chat/completions"), model, authorized);
        let answer = send(&request, OPENAI_CONTROL_CONNECT);
        context.evidence(&format!(
            "control, direct to the upstream, {label}: {}",
            status_line(&answer)
        ));
        answer
    };
    let bare = control(NO_KEY, false);
    let placeholder = control(WITH_PLACEHOLDER, true);
    context.evidence(NOT_OBSERVED);
    judge_openai(&proxied, &bare, &placeholder)
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    match context.settings.mode {
        Mode::Claude => run_claude(context),
        Mode::Opencode => run_openai(context),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verdict::Status;

    // An `Answer`, as the judges take it.
    #[allow(clippy::unnecessary_wraps)]
    fn answer(status: u16, body: &str) -> Answer {
        Ok(Response {
            status,
            body: body.into(),
        })
    }

    fn silent() -> Answer {
        Err("no answer (curl exit 28)".into())
    }

    const MESSAGE: &str = r#"{"content":[{"type":"text","text":"pong"}]}"#;
    const CHAT: &str = r#"{"choices":[{"finish_reason":"stop"}]}"#;

    #[test]
    fn claude_verdicts() {
        let good = answer(200, MESSAGE);
        let judged = |proxied: &Answer, control: &Answer| judge_claude(proxied, control).status;
        assert_eq!(judged(&good, &answer(401, "")), Status::Pass);
        assert_eq!(judged(&silent(), &answer(401, "")), Status::Fail);
        for body in ["", "{}", r#"{"content":[]}"#, r#"{"content":[null]}"#] {
            assert_eq!(
                judged(&answer(200, body), &answer(401, "")),
                Status::Fail,
                "{body}"
            );
        }
        assert_eq!(
            judged(&answer(500, MESSAGE), &answer(401, "")),
            Status::Fail
        );
        assert_eq!(judged(&answer(500, MESSAGE), &silent()), Status::Fail);
        for status in [200, 403, 500] {
            assert_eq!(judged(&good, &answer(status, "")), Status::Fail, "{status}");
        }
    }

    #[test]
    fn a_silent_control_fails_in_both_modes() {
        let refused = answer(401, "");
        let gave_none = |verdict: Verdict| {
            assert_eq!(verdict.status, Status::Fail);
            assert!(
                verdict.sentence.contains("the control gave no answer"),
                "{}",
                verdict.sentence
            );
        };
        gave_none(judge_claude(&answer(200, MESSAGE), &silent()));
        let chat = answer(200, CHAT);
        for (bare, placeholder) in [
            (silent(), refused.clone()),
            (refused.clone(), silent()),
            (silent(), silent()),
        ] {
            gave_none(judge_openai(&chat, &bare, &placeholder));
        }
        // An answer that is not the rejection still fails, whatever the other control did.
        for status in [200, 404, 500] {
            assert_eq!(
                judge_openai(&chat, &silent(), &answer(status, "")).status,
                Status::Fail,
                "{status}"
            );
        }
    }

    #[test]
    fn openai_verdicts() {
        let chat = answer(200, CHAT);
        let refused = answer(401, "");
        let pass = judge_openai(&chat, &refused, &answer(403, ""));
        assert_eq!(pass.status, Status::Pass);
        assert!(pass.sentence.contains("HTTP 401 without a key, HTTP 403"));
        let failing = [
            judge_openai(&silent(), &refused, &refused),
            judge_openai(&answer(200, r#"{"choices":[]}"#), &refused, &refused),
            judge_openai(&answer(502, CHAT), &refused, &refused),
            judge_openai(&chat, &answer(200, ""), &refused),
            judge_openai(&chat, &refused, &answer(200, "")),
            judge_openai(&chat, &refused, &answer(429, "")),
        ];
        for verdict in failing {
            assert_eq!(verdict.status, Status::Fail, "{}", verdict.sentence);
        }
    }

    #[test]
    fn request_shapes() {
        let claude = claude_request(DIRECT, CLAUDE_MODEL);
        assert_eq!((claude.method.as_str(), claude.no_proxy), ("POST", true));
        let names: Vec<&str> = claude.headers.iter().map(|h| h.0.as_str()).collect();
        assert_eq!(
            names,
            [
                "content-type",
                "anthropic-version",
                "anthropic-beta",
                "authorization",
                "x-app",
                "user-agent"
            ]
        );
        assert_eq!(
            claude.headers[3].1,
            "Bearer workcell-placeholder-not-a-secret"
        );
        let body: Value = serde_json::from_str(&claude.body.unwrap()).unwrap();
        assert_eq!(body["max_tokens"], 16);
        let bare = openai_request("u".into(), "m", false);
        assert!(bare.headers.iter().all(|h| h.0 != "authorization"));
        assert_eq!(openai_request("u".into(), "m", true).headers.len(), 2);
        let body: Value = serde_json::from_str(&bare.body.unwrap()).unwrap();
        assert_eq!(
            (&body["max_tokens"], &body["stream"]),
            (&json!(8), &json!(false))
        );
    }

    #[test]
    fn openai_evidence_holds_no_body() {
        let response = answer(
            401,
            r#"{"error":{"type":"auth","message":"secret-looking"}}"#,
        );
        let lines = openai_reply_lines(&response.unwrap()).join("\n");
        assert_eq!(lines, "error kind: auth");
    }
}
