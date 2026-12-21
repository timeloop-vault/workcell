//! A scriptable ACP agent for the integration tests. It speaks ACP v1 on stdio, built with the
//! agent side of the `agent-client-protocol` crate.
//!
//! Usage: `fake-acp-agent <scenario.json> <state-dir>`.
//!
//! The scenario file says what to advertise and what each prompt turn does (see [`Scenario`]).
//! The state directory holds three things:
//!
//! - `sessions.json`: the session store, so a later process can resume or load a session;
//! - `journal.jsonl`: one JSON line per thing this agent received or did, across all launches.
//!   The `start` line lists the names (never the values) of its environment variables;
//! - `alive-<pid>.lock`: held with an exclusive file lock for as long as the process lives, so a
//!   test can tell that the process is gone by taking the lock. The operating system drops the
//!   lock when the process dies, even when it is killed.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, CancelNotification, CloseSessionRequest, CloseSessionResponse, ContentBlock,
    ContentChunk, InitializeRequest, InitializeResponse, LoadSessionRequest, LoadSessionResponse,
    NewSessionRequest, NewSessionResponse, PermissionOption, PermissionOptionKind, PromptRequest,
    PromptResponse, RequestPermissionOutcome, RequestPermissionRequest, ResumeSessionRequest,
    ResumeSessionResponse, SessionCapabilities, SessionCloseCapabilities, SessionId,
    SessionNotification, SessionResumeCapabilities, SessionUpdate, StopReason, TextContent,
    ToolCall, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use agent_client_protocol::{Client, Error, Stdio, UntypedMessage};
use serde::Deserialize;
use serde_json::{Value, json};

/// What the agent does. Every field is optional.
// The scenario is a bag of independent on/off switches read from JSON; a state enum would not
// fit them.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Scenario {
    /// Advertise `loadSession`.
    load_session: bool,
    /// Advertise `sessionCapabilities.resume`.
    resume: bool,
    /// Advertise `sessionCapabilities.close`.
    close: bool,
    /// `session/resume` answers with an error.
    resume_fails: bool,
    /// `session/load` answers with an error.
    load_fails: bool,
    /// Text chunks `session/load` replays before it answers.
    replay_updates: u32,
    /// What a prompt turn does, in order.
    turn: Vec<Step>,
    /// What a rejected permission request does to the turn.
    on_reject: OnReject,
    /// The stop reason the turn ends with. Default `end_turn`.
    stop_reason: Option<String>,
    /// When set, the prompt request fails with a JSON-RPC error carrying this message, after the
    /// scripted turn ran.
    prompt_error: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OnReject {
    /// End the turn with stop reason `cancelled`, like opencode.
    #[default]
    Cancel,
    /// Carry on with the next step, like Claude Code.
    Continue,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    /// An agent message text chunk.
    Text { text: String },
    /// Announce a tool call.
    ToolCall {
        id: String,
        kind: Option<String>,
        title: String,
        status: Option<String>,
    },
    /// Update a tool call, without a permission request.
    ToolUpdate {
        id: String,
        kind: Option<String>,
        title: Option<String>,
        status: Option<String>,
    },
    /// Ask the client for permission and wait for the answer.
    Permission {
        id: String,
        kind: Option<String>,
        title: String,
        options: Vec<OptionSpec>,
        /// Notification steps sent after the request and before its answer arrives.
        #[serde(default)]
        while_waiting: Vec<Step>,
    },
    /// A notification the client does not know.
    Notification { method: String, params: Value },
    /// A `session/update` whose `sessionUpdate` kind the client does not know.
    UnknownUpdate,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionSpec {
    id: String,
    /// `allow_once`, `allow_always`, `reject_once` or `reject_always`.
    kind: String,
}

struct Fake {
    scenario: Scenario,
    dir: PathBuf,
}

impl Fake {
    fn journal(&self, entry: &Value) {
        let mut line = entry.to_string();
        line.push('\n');
        let written = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("journal.jsonl"))
            .and_then(|mut file| file.write_all(line.as_bytes()));
        if let Err(error) = written {
            eprintln!("fake agent: cannot write the journal: {error}");
        }
    }

    fn store_path(&self) -> PathBuf {
        self.dir.join("sessions.json")
    }

    fn read_store(&self) -> Vec<String> {
        fs::read_to_string(self.store_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn new_session_id(&self) -> String {
        let mut ids = self.read_store();
        let id = format!("fake-session-{}", ids.len() + 1);
        ids.push(id.clone());
        if let Err(error) = fs::write(self.store_path(), json!(ids).to_string()) {
            eprintln!("fake agent: cannot write the session store: {error}");
        }
        id
    }

    fn knows(&self, id: &SessionId) -> bool {
        self.read_store().iter().any(|stored| *stored == *id.0)
    }
}

fn parse<T: for<'de> Deserialize<'de>>(name: &str) -> Result<T, Error> {
    serde_json::from_value(Value::String(name.to_owned()))
        .map_err(|e| Error::internal_error().data(format!("bad scenario value `{name}`: {e}")))
}

fn notify(
    conn: &ConnectionTo<Client>,
    session: &SessionId,
    update: SessionUpdate,
) -> Result<(), Error> {
    conn.send_notification(SessionNotification::new(session.clone(), update))
}

fn text_chunk(text: &str) -> SessionUpdate {
    SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
        text,
    ))))
}

fn fields(
    kind: Option<&String>,
    title: Option<&String>,
    status: Option<&String>,
) -> Result<ToolCallUpdateFields, Error> {
    let kind: Option<ToolKind> = kind.map(|k| parse(k)).transpose()?;
    let status: Option<ToolCallStatus> = status.map(|s| parse(s)).transpose()?;
    Ok(ToolCallUpdateFields::new()
        .kind(kind)
        .title(title.cloned())
        .status(status))
}

/// Run one step that is not a permission request.
fn notification_step(
    conn: &ConnectionTo<Client>,
    session: &SessionId,
    step: &Step,
) -> Result<(), Error> {
    match step {
        Step::Text { text } => notify(conn, session, text_chunk(text)),
        Step::ToolCall {
            id,
            kind,
            title,
            status,
        } => {
            let mut call = ToolCall::new(id.clone(), title.clone());
            if let Some(kind) = kind {
                call = call.kind(parse(kind)?);
            }
            if let Some(status) = status {
                call = call.status(parse(status)?);
            }
            notify(conn, session, SessionUpdate::ToolCall(call))
        }
        Step::ToolUpdate {
            id,
            kind,
            title,
            status,
        } => {
            let update = ToolCallUpdate::new(
                id.clone(),
                fields(kind.as_ref(), title.as_ref(), status.as_ref())?,
            );
            notify(conn, session, SessionUpdate::ToolCallUpdate(update))
        }
        Step::Notification { method, params } => {
            conn.send_notification(UntypedMessage::new(method, params)?)
        }
        Step::UnknownUpdate => conn.send_notification(UntypedMessage::new(
            "session/update",
            json!({
                "sessionId": &*session.0,
                "update": {"sessionUpdate": "brand_new_update_kind", "payload": 1},
            }),
        )?),
        Step::Permission { .. } => Err(Error::internal_error().data("nested permission step")),
    }
}

/// Run the scripted turn. Returns the stop reason.
async fn run_turn(
    fake: &Fake,
    conn: &ConnectionTo<Client>,
    session: &SessionId,
) -> Result<StopReason, Error> {
    for step in &fake.scenario.turn {
        let Step::Permission {
            id,
            kind,
            title,
            options,
            while_waiting,
        } = step
        else {
            if matches!(step, Step::Notification { .. } | Step::UnknownUpdate) {
                fake.journal(&json!({"ev": "sent_raw", "step": format!("{step:?}")}));
            }
            notification_step(conn, session, step)?;
            continue;
        };
        let mut specs = Vec::new();
        for option in options {
            let kind: PermissionOptionKind = parse(&option.kind)?;
            specs.push(PermissionOption::new(
                option.id.clone(),
                option.id.clone(),
                kind,
            ));
        }
        let call = ToolCallUpdate::new(id.clone(), fields(kind.as_ref(), Some(title), None)?);
        let request = conn.send_request(RequestPermissionRequest::new(
            session.clone(),
            call,
            specs.clone(),
        ));
        for extra in while_waiting {
            notification_step(conn, session, extra)?;
        }
        let response = request.block_task().await?;
        let (answer, rejected) = match &response.outcome {
            RequestPermissionOutcome::Selected(selected) => {
                let chosen = specs.iter().find(|o| o.option_id == selected.option_id);
                let kind = chosen.map(|o| o.kind);
                let rejected = matches!(
                    kind,
                    Some(PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways)
                );
                let kind_name = chosen
                    .and_then(|o| serde_json::to_value(o.kind).ok())
                    .unwrap_or(Value::Null);
                (
                    json!({"outcome": "selected", "option_id": &*selected.option_id.0,
                           "option_kind": kind_name}),
                    rejected,
                )
            }
            _ => (json!({"outcome": "cancelled"}), true),
        };
        fake.journal(&json!({"ev": "permission_answer", "tool_call_id": id, "answer": answer}));
        if rejected && matches!(fake.scenario.on_reject, OnReject::Cancel) {
            return Ok(StopReason::Cancelled);
        }
    }
    let name = fake.scenario.stop_reason.as_deref().unwrap_or("end_turn");
    parse(name)
}

fn capabilities(scenario: &Scenario) -> AgentCapabilities {
    let mut session = SessionCapabilities::new();
    if scenario.resume {
        session = session.resume(SessionResumeCapabilities::new());
    }
    if scenario.close {
        session = session.close(SessionCloseCapabilities::new());
    }
    AgentCapabilities::new()
        .load_session(scenario.load_session)
        .session_capabilities(session)
}

// The handler registrations read best in one place, in protocol order.
#[allow(clippy::too_many_lines)]
fn run(scenario_path: &Path, dir: &Path) -> Result<(), Error> {
    let text = fs::read_to_string(scenario_path)
        .map_err(|e| Error::internal_error().data(format!("cannot read the scenario: {e}")))?;
    let scenario: Scenario = serde_json::from_str(&text)
        .map_err(|e| Error::internal_error().data(format!("bad scenario: {e}")))?;
    let fake = Arc::new(Fake {
        scenario,
        dir: dir.to_path_buf(),
    });

    let on_init = Arc::clone(&fake);
    let on_new = Arc::clone(&fake);
    let on_resume = Arc::clone(&fake);
    let on_load = Arc::clone(&fake);
    let on_prompt = Arc::clone(&fake);
    let on_cancel = Arc::clone(&fake);
    let on_close = Arc::clone(&fake);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|e| Error::internal_error().data(e.to_string()))?;
    runtime.block_on(
        agent_client_protocol::Agent
            .v1()
            .name("fake-acp-agent")
            .on_receive_request(
                async move |request: InitializeRequest, responder, _conn| {
                    on_init.journal(&json!({"ev": "initialize"}));
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(capabilities(&on_init.scenario)),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest, responder, _conn| {
                    let id = on_new.new_session_id();
                    on_new.journal(&json!({"ev": "new_session", "id": id}));
                    responder.respond(NewSessionResponse::new(id))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: ResumeSessionRequest, responder, _conn| {
                    on_resume.journal(&json!({"ev": "resume", "id": &*request.session_id.0}));
                    if on_resume.scenario.resume_fails || !on_resume.knows(&request.session_id) {
                        return responder.respond_with_error(Error::invalid_params());
                    }
                    responder.respond(ResumeSessionResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: LoadSessionRequest, responder, conn| {
                    on_load.journal(&json!({"ev": "load", "id": &*request.session_id.0}));
                    if on_load.scenario.load_fails || !on_load.knows(&request.session_id) {
                        return responder.respond_with_error(Error::invalid_params());
                    }
                    for n in 1..=on_load.scenario.replay_updates {
                        let update = text_chunk(&format!("replayed-{n}"));
                        notify(&conn, &request.session_id, update)?;
                    }
                    responder.respond(LoadSessionResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder, conn| {
                    let text = request
                        .prompt
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::Text(text) => Some(text.text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    on_prompt.journal(&json!({
                        "ev": "prompt",
                        "session": &*request.session_id.0,
                        "text": text,
                    }));
                    let fake = Arc::clone(&on_prompt);
                    let session = request.session_id.clone();
                    // The turn waits for answers from the client, so it runs off the loop.
                    conn.clone().spawn(async move {
                        match run_turn(&fake, &conn, &session).await {
                            Ok(_) if fake.scenario.prompt_error.is_some() => {
                                // The error comes after the scripted turn ran.
                                let message =
                                    fake.scenario.prompt_error.clone().unwrap_or_default();
                                responder.respond_with_error(Error::internal_error().data(message))
                            }
                            Ok(stop) => responder.respond(PromptResponse::new(stop)),
                            Err(error) => responder.respond_with_error(error),
                        }
                    })?;
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_notification(
                async move |_cancel: CancelNotification, _conn| {
                    on_cancel.journal(&json!({"ev": "cancel"}));
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: CloseSessionRequest, responder, _conn| {
                    on_close.journal(&json!({"ev": "close", "id": &*request.session_id.0}));
                    responder.respond(CloseSessionResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(Stdio::new()),
    )
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(scenario), Some(dir)) = (args.next(), args.next()) else {
        eprintln!("usage: fake-acp-agent <scenario.json> <state-dir>");
        std::process::exit(2);
    };
    let dir = PathBuf::from(dir);
    // Hold a lock for the life of the process. Dropping `lock` at the end of `main` is not
    // needed: the operating system releases it when the process ends, however it ends.
    let lock = File::create(dir.join(format!("alive-{}.lock", std::process::id())))
        .and_then(|file| file.lock().map(|()| file));
    let _lock = match lock {
        Ok(file) => file,
        Err(error) => {
            eprintln!("fake agent: cannot take the lock: {error}");
            std::process::exit(2);
        }
    };
    let fake = Fake {
        scenario: Scenario::default(),
        dir: dir.clone(),
    };
    // The names of the environment this process started with, never the values.
    let mut env: Vec<String> = std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
    env.sort();
    // The values of the session variables a test checks. They are paths, never secrets. The
    // settings file is read through the HOME the agent sees, the way a harness would find it.
    let var = |name: &str| std::env::var(name).ok();
    let home = var("HOME").or_else(|| var("USERPROFILE"));
    let temp = var("TMPDIR").or_else(|| var("TEMP"));
    let settings = home
        .as_ref()
        .and_then(|home| std::fs::read(Path::new(home).join(".claude").join("settings.json")).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let cwd = std::env::current_dir()
        .ok()
        .map(|cwd| cwd.to_string_lossy().into_owned());
    fake.journal(&json!({
        "ev": "start",
        "env": env,
        "home": home,
        "temp": temp,
        "cwd": cwd,
        "claude_config_dir": var("CLAUDE_CONFIG_DIR"),
        "settings": settings,
    }));
    let result = run(Path::new(&scenario), &dir);
    fake.journal(&json!({"ev": "exit", "ok": result.is_ok()}));
    if let Err(error) = result {
        eprintln!("fake agent: {error}");
        std::process::exit(1);
    }
}
