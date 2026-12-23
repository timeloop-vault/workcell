//! Spike: the cell-side MCP tool server. It holds the SSH key, sends a workspace to a remote
//! Windows target and runs the configured commands there. Same tools as `rt-server`.

mod config;
mod job;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use axum::Router;
use axum::extract::{Request, State as AxumState};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use crate::config::Config;
use crate::job::{Job, Jobs, State};

#[derive(Debug, Deserialize, JsonSchema)]
struct StartArgs {
    /// Accepted and ignored: the workspace is sent as it is.
    #[allow(dead_code)] // Only declared, so that a client of `rt-server` can call this.
    commit: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct JobArgs {
    /// Id returned by `job_start`.
    job_id: String,
}

#[derive(Clone)]
struct Tools {
    jobs: Arc<Jobs>,
}

fn refusal(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.into())])
}

impl Tools {
    fn job(&self, id: &str) -> Result<Arc<Job>, CallToolResult> {
        self.jobs
            .get(id)
            .ok_or_else(|| refusal(format!("unknown job_id {id:?}")))
    }
}

fn status_of(job: &Job) -> CallToolResult {
    let snapshot = job.snapshot();
    CallToolResult::structured(json!({
        "job_id": job.id,
        "state": snapshot.state,
        "phase": snapshot.current.as_ref().map(|(name, _)| name),
        "phases": snapshot.phases_so_far(),
    }))
}

#[tool_router]
impl Tools {
    #[tool(
        description = "Send the workspace to the target and run it. Returns at once with a job_id."
    )]
    async fn job_start(&self, Parameters(_): Parameters<StartArgs>) -> CallToolResult {
        match self.jobs.start() {
            Ok(job) => CallToolResult::structured(json!({
                "job_id": job.id,
                "lease_expires_in_seconds": self.jobs.config.lease_seconds,
            })),
            Err(e) => refusal(format!("{e:#}")),
        }
    }

    #[tool(description = "State and phase of a job. Renews its lease: call it until the job ends.")]
    async fn job_status(&self, Parameters(args): Parameters<JobArgs>) -> CallToolResult {
        match self.job(&args.job_id) {
            Ok(job) => {
                job.renew_lease();
                status_of(&job)
            }
            Err(refused) => refused,
        }
    }

    #[tool(description = "Stop a running job.")]
    async fn job_cancel(&self, Parameters(args): Parameters<JobArgs>) -> CallToolResult {
        match self.job(&args.job_id) {
            Ok(job) => {
                job.cancel().await;
                status_of(&job)
            }
            Err(refused) => refused,
        }
    }

    #[tool(description = "Result of a finished job: timings, log tail and screenshot.")]
    async fn job_result(&self, Parameters(args): Parameters<JobArgs>) -> CallToolResult {
        let job = match self.job(&args.job_id) {
            Ok(job) => job,
            Err(refused) => return refused,
        };
        let snapshot = job.snapshot();
        if snapshot.state == State::Running {
            return refusal("the job is still running; ask job_status");
        }
        let mut content = vec![ContentBlock::text(
            job.log_tail(self.jobs.config.log_tail_lines),
        )];
        if let Some(shot) = &snapshot.screenshot {
            content.push(ContentBlock::image(BASE64.encode(&shot.png), "image/png"));
        }
        let mut result = CallToolResult::success(content);
        result.structured_content = Some(json!({
            "job_id": job.id,
            "state": snapshot.state,
            "commit": null,
            "commit_built": null,
            "workspace_sha256": snapshot.sent.as_ref().map(|sent| &sent.sha256),
            "workspace_bytes": snapshot.sent.as_ref().map(|sent| sent.bytes),
            "exit_code": snapshot.exit_code,
            "error": snapshot.error,
            "phases": snapshot.phases,
            "total_ms": snapshot.total_ms,
            "screenshot": snapshot.screenshot.as_ref().map(|shot| json!({
                "file_name": shot.file_name,
                "sha256": shot.sha256,
                "bytes": shot.png.len(),
            })),
        }));
        result
    }
}

#[tool_handler(router = Self::tool_router(), name = "rt-bridge")]
impl ServerHandler for Tools {}

/// Compares without stopping at the first different byte.
fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn require_token(
    AxumState(expected): AxumState<Arc<str>>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let given = request.headers().get(header::AUTHORIZATION);
    if given.is_some_and(|value| same_bytes(value.as_bytes(), expected.as_bytes())) {
        Ok(next.run(request).await)
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

fn config_path() -> Result<PathBuf> {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(path), None) if flag == "--config" => Ok(path.into()),
        _ => bail!("usage: rt-bridge --config <path.toml>"),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::load(&config_path()?)?;
    let expected: Option<Arc<str>> = match &config.token_file {
        Some(path) => {
            let token = std::fs::read_to_string(path).context("cannot read token_file")?;
            let token = token.trim();
            ensure!(!token.is_empty(), "token_file is empty");
            Some(format!("Bearer {token}").into())
        }
        None => None,
    };
    std::fs::create_dir_all(&config.job_root).context("cannot create job_root")?;

    let listen = config.listen;
    let jobs = Arc::new(Jobs::new(config));
    let tools = Tools {
        jobs: Arc::clone(&jobs),
    };
    // Without a token, the default stays: loopback Host headers only, against DNS rebinding.
    let mut http = StreamableHttpServerConfig::default();
    if expected.is_some() {
        http = http.disable_allowed_hosts();
    }
    let service = StreamableHttpService::new(
        move || Ok(tools.clone()),
        Arc::new(LocalSessionManager::default()),
        http,
    );
    let mut app = Router::new().nest_service("/mcp", service);
    if let Some(expected) = expected {
        app = app.layer(middleware::from_fn_with_state(expected, require_token));
    }

    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    eprintln!("rt-bridge: listening on http://{listen}/mcp");
    tokio::select! {
        served = axum::serve(listener, app) => served.context("server failed")?,
        signal = tokio::signal::ctrl_c() => {
            signal.context("cannot wait for ctrl-c")?;
            if let Some(job) = jobs.running() {
                job.cancel().await;
            }
        }
    }
    Ok(())
}
