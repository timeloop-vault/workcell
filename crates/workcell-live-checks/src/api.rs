//! serve's REST API on loopback, through [`crate::http`], and a run's events from serve's event
//! log. The bearer token travels in curl's stdin config only: it is in no argument and no output.
//!
//! The token file and the database belong to the serve uid: a caller under another uid gets an
//! "unreadable" error, never "absent".

use std::io::{self, ErrorKind};
use std::path::Path;

use serde_json::{Value, json};
use workcell_engine::{Event, EventLog, EventLogError};

use crate::http::{self, HttpError, Request, Response};
use crate::wait::wait_until;

/// The port the bed gives `workcell serve`.
pub const SERVE_PORT: u16 = 8080;

/// Why a call failed. No variant carries the token, and of a response body only the error code.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("the API token file is absent")]
    TokenAbsent,
    #[error("the API token file cannot be read: {0}")]
    TokenUnreadable(io::Error),
    #[error("the API token is empty or not one line")]
    BadToken,
    #[error("not a run id")]
    BadRunId,
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error("HTTP {status} {code}")]
    Status { status: u16, code: String },
    #[error("the answer is not a run")]
    BadRun,
    #[error("serve ended while the run was awaited")]
    ServeGone,
    #[error("the event log database is absent")]
    DatabaseAbsent,
    #[error("the event log database cannot be reached: {0}")]
    DatabaseUnreadable(io::Error),
    #[error(transparent)]
    EventLog(#[from] EventLogError),
}

/// Where a run is, as the API names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    Completed,
    Failed,
    Interrupted,
}

impl RunState {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }

    /// Nothing more happens to the run in this serve.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        self != Self::Running
    }
}

/// One run as the API answered it.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub state: RunState,
    /// The whole answer: `run_id`, `workflow`, `steps`, `endpoints`, `output`, `error` and the
    /// times.
    pub body: Value,
}

/// A client of one serve. It holds the token, so it has no `Debug`.
pub struct Api {
    base: String,
    token: String,
}

impl Api {
    /// A client of the serve on `127.0.0.1:port` with the token as its file holds it.
    ///
    /// # Errors
    ///
    /// [`ApiError::BadToken`] when the text is empty or more than one line.
    pub fn new(port: u16, token: &str) -> Result<Self, ApiError> {
        let token = token.trim();
        if token.is_empty() || token.contains(char::is_whitespace) {
            return Err(ApiError::BadToken);
        }
        Ok(Self {
            base: format!("http://127.0.0.1:{port}/v1/runs"),
            token: token.to_owned(),
        })
    }

    /// [`Api::new`] with the token read from `file`.
    ///
    /// # Errors
    ///
    /// When the file is absent, unreadable or does not hold one token.
    pub fn from_token_file(port: u16, file: &Path) -> Result<Self, ApiError> {
        let token = std::fs::read_to_string(file).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                ApiError::TokenAbsent
            } else {
                ApiError::TokenUnreadable(error)
            }
        })?;
        Self::new(port, &token)
    }

    fn request(&self, method: &str, url: String, body: Option<String>) -> Request {
        let mut headers = vec![("authorization".into(), format!("Bearer {}", self.token))];
        if body.is_some() {
            headers.push(("content-type".into(), "application/json".into()));
        }
        Request {
            method: method.into(),
            url,
            headers,
            body,
            // A proxy variable must not send the token anywhere but to serve.
            no_proxy: true,
        }
    }

    /// The status of `GET /v1/runs`, the sign that serve answers. A connection not made within
    /// `connect_seconds` is no answer.
    ///
    /// # Errors
    ///
    /// When there is no answer.
    pub fn list_status(&self, connect_seconds: u32) -> Result<u16, ApiError> {
        let request = self.request("GET", self.base.clone(), None);
        Ok(http::send_with_connect_timeout(&request, connect_seconds)?.status)
    }

    /// `GET /v1/runs`: every run serve knows, with its state.
    ///
    /// # Errors
    ///
    /// When there is no answer, or it is not a 200 with a list of runs.
    pub fn list_runs(&self, connect_seconds: u32) -> Result<Vec<(String, RunState)>, ApiError> {
        let request = self.request("GET", self.base.clone(), None);
        parse_list(&http::send_with_connect_timeout(&request, connect_seconds)?)
    }

    fn start_request(&self, workflow: &str, run_id: &str, input: Option<&Value>) -> Request {
        let mut body = json!({"workflow": workflow, "run_id": run_id});
        if let Some(input) = input {
            body["input"] = input.clone();
        }
        self.request("POST", self.base.clone(), Some(body.to_string()))
    }

    /// `POST /v1/runs`: starts `workflow` as run `run_id`.
    ///
    /// # Errors
    ///
    /// When there is no answer, or it is not a 202 with a run.
    pub fn start_run(
        &self,
        workflow: &str,
        run_id: &str,
        input: Option<&Value>,
    ) -> Result<Run, ApiError> {
        check_run_id(run_id)?;
        let response = http::send(&self.start_request(workflow, run_id, input))?;
        parse_run(&response, 202)
    }

    /// `GET /v1/runs/{run_id}`.
    ///
    /// # Errors
    ///
    /// When there is no answer, or it is not a 200 with a run.
    pub fn run(&self, run_id: &str) -> Result<Run, ApiError> {
        check_run_id(run_id)?;
        let url = format!("{}/{run_id}", self.base);
        let response = http::send(&self.request("GET", url, None))?;
        parse_run(&response, 200)
    }

    /// Reads the run until its state is terminal. `on_read` runs after every read, for what can
    /// only be seen while the run is live. There is no deadline: it gives up only when
    /// `serve_alive` says serve is gone. A read with no answer is tried again while serve lives.
    ///
    /// # Errors
    ///
    /// [`ApiError::ServeGone`], or the first answer that is not a run.
    pub fn wait_for_end(
        &self,
        run_id: &str,
        serve_alive: impl FnMut() -> bool,
        on_read: impl FnMut(),
    ) -> Result<Run, ApiError> {
        wait_for_end_with(|| self.run(run_id), serve_alive, on_read)
    }
}

fn wait_for_end_with(
    mut read: impl FnMut() -> Result<Run, ApiError>,
    serve_alive: impl FnMut() -> bool,
    mut on_read: impl FnMut(),
) -> Result<Run, ApiError> {
    let mut end = None;
    wait_until(
        || {
            let answer = read();
            on_read();
            match answer {
                Ok(run) if !run.state.is_terminal() => false,
                Err(ApiError::Http(HttpError::NoAnswer(_))) => false,
                other => {
                    end = Some(other);
                    true
                }
            }
        },
        serve_alive,
    );
    end.unwrap_or(Err(ApiError::ServeGone))
}

/// The rule of `POST /v1/runs`, so that an id is safe in a URL.
fn check_run_id(id: &str) -> Result<(), ApiError> {
    let ok = id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && !id.ends_with('.');
    if ok { Ok(()) } else { Err(ApiError::BadRunId) }
}

fn parse_run(response: &Response, expected: u16) -> Result<Run, ApiError> {
    let body: Option<Value> = serde_json::from_slice(&response.body).ok();
    if response.status != expected {
        let code = body
            .as_ref()
            .and_then(|body| body["error"]["code"].as_str())
            .filter(|code| code.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
            .unwrap_or_default();
        return Err(ApiError::Status {
            status: response.status,
            code: code.to_owned(),
        });
    }
    let body = body.ok_or(ApiError::BadRun)?;
    let state = body["state"]
        .as_str()
        .and_then(RunState::parse)
        .ok_or(ApiError::BadRun)?;
    Ok(Run { state, body })
}

/// Every id is one that `POST /v1/runs` takes.
fn parse_list(response: &Response) -> Result<Vec<(String, RunState)>, ApiError> {
    if response.status != 200 {
        return Err(ApiError::Status {
            status: response.status,
            code: String::new(),
        });
    }
    let body: Value = serde_json::from_slice(&response.body).map_err(|_| ApiError::BadRun)?;
    let runs = body["runs"].as_array().ok_or(ApiError::BadRun)?;
    runs.iter()
        .map(|run| {
            let id = run["run_id"].as_str().ok_or(ApiError::BadRun)?;
            check_run_id(id)?;
            let state = run["state"].as_str().and_then(RunState::parse);
            Ok((id.to_owned(), state.ok_or(ApiError::BadRun)?))
        })
        .collect()
}

/// The events of `run_id` from serve's database, in order. The database is opened read-only, so
/// that serve, which has it open, is not disturbed.
///
/// # Errors
///
/// When the database is absent, cannot be reached or is not an event log.
pub fn read_events(database: &Path, run_id: &str) -> Result<Vec<Event>, ApiError> {
    std::fs::metadata(database).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            ApiError::DatabaseAbsent
        } else {
            ApiError::DatabaseUnreadable(error)
        }
    })?;
    Ok(EventLog::open_read_only(database)?.events(run_id)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "not-a-real-token";

    fn response(status: u16, body: &str) -> Response {
        Response {
            status,
            body: body.into(),
        }
    }

    fn run(state: RunState) -> Run {
        Run {
            state,
            body: Value::Null,
        }
    }

    #[test]
    fn requests() {
        let api = Api::new(SERVE_PORT, &format!("{TOKEN}\n")).unwrap();
        let start = api.start_request("hello", "e2e-1", None);
        assert_eq!(start.method, "POST");
        assert_eq!(start.url, "http://127.0.0.1:8080/v1/runs");
        assert_eq!(start.headers[0].1, format!("Bearer {TOKEN}"));
        assert_eq!(
            serde_json::from_str::<Value>(&start.body.unwrap()).unwrap(),
            json!({"workflow": "hello", "run_id": "e2e-1"})
        );
        let input = json!({"one": "a b"});
        let body = api.start_request("w", "r", Some(&input)).body.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["input"],
            input
        );
        assert!(start.no_proxy);
    }

    #[test]
    fn tokens_and_run_ids() {
        for bad in ["", "\n", "a b", "a\nb"] {
            assert!(matches!(Api::new(1, bad), Err(ApiError::BadToken)));
        }
        let absent = Api::from_token_file(1, Path::new("no-such-token-file"));
        assert!(matches!(absent, Err(ApiError::TokenAbsent)));
        assert!(check_run_id("c7-ab.c_1").is_ok());
        for bad in ["", "-a", "a/b", "a?b", "a.", &"a".repeat(129)] {
            assert!(check_run_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn answers() {
        let parsed = parse_run(&response(200, r#"{"state":"failed","steps":[]}"#), 200).unwrap();
        assert_eq!(parsed.state, RunState::Failed);
        assert!(parsed.state.is_terminal());
        let refused = response(409, r#"{"error":{"code":"run_exists","message":"x"}}"#);
        assert_eq!(
            parse_run(&refused, 202).unwrap_err().to_string(),
            "HTTP 409 run_exists"
        );
        for bad in ["", "{}", r#"{"state":"done"}"#] {
            assert!(matches!(
                parse_run(&response(200, bad), 200),
                Err(ApiError::BadRun)
            ));
        }
    }

    #[test]
    fn lists() {
        let body = r#"{"runs":[{"run_id":"a","state":"running"},{"run_id":"b","state":"failed"}]}"#;
        let runs = parse_list(&response(200, body)).unwrap();
        let expected = [("a", RunState::Running), ("b", RunState::Failed)];
        assert_eq!(runs, expected.map(|(id, state)| (id.to_owned(), state)));
        for bad in ["{}", r#"{"runs":[{"run_id":"a b","state":"running"}]}"#] {
            assert!(parse_list(&response(200, bad)).is_err(), "{bad}");
        }
        assert!(parse_list(&response(500, body)).is_err());
    }

    #[test]
    fn waiting_ends_on_the_state_or_with_serve() {
        let mut answers = vec![
            Ok(run(RunState::Interrupted)),
            Err(ApiError::Http(HttpError::NoAnswer(7))),
            Ok(run(RunState::Running)),
        ];
        let mut reads = 0;
        let end = wait_for_end_with(|| answers.pop().unwrap(), || true, || reads += 1).unwrap();
        assert_eq!((end.state, reads), (RunState::Interrupted, 3));
        let gone = wait_for_end_with(|| Ok(run(RunState::Running)), || false, || {});
        assert!(matches!(gone, Err(ApiError::ServeGone)));
        let refused = wait_for_end_with(|| Err(ApiError::BadRun), || true, || {});
        assert!(matches!(refused, Err(ApiError::BadRun)));
    }

    #[test]
    fn events_of_an_absent_database() {
        assert!(matches!(
            read_events(Path::new("no-such-database"), "r"),
            Err(ApiError::DatabaseAbsent)
        ));
    }
}
