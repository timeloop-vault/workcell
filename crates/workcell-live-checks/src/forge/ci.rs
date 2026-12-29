//! A stub CI system under [`BASE`], shaped like the part of the GitHub Actions REST API that the
//! CI example workflow uses (ADR-0041). It takes its own fake Bearer token, never the forge API's
//! token or the git credential. It keeps its runs in memory and builds nothing: a run moves on
//! when it is read, never with time.

use std::hint::black_box;
use std::sync::{Mutex, PoisonError};

use axum::http::{StatusCode, request::Parts};
use axum::response::Response;
use serde_json::{Value, json};

use super::api::{is_full_id, message, not_found, number, reply};
use super::base64;

/// Where the API of the CI repository starts.
const BASE: &str = "/api/v1/repos/acme/ci-definitions";
/// The one credential the CI system takes. It is fake.
const CI_CREDENTIAL: &str = "ci-start-token:sk-test-not-a-real-key";
/// The id of the first run.
const FIRST_RUN: u64 = 4201;
/// The digest of the one artifact of a successful run. It is fake.
const DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000001";
/// A start whose `inputs.request` contains this gets a run whose result step names 40 zeros
/// instead of the commit: a wrong result on request.
pub(crate) const WRONG_COMMIT_MARKER: &str = "other-commit";

/// The token of the CI system: the pre-encoded [`CI_CREDENTIAL`]. It is computed when asked for,
/// for the reason of [`super::basic_value`].
pub(crate) fn ci_token() -> String {
    base64(black_box(CI_CREDENTIAL).as_bytes())
}

/// Whether `path` is one of the CI system's, and so takes its token.
pub(super) fn serves(path: &str) -> bool {
    path.strip_prefix(BASE)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[derive(Clone, Copy)]
enum Progress {
    Unread,
    ReadOnce,
    Succeeded,
    Cancelled,
}

struct Run {
    id: u64,
    commit: String,
    request: String,
    progress: Progress,
}

impl Run {
    fn completed(&self) -> bool {
        matches!(self.progress, Progress::Succeeded | Progress::Cancelled)
    }

    /// The run's `status` and `conclusion`.
    fn state(&self) -> (&'static str, Option<&'static str>) {
        match self.progress {
            Progress::Unread | Progress::ReadOnce => ("in_progress", None),
            Progress::Succeeded => ("completed", Some("success")),
            Progress::Cancelled => ("completed", Some("cancelled")),
        }
    }

    /// The first read finds the run in progress, every later one finds it completed.
    fn read(&mut self) -> Response {
        self.progress = match self.progress {
            Progress::Unread => Progress::ReadOnce,
            Progress::ReadOnce => Progress::Succeeded,
            done @ (Progress::Succeeded | Progress::Cancelled) => done,
        };
        let (status, conclusion) = self.state();
        let body = json!({ "id": self.id, "status": status, "conclusion": conclusion });
        reply(StatusCode::OK, &body)
    }

    /// One job. Only a successful run has the step that names the commit and the artifact.
    fn jobs(&self) -> Response {
        let (status, conclusion) = self.state();
        let mut steps = vec![json!({ "name": "build", "conclusion": conclusion })];
        if matches!(self.progress, Progress::Succeeded) {
            let commit = if self.request.contains(WRONG_COMMIT_MARKER) {
                "0".repeat(40)
            } else {
                self.commit.clone()
            };
            let name = format!("result sha={commit} artifact={DIGEST}");
            steps.push(json!({ "name": name, "conclusion": conclusion }));
        }
        let job = json!({
            "name": "build", "status": status, "conclusion": conclusion, "steps": steps,
        });
        reply(StatusCode::OK, &json!({ "total_count": 1, "jobs": [job] }))
    }

    fn artifacts(&self) -> Response {
        let artifacts = if matches!(self.progress, Progress::Succeeded) {
            vec![json!({ "id": self.id, "name": "app", "digest": DIGEST })]
        } else {
            Vec::new()
        };
        let body = json!({ "total_count": artifacts.len(), "artifacts": artifacts });
        reply(StatusCode::OK, &body)
    }

    fn cancel(&mut self) -> Response {
        if self.completed() {
            return message(StatusCode::CONFLICT, "the run is completed");
        }
        self.progress = Progress::Cancelled;
        reply(StatusCode::ACCEPTED, &json!({}))
    }
}

/// Makes a run from the body of a start, or none if the body is not one.
fn start(runs: &mut Vec<Run>, body: &[u8]) -> Response {
    let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let commit = body["inputs"]["commit"].as_str().filter(|c| is_full_id(c));
    let request = body["inputs"]["request"].as_str().filter(|r| !r.is_empty());
    let (true, Some(commit), Some(request)) = (body["ref"].is_string(), commit, request) else {
        return message(
            StatusCode::BAD_REQUEST,
            "a start needs ref, inputs.commit and inputs.request",
        );
    };
    let id = runs.last().map_or(FIRST_RUN, |run| run.id + 1);
    runs.push(Run {
        id,
        commit: commit.to_owned(),
        request: request.to_owned(),
        progress: Progress::Unread,
    });
    reply(StatusCode::OK, &json!({ "workflow_run_id": id }))
}

/// The runs, newest first. Listing is not a read of a run.
fn list(runs: &[Run]) -> Response {
    let listed: Vec<Value> = runs
        .iter()
        .rev()
        .map(|run| {
            let (status, conclusion) = run.state();
            json!({
                "id": run.id,
                "display_title": run.request,
                "status": status,
                "conclusion": conclusion,
            })
        })
        .collect();
    let body = json!({ "total_count": listed.len(), "workflow_runs": listed });
    reply(StatusCode::OK, &body)
}

/// The CI system's state.
#[derive(Default)]
pub(super) struct Ci(Mutex<Vec<Run>>);

impl Ci {
    /// The answer to one request that has the token.
    pub(super) fn route(&self, parts: &Parts, body: &[u8]) -> Response {
        let Some(path) = parts
            .uri
            .path()
            .strip_prefix(BASE)
            .and_then(|rest| rest.strip_prefix("/actions/"))
        else {
            return not_found();
        };
        let segments: Vec<&str> = path.split('/').collect();
        let mut runs = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (id, rest) = match (parts.method.as_str(), segments.as_slice()) {
            ("POST", ["workflows", "build.yml", "dispatches"]) => return start(&mut runs, body),
            ("GET", ["runs"]) => return list(&runs),
            (_, ["runs", id, rest @ ..]) => (number(id), rest),
            _ => return not_found(),
        };
        let Some(run) = runs.iter_mut().find(|run| Some(run.id) == id) else {
            return not_found();
        };
        match (parts.method.as_str(), rest) {
            ("GET", []) => run.read(),
            ("GET", ["jobs"]) => run.jobs(),
            ("GET", ["artifacts"]) => run.artifacts(),
            ("POST", ["cancel"]) => run.cancel(),
            // Answered on purpose, and the bed never lists it as an allowed operation: a refusal
            // of it then cannot be the stub's own 404. It changes nothing.
            ("POST", ["force-cancel"]) => reply(StatusCode::ACCEPTED, &json!({})),
            _ => not_found(),
        }
    }
}

#[cfg(test)]
mod tests;
