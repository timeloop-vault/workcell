//! `POST /v1/runs/{run_id}/rerun`: run a failed run again. See
//! docs/adr/0042-rerun-a-failed-run-through-the-rest-api.md.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use workcell_engine::{Engine, RerunError};

use super::{ApiError, AppState, ErrorBody, RunBody, accepted};

/// Rerun a failed run.
#[utoipa::path(
    post,
    path = "/v1/runs/{run_id}/rerun",
    params(("run_id" = String, Path, description = "The run id")),
    security(("bearerAuth" = [])),
    responses(
        (status = 202, description = "The rerun was accepted", body = RunBody,
            headers(("Location" = String, description = "The URL of the run"))),
        (status = 400, description = "The request has a body (invalid_request)",
            body = ErrorBody),
        (status = 401, description = "Missing or invalid credentials (unauthorized)",
            body = ErrorBody),
        (status = 404, description = "No such run (run_not_found)", body = ErrorBody),
        (status = 409,
            description = "The run is not failed (run_not_failed), its workflow changed or is \
                           missing (workflow_changed), or its log stores no workflow \
                           (run_not_rerunnable)",
            body = ErrorBody),
        (status = 422,
            description = "The workflow exists but the engine cannot run it (workflow_not_runnable)",
            body = ErrorBody),
        (status = 500, description = "Internal error (internal_error)", body = ErrorBody)
    )
)]
pub(super) async fn rerun_run<E: Engine + 'static>(
    State(state): State<AppState<E>>,
    Path(run_id): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    // A body over the size limit is a body too, and gets the same answer.
    if !body.is_ok_and(|bytes| bytes.is_empty()) {
        return Err(ApiError::bad_request("a rerun takes no request body"));
    }
    state
        .registry
        .rerun(&run_id, |name| state.workflows.get(name).cloned())
        .await
        .map_err(|error| refusal(&error))?;
    accepted(&state.registry, &run_id).await
}

/// The error response for a rerun the registry refused or could not do.
fn refusal(error: &RerunError) -> ApiError {
    let conflict = |code| ApiError::new(StatusCode::CONFLICT, code, error.to_string());
    match error {
        RerunError::NotFound { run_id } => ApiError::run_not_found(run_id),
        RerunError::NotFailed { .. } => conflict("run_not_failed"),
        RerunError::WorkflowChanged { .. } => conflict("workflow_changed"),
        RerunError::NotRerunnable { .. } => conflict("run_not_rerunnable"),
        RerunError::NotRunnable { .. } => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "workflow_not_runnable",
            error.to_string(),
        ),
        RerunError::EventLog(inner) => ApiError::internal("rerun run", inner),
        RerunError::Engine(inner) => ApiError::internal("rerun run", inner),
        RerunError::Join(inner) => ApiError::internal("rerun run", inner),
    }
}
