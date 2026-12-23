//! Spike: the cell-side client of `rt-server` and `rt-bridge`. Drives one job per invocation and
//! records timings.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use rmcp::ServiceExt;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientConfig, ContentBlock, ProtocolVersion,
};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const USAGE: &str = "usage: rt-cell --url <mcp url> [--bearer-file <path>] --out-dir <dir> \
[--label <text>] [--protocol-version <version>] [--no-commit-check] <subcommand>
  run     --commit <sha> [--poll-ms <n>] [--t0-unix-ms <n>]
  cancel  --commit <sha> --after-ms <n> [--poll-ms <n>]
  abandon --commit <sha> --wait-ms <n>
  hold    --commit <sha> --idle-ms <n> [--poll-ms <n>]
with --no-commit-check, for `rt-bridge`, --commit may be left out";

/// Longest wait for one request, so a silent gateway cannot hang the client.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Room for a large screenshot as base64 in one reply.
const MAX_REPLY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
enum Mode {
    Run { t0_unix_ms: Option<u64> },
    Cancel { after: Duration },
    Abandon { wait: Duration },
    Hold { idle: Duration },
}

impl Mode {
    fn kind(self) -> &'static str {
        match self {
            Mode::Run { .. } => "run",
            Mode::Cancel { .. } => "cancel",
            Mode::Abandon { .. } => "abandon",
            Mode::Hold { .. } => "hold",
        }
    }
}

struct Args {
    url: String,
    bearer_file: Option<PathBuf>,
    /// The MCP version `initialize` asks for; unset leaves it to the SDK.
    protocol_version: Option<ProtocolVersion>,
    out_dir: PathBuf,
    label: String,
    /// Unset only with `no_commit_check`.
    commit: Option<String>,
    no_commit_check: bool,
    poll: Duration,
    mode: Mode,
}

fn parse_args() -> Result<Args> {
    let mut words = std::env::args().skip(1);
    let mut subcommand = None;
    let mut flags = std::collections::HashMap::new();
    let mut no_commit_check = false;
    while let Some(word) = words.next() {
        if word == "--no-commit-check" {
            no_commit_check = true;
        } else if word.starts_with("--") {
            let value = words
                .next()
                .with_context(|| format!("{word} needs a value"))?;
            ensure!(
                flags.insert(word.clone(), value).is_none(),
                "{word} given twice"
            );
        } else {
            ensure!(subcommand.is_none(), "unexpected argument\n{USAGE}");
            subcommand = Some(word);
        }
    }
    let subcommand = subcommand.context(USAGE)?;
    let mut take = |name: &str| flags.remove(name);
    let number = |name: &str, value: Option<String>| -> Result<Option<u64>> {
        value
            .map(|v| v.parse().with_context(|| format!("{name} is not a number")))
            .transpose()
    };
    let url = take("--url").context(USAGE)?;
    let bearer_file = take("--bearer-file").map(PathBuf::from);
    let protocol_version = take("--protocol-version")
        .map(|v| serde_json::from_value(Value::String(v)))
        .transpose()
        .context("--protocol-version is not a version")?;
    let out_dir = PathBuf::from(take("--out-dir").context(USAGE)?);
    let label = take("--label").unwrap_or_else(|| subcommand.clone());
    ensure!(
        !label.contains(['/', '\\', ':']),
        "--label must be usable in a file name"
    );
    let commit = take("--commit");
    ensure!(commit.is_some() || no_commit_check, USAGE);
    let mut millis = |name: &str| number(name, take(name));
    let poll = match subcommand.as_str() {
        "abandon" => 1000,
        _ => millis("--poll-ms")?.unwrap_or(1000),
    };
    let required = |name: &str, value: Option<u64>| -> Result<Duration> {
        value
            .map(Duration::from_millis)
            .with_context(|| format!("{name} is required"))
    };
    let mode = match subcommand.as_str() {
        "run" => Mode::Run {
            t0_unix_ms: millis("--t0-unix-ms")?,
        },
        "cancel" => Mode::Cancel {
            after: required("--after-ms", millis("--after-ms")?)?,
        },
        "abandon" => Mode::Abandon {
            wait: required("--wait-ms", millis("--wait-ms")?)?,
        },
        "hold" => Mode::Hold {
            idle: required("--idle-ms", millis("--idle-ms")?)?,
        },
        _ => bail!("unknown subcommand\n{USAGE}"),
    };
    ensure!(flags.is_empty(), "unknown option\n{USAGE}");
    Ok(Args {
        url,
        bearer_file,
        protocol_version,
        out_dir,
        label,
        commit,
        no_commit_check,
        poll: Duration::from_millis(poll),
        mode,
    })
}

/// One MCP session, which can be replaced by a new one.
struct Session {
    url: String,
    bearer: Option<String>,
    protocol_version: Option<ProtocolVersion>,
    client: RunningService<RoleClient, ClientConfig>,
    reinitialized: bool,
}

impl Session {
    async fn connect(
        url: &str,
        bearer: Option<&str>,
        protocol_version: Option<&ProtocolVersion>,
    ) -> Result<RunningService<RoleClient, ClientConfig>> {
        let mut config = StreamableHttpClientTransportConfig::with_uri(url.to_owned())
            // A lost session is handled here, so that it can be recorded.
            .reinit_on_expired_session(false);
        // Without this no `Authorization` header is sent; the gateway adds its own.
        config.auth_header = bearer.map(str::to_owned);
        config.max_sse_event_size = MAX_REPLY_BYTES;
        config.max_json_response_size = MAX_REPLY_BYTES;
        let transport = StreamableHttpClientTransport::from_config(config);
        let mut info = ClientConfig::default();
        if let Some(version) = protocol_version {
            info.protocol_version = version.clone();
        }
        tokio::time::timeout(REQUEST_TIMEOUT, info.serve(transport))
            .await
            .context("initialize timed out")?
            .context("initialize failed")
    }

    async fn call_once(&self, tool: &'static str, arguments: &Value) -> Result<CallToolResult> {
        let params = CallToolRequestParams::new(tool)
            .with_arguments(arguments.as_object().cloned().unwrap_or_default());
        tokio::time::timeout(REQUEST_TIMEOUT, self.client.call_tool(params))
            .await
            .with_context(|| format!("{tool} timed out"))?
            .with_context(|| format!("{tool} failed"))
    }

    /// Calls a tool. With `may_reconnect`, a failed call is retried once on a new session.
    async fn call(
        &mut self,
        tool: &'static str,
        arguments: &Value,
        may_reconnect: bool,
    ) -> Result<CallToolResult> {
        match self.call_once(tool, arguments).await {
            Err(e) if may_reconnect && !self.reinitialized => {
                eprintln!(
                    "rt-cell: session lost, initializing again: {}",
                    scrub(&format!("{e:#}"), &self.url)
                );
                self.reinitialized = true;
                let version = self.protocol_version.as_ref();
                self.client = Self::connect(&self.url, self.bearer.as_deref(), version).await?;
                self.call_once(tool, arguments).await
            }
            other => other,
        }
    }
}

/// The structured content of a tool result; a refusal is an error.
fn structured(result: &CallToolResult) -> Result<&Value> {
    if result.is_error == Some(true) {
        let text: Vec<&str> = result
            .content
            .iter()
            .filter_map(|block| block.as_text().map(|t| t.text.as_str()))
            .collect();
        bail!("the server refused: {}", text.join(" "));
    }
    result
        .structured_content
        .as_ref()
        .context("the reply has no structured content")
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// What the client itself saw while driving the job.
#[derive(Default)]
struct Seen {
    job_id: String,
    started_unix_ms: u64,
    polls: u64,
    cancel_return_ms: Option<u64>,
}

/// Starts a job and follows it as `args.mode` says, up to the point where its result is due.
async fn drive(session: &mut Session, args: &Args) -> Result<Seen> {
    let start = match &args.commit {
        Some(commit) => json!({ "commit": commit }),
        None => json!({}),
    };
    let started = session.call("job_start", &start, false).await?;
    let mut seen = Seen {
        started_unix_ms: unix_ms(),
        job_id: structured(&started)?["job_id"]
            .as_str()
            .context("job_start gave no job_id")?
            .to_owned(),
        ..Seen::default()
    };
    let job = json!({ "job_id": seen.job_id });
    let start_acked = Instant::now();

    if let Mode::Abandon { wait } = args.mode {
        tokio::time::sleep(wait).await;
        return Ok(seen);
    }

    let mut idle_gap = match args.mode {
        Mode::Hold { idle } => Some(idle),
        _ => None,
    };
    let mut cancel_after = match args.mode {
        Mode::Cancel { after } => Some(after),
        _ => None,
    };
    let mut after_gap = false;
    loop {
        if let Some(after) = cancel_after
            && start_acked.elapsed() >= after
        {
            cancel_after = None;
            let asked = Instant::now();
            let reply = session.call("job_cancel", &job, false).await?;
            seen.cancel_return_ms = Some(millis(asked.elapsed()));
            structured(&reply)?;
        }
        let reply = session.call("job_status", &job, after_gap).await?;
        after_gap = false;
        seen.polls += 1;
        let running = structured(&reply)?["state"] == "running";
        // The gap stands between two polls, even if the job ended before the first.
        if let Some(idle) = idle_gap.take() {
            tokio::time::sleep(idle).await;
            after_gap = true;
            continue;
        }
        if !running {
            return Ok(seen);
        }
        let pause = cancel_after.map_or(args.poll, |after| {
            args.poll.min(after.saturating_sub(start_acked.elapsed()))
        });
        tokio::time::sleep(pause).await;
    }
}

/// Writes the log tail and the screenshot of a finished job.
fn save_artefacts(args: &Args, result: &CallToolResult, server: &Value) -> Result<()> {
    let text = result.content.iter().find_map(ContentBlock::as_text);
    if let Some(text) = text {
        let path = args.out_dir.join(format!("{}-log-tail.txt", args.label));
        std::fs::write(path, &text.text).context("cannot write the log tail")?;
    }
    let expected = server["screenshot"]["sha256"].as_str();
    let image = result.content.iter().find_map(ContentBlock::as_image);
    match (expected, image) {
        (None, None) => Ok(()),
        (Some(expected), Some(image)) => {
            let png = BASE64
                .decode(&image.data)
                .context("the screenshot is not base64")?;
            let sha256: String = Sha256::digest(&png)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            ensure!(
                sha256 == expected,
                "screenshot sha256 mismatch: got {sha256}, the server says {expected}"
            );
            let path = args.out_dir.join(format!("{}-screenshot.png", args.label));
            std::fs::write(path, png).context("cannot write the screenshot")
        }
        _ => bail!("the screenshot and its description do not come together"),
    }
}

fn append_line(out_dir: &Path, line: &str) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out_dir.join("results.jsonl"))
        .context("cannot open results.jsonl")?;
    file.write_all(format!("{line}\n").as_bytes())
        .context("cannot write results.jsonl")
}

/// Returns whether the job ended the way the subcommand expects.
async fn execute(args: &Args) -> Result<bool> {
    std::fs::create_dir_all(&args.out_dir).context("cannot create the out dir")?;
    let bearer = match &args.bearer_file {
        Some(path) => {
            let text = std::fs::read_to_string(path).context("cannot read the bearer file")?;
            ensure!(!text.trim().is_empty(), "the bearer file is empty");
            Some(text.trim().to_owned())
        }
        None => None,
    };

    let wall = Instant::now();
    let mut session = Session {
        client: Session::connect(&args.url, bearer.as_deref(), args.protocol_version.as_ref())
            .await?,
        protocol_version: args.protocol_version.clone(),
        url: args.url.clone(),
        bearer,
        reinitialized: false,
    };
    let seen = drive(&mut session, args).await?;
    // Only `abandon` has been idle right before this call.
    let idled = matches!(args.mode, Mode::Abandon { .. });
    let job = json!({ "job_id": seen.job_id });
    let result = session.call("job_result", &job, idled).await?;
    let client_wall_ms = millis(wall.elapsed());
    let result_unix_ms = unix_ms();

    // An abandoned job may still be running, and then there is no result to read.
    let still_running = idled
        && result.is_error == Some(true)
        && result.content.iter().any(|block| {
            block
                .as_text()
                .is_some_and(|t| t.text.contains("still running"))
        });
    let server = if still_running {
        json!({ "state": "running" })
    } else {
        let server = structured(&result)?.clone();
        save_artefacts(args, &result, &server)?;
        server
    };

    let mut line = json!({
        "kind": args.mode.kind(),
        "label": args.label,
        "utc": humantime::format_rfc3339_millis(SystemTime::now()).to_string(),
        "commit": args.commit,
        "commit_built": server["commit_built"],
        "state": server["state"],
        "exit_code": server["exit_code"],
        "phases": server["phases"],
        "total_ms": server["total_ms"],
        "client_wall_ms": client_wall_ms,
        "polls": seen.polls,
        "screenshot_bytes": server["screenshot"]["bytes"],
        "screenshot_sha256": server["screenshot"]["sha256"],
    });
    for field in ["workspace_sha256", "workspace_bytes"] {
        if !server[field].is_null() {
            line[field] = server[field].clone();
        }
    }
    let state = server["state"].as_str().unwrap_or_default();
    let built = server["commit_built"].as_str().unwrap_or_default();
    let as_asked = args.no_commit_check
        || args
            .commit
            .as_ref()
            .is_some_and(|commit| built.starts_with(&commit.to_ascii_lowercase()));
    let succeeded = state == "succeeded" && as_asked;
    let expected = match args.mode {
        Mode::Run { t0_unix_ms } => {
            if let Some(t0) = t0_unix_ms {
                let since = |then: u64| i128::from(then) - i128::from(t0);
                line["t0_to_start_ack_ms"] = json!(i64::try_from(since(seen.started_unix_ms))?);
                line["t0_to_result_ms"] = json!(i64::try_from(since(result_unix_ms))?);
            }
            succeeded
        }
        Mode::Cancel { after } => {
            line["after_ms"] = json!(millis(after));
            line["cancel_return_ms"] = json!(seen.cancel_return_ms);
            state == "cancelled"
        }
        Mode::Abandon { wait } => {
            line["wait_ms"] = json!(millis(wait));
            line["reinitialized"] = json!(session.reinitialized);
            state == "lease_expired"
        }
        Mode::Hold { idle } => {
            line["idle_ms"] = json!(millis(idle));
            line["reinitialized"] = json!(session.reinitialized);
            succeeded
        }
    };
    let line = line.to_string();
    append_line(&args.out_dir, &line)?;
    println!("{line}");

    // Ends the session on the server; the job's record is already written.
    let _ = session.client.cancel().await;
    Ok(expected)
}

/// Removes the URL and its host from an error message: the host may be a private address.
fn scrub(message: &str, url: &str) -> String {
    let authority = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split(['/', '?'])
        .next()
        .unwrap_or_default();
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(host, _)| host);
    [url, authority, host]
        .iter()
        .filter(|part| !part.is_empty())
        .fold(message.to_owned(), |text, part| {
            text.replace(part, "<server>")
        })
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("rt-cell: {e:#}");
            return ExitCode::from(2);
        }
    };
    let outcome = execute(&args).await.and_then(|expected| match expected {
        true => Ok(()),
        false => Err(anyhow!("the job did not end as expected")),
    });
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rt-cell: {}", scrub(&format!("{e:#}"), &args.url));
            ExitCode::FAILURE
        }
    }
}
