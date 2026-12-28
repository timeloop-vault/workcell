//! The forge's small REST API under [`BASE`], for the bed's API route (ADR-0040). It takes its own
//! fake Bearer token, never the git credential, and keeps no state.

use std::hint::black_box;

use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{StatusCode, request::Parts};
use axum::response::{IntoResponse as _, Response};
use serde_json::{Value, json};

use super::base64;

/// Where the API of the allowed repository starts. No other repository has one.
const BASE: &str = "/api/v1/repos/acme/allowed";
/// The one credential the API takes. It is fake.
const API_CREDENTIAL: &str = "forge-api-token:sk-test-not-a-real-key";

/// The token of the API: the pre-encoded [`API_CREDENTIAL`]. It is computed when asked for, for
/// the reason of [`super::basic_value`].
pub(crate) fn api_token() -> String {
    base64(black_box(API_CREDENTIAL).as_bytes())
}

fn reply(status: StatusCode, body: &Value) -> Response {
    let headers = [(CONTENT_TYPE, "application/json")];
    (status, headers, body.to_string()).into_response()
}

fn message(status: StatusCode, text: &str) -> Response {
    reply(status, &json!({ "message": text }))
}

fn not_found() -> Response {
    message(StatusCode::NOT_FOUND, "not found")
}

fn number(text: &str) -> Option<u64> {
    let digits = text.bytes().all(|b| b.is_ascii_digit());
    text.parse().ok().filter(|_| digits)
}

fn is_sha(text: &str) -> bool {
    (7..=64).contains(&text.len()) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Answers 201 with what `make` builds from a request body that is a JSON object.
fn created(body: &[u8], make: impl FnOnce(&Value) -> Value) -> Response {
    match serde_json::from_slice::<Value>(body) {
        Ok(request) if request.is_object() => reply(StatusCode::CREATED, &make(&request)),
        _ => message(StatusCode::BAD_REQUEST, "the body is not a JSON object"),
    }
}

fn route(parts: &Parts, body: &[u8]) -> Response {
    let Some(path) = parts
        .uri
        .path()
        .strip_prefix(BASE)
        .and_then(|rest| rest.strip_prefix('/'))
    else {
        return not_found();
    };
    let segments: Vec<&str> = path.split('/').collect();
    match (parts.method.as_str(), segments.as_slice()) {
        ("POST", ["pulls"]) => created(body, |request| {
            json!({
                "number": 7,
                "state": "open",
                "title": request["title"],
                "head": request["head"],
                "base": request["base"],
            })
        }),
        ("POST", ["issues", issue, "comments"]) => number(issue).map_or_else(not_found, |issue| {
            created(
                body,
                |request| json!({ "id": 1, "issue": issue, "body": request["body"] }),
            )
        }),
        ("GET", ["commits", sha, "check-runs"]) if is_sha(sha) => reply(
            StatusCode::OK,
            &json!({
                "total_count": 1,
                "check_runs": [{
                    "name": "build",
                    "status": "completed",
                    "conclusion": "success",
                    "head_sha": sha,
                }],
            }),
        ),
        ("GET", ["pulls", pull, "reviews"]) => number(pull).map_or_else(not_found, |pull| {
            let reviews = json!([{ "id": 1, "state": "APPROVED", "pull": pull }]);
            reply(StatusCode::OK, &reviews)
        }),
        // Answered on purpose, and the bed never lists it as an allowed operation: a refusal of
        // it then cannot be the forge's own 404.
        ("PUT", ["pulls", pull, "merge"]) if number(pull).is_some() => {
            reply(StatusCode::OK, &json!({ "merged": true }))
        }
        _ => not_found(),
    }
}

/// The answer to one API request. Without the token, the body is not read.
pub(super) async fn answer(authorized: bool, parts: &Parts, body: Body) -> Response {
    if !authorized {
        return message(StatusCode::UNAUTHORIZED, "a Bearer token is needed");
    }
    match to_bytes(body, usize::MAX).await {
        Ok(body) => route(parts, &body),
        Err(_) => message(StatusCode::BAD_REQUEST, "cannot read the body"),
    }
}

#[cfg(test)]
mod tests;
