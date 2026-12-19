//! Throwaway spike: answer every ACP `session/request_permission` from a small generic policy
//! file and log what each request carried. Starts as a copy of the parts of `spikes/acp-drive`.

use std::collections::{BTreeMap, HashMap};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CancelNotification, ClientCapabilities, ContentBlock, InitializeRequest, McpServer,
    McpServerStdio, NewSessionRequest, PermissionOption, PermissionOptionId, PermissionOptionKind,
    PromptRequest, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionNotification, TextContent,
};
use agent_client_protocol::{AcpAgent, Agent, LineDirection};
use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};

#[derive(Parser)]
#[command(about = "Spike: answer ACP permission requests from a generic policy file")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// New session, one prompt, every permission request answered by the policy.
    Run(RunArgs),
}

#[derive(Args, Clone)]
struct RunArgs {
    #[arg(long, value_enum)]
    agent: AgentKind,
    /// Override the whole agent command string.
    #[arg(long)]
    agent_cmd: Option<String>,
    /// Absolute working directory for the session.
    #[arg(long)]
    cwd: PathBuf,
    #[arg(long)]
    prompt: String,
    /// Append one JSON object per protocol event and per permission request to this file.
    #[arg(long)]
    events: Option<PathBuf>,
    /// Send session/cancel after this many seconds.
    #[arg(long)]
    cancel_after: Option<u64>,
    /// JSON policy file: {"default":..,"kinds":{..},"mcp":{"server/tool":..}}.
    #[arg(long)]
    policy_file: PathBuf,
    /// Seconds an `ask` request is held open before the simulated human answers.
    #[arg(long, default_value_t = 0)]
    ask_hold_secs: u64,
    /// The simulated human's answer to `ask`.
    #[arg(long, value_enum, default_value = "deny")]
    ask_answer: AskAnswer,
    /// Stdio MCP server passed in session/new, as "<name>=<command line>". Repeatable.
    #[arg(long = "mcp-server")]
    mcp_server: Vec<String>,
}

#[derive(Clone, Copy, ValueEnum)]
enum AgentKind {
    Opencode,
    Claude,
}

#[derive(Clone, Copy, ValueEnum)]
enum AskAnswer {
    Allow,
    Deny,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    Allow,
    Deny,
    Ask,
}

impl Action {
    fn parse(v: &Value, what: &str) -> Result<Self> {
        match v.as_str() {
            Some("allow") => Ok(Self::Allow),
            Some("deny") => Ok(Self::Deny),
            Some("ask") => Ok(Self::Ask),
            _ => bail!("policy {what}: expected allow|deny|ask, got {v}"),
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::Ask => "ask",
        }
    }
}

struct PolicyFile {
    default: Action,
    kinds: BTreeMap<String, Action>,
    mcp: BTreeMap<String, Action>,
}

impl PolicyFile {
    fn load(p: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(p).with_context(|| format!("policy {}", p.display()))?;
        let v: Value = serde_json::from_str(&text).context("policy file is not JSON")?;
        let default = Action::parse(&v["default"], "default")?;
        let table = |key: &str| -> Result<BTreeMap<String, Action>> {
            let mut m = BTreeMap::new();
            if let Some(o) = v.get(key).and_then(Value::as_object) {
                for (k, a) in o {
                    m.insert(k.clone(), Action::parse(a, &format!("{key}.{k}"))?);
                }
            }
            Ok(m)
        };
        Ok(Self {
            default,
            kinds: table("kinds")?,
            mcp: table("mcp")?,
        })
    }
}

/// Where a `<server>/<tool>` identity was found in the request.
struct McpMatch {
    key: String,
    field: String,
}

/// Forms in which harnesses spell a tool of an MCP server.
fn mcp_forms(key: &str) -> Vec<String> {
    let Some((s, t)) = key.split_once('/') else {
        return vec![key.to_string()];
    };
    vec![
        format!("mcp__{s}__{t}"),
        format!("{s}_{t}"),
        format!("{s}/{t}"),
        format!("{s}:{t}"),
        format!("{s}.{t}"),
        format!("{s}__{t}"),
    ]
}

/// Best-effort identity match. Fields are tried in a fixed order; the first hit wins.
/// Returns the match (if any) and the list of fields that were checked and non-empty.
fn find_mcp(tc: &Value, policy: &PolicyFile) -> (Option<McpMatch>, Vec<String>) {
    // (field path, string value)
    let mut cands: Vec<(String, String)> = Vec::new();
    if let Some(n) = tc.get("name").and_then(Value::as_str) {
        cands.push(("name".into(), n.into()));
    }
    if let Some(m) = tc.get("_meta") {
        collect_strings(m, "_meta", &mut cands);
    }
    if let Some(t) = tc.get("title").and_then(Value::as_str) {
        cands.push(("title".into(), t.into()));
    }
    if let Some(ri) = tc.get("rawInput") {
        collect_strings(ri, "rawInput", &mut cands);
        // server + tool given as separate fields
        let get = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| ri.get(*k).and_then(Value::as_str).map(String::from))
        };
        if let (Some(s), Some(t)) = (
            get(&["server", "serverName", "server_name"]),
            get(&["tool", "toolName", "tool_name"]),
        ) {
            cands.push(("rawInput.server+rawInput.tool".into(), format!("{s}/{t}")));
        }
    }
    let seen: Vec<String> = cands.iter().map(|(f, _)| f.clone()).collect();
    for (field, val) in &cands {
        for key in policy.mcp.keys() {
            let hit = mcp_forms(key)
                .iter()
                .any(|f| val == f || (field == "title" && val.contains(f.as_str())));
            if hit {
                return (
                    Some(McpMatch {
                        key: key.clone(),
                        field: field.clone(),
                    }),
                    seen,
                );
            }
        }
    }
    (None, seen)
}

fn collect_strings(v: &Value, path: &str, out: &mut Vec<(String, String)>) {
    match v {
        Value::String(s) => out.push((path.into(), s.clone())),
        Value::Object(o) => {
            for (k, x) in o {
                collect_strings(x, &format!("{path}.{k}"), out);
            }
        }
        _ => {}
    }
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

fn abs_cwd(p: &Path) -> Result<PathBuf> {
    let c = std::fs::canonicalize(p).with_context(|| format!("cwd {}", p.display()))?;
    let s = c.to_string_lossy();
    Ok(match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => c,
    })
}

/// ACP wants an absolute MCP command path; resolve a bare name through PATH.
fn resolve_command(cmd: &str) -> PathBuf {
    let p = Path::new(cmd);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    let exts: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd"]
    } else {
        &[""]
    };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for e in exts {
                let c = dir.join(format!("{cmd}{e}"));
                if c.is_file() {
                    return c;
                }
            }
        }
    }
    p.to_path_buf()
}

fn parse_mcp_server(spec: &str) -> Result<McpServer> {
    let (name, line) = spec
        .split_once('=')
        .context("--mcp-server needs <name>=<command line>")?;
    let mut words = line.split_whitespace();
    let cmd = words.next().context("--mcp-server: empty command line")?;
    let args: Vec<String> = words.map(String::from).collect();
    Ok(McpServer::Stdio(
        McpServerStdio::new(name.trim(), resolve_command(cmd)).args(args),
    ))
}

fn now() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:03}", d.as_secs(), d.subsec_millis())
}

/// Event log: raw JSON-RPC lines from the transport plus one record per permission request.
#[derive(Clone)]
struct EventLog {
    file: Arc<Mutex<std::fs::File>>,
    // (direction, id) -> method, so responses can name their method.
    pending: Arc<Mutex<HashMap<(bool, String), String>>>,
}

impl EventLog {
    fn open(path: &Path) -> Result<Self> {
        let f = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            file: Arc::new(Mutex::new(f)),
            pending: Default::default(),
        })
    }

    fn emit(&self, rec: &Value) {
        if let Ok(mut f) = self.file.lock() {
            let _ = writeln!(f, "{rec}");
        }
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
        self.emit(&json!({
            "ts": now(), "dir": if out { "out" } else { "in" }, "kind": kind,
            "method": method, "session_id": session_id, "payload_summary": v,
        }));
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

fn kind_str(k: PermissionOptionKind) -> String {
    serde_json::to_value(k)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "?".into())
}

fn pick(
    options: &[PermissionOption],
    prefs: &[PermissionOptionKind],
) -> Option<PermissionOptionId> {
    prefs.iter().find_map(|k| {
        options
            .iter()
            .find(|o| o.kind == *k)
            .map(|o| o.option_id.clone())
    })
}

/// One row of the end-of-run table.
struct Row {
    tool_call_id: String,
    kind: Option<String>,
    rule: String,
    decision: String,
    answer: String,
    hold_ms: u128,
    answer_ms: u128,
}

#[derive(Default)]
struct Stats {
    rows: Vec<Row>,
    current: usize,
    peak: usize,
}

struct Shared {
    policy: PolicyFile,
    ask_hold: Duration,
    ask_answer: AskAnswer,
    log: Option<EventLog>,
    stats: Mutex<Stats>,
    cancel_sent: AtomicBool,
    updates: AtomicUsize,
}

/// Decide, hold if `ask`, answer. Runs in its own task so the connection loop keeps going.
async fn handle_permission(
    sh: Arc<Shared>,
    req: RequestPermissionRequest,
) -> (RequestPermissionOutcome, Row) {
    let received = Instant::now();
    {
        let mut st = sh.stats.lock().unwrap_or_else(|e| e.into_inner());
        st.current += 1;
        st.peak = st.peak.max(st.current);
    }
    let tc = serde_json::to_value(&req.tool_call).unwrap_or(Value::Null);
    let tool_call_id = s(&tc, "/toolCallId");
    let kind = tc.get("kind").and_then(Value::as_str).map(String::from);
    let title = tc.get("title").and_then(Value::as_str).map(String::from);
    println!("\n[permission] id={tool_call_id} kind={kind:?} title={title:?}");

    // Match: mcp identity first, then kind, then default.
    let (m, seen_fields) = find_mcp(&tc, &sh.policy);
    let (rule, action, identity) = if let Some(m) = &m {
        (
            format!("mcp.{}", m.key),
            sh.policy.mcp[&m.key],
            json!({"matched_field": m.field, "key": m.key}),
        )
    } else {
        let ident = json!({"matched_field": null, "fields_checked": seen_fields,
            "note": "no mcp identity found"});
        match kind
            .as_deref()
            .and_then(|k| sh.policy.kinds.get(k).map(|a| (k, *a)))
        {
            Some((k, a)) => (format!("kinds.{k}"), a, ident),
            None => ("default".to_string(), sh.policy.default, ident),
        }
    };

    let mut hold_ms = 0u128;
    let mut cancel_before_answer = false;
    let effective = if action == Action::Ask {
        tokio::time::sleep(sh.ask_hold).await;
        hold_ms = received.elapsed().as_millis();
        cancel_before_answer = sh.cancel_sent.load(Ordering::SeqCst);
        match sh.ask_answer {
            AskAnswer::Allow => Action::Allow,
            AskAnswer::Deny => Action::Deny,
        }
    } else {
        action
    };

    let (prefs, want): (&[PermissionOptionKind], &str) = match effective {
        Action::Allow => (&[PermissionOptionKind::AllowOnce], "allow_once"),
        _ => (&[PermissionOptionKind::RejectOnce], "reject_once"),
    };
    let mut note = None;
    let mut choice = pick(&req.options, prefs);
    let mut answered_kind = want.to_string();
    if choice.is_none() {
        // Needed option kind absent: closest reject, else Cancelled.
        choice = pick(
            &req.options,
            &[
                PermissionOptionKind::RejectOnce,
                PermissionOptionKind::RejectAlways,
            ],
        );
        note = Some(format!("option kind {want} not offered"));
        answered_kind = match &choice {
            Some(id) => req
                .options
                .iter()
                .find(|o| &o.option_id == id)
                .map_or("?".into(), |o| kind_str(o.kind)),
            None => "cancelled".into(),
        };
        println!(
            "  note: {} -> answering {answered_kind}",
            note.as_deref().unwrap_or("")
        );
    }
    let outcome = match choice {
        Some(id) => RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id)),
        None => RequestPermissionOutcome::Cancelled,
    };
    let answer_ms = received.elapsed().as_millis();
    println!(
        "  rule={rule} decision={} -> {answered_kind}",
        effective.name()
    );

    {
        let mut st = sh.stats.lock().unwrap_or_else(|e| e.into_inner());
        st.current = st.current.saturating_sub(1);
    }
    if let Some(l) = &sh.log {
        let block_types: Vec<String> = tc
            .get("content")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|c| {
                        c.get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("?")
                            .to_string()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let raw_keys: Option<Vec<String>> = tc
            .get("rawInput")
            .and_then(Value::as_object)
            .map(|o| o.keys().cloned().collect());
        l.emit(&json!({
            "ts": now(), "event": "permission_decision",
            "toolCallId": tool_call_id, "kind": kind, "title": title,
            "present": {
                "rawInput": tc.get("rawInput").is_some(),
                "rawInput_keys": raw_keys,
                "content_block_types": block_types,
                "locations": tc.get("locations").is_some(),
                "_meta": tc.get("_meta").is_some(),
                "name": tc.get("name").is_some(),
            },
            "option_kinds": req.options.iter().map(|o| kind_str(o.kind)).collect::<Vec<_>>(),
            "matched_rule": rule, "mcp_identity": identity,
            "policy_action": action.name(), "decision": effective.name(),
            "answered_option_kind": answered_kind, "note": note,
            "hold_ms": hold_ms, "answer_ms": answer_ms,
            "cancel_sent_before_answer": cancel_before_answer,
        }));
    }
    let row = Row {
        tool_call_id,
        kind,
        rule,
        decision: if action == Action::Ask {
            format!("ask->{}", effective.name())
        } else {
            effective.name().into()
        },
        answer: answered_kind,
        hold_ms,
        answer_ms,
    };
    (outcome, row)
}

async fn run(a: RunArgs) -> Result<()> {
    let policy = PolicyFile::load(&a.policy_file)?;
    let cwd = abs_cwd(&a.cwd)?;
    let mcp: Vec<McpServer> = a
        .mcp_server
        .iter()
        .map(|m| parse_mcp_server(m))
        .collect::<Result<_>>()?;
    let cmd = a.agent_cmd.clone().unwrap_or_else(|| default_cmd(a.agent));
    eprintln!("spawning: {cmd}");
    let log = a.events.as_deref().map(EventLog::open).transpose()?;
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

    let sh = Arc::new(Shared {
        policy,
        ask_hold: Duration::from_secs(a.ask_hold_secs),
        ask_answer: a.ask_answer,
        log: log.clone(),
        stats: Mutex::new(Stats::default()),
        cancel_sent: AtomicBool::new(false),
        updates: AtomicUsize::new(0),
    });
    let stop_reason: Arc<Mutex<Option<String>>> = Default::default();

    let (sh_n, sh_r, sh_c, stop_c) = (sh.clone(), sh.clone(), sh.clone(), stop_reason.clone());
    let (prompt, cancel_after) = (a.prompt.clone(), a.cancel_after);

    agent_client_protocol::Client
        .v1()
        .on_receive_notification(
            async move |n: SessionNotification, _cx| {
                sh_n.updates.fetch_add(1, Ordering::SeqCst);
                if let Ok(v) = serde_json::to_value(&n.update) {
                    summarize(&v);
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |req: RequestPermissionRequest, responder, conn| {
                // Do not hold the connection loop: answer from a spawned task.
                let sh = sh_r.clone();
                conn.spawn(async move {
                    let (outcome, row) = handle_permission(sh.clone(), req).await;
                    sh.stats.lock().unwrap_or_else(|e| e.into_inner()).rows.push(row);
                    responder.respond(RequestPermissionResponse::new(outcome))
                })?;
                Ok(())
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
            println!(
                "agentInfo: {}",
                serde_json::to_string(&init.agent_info).unwrap_or_default()
            );
            let r = conn
                .send_request(NewSessionRequest::new(cwd).mcp_servers(mcp))
                .block_task()
                .await?;
            println!("sessionId: {}", r.session_id);
            let session_id = r.session_id;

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
                        let pending = sh_c.stats.lock().map(|s| s.current).unwrap_or(0);
                        sh_c.cancel_sent.store(true, Ordering::SeqCst);
                        println!("\n[sending session/cancel; {pending} permission request(s) pending]");
                        if let Some(l) = &sh_c.log {
                            l.emit(&json!({"ts": now(), "event": "cancel_sent",
                                "pending_permission_requests": pending}));
                        }
                        conn.send_notification(CancelNotification::new(session_id.clone()))?;
                    }
                }
            };
            let sr = format!("{:?}", resp.stop_reason);
            println!("\nstopReason: {sr}");
            *stop_c.lock().unwrap_or_else(|e| e.into_inner()) = Some(sr);
            Ok(())
        })
        .await?;

    let stop = stop_reason.lock().ok().and_then(|g| g.clone());
    let st = sh.stats.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(l) = &log {
        l.emit(&json!({
            "ts": now(), "event": "run_summary", "stopReason": stop,
            "permission_requests": st.rows.len(), "peak_concurrent_pending": st.peak,
            "updates": sh.updates.load(Ordering::SeqCst),
        }));
    }
    println!("\n== permission summary ==");
    println!(
        "{:<24} {:<9} {:<22} {:<12} {:<14} {:>7} {:>7}",
        "toolCallId", "kind", "rule", "decision", "answer", "hold_ms", "ans_ms"
    );
    for r in &st.rows {
        println!(
            "{:<24} {:<9} {:<22} {:<12} {:<14} {:>7} {:>7}",
            r.tool_call_id,
            r.kind.as_deref().unwrap_or("-"),
            r.rule,
            r.decision,
            r.answer,
            r.hold_ms,
            r.answer_ms
        );
    }
    println!(
        "requests={} peak_concurrent_pending={} stopReason={}",
        st.rows.len(),
        st.peak,
        stop.as_deref().unwrap_or("none")
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Run(a) => run(a).await,
    }
}
