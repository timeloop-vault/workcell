//! Spike: the target-side MCP tool server. Builds and runs one pushed commit at a time.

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
    /// Commit to build, 7 to 40 hex characters.
    commit: String,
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
        description = "Start building and running a pushed commit. Returns at once with a job_id."
    )]
    async fn job_start(&self, Parameters(args): Parameters<StartArgs>) -> CallToolResult {
        match self.jobs.start(&args.commit) {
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

    #[tool(description = "Kill a running job's process tree.")]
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
            "commit": job.commit,
            "commit_built": snapshot.commit_built,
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

#[tool_handler(router = Self::tool_router(), name = "rt-server")]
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
        _ => bail!("usage: rt-server --config <path.toml>"),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::load(&config_path()?)?;
    let token = std::fs::read_to_string(&config.token_file).context("cannot read token_file")?;
    let token = token.trim();
    ensure!(!token.is_empty(), "token_file is empty");
    let expected: Arc<str> = format!("Bearer {token}").into();
    std::fs::create_dir_all(&config.work_dir).context("cannot create work_dir")?;

    let listen = config.listen;
    let jobs = Arc::new(Jobs::new(config));
    let tools = Tools {
        jobs: Arc::clone(&jobs),
    };
    // The default allows loopback Host headers only. Here the gateway reaches the server by
    // another name, and every request needs the token.
    let service = StreamableHttpService::new(
        move || Ok(tools.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default().disable_allowed_hosts(),
    );
    let app = Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn_with_state(expected, require_token));

    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    eprintln!("rt-server: listening on http://{listen}/mcp");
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
