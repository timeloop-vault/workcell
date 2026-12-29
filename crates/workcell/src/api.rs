//! The control plane REST API: the router, its handlers, the JSON types and the `OpenAPI` document.
//!
//! The router is generic over the engine, so a test can drive it with a stub executor and
//! `tower::ServiceExt::oneshot`, without a socket or a real harness.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi, ToSchema};
use workcell_engine::{
    EndpointStatus, Engine, FailedOutcome, RunFailure, RunPhase, RunRegistry, RunStatus,
    StartError, StepPhase, StepStatus, Workflow,
};

mod auth;
#[cfg(test)]
mod openapi_tests;
mod rerun;
#[cfg(test)]
mod rerun_tests;
#[cfg(test)]
mod tests;

pub use auth::ApiToken;

/// The longest run id a caller may send.
const MAX_RUN_ID_LEN: usize = 128;

/// The workflows the server knows, keyed by `document.name`.
pub type WorkflowMap = BTreeMap<String, Workflow>;

/// The body of `POST /v1/runs`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartRunRequest {
    /// The name of a workflow the server loaded (`document.name`).
    pub workflow: String,
    /// The run input. Any JSON value; `null` when absent.
    #[serde(default)]
    pub input: Value,
    /// An optional run id of 1 to 128 characters: letters, digits, `.`, `_` and `-`, starting with
    /// a letter or digit and not ending with a dot. The server generates a UUID when absent.
    #[serde(default)]
    pub run_id: Option<String>,
}

/// Where a run is.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// The run is active in this server.
    Running,
    /// The run completed.
    Completed,
    /// The run failed. It can be rerun under the same run id; a start with a new run id is a new
    /// run.
    Failed,
    /// The run started, did not finish and is not active.
    Interrupted,
}

/// Where a step is.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    /// The latest attempt started and has not ended.
    Running,
    /// The latest attempt completed.
    Completed,
    /// The latest attempt failed.
    Failed,
    /// The step was passed over without running.
    Skipped,
}

/// Why a step was passed over.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// The task's `if` condition was false.
    Condition,
    /// A `then` jump went past the step.
    Jumped,
    /// A `then: exit` left the task list.
    Exited,
    /// A `then: end` ended the workflow.
    Ended,
}

/// What is known about the effect of a failed step, when that needs saying.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    /// A write may or may not have been carried out.
    Unknown,
}

/// What an endpoint makes run code, as the operator states it.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum EndpointTrust {
    /// The code runs on a machine that is thrown away afterwards.
    Disposable,
    /// The code runs on a machine kept for this work.
    Dedicated,
    /// The endpoint makes no machine run code.
    None,
}

/// An endpoint other than `forge` that the workflow uses.
#[derive(Debug, Serialize, ToSchema)]
pub struct EndpointBody {
    /// The endpoint name.
    pub name: String,
    /// Every trust class recorded for the run, in order, normally one. Empty when the run was
    /// recorded before classes were.
    pub trust: Vec<EndpointTrust>,
}

/// One step of a run.
#[derive(Debug, Serialize, ToSchema)]
pub struct StepBody {
    /// The step path, such as `/do/0/build`.
    pub step_path: String,
    /// The task name.
    pub name: String,
    /// Where the step is.
    pub state: StepState,
    /// How many times the step started.
    pub attempts: u32,
    /// The failure message, while the step is failed.
    pub error: Option<String>,
    /// Set while the step is failed and it is not known whether its write was carried out; left
    /// out otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<StepOutcome>,
    /// Why the step was passed over, while the step is skipped.
    pub skip_reason: Option<SkipReason>,
}

/// Why a run failed.
#[derive(Debug, Serialize, ToSchema)]
pub struct RunFailureBody {
    /// The failed step, when a step caused the failure.
    pub step_path: Option<String>,
    /// The failure message.
    pub message: String,
}

/// The status of one run.
#[derive(Debug, Serialize, ToSchema)]
pub struct RunBody {
    /// The run id.
    pub run_id: String,
    /// The workflow name, once the run has started.
    pub workflow: Option<String>,
    /// Where the run is.
    pub state: RunState,
    /// How many times the run was rerun after a failure.
    pub reruns: u32,
    /// The steps seen so far, in order of first appearance.
    pub steps: Vec<StepBody>,
    /// The endpoints other than `forge` that the workflow uses, sorted by name.
    pub endpoints: Vec<EndpointBody>,
    /// The output, once the run completed. Any JSON value.
    pub output: Option<Value>,
    /// The failure, while the run is failed.
    pub error: Option<RunFailureBody>,
    /// When the run started (UTC, RFC 3339).
    pub started_at: Option<String>,
    /// When the run completed or failed (UTC, RFC 3339).
    pub ended_at: Option<String>,
}

/// The body of `GET /v1/runs`.
#[derive(Debug, Serialize, ToSchema)]
pub struct RunListBody {
    /// Every known run, oldest first.
    pub runs: Vec<RunBody>,
}

/// The inside of every error response.
#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorDetail {
    /// A stable `snake_case` code.
    pub code: String,
    /// A human-readable message. It never carries file paths or configuration.
    pub message: String,
}

/// The body of every error response.
#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorBody {
    /// What went wrong.
    pub error: ErrorDetail,
}

impl From<RunPhase> for RunState {
    fn from(phase: RunPhase) -> Self {
        match phase {
            RunPhase::Running => Self::Running,
            RunPhase::Completed => Self::Completed,
            RunPhase::Failed => Self::Failed,
            RunPhase::Interrupted => Self::Interrupted,
        }
    }
}

impl From<StepPhase> for StepState {
    fn from(phase: StepPhase) -> Self {
        match phase {
            StepPhase::Running => Self::Running,
            StepPhase::Completed => Self::Completed,
            StepPhase::Failed => Self::Failed,
            StepPhase::Skipped => Self::Skipped,
        }
    }
}

impl From<workcell_engine::SkipReason> for SkipReason {
    fn from(reason: workcell_engine::SkipReason) -> Self {
        match reason {
            workcell_engine::SkipReason::Condition => Self::Condition,
            workcell_engine::SkipReason::Jumped => Self::Jumped,
            workcell_engine::SkipReason::Exited => Self::Exited,
            workcell_engine::SkipReason::Ended => Self::Ended,
        }
    }
}

impl From<FailedOutcome> for StepOutcome {
    fn from(outcome: FailedOutcome) -> Self {
        match outcome {
            FailedOutcome::Unknown => Self::Unknown,
        }
    }
}

impl From<workcell_engine::EndpointTrust> for EndpointTrust {
    fn from(trust: workcell_engine::EndpointTrust) -> Self {
        match trust {
            workcell_engine::EndpointTrust::Disposable => Self::Disposable,
            workcell_engine::EndpointTrust::Dedicated => Self::Dedicated,
            workcell_engine::EndpointTrust::None => Self::None,
        }
    }
}

impl From<EndpointStatus> for EndpointBody {
    fn from(endpoint: EndpointStatus) -> Self {
        Self {
            name: endpoint.name,
            trust: endpoint.trust.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<StepStatus> for StepBody {
    fn from(step: StepStatus) -> Self {
        Self {
            step_path: step.step_path,
            name: step.name,
            state: step.state.into(),
            attempts: step.attempts,
            error: step.error,
            outcome: step.outcome.map(Into::into),
            skip_reason: step.skip_reason.map(Into::into),
        }
    }
}

impl From<RunFailure> for RunFailureBody {
    fn from(failure: RunFailure) -> Self {
        Self {
            step_path: failure.step_path,
            message: failure.message,
        }
    }
}

impl From<RunStatus> for RunBody {
    fn from(status: RunStatus) -> Self {
        Self {
            run_id: status.run_id,
            workflow: status.workflow,
            state: status.state.into(),
            reruns: status.reruns,
            steps: status.steps.into_iter().map(Into::into).collect(),
            endpoints: status.endpoints.into_iter().map(Into::into).collect(),
            output: status.output,
            error: status.error.map(Into::into),
            started_at: status.started_at,
            ended_at: status.ended_at,
        }
    }
}

/// An error response: a status and the one error shape.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }

    fn run_not_found(run_id: &str) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "run_not_found",
            format!("no run `{run_id}`"),
        )
    }

    /// A 500 with a generic message. The detail goes to stderr only.
    fn internal(context: &str, detail: &dyn std::fmt::Display) -> Self {
        eprintln!("internal error: {context}: {detail}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "internal error",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorBody {
            error: ErrorDetail {
                code: self.code.to_owned(),
                message: self.message,
            },
        };
        (self.status, axum::Json(body)).into_response()
    }
}

/// True for a run id a caller may send: `[A-Za-z0-9][A-Za-z0-9._-]{0,127}`, and not ending with a
/// dot (the engine refuses such a name in a session path).
pub fn is_valid_run_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    let Some(first) = bytes.first() else {
        return false;
    };
    bytes.len() <= MAX_RUN_ID_LEN
        && first.is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !id.ends_with('.')
}

struct AppState<E> {
    registry: RunRegistry<E>,
    workflows: Arc<WorkflowMap>,
}

impl<E> Clone for AppState<E> {
    fn clone(&self) -> Self {
        Self {
            registry: self.registry.clone(),
            workflows: Arc::clone(&self.workflows),
        }
    }
}

/// The `OpenAPI` document of this API.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "Workcell control plane",
        description = "Start workflow runs, rerun failed ones and read their status.",
        version = "0.1.0"
    ),
    paths(start_run, get_run, list_runs, rerun::rerun_run),
    modifiers(&BearerAuth),
    components(schemas(
        StartRunRequest,
        RunBody,
        RunListBody,
        RunState,
        StepBody,
        StepState,
        StepOutcome,
        SkipReason,
        EndpointBody,
        EndpointTrust,
        RunFailureBody,
        ErrorBody,
        ErrorDetail
    ))
)]
struct ApiDoc;

/// Declares the `bearerAuth` security scheme the operations refer to.
struct BearerAuth;

impl Modify for BearerAuth {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        openapi
            .components
            .get_or_insert_default()
            .add_security_scheme(
                "bearerAuth",
                SecurityScheme::Http(HttpBuilder::new().scheme(HttpAuthScheme::Bearer).build()),
            );
    }
}

/// The `OpenAPI` document, as served at `GET /openapi.json`.
pub fn openapi() -> utoipa::openapi::OpenApi {
    ApiDoc::openapi()
}

/// Builds the router over a registry and the workflows a request may name. Every request must
/// carry `token` as a bearer token.
pub fn router<E: Engine + 'static>(
    registry: RunRegistry<E>,
    workflows: Arc<WorkflowMap>,
    token: Arc<ApiToken>,
) -> Router {
    let api = Router::new()
        .route("/v1/runs", get(list_runs::<E>).post(start_run::<E>))
        .route("/v1/runs/{run_id}", get(get_run::<E>))
        .route("/v1/runs/{run_id}/rerun", post(rerun::rerun_run::<E>))
        .route("/openapi.json", get(openapi_document))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .with_state(AppState {
            registry,
            workflows,
        });
    // The check wraps the whole API, so it runs before routing: a layer on `api` itself would
    // still let axum add an `Allow` header to the 401 of a wrong method.
    Router::new()
        .fallback_service(api)
        .layer(middleware::from_fn_with_state(token, auth::require_bearer))
}

async fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such endpoint")
}

async fn method_not_allowed() -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "method not allowed for this endpoint",
    )
}

async fn openapi_document() -> axum::Json<utoipa::openapi::OpenApi> {
    axum::Json(openapi())
}

/// Start a run of a named workflow.
#[utoipa::path(
    post,
    path = "/v1/runs",
    request_body = StartRunRequest,
    security(("bearerAuth" = [])),
    responses(
        (status = 202, description = "The run was accepted and is running", body = RunBody,
            headers(("Location" = String, description = "The URL of the run"))),
        (status = 400, description = "Malformed body, unknown field or bad run id (invalid_request)",
            body = ErrorBody),
        (status = 401, description = "Missing or invalid credentials (unauthorized)",
            body = ErrorBody),
        (status = 404, description = "No workflow has that name (workflow_not_found)",
            body = ErrorBody),
        (status = 409, description = "The run id is active or already in the log (run_exists)",
            body = ErrorBody),
        (status = 422,
            description = "The workflow exists but the engine cannot run it (workflow_not_runnable)",
            body = ErrorBody),
        (status = 500, description = "Internal error (internal_error)", body = ErrorBody)
    )
)]
async fn start_run<E: Engine + 'static>(
    State(state): State<AppState<E>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let request: StartRunRequest = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request(format!("invalid request body: {e}")))?;
    let run_id = match request.run_id {
        Some(id) if is_valid_run_id(&id) => id,
        Some(_) => {
            return Err(ApiError::bad_request(
                "run_id must be 1 to 128 characters of letters, digits, '.', '_' and '-', \
                 start with a letter or digit and not end with '.'",
            ));
        }
        None => uuid::Uuid::new_v4().to_string(),
    };
    let workflow = state.workflows.get(&request.workflow).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "workflow_not_found",
            format!("no workflow named `{}`", request.workflow),
        )
    })?;
    match state
        .registry
        .start(run_id.clone(), workflow.clone(), request.input)
        .await
    {
        Ok(()) => {}
        Err(StartError::AlreadyExists { run_id }) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "run_exists",
                format!("run `{run_id}` already exists"),
            ));
        }
        Err(StartError::NotRunnable { message }) => {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "workflow_not_runnable",
                message,
            ));
        }
        Err(error) => return Err(ApiError::internal("start run", &error)),
    }
    accepted(&state.registry, &run_id).await
}

/// The answer to an accepted start or rerun: 202, the run's `Location` and its status.
async fn accepted<E: Engine + 'static>(
    registry: &RunRegistry<E>,
    run_id: &str,
) -> Result<Response, ApiError> {
    let status = registry
        .status(run_id)
        .await
        .map_err(|e| ApiError::internal("read status of an accepted run", &e))?
        .ok_or_else(|| ApiError::internal("read status of an accepted run", &"run not found"))?;
    let location = HeaderValue::from_str(&format!("/v1/runs/{run_id}"))
        .map_err(|e| ApiError::internal("build location header", &e))?;
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, location)],
        axum::Json(RunBody::from(status)),
    )
        .into_response())
}

/// Read the status of one run.
#[utoipa::path(
    get,
    path = "/v1/runs/{run_id}",
    params(("run_id" = String, Path, description = "The run id")),
    security(("bearerAuth" = [])),
    responses(
        (status = 200, description = "The run status", body = RunBody),
        (status = 401, description = "Missing or invalid credentials (unauthorized)",
            body = ErrorBody),
        (status = 404, description = "No such run (run_not_found)", body = ErrorBody),
        (status = 500, description = "Internal error (internal_error)", body = ErrorBody)
    )
)]
async fn get_run<E: Engine + 'static>(
    State(state): State<AppState<E>>,
    Path(run_id): Path<String>,
) -> Result<axum::Json<RunBody>, ApiError> {
    match state.registry.status(&run_id).await {
        Ok(Some(status)) => Ok(axum::Json(status.into())),
        Ok(None) => Err(ApiError::run_not_found(&run_id)),
        Err(error) => Err(ApiError::internal("read run status", &error)),
    }
}

/// List every known run.
#[utoipa::path(
    get,
    path = "/v1/runs",
    security(("bearerAuth" = [])),
    responses(
        (status = 200, description = "Every known run", body = RunListBody),
        (status = 401, description = "Missing or invalid credentials (unauthorized)",
            body = ErrorBody),
        (status = 500, description = "Internal error (internal_error)", body = ErrorBody)
    )
)]
async fn list_runs<E: Engine + 'static>(
    State(state): State<AppState<E>>,
) -> Result<axum::Json<RunListBody>, ApiError> {
    let runs = state
        .registry
        .list()
        .await
        .map_err(|e| ApiError::internal("list runs", &e))?;
    Ok(axum::Json(RunListBody {
        runs: runs.into_iter().map(Into::into).collect(),
    }))
}
