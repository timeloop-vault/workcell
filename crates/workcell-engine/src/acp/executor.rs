//! `AcpExecutor`: runs an agent step by launching a harness and driving it over ACP
//! (docs/adr/0010-drive-harnesses-over-acp.md), answering permission requests from the policy
//! (docs/adr/0013-harness-permission-policy.md).
//!
//! The engine spawns the harness itself with a cleared environment (see `process`), in its
//! engine-owned session directory and wrapped in srt when the sandbox kind is srt (see `session`),
//! and connects over its pipes. A guard owns the child and kills it when dropped, so the child cannot outlive
//! the step on any path, including a dropped `execute` future. On a normal finish the connection
//! closes the child's stdin, the guard waits briefly, then kills what is left. The connection
//! futures are `Send`, so `execute` runs on the caller's runtime and needs no dedicated thread.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    ClientCapabilities, CloseSessionRequest, ContentBlock, InitializeRequest, LoadSessionRequest,
    NewSessionRequest, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, ResumeSessionRequest, SessionId, SessionNotification, SessionUpdate,
    TextContent,
};
use agent_client_protocol::{Agent, ByteStreams, Client};
use serde_json::{Value, json};
use workcell_workflow::path::{
    ROOT_LIST, catch_list_path, for_pass_path, nested_list_path, task_path, try_attempt_path,
};

use super::agents::{AgentDefinition, AgentTable};
use super::approver::{ApprovalRequest, Approver, resolve_ask};
use super::error::AcpError;
use super::guard;
use super::harness::{Harness, LaunchSpec};
use super::process::{ChildEnv, Spawned, spawn};
use super::session::{SessionDir, agent_launch, owned_env, remove_run_as, session_env};
use super::turn::{
    Answer, Attach, Capabilities, DeniedRequest, ResumePlan, ToolTracker, TurnOutcome, TurnRecord,
    UnaskedCall, attach_order, extract_json, kind_name, permission_kind, resume_plan,
    select_option, stop_reason_name,
};
use crate::config::normalised;
use crate::config::{HarnessEnvironment, HarnessUser, SandboxConfig};
use crate::event_log::EventKind;
use crate::executor::{StepError, StepEvents, StepExecutor, StepOutput, StepRequest};
use crate::model::{
    AgentSession, PermissionAction, PermissionKind, ResultFormat, Task, TaskKind, Workflow,
};
use crate::policy::{SetBy, check_narrowing, effective};

/// How long an `ask` waits for the approver before it becomes a deny.
pub const DEFAULT_ASK_TIMEOUT: Duration = Duration::from_secs(300);

/// Runs agent steps over ACP.
///
/// `execute` must run on a tokio runtime with the time driver enabled (`enable_time` or
/// `enable_all`). It spawns a task and uses `tokio::time::timeout`, which panics without it.
pub struct AcpExecutor {
    agents: AgentTable,
    environment: HarnessEnvironment,
    approver: Option<Arc<dyn Approver>>,
    ask_timeout: Duration,
    /// The workspace root, which the `.git` guard searches from.
    workspace: Option<PathBuf>,
    /// The program that runs the `.git` guard as the harness user.
    git_guard_helper: Option<PathBuf>,
    /// Test seam: replaces the exit grace and the stderr drain wait, and on Unix also the term
    /// and kill graces, of the harness processes this executor starts (see `run_session`), so
    /// that a test's result cannot depend on how fast the machine is.
    #[cfg(test)]
    process_grace: Option<Duration>,
}

impl AcpExecutor {
    /// An executor over `agents`, launching harnesses as `environment` says (there is no
    /// default: the caller states the sandbox). With no approver, `ask` is a deny at once.
    #[must_use]
    pub fn new(
        agents: AgentTable,
        environment: HarnessEnvironment,
        approver: Option<Arc<dyn Approver>>,
        ask_timeout: Duration,
    ) -> Self {
        Self {
            agents,
            environment,
            approver,
            ask_timeout,
            workspace: None,
            git_guard_helper: None,
            #[cfg(test)]
            process_grace: None,
        }
    }

    /// The configured workspace root; none by default. Under srt, the `.git` protection of an
    /// agent step covers the repositories of the whole workspace when the step's working
    /// directory is in it, and otherwise those of that directory (docs/adr/0037, D4).
    #[must_use]
    pub fn with_workspace(mut self, workspace: PathBuf) -> Self {
        self.workspace = Some(workspace);
        self
    }

    /// The `workcell` binary, run as `<helper> git-guard` under the harness user to protect
    /// `.git`. Only needed with a harness user under srt; such a step fails without it.
    #[must_use]
    pub fn with_git_guard_helper(mut self, helper: PathBuf) -> Self {
        self.git_guard_helper = Some(helper);
        self
    }

    /// An executor with no approver and the default ask timeout.
    #[must_use]
    pub fn from_agents(agents: AgentTable, environment: HarnessEnvironment) -> Self {
        Self::new(agents, environment, None, DEFAULT_ASK_TIMEOUT)
    }

    fn definition(&self, path: &str, call: &AgentSession) -> Result<&AgentDefinition, AcpError> {
        self.agents
            .get(&call.agent)
            .ok_or_else(|| AcpError::UnknownAgent {
                path: path.to_owned(),
                agent: call.agent.clone(),
            })
    }

    fn validate_step(&self, path: &str, call: &AgentSession) -> Result<(), AcpError> {
        let definition = self.definition(path, call)?;
        check_narrowing(&definition.permissions, &call.permissions).map_err(|source| {
            AcpError::Widening {
                path: path.to_owned(),
                source,
            }
        })?;
        if call.session.is_some() {
            return Err(AcpError::SessionUnsupported {
                path: path.to_owned(),
            });
        }
        Ok(())
    }

    /// Check every agent step in the tree. No pass or attempt has run yet, so a step in a `for` or
    /// a `try` is named by the first one, as the static workflow checks do.
    fn validate_tasks(&self, tasks: &[Task], list_path: &str) -> Result<(), AcpError> {
        for (index, task) in tasks.iter().enumerate() {
            let path = task_path(list_path, index, task);
            match &task.kind {
                TaskKind::AgentSession(call) => self.validate_step(&path, call)?,
                TaskKind::Do(inner) => self.validate_tasks(inner, &nested_list_path(&path))?,
                TaskKind::For(spec) => {
                    self.validate_tasks(&spec.tasks, &for_pass_path(&path, 0))?;
                }
                TaskKind::Try(spec) => {
                    self.validate_tasks(&spec.tasks, &try_attempt_path(&path, 0))?;
                    if let Some(tasks) = &spec.catch.tasks {
                        self.validate_tasks(tasks, &catch_list_path(&path))?;
                    }
                }
                // The first four hold no tasks and no agent settings. The static workflow checks
                // refuse `fork` and `listen` before the executor is asked.
                TaskKind::Set(_)
                | TaskKind::Switch(_)
                | TaskKind::Wait(_)
                | TaskKind::Run(_)
                | TaskKind::Fork(_)
                | TaskKind::Listen(_) => {}
            }
        }
        Ok(())
    }

    async fn run(&self, request: StepRequest) -> Result<StepOutput, StepError> {
        self.validate_step(&request.step_path, &request.call)?;
        let definition = self.definition(&request.step_path, &request.call)?;
        let harness = Arc::clone(&definition.harness);
        let session_id = match resume_plan(&request.prior_events)? {
            ResumePlan::Finished(record) => {
                return finish(harness.as_ref(), &record, request.call.result);
            }
            ResumePlan::Reattach { session_id } => Some(session_id),
            ResumePlan::Fresh => None,
        };
        let shared = Arc::new(Shared {
            events: request.events.clone(),
            run_id: request.run_id.clone(),
            step_path: request.step_path.clone(),
            ceiling: definition.permissions.clone(),
            step_permissions: request.call.permissions.clone(),
            approver: self.approver.clone(),
            ask_timeout: self.ask_timeout,
            state: Mutex::new(TurnState::default()),
        });
        let cwd = PathBuf::from(&request.call.cwd);
        if !cwd.is_absolute() {
            return Err(AcpError::RelativeWorkingDirectory { path: cwd }.into());
        }
        if !cwd.is_dir() {
            return Err(AcpError::MissingWorkingDirectory { path: cwd }.into());
        }
        let spec = harness.launch();
        // The session directory is engine-owned and reused by every step of this run and agent.
        let dir = SessionDir::locate(
            &self.environment.sessions_root,
            &request.run_id,
            &request.call.agent,
        )
        .map_err(AcpError::from)?;
        let user = self.environment.harness_user;
        dir.prepare_as(&harness.session_files(), user)
            .map_err(AcpError::from)?;
        let sandbox = &self.environment.sandbox;
        let srt = matches!(sandbox, SandboxConfig::Srt { .. });
        // srt is started outside the repository: it puts mask files where it starts, and its own
        // `.git` rule would hang on that directory (docs/adr/0037, D4).
        let start = if cfg!(unix) && srt {
            Some(dir.prepare_start_dir(user).map_err(AcpError::from)?)
        } else {
            None
        };
        let owned = owned_env(&dir, harness.as_ref()).map_err(AcpError::from)?;
        // The real process environment is the source; only the listed names are copied from it.
        let env = session_env(&spec, &owned, |name| std::env::var(name).ok());
        // Before the settings are written and before anything is started.
        let deny_write = if srt {
            // Operator configuration may hold `..`, which the guard refuses; only the step's
            // `cwd`, which is not the operator's, keeps that rule.
            let workspace = self.workspace.as_deref().map(normalised);
            let plan = guard::plan(
                user,
                self.git_guard_helper.as_deref(),
                workspace.as_deref(),
                &cwd,
                start.as_deref().unwrap_or(&dir.root),
                env.vars.get("PATH").map(String::as_str),
            )
            .await?;
            plan.deny_write
        } else {
            Vec::new()
        };
        dir.write_agent_srt_settings(sandbox, &cwd, start.as_deref(), &deny_write, user)
            .map_err(AcpError::from)?;
        let (command, args) = agent_launch(sandbox, &spec, &dir, &cwd, start.as_deref(), user)
            .map_err(AcpError::from)?;
        let plan = Plan {
            harness: harness.name().to_owned(),
            spec,
            command,
            args,
            sandbox: self.environment.sandbox.kind_name(),
            env,
            spawn_dir: start.unwrap_or_else(|| cwd.clone()),
            cwd,
            prompt: request.call.prompt.clone(),
            session_id,
            harness_user: user,
            #[cfg(test)]
            process_grace: self.process_grace,
        };
        let record = run_session(&plan, &shared).await?;
        finish(harness.as_ref(), &record, request.call.result)
    }
}

impl StepExecutor for AcpExecutor {
    fn validate(&self, workflow: &Workflow) -> Result<(), StepError> {
        Ok(self.validate_tasks(&workflow.tasks, ROOT_LIST)?)
    }

    async fn execute(&self, request: StepRequest) -> Result<StepOutput, StepError> {
        self.run(request).await
    }

    /// Delete the run's session directories. A missing directory is not an error.
    async fn run_finished(&self, run_id: &str) -> Result<(), StepError> {
        // `find -delete` over a large tree can take long: keep it off the async worker.
        // The blocking task is not cancelled when this future is dropped: it runs to the end on
        // its own. A re-run that recreates the same run directory while it is still deleting
        // could lose files, so callers must not start a run with this id before this returns.
        let sessions_root = self.environment.sessions_root.clone();
        let run_id = run_id.to_owned();
        let user = self.environment.harness_user;
        tokio::task::spawn_blocking(move || remove_run_as(&sessions_root, &run_id, user))
            .await
            .map_err(|e| StepError::failed(format!("the run cleanup task failed: {e}")))?
            .map_err(|e| AcpError::from(e).into())
    }
}

/// Turn a finished turn into the step result.
/// With `result: json` the parsed reply is added to the output as `json`.
fn finish(
    harness: &dyn Harness,
    record: &TurnRecord,
    result: Option<ResultFormat>,
) -> Result<StepOutput, StepError> {
    match harness.classify_turn(&record.stop_reason, &record.denied) {
        TurnOutcome::Completed => {
            let mut output = record.to_value();
            if let Some(ResultFormat::Json) = result {
                let parsed = extract_json(&record.text).map_err(StepError::failed)?;
                if let Value::Object(map) = &mut output {
                    map.insert("json".to_owned(), parsed);
                }
            }
            Ok(StepOutput { output })
        }
        TurnOutcome::PermissionDenied => {
            // Kinds and a count only: a title can embed command text.
            let mut kinds: Vec<&str> = Vec::new();
            for d in &record.denied {
                let kind = d.kind.as_deref().unwrap_or("unknown");
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
            Err(StepError::permission_denied(format!(
                "the permission policy denied {} request(s) (kind: {}) and the turn was cancelled",
                record.denied.len(),
                kinds.join(", ")
            )))
        }
        TurnOutcome::Cancelled => Err(StepError::cancelled("the turn was cancelled")),
        TurnOutcome::Failed(message) => Err(StepError::failed(message)),
    }
}

/// What one session run needs, apart from the shared state.
struct Plan {
    harness: String,
    /// The harness's own launch spec (for the event payload).
    spec: LaunchSpec,
    /// The command to run: the harness command, or the sandbox wrapper around it.
    command: String,
    args: Vec<String>,
    /// The sandbox kind, `none` or `srt`.
    sandbox: &'static str,
    env: ChildEnv,
    /// The directory the command is started in: `cwd`, or the session's start directory.
    spawn_dir: PathBuf,
    /// The step's working directory, where the harness works.
    cwd: PathBuf,
    prompt: String,
    session_id: Option<String>,
    /// The uid the harness runs as, when it differs from the engine's.
    harness_user: Option<HarnessUser>,
    /// Test seam: see `AcpExecutor::process_grace`.
    #[cfg(test)]
    process_grace: Option<Duration>,
}

/// State shared with the connection callbacks.
struct Shared {
    events: StepEvents,
    run_id: String,
    step_path: String,
    ceiling: BTreeMap<PermissionKind, PermissionAction>,
    step_permissions: BTreeMap<PermissionKind, PermissionAction>,
    approver: Option<Arc<dyn Approver>>,
    ask_timeout: Duration,
    state: Mutex<TurnState>,
}

#[derive(Default)]
struct TurnState {
    /// False while a stored session replays its history, so replayed updates do not count.
    collecting: bool,
    text: String,
    tools: ToolTracker,
    denied: Vec<DeniedRequest>,
    /// The first error a callback hit. It ends the step once the turn returns.
    failure: Option<AcpError>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, TurnState> {
        // A poisoned lock means a callback panicked; the data is still usable.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn emit(&self, kind: EventKind, payload: Value) -> Result<(), AcpError> {
        Ok(self.events.emit(kind, payload).await?)
    }

    /// Emit from a callback, which cannot return the error: keep the first one.
    /// Returns `Err` when the emit failed, after storing the failure.
    async fn emit_or_note(&self, kind: EventKind, payload: Value) -> Result<(), ()> {
        match self.emit(kind, payload).await {
            Ok(()) => Ok(()),
            Err(error) => {
                self.state().failure.get_or_insert(error);
                Err(())
            }
        }
    }
}

/// Launch the harness, run the turn, then close the connection and take the child down. If this
/// future is dropped, the guard kills the child.
async fn run_session(plan: &Plan, shared: &Arc<Shared>) -> Result<TurnRecord, AcpError> {
    let Spawned {
        process,
        stdin,
        stdout,
    } = spawn(
        &plan.command,
        &plan.args,
        &plan.env,
        &plan.spawn_dir,
        plan.harness_user,
    )
    .map_err(|source| AcpError::Launch {
        command: plan.command.clone(),
        source,
    })?;
    #[cfg(test)]
    let process = {
        let mut process = process;
        if let Some(grace) = plan.process_grace {
            process.set_exit_grace(grace);
            process.set_drain_wait(grace);
            #[cfg(unix)]
            {
                process.set_term_grace(grace);
                process.set_kill_grace(grace);
            }
        }
        process
    };
    let transport = ByteStreams::new(stdin, stdout);

    let on_update = Arc::clone(shared);
    let on_permission = Arc::clone(shared);
    let drive_shared = Arc::clone(shared);
    let result = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                handle_update(&on_update, notification.update).await;
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, conn| {
                let shared = Arc::clone(&on_permission);
                // Mark the call asked before the loop reads the next message, so an update that
                // follows at once cannot be taken for an unasked call.
                let asked = note_asked(&shared, &request);
                // Answer off the connection loop so updates keep flowing while a request waits.
                conn.spawn(async move {
                    let outcome = handle_permission(&shared, request, asked).await;
                    responder.respond(RequestPermissionResponse::new(outcome))
                })?;
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(transport, async move |conn: ConnectionTo<Agent>| {
            Ok(drive(&conn, &drive_shared, plan).await)
        })
        .await;
    let result = match result {
        Err(error) => {
            let error = AcpError::protocol(error);
            // A stored log failure is a second cause, not a detail to lose.
            Err(match shared.state().failure.take() {
                Some(failure) => AcpError::Protocol(format!(
                    "{}; also: {failure}",
                    error.to_string().trim_start_matches("ACP error: ")
                )),
                None => error,
            })
        }
        Ok(inner) => inner,
    };
    // The connection is closed, so the child's stdin is too.
    let exit = process.finish().await;
    if let Some(stuck) = exit.stuck {
        // The step fails whatever the turn did: a harness left running is not a finished step.
        return Err(AcpError::HarnessStuck {
            pid: stuck.pid,
            signal_failed: stuck.signal_failed,
            // Keep the turn's own failure: it is often the reason the harness hung.
            cause: result.err().map(|e| e.to_string()),
        });
    }
    match (result, exit.abnormal) {
        (Err(AcpError::Protocol(protocol)), Some(status)) => Err(AcpError::HarnessExited {
            status,
            protocol,
            stderr_tail: exit.stderr_tail,
        }),
        (result, _) => result,
    }
}

// One linear sequence of protocol calls; splitting it would scatter the turn flow.
#[allow(clippy::too_many_lines)]
async fn drive(
    conn: &ConnectionTo<Agent>,
    shared: &Shared,
    plan: &Plan,
) -> Result<TurnRecord, AcpError> {
    let init = conn
        .send_request(
            InitializeRequest::new(ProtocolVersion::V1)
                .client_capabilities(ClientCapabilities::new()),
        )
        .block_task()
        .await
        .map_err(AcpError::protocol)?;
    let caps = Capabilities {
        load_session: init.agent_capabilities.load_session,
        resume: init
            .agent_capabilities
            .session_capabilities
            .resume
            .is_some(),
        close: init.agent_capabilities.session_capabilities.close.is_some(),
    };

    let mut attached = None;
    // Methods that were tried and failed before the one that worked. Names only.
    let mut attach_failed: Vec<&'static str> = Vec::new();
    for method in attach_order(plan.session_id.is_some(), caps) {
        let stored = plan.session_id.as_deref().map(SessionId::new);
        match (method, stored) {
            (Attach::Resumed, Some(id)) => {
                let request = ResumeSessionRequest::new(id.clone(), plan.cwd.clone());
                if conn.send_request(request).block_task().await.is_ok() {
                    attached = Some((method, id));
                    break;
                }
                attach_failed.push("resume");
            }
            (Attach::Loaded, Some(id)) => {
                // Replayed updates arrive before the response; `collecting` is still false.
                let request = LoadSessionRequest::new(id.clone(), plan.cwd.clone());
                if conn.send_request(request).block_task().await.is_ok() {
                    attached = Some((method, id));
                    break;
                }
                attach_failed.push("load");
            }
            _ => {
                let response = conn
                    .send_request(NewSessionRequest::new(plan.cwd.clone()))
                    .block_task()
                    .await
                    .map_err(AcpError::protocol)?;
                attached = Some((Attach::New, response.session_id));
                break;
            }
        }
    }
    let (attach, session_id) =
        attached.ok_or_else(|| AcpError::Protocol("no session could be attached".to_owned()))?;
    shared.state().collecting = true;

    shared
        .emit(
            EventKind::SessionStarted,
            session_started_payload(plan, &session_id.0, caps, attach, &attach_failed),
        )
        .await?;
    shared
        .emit(
            EventKind::PromptSent,
            json!({"session_id": &*session_id.0, "prompt": plan.prompt}),
        )
        .await?;

    let response = conn
        .send_request(PromptRequest::new(
            session_id.clone(),
            vec![ContentBlock::Text(TextContent::new(plan.prompt.clone()))],
        ))
        .block_task()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            let error = AcpError::protocol(error);
            // A stored log failure is a second cause, not a detail to lose.
            return Err(match shared.state().failure.take() {
                Some(failure) => AcpError::Protocol(format!(
                    "{}; also: {failure}",
                    error.to_string().trim_start_matches("ACP error: ")
                )),
                None => error,
            });
        }
    };

    let record = {
        let mut state = shared.state();
        if let Some(error) = state.failure.take() {
            return Err(error);
        }
        TurnRecord {
            stop_reason: stop_reason_name(&response.stop_reason),
            text: state.text.clone(),
            denied: state.denied.clone(),
        }
    };
    shared.emit(EventKind::TurnEnded, record.to_value()).await?;

    if caps.close {
        // A failed close changes nothing: the turn is already recorded.
        let _ = conn
            .send_request(CloseSessionRequest::new(session_id))
            .block_task()
            .await;
    }
    Ok(record)
}

/// The `session_started` payload. It names environment variables, never their values.
fn session_started_payload(
    plan: &Plan,
    session_id: &str,
    caps: Capabilities,
    attach: Attach,
    attach_failed: &[&str],
) -> Value {
    let spec = &plan.spec;
    json!({
        "harness": plan.harness,
        "command": spec.command,
        "args": spec.args,
        "env_passthrough": spec.env_passthrough,
        "env_fixed": spec.env_fixed.keys().collect::<Vec<_>>(),
        "env_base": plan.env.base,
        "sandbox": plan.sandbox,
        "cwd": plan.cwd.to_string_lossy(),
        "session_id": session_id,
        "capabilities": caps,
        "attach": attach,
        "attach_failed": attach_failed,
    })
}

/// The `tool_call_unasked` payload. No raw input.
pub(crate) fn unasked_payload(call: &UnaskedCall) -> Value {
    json!({
        "tool_call_id": call.tool_call_id,
        "kind": call.kind.map(kind_name),
        "title": call.title,
    })
}

/// What the policy and the approver decided about one request.
pub(crate) struct DecisionRecord<'a> {
    pub tool_call_id: &'a str,
    pub kind: Option<PermissionKind>,
    pub title: &'a str,
    pub action: PermissionAction,
    pub set_by: SetBy,
    pub answer: Answer,
    /// Present for `ask` only: approver name, ms waited, timed out.
    pub ask: Option<(Option<&'a str>, u64, bool)>,
}

/// The `permission_decided` payload. No raw input.
pub(crate) fn decision_payload(record: &DecisionRecord<'_>) -> Value {
    let mut payload = json!({
        "tool_call_id": record.tool_call_id,
        "kind": record.kind.map(kind_name),
        "title": record.title,
        "action": record.action,
        "set_by": record.set_by,
        "answer": record.answer,
    });
    if let (Some((approver, waited_ms, timed_out)), Some(map)) =
        (record.ask, payload.as_object_mut())
    {
        map.insert("approver".to_owned(), json!(approver));
        map.insert("waited_ms".to_owned(), json!(waited_ms));
        map.insert("timed_out".to_owned(), json!(timed_out));
    }
    payload
}

async fn handle_update(shared: &Shared, update: SessionUpdate) {
    let unasked = {
        let mut state = shared.state();
        if !state.collecting {
            return;
        }
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let ContentBlock::Text(text) = chunk.content {
                    state.text.push_str(&text.text);
                }
                None
            }
            SessionUpdate::ToolCall(call) => state.tools.observe(
                &call.tool_call_id.0,
                Some(call.kind),
                Some(call.title),
                Some(call.status),
            ),
            SessionUpdate::ToolCallUpdate(update) => state.tools.observe(
                &update.tool_call_id.0,
                update.fields.kind,
                update.fields.title,
                update.fields.status,
            ),
            // Other update kinds do not matter here.
            _ => None,
        }
    };
    if let Some(call) = unasked {
        // A failure is stored and ends the step once the turn returns.
        let _ = shared
            .emit_or_note(EventKind::ToolCallUnasked, unasked_payload(&call))
            .await;
    }
}

/// What a permission request names, read when it arrives.
struct AskedCall {
    tool_call_id: String,
    kind: Option<PermissionKind>,
    title: String,
}

/// Record that a request named a tool call. Runs on the connection loop, never in a spawned task.
fn note_asked(shared: &Shared, request: &RequestPermissionRequest) -> AskedCall {
    let tool_call_id = request.tool_call.tool_call_id.0.to_string();
    let kind = permission_kind(request.tool_call.fields.kind.as_ref());
    let title = shared
        .state()
        .tools
        .mark_asked(&tool_call_id, request.tool_call.fields.title.clone());
    AskedCall {
        tool_call_id,
        kind,
        title,
    }
}

async fn handle_permission(
    shared: &Shared,
    request: RequestPermissionRequest,
    asked: AskedCall,
) -> RequestPermissionOutcome {
    let AskedCall {
        tool_call_id,
        kind,
        title,
    } = asked;

    let decision = effective(&shared.ceiling, &shared.step_permissions, kind.as_ref());
    let (approve, ask) = match decision.action {
        PermissionAction::Allow => (true, None),
        PermissionAction::Deny => (false, None),
        PermissionAction::Ask => {
            let approval = ApprovalRequest {
                run_id: shared.run_id.clone(),
                step_path: shared.step_path.clone(),
                kind,
                title: title.clone(),
            };
            let result =
                resolve_ask(shared.approver.as_deref(), approval, shared.ask_timeout).await;
            (result.approved, Some(result))
        }
    };
    let mut selection = select_option(&request.options, approve);
    let payload = decision_payload(&DecisionRecord {
        tool_call_id: &tool_call_id,
        kind,
        title: &title,
        action: decision.action,
        set_by: decision.set_by,
        answer: selection.answer,
        ask: ask
            .as_ref()
            .map(|a| (a.approver.as_deref(), a.waited_ms, a.timed_out)),
    });
    // A decision that cannot be logged must not let a tool run: answer reject or cancelled.
    if shared
        .emit_or_note(EventKind::PermissionDecided, payload)
        .await
        .is_err()
    {
        selection = select_option(&request.options, false);
    }
    if selection.is_denied() {
        shared.state().denied.push(DeniedRequest {
            kind: kind.map(|k| kind_name(k).to_owned()),
            title,
        });
    }
    selection.outcome()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::harness::{ClaudeCode, OPENCODE_CONFIG_ENV, Opencode};
    use crate::model::{Document, SemVer};
    use crate::{Engine, EventLog, LocalEngine, RunOutcome};
    use PermissionAction::{Allow, Ask, Deny};
    use PermissionKind::{Edit, Execute, Read};

    fn step(
        agent: &str,
        session: Option<&str>,
        perms: &[(PermissionKind, PermissionAction)],
    ) -> AgentSession {
        AgentSession {
            function_version: SemVer {
                major: 1,
                minor: 0,
                patch: 0,
            },
            agent: agent.to_owned(),
            prompt: "do it".to_owned(),
            cwd: "/work".to_owned(),
            session: session.map(str::to_owned),
            permissions: perms.iter().copied().collect(),
            result: None,
        }
    }

    fn workflow(calls: Vec<AgentSession>) -> Workflow {
        let tasks = calls
            .into_iter()
            .enumerate()
            .map(|(i, call)| Task {
                name: format!("s{i}"),
                condition: None,
                then: None,
                kind: TaskKind::AgentSession(call),
                input_from: None,
                output_as: None,
                export_as: None,
            })
            .collect();
        Workflow {
            document: Document {
                dsl: "1.0.0".to_owned(),
                namespace: "test".to_owned(),
                name: "w".to_owned(),
                version: "0.0.1".to_owned(),
                title: None,
                summary: None,
            },
            tasks,
            input_from: None,
            output_as: None,
        }
    }

    fn test_plan(harness: &str, spec: LaunchSpec, base: &[&str]) -> Plan {
        Plan {
            harness: harness.to_owned(),
            command: spec.command.clone(),
            args: spec.args.clone(),
            sandbox: "none",
            spec,
            env: ChildEnv {
                vars: BTreeMap::new(),
                base: base.iter().map(|n| (*n).to_owned()).collect(),
            },
            spawn_dir: PathBuf::from("/work"),
            cwd: PathBuf::from("/work"),
            prompt: "do it".to_owned(),
            session_id: None,
            harness_user: None,
            process_grace: None,
        }
    }

    /// Where the harness that exits abnormally gets the text it writes to stderr. Only the name
    /// of a fixed variable is logged, so the text can reach the log only through stderr.
    const MARKER_ENV: &str = "STDERR_MARKER";
    const MARKER: &str = "text-only-on-stderr";

    /// A shell that waits for the first line of the protocol, writes to stderr and exits with
    /// status 3 when the variable it wrote holds the marker, and with status 1 otherwise. So the
    /// status shows that the marker, not an unexpanded name, went to stderr.
    struct ExitsAbnormally;

    impl Harness for ExitsAbnormally {
        fn name(&self) -> &'static str {
            "exits-abnormally"
        }

        fn launch(&self) -> LaunchSpec {
            #[cfg(unix)]
            let spec = LaunchSpec::new("/bin/sh").args([
                "-c".to_owned(),
                format!(
                    r#"read -r line; echo "${MARKER_ENV}" >&2; [ "${MARKER_ENV}" = {MARKER} ] && exit 3; exit 1"#
                ),
            ]);
            #[cfg(windows)]
            // No quotes inside the script: `cmd` does not read the escaping the spawn adds.
            let spec = LaunchSpec::new("cmd").args([
                "/d".to_owned(),
                "/c".to_owned(),
                format!(
                    "set /p line= & echo %{MARKER_ENV}% 1>&2 & \
                     if %{MARKER_ENV}%=={MARKER} (exit 3) else (exit 1)"
                ),
            ]);
            spec.fixed(MARKER_ENV, MARKER)
        }
    }

    // With the real grace periods, a machine that stalls between the end of the harness's output
    // and its exit makes the engine kill it, and the abnormal exit is then not reported. So this
    // test sets periods that never run out, which only a unit test can do.
    #[tokio::test]
    async fn a_harness_that_exits_abnormally_is_reported_without_its_stderr() {
        let root = std::env::temp_dir().join(format!("workcell-executor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut agents = AgentTable::new();
        agents.insert(
            "coder".to_owned(),
            AgentDefinition::new(Arc::new(ExitsAbnormally)),
        );
        let mut executor = AcpExecutor::from_agents(
            agents,
            HarnessEnvironment {
                sessions_root: root.join("sessions"),
                sandbox: crate::config::SandboxConfig::None {},
                harness_user: None,
            },
        );
        executor.process_grace = Some(Duration::from_hours(24));
        let mut call = step("coder", None, &[]);
        call.cwd = root.to_string_lossy().into_owned();
        let log = EventLog::open_in_memory().unwrap();

        let outcome = LocalEngine::new(log.clone(), executor)
            .run("run-1", &workflow(vec![call]), json!({}))
            .await
            .unwrap();

        let RunOutcome::Failed { step_path, message } = outcome else {
            panic!("expected a failed run, got {outcome:?}");
        };
        assert_eq!(step_path, "/do/0/s0");
        assert!(message.contains("exited abnormally"), "{message}");
        // The positive control: without it the two checks below could pass with no marker at all.
        #[cfg(unix)]
        let marker_written = "exit status: 3";
        #[cfg(windows)]
        let marker_written = "exit code: 3";
        assert!(message.contains(marker_written), "{message}");
        assert!(!message.contains(MARKER), "stderr leaked: {message}");
        assert!(!format!("{:?}", log.events("run-1").unwrap()).contains(MARKER));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn executor() -> AcpExecutor {
        let mut agents = AgentTable::new();
        agents.insert(
            "coder".to_owned(),
            AgentDefinition::new(Arc::new(ClaudeCode::new()))
                .permission(Read, Allow)
                .permission(Edit, Ask),
        );
        AcpExecutor::from_agents(
            agents,
            HarnessEnvironment {
                sessions_root: PathBuf::from("/sessions"),
                sandbox: crate::config::SandboxConfig::None {},
                harness_user: None,
            },
        )
    }

    #[test]
    fn validate_accepts_a_valid_workflow() {
        let w = workflow(vec![
            step("coder", None, &[]),
            step(
                "coder",
                None,
                &[(Edit, Deny), (Read, Allow), (Execute, Deny)],
            ),
        ]);
        assert!(executor().validate(&w).is_ok());
    }

    #[test]
    fn validate_rejects_an_unknown_agent() {
        let w = workflow(vec![step("nobody", None, &[])]);
        let err = executor().validate(&w).unwrap_err();
        assert!(err.message.contains("/do/0/s0"), "{err}");
        assert!(err.message.contains("`nobody`"), "{err}");
    }

    #[test]
    fn validate_rejects_widening() {
        let w = workflow(vec![step("coder", None, &[(Edit, Allow)])]);
        let err = executor().validate(&w).unwrap_err();
        assert!(err.message.contains("widens"), "{err}");
        let w = workflow(vec![step("coder", None, &[(Execute, Ask)])]);
        assert!(executor().validate(&w).is_err());
    }

    #[test]
    fn validate_rejects_the_session_field() {
        let w = workflow(vec![step("coder", Some("shared"), &[])]);
        let err = executor().validate(&w).unwrap_err();
        assert!(
            err.message.contains("`session` field is not supported yet"),
            "{err}"
        );
    }

    #[test]
    fn validate_walks_nested_lists_and_names_the_path() {
        let inner = workflow(vec![step("nobody", None, &[])]).tasks;
        let mut w = workflow(vec![]);
        w.tasks = vec![Task {
            name: "group".to_owned(),
            condition: None,
            then: None,
            kind: TaskKind::Do(inner),
            input_from: None,
            output_as: None,
            export_as: None,
        }];
        let err = executor().validate(&w).unwrap_err();
        assert!(err.message.contains("/do/0/group/do/0/s0"), "{err}");
    }

    #[test]
    fn session_started_payload_has_names_only() {
        let value_marker = "VALUE-MUST-NOT-APPEAR";
        let spec = LaunchSpec::new("fake")
            .pass_through("PASSED_NAME")
            .fixed("FIXED_NAME", value_marker);
        // Even with the value resolved in the environment, the payload builder never sees it.
        let env = spec.resolve_env(|_| Some(value_marker.to_owned()));
        assert!(env.values().any(|v| v == value_marker));
        let payload = session_started_payload(
            &test_plan("fake", spec, &["PATH"]),
            "sess-1",
            Capabilities {
                load_session: true,
                resume: false,
                close: true,
            },
            Attach::Loaded,
            &["resume"],
        );
        assert_eq!(payload["attach_failed"], json!(["resume"]));
        assert!(!payload.to_string().contains(value_marker));
        assert_eq!(payload["env_passthrough"], json!(["PASSED_NAME"]));
        assert_eq!(payload["env_fixed"], json!(["FIXED_NAME"]));
        assert_eq!(payload["env_base"], json!(["PATH"]));
        assert_eq!(payload["sandbox"], "none");
        assert_eq!(payload["attach"], "loaded");
        assert_eq!(payload["session_id"], "sess-1");
        assert_eq!(
            payload["capabilities"],
            json!({"load_session": true, "resume": false, "close": true})
        );
    }

    #[test]
    fn opencode_config_value_is_not_logged() {
        let spec = Opencode::with_launch(LaunchSpec::new("opencode").args(["acp"]).fixed(
            OPENCODE_CONFIG_ENV,
            r#"{"permissions":[{"action":"*","resource":"*","effect":"ask"}]}"#,
        ))
        .launch();
        let payload = session_started_payload(
            &test_plan("opencode", spec, &[]),
            "s",
            Capabilities::default(),
            Attach::New,
            &[],
        );
        let text = payload.to_string();
        assert!(text.contains("OPENCODE_CONFIG_CONTENT"));
        assert!(!text.contains("effect"));
    }

    #[test]
    fn decision_payload_adds_ask_fields_only_for_ask() {
        let plain = decision_payload(&DecisionRecord {
            tool_call_id: "c1",
            kind: Some(Read),
            title: "Read a",
            action: Allow,
            set_by: SetBy::Agent,
            answer: Answer::AllowOnce,
            ask: None,
        });
        assert_eq!(
            plain,
            json!({"tool_call_id": "c1", "kind": "read", "title": "Read a", "action": "allow",
                   "set_by": "agent", "answer": "allow_once"})
        );
        let asked = decision_payload(&DecisionRecord {
            tool_call_id: "c2",
            kind: None,
            title: "Odd",
            action: Ask,
            set_by: SetBy::Default,
            answer: Answer::Cancelled,
            ask: Some((None, 12, true)),
        });
        assert_eq!(asked["kind"], Value::Null);
        assert_eq!(asked["approver"], Value::Null);
        assert_eq!(asked["waited_ms"], 12);
        assert_eq!(asked["timed_out"], true);
        assert_eq!(asked["answer"], "cancelled");
    }

    #[test]
    fn finish_maps_a_record_to_a_step_result() {
        let harness = ClaudeCode::new();
        let record = |stop: &str, denied: Vec<DeniedRequest>| TurnRecord {
            stop_reason: stop.to_owned(),
            text: "hi".to_owned(),
            denied,
        };
        let ok = finish(&harness, &record("end_turn", vec![]), None).unwrap();
        assert_eq!(
            ok.output,
            json!({"stop_reason": "end_turn", "text": "hi", "denied": []})
        );
        let json_record = TurnRecord {
            text: "ok:\n```json\n{\"a\": 1}\n```".to_owned(),
            ..record("end_turn", vec![])
        };
        let parsed = finish(&harness, &json_record, Some(ResultFormat::Json)).unwrap();
        assert_eq!(parsed.output["json"], json!({"a": 1}));
        let err = finish(
            &harness,
            &record("end_turn", vec![]),
            Some(ResultFormat::Json),
        )
        .unwrap_err();
        assert_eq!(err.kind, crate::StepErrorKind::Failed);
        assert!(!err.message.contains("hi"), "{err}");
        let denied = vec![DeniedRequest {
            kind: Some("edit".to_owned()),
            title: "Edit a".to_owned(),
        }];
        let err = finish(&harness, &record("cancelled", denied), None).unwrap_err();
        assert_eq!(err.kind, crate::StepErrorKind::PermissionDenied);
        assert!(err.message.contains("denied 1 request(s) (kind: edit)"));
        assert!(!err.message.contains("Edit a"), "{err}");
        let err = finish(&harness, &record("cancelled", vec![]), None).unwrap_err();
        assert_eq!(err.kind, crate::StepErrorKind::Cancelled);
        let err = finish(&harness, &record("refusal", vec![]), None).unwrap_err();
        assert_eq!(err.kind, crate::StepErrorKind::Failed);
        assert!(err.message.contains("refusal"));
    }
}
