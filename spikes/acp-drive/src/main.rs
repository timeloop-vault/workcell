//! Throwaway spike: drive an ACP agent over stdio as the client.
//! Stable v1 API only; `session/resume` and `session/close` are stable in
//! agent-client-protocol-schema 1.25 (no unstable feature needed).

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CancelNotification, ClientCapabilities, CloseSessionRequest, ContentBlock, InitializeRequest,
    LoadSessionRequest, NewSessionRequest, PermissionOptionKind, PromptRequest,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    ResumeSessionRequest, SelectedPermissionOutcome, SessionId, SessionNotification, TextContent,
};
use agent_client_protocol::{AcpAgent, Agent, LineDirection};
use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::Value;

#[derive(Parser)]
#[command(about = "Spike: drive an ACP agent (opencode, Claude Code) over stdio")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// New session, one prompt, stream updates.
    Run {
        #[command(flatten)]
        common: Common,
        /// Absolute working directory for the session.
        #[arg(long)]
        cwd: PathBuf,
        #[arg(long)]
        prompt: String,
        /// Send session/cancel after this many seconds.
        #[arg(long)]
        cancel_after: Option<u64>,
    },
    /// Reattach to an existing session in a new process, then prompt.
    Resume {
        #[command(flatten)]
        common: Common,
        #[arg(long)]
        cwd: PathBuf,
        #[arg(long)]
        session_id: String,
        #[arg(long)]
        prompt: String,
        #[arg(long, value_enum, default_value = "resume")]
        mode: Mode,
        #[arg(long)]
        cancel_after: Option<u64>,
    },
    /// Initialize only; print capabilities and auth method names.
    Caps {
        #[command(flatten)]
        common: Common,
    },
}

#[derive(Args, Clone)]
struct Common {
    #[arg(long, value_enum)]
    agent: AgentKind,
    /// Override the whole agent command string.
    #[arg(long)]
    agent_cmd: Option<String>,
    #[arg(long, value_enum, default_value = "deny")]
    policy: Policy,
    /// Append one JSON object per protocol event to this file.
    #[arg(long)]
    events: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum AgentKind {
    Opencode,
    Claude,
}

#[derive(Clone, Copy, ValueEnum)]
enum Policy {
    Allow,
    Deny,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum Mode {
    Resume,
    Load,
}

enum Action {
    CapsOnly,
    New {
        cwd: PathBuf,
        prompt: String,
        cancel_after: Option<u64>,
    },
    Reattach {
        cwd: PathBuf,
        session_id: String,
        prompt: String,
        mode: Mode,
        cancel_after: Option<u64>,
    },
}

fn default_cmd(kind: AgentKind) -> String {
    match kind {
        AgentKind::Opencode => "opencode acp".into(),
        // Rust's Command resolves .cmd shims on Windows; override with --agent-cmd if not.
        AgentKind::Claude if cfg!(windows) => {
            "npx.cmd -y @agentclientprotocol/claude-agent-acp@0.118.1".into()
        }
        AgentKind::Claude => "npx -y @agentclientprotocol/claude-agent-acp@0.118.1".into(),
    }
}

fn abs_cwd(p: &std::path::Path) -> Result<PathBuf> {
    let c = std::fs::canonicalize(p).with_context(|| format!("cwd {}", p.display()))?;
    let s = c.to_string_lossy();
    Ok(match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => c,
    })
}

fn now() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:03}", d.as_secs(), d.subsec_millis())
}

/// Event log built from the raw JSON-RPC lines the transport sees.
#[derive(Clone)]
struct EventLog {
    file: Arc<Mutex<std::fs::File>>,
    // (direction, id) -> method, so responses can name their method.
    pending: Arc<Mutex<HashMap<(bool, String), String>>>,
}

impl EventLog {
    fn open(path: &std::path::Path) -> Result<Self> {
        let f = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            file: Arc::new(Mutex::new(f)),
            pending: Default::default(),
        })
    }

    fn record(&self, line: &str, out: bool) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let id = v.get("id").map(|i| i.to_string());
        let method = v.get("method").and_then(|m| m.as_str()).map(String::from);
        let (kind, method) = match (&method, &id) {
            (Some(m), Some(i)) => {
                if let Ok(mut p) = self.pending.lock() {
                    p.insert((out, i.clone()), m.clone());
                }
                ("request", m.clone())
            }
            (Some(m), None) => ("notification", m.clone()),
            (None, Some(i)) => {
                // A response travelling "out" answers a request that came "in".
                let m = self
                    .pending
                    .lock()
                    .ok()
                    .and_then(|mut p| p.remove(&(!out, i.clone())))
                    .unwrap_or_default();
                ("response", m)
            }
            _ => return,
        };
        let session_id = v
            .pointer("/params/sessionId")
            .or_else(|| v.pointer("/result/sessionId"))
            .cloned()
            .unwrap_or(Value::Null);
        let rec = serde_json::json!({
            "ts": now(), "dir": if out { "out" } else { "in" }, "kind": kind,
            "method": method, "session_id": session_id, "payload_summary": v,
        });
        if let Ok(mut f) = self.file.lock() {
            let _ = writeln!(f, "{rec}");
        }
    }
}

fn s(v: &Value, p: &str) -> String {
    v.pointer(p)
        .and_then(|x| x.as_str())
        .unwrap_or("?")
        .to_string()
}

fn summarize(u: &Value) {
    match u["sessionUpdate"].as_str().unwrap_or("?") {
        "agent_message_chunk" => print!(
            "{}",
            u.pointer("/content/text")
                .and_then(|t| t.as_str())
                .unwrap_or("")
        ),
        "tool_call" => println!(
            "\n[tool_call] id={} title={:?} kind={} status={}",
            s(u, "/toolCallId"),
            s(u, "/title"),
            s(u, "/kind"),
            s(u, "/status")
        ),
        "tool_call_update" => println!(
            "\n[tool_call_update] id={} status={}",
            s(u, "/toolCallId"),
            s(u, "/status")
        ),
        "plan" => println!(
            "\n[plan] {} entries",
            u["entries"].as_array().map_or(0, |e| e.len())
        ),
        other => println!("\n[{other}]"),
    }
}

fn pick(
    options: &[agent_client_protocol::v1::schema::PermissionOption],
    prefs: [PermissionOptionKind; 2],
) -> Option<agent_client_protocol::v1::schema::PermissionOptionId> {
    prefs.iter().find_map(|k| {
        options
            .iter()
            .find(|o| o.kind == *k)
            .map(|o| o.option_id.clone())
    })
}

async fn drive(common: Common, action: Action) -> Result<()> {
    let cmd = common
        .agent_cmd
        .clone()
        .unwrap_or_else(|| default_cmd(common.agent));
    eprintln!("spawning: {cmd}");
    let log = common.events.as_deref().map(EventLog::open).transpose()?;
    let mut agent = AcpAgent::from_str(&cmd)?;
    {
        let log = log.clone();
        agent = agent.with_debug(move |line, dir| match dir {
            LineDirection::Stdin => {
                if let Some(l) = &log {
                    l.record(line, true)
                }
            }
            LineDirection::Stdout => {
                if let Some(l) = &log {
                    l.record(line, false)
                }
            }
            LineDirection::Stderr => eprintln!("[agent stderr] {line}"),
        });
    }

    let cancelled = Arc::new(AtomicBool::new(false));
    let updates = Arc::new(AtomicUsize::new(0));
    let failure: Arc<Mutex<Option<String>>> = Default::default();
    let policy = common.policy;

    let (u1, c2, fail2) = (updates.clone(), cancelled.clone(), failure.clone());

    agent_client_protocol::Client
        .v1()
        .on_receive_notification(
            async move |n: SessionNotification, _cx| {
                u1.fetch_add(1, Ordering::SeqCst);
                if let Ok(v) = serde_json::to_value(&n.update) {
                    summarize(&v);
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |req: RequestPermissionRequest, responder, _conn| {
                let title = req.tool_call.fields.title.clone().unwrap_or_default();
                println!("\n[permission] tool={title:?}");
                for o in &req.options {
                    println!("  option id={} name={:?} kind={:?}", o.option_id, o.name, o.kind);
                }
                let choice = if c2.load(Ordering::SeqCst) {
                    None
                } else {
                    match policy {
                        Policy::Allow => pick(
                            &req.options,
                            [PermissionOptionKind::AllowOnce, PermissionOptionKind::AllowAlways],
                        ),
                        Policy::Deny => pick(
                            &req.options,
                            [PermissionOptionKind::RejectOnce, PermissionOptionKind::RejectAlways],
                        ),
                    }
                };
                let outcome = match choice {
                    Some(id) => {
                        println!("  -> selected {id}");
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id))
                    }
                    None => {
                        println!("  -> cancelled");
                        RequestPermissionOutcome::Cancelled
                    }
                };
                responder.respond(RequestPermissionResponse::new(outcome))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, |conn: ConnectionTo<Agent>| async move {
            let init = conn
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1)
                        .client_capabilities(ClientCapabilities::new()),
                )
                .block_task()
                .await?;
            print_caps(&init);
            let caps = serde_json::to_value(&init.agent_capabilities).unwrap_or_default();
            let (cwd, prompt, mode, cancel_after, reattach_id) = match action {
                Action::CapsOnly => return Ok(()),
                Action::New { cwd, prompt, cancel_after } => (cwd, prompt, None, cancel_after, None),
                Action::Reattach { cwd, session_id, prompt, mode, cancel_after } => {
                    (cwd, prompt, Some(mode), cancel_after, Some(session_id))
                }
            };

            let session_id: SessionId = match reattach_id {
                None => {
                    let r = conn.send_request(NewSessionRequest::new(cwd)).block_task().await?;
                    println!("sessionId: {}", r.session_id);
                    r.session_id
                }
                Some(id) => {
                    let sid = SessionId::new(id);
                    if mode == Some(Mode::Load) {
                        if caps["loadSession"] != true {
                            *fail2.lock().unwrap() = Some("loadSession not advertised".into());
                            println!("loadSession is NOT advertised by this agent");
                            return Ok(());
                        }
                        let before = updates.load(Ordering::SeqCst);
                        conn.send_request(LoadSessionRequest::new(sid.clone(), cwd))
                            .block_task()
                            .await?;
                        let n = updates.load(Ordering::SeqCst) - before;
                        println!("\nload done; {n} replayed session/update notifications before the response");
                    } else {
                        if caps.pointer("/sessionCapabilities/resume").is_none_or(Value::is_null) {
                            *fail2.lock().unwrap() = Some("session/resume not advertised".into());
                            println!("sessionCapabilities.resume is NOT advertised by this agent");
                            return Ok(());
                        }
                        conn.send_request(ResumeSessionRequest::new(sid.clone(), cwd))
                            .block_task()
                            .await?;
                        println!("resume ok");
                    }
                    sid
                }
            };

            let sent = conn.send_request(PromptRequest::new(
                session_id.clone(),
                vec![ContentBlock::Text(TextContent::new(prompt))],
            ));
            let mut fut = std::pin::pin!(sent.block_task());
            let mut timer = std::pin::pin!(async {
                match cancel_after {
                    Some(n) => tokio::time::sleep(Duration::from_secs(n)).await,
                    None => std::future::pending().await,
                }
            });
            let mut sent_cancel = false;
            let resp = loop {
                tokio::select! {
                    r = &mut fut => break r?,
                    _ = &mut timer, if !sent_cancel => {
                        sent_cancel = true;
                        cancelled.store(true, Ordering::SeqCst);
                        println!("\n[sending session/cancel]");
                        conn.send_notification(CancelNotification::new(session_id.clone()))?;
                    }
                }
            };
            println!("\nstopReason: {:?}", resp.stop_reason);

            if caps.pointer("/sessionCapabilities/close").is_some_and(|v| !v.is_null()) {
                match conn.send_request(CloseSessionRequest::new(session_id)).block_task().await {
                    Ok(_) => println!("session/close ok"),
                    Err(e) => println!("session/close failed: {e:?}"),
                }
            }
            Ok(())
        })
        .await?;

    if let Some(msg) = failure.lock().ok().and_then(|f| f.clone()) {
        bail!(msg);
    }
    Ok(())
}

fn print_caps(init: &agent_client_protocol::v1::schema::InitializeResponse) {
    fn j<T: serde::Serialize>(v: &T) -> String {
        serde_json::to_string_pretty(v).unwrap_or_default()
    }
    println!("agentInfo: {}", j(&init.agent_info));
    println!("agentCapabilities: {}", j(&init.agent_capabilities));
    let names: Vec<String> = init
        .auth_methods
        .iter()
        .filter_map(|m| serde_json::to_value(m).ok())
        .map(|v| format!("{} ({})", s(&v, "/name"), s(&v, "/id")))
        .collect();
    println!("authMethods: {names:?}");
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Caps { common } => drive(common, Action::CapsOnly).await,
        Cmd::Run {
            common,
            cwd,
            prompt,
            cancel_after,
        } => {
            let cwd = abs_cwd(&cwd)?;
            drive(
                common,
                Action::New {
                    cwd,
                    prompt,
                    cancel_after,
                },
            )
            .await
        }
        Cmd::Resume {
            common,
            cwd,
            session_id,
            prompt,
            mode,
            cancel_after,
        } => {
            let cwd = abs_cwd(&cwd)?;
            drive(
                common,
                Action::Reattach {
                    cwd,
                    session_id,
                    prompt,
                    mode,
                    cancel_after,
                },
            )
            .await
        }
    }
}
