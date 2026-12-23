//! The `serve` subcommand: loads the engine config and the workflows, wires config -> engine ->
//! ACP executor -> run registry, resumes interrupted runs and serves the REST API.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use workcell_engine::{
    EngineConfig, EventLog, HarnessEnvironment, LocalEngine, RunRegistry, SandboxConfig, Workflow,
    acp::AcpExecutor, command::CommandRunner, parse_workflow_located,
};

use crate::api::{ApiToken, WorkflowMap, router};

/// The stop signals: Ctrl-C everywhere, and SIGTERM on Unix, which is the normal stop signal in a
/// container. The handlers are installed when this is created, not when it is first polled, so a
/// signal that arrives while `serve` is still starting is held, not answered with the default
/// action (which would kill `serve` and leave the gateway running). A handler that cannot be
/// installed is reported on stderr and the other signal still works; with neither, only a kill
/// stops the server.
struct StopSignals {
    #[cfg(unix)]
    interrupt: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    terminate: Option<tokio::signal::unix::Signal>,
    #[cfg(windows)]
    ctrl_c: Option<tokio::signal::windows::CtrlC>,
}

impl StopSignals {
    /// Installs the handlers. Must run inside the tokio runtime's context.
    fn install() -> Self {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let handler = |kind: SignalKind, name: &str| match signal(kind) {
                Ok(handler) => Some(handler),
                Err(error) => {
                    eprintln!("workcell: cannot listen for {name}: {error}");
                    None
                }
            };
            Self {
                interrupt: handler(SignalKind::interrupt(), "SIGINT"),
                terminate: handler(SignalKind::terminate(), "SIGTERM"),
            }
        }
        #[cfg(windows)]
        {
            let ctrl_c = tokio::signal::windows::ctrl_c()
                .inspect_err(|error| eprintln!("workcell: cannot listen for Ctrl-C: {error}"))
                .ok();
            Self { ctrl_c }
        }
    }

    /// Resolves when a stop signal arrives; never, when no handler could be installed.
    async fn recv(&mut self) {
        #[cfg(unix)]
        {
            async fn one(signal: &mut Option<tokio::signal::unix::Signal>) {
                match signal {
                    Some(signal) => {
                        signal.recv().await;
                    }
                    None => std::future::pending().await,
                }
            }
            tokio::select! {
                () = one(&mut self.interrupt) => {}
                () = one(&mut self.terminate) => {}
            }
        }
        #[cfg(windows)]
        match &mut self.ctrl_c {
            Some(ctrl_c) => {
                ctrl_c.recv().await;
            }
            None => std::future::pending().await,
        }
    }
}

/// Runs `future` unless a stop signal comes first, which gives `None`.
async fn unless_stopped<T>(
    signals: &mut StopSignals,
    future: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        () = signals.recv() => None,
        value = future => Some(value),
    }
}

/// The result of `serve` once everything is stopped. The gateway's death is an error only when it
/// is what ended the server: a gateway that dies during a graceful stop after a signal is part
/// of that stop, and exits cleanly.
fn finish(
    result: Result<()>,
    gateway_ended_serve: bool,
    died: Option<gateway::GatewayError>,
) -> Result<()> {
    match (result, died) {
        (Err(error), _) => Err(error),
        (Ok(()), Some(error)) if gateway_ended_serve => Err(error.into()),
        (Ok(()), _) => Ok(()),
    }
}

mod gateway;

#[cfg(test)]
mod tests;

/// The usage text of `serve`.
pub const SERVE_USAGE: &str = "usage: workcell serve --config <engine.json> --workflows <dir> \
--db <file> --auth-token-file <path> [--listen <addr:port>] [--allow-non-loopback]";

const DEFAULT_LISTEN: &str = "127.0.0.1:8080";

/// How long running runs get to be dropped when the server stops.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// The parsed `serve` arguments.
#[derive(Debug, PartialEq)]
pub struct ServeArgs {
    /// The engine config file.
    pub config: PathBuf,
    /// The directory of workflow files.
    pub workflows: PathBuf,
    /// The event log file.
    pub db: PathBuf,
    /// The file holding the bearer token the API requires.
    pub auth_token_file: PathBuf,
    /// The address to listen on.
    pub listen: SocketAddr,
    /// Whether a non-loopback address is allowed.
    pub allow_non_loopback: bool,
}

/// Why `serve` arguments were refused. Both are usage errors (exit code 2).
#[derive(Debug, PartialEq)]
pub enum ServeArgError {
    /// Wrong shape: unknown flag, missing value or missing required flag.
    Usage,
    /// `--listen` is not an `addr:port`.
    BadListen(String),
}

/// Parses the arguments after `serve`. `--flag value` and `--flag=value` are both accepted.
pub fn parse_serve_args(args: &[String]) -> Result<ServeArgs, ServeArgError> {
    let (mut config, mut workflows, mut db, mut listen) = (None, None, None, None);
    let mut auth_token_file = None;
    let mut allow_non_loopback = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--allow-non-loopback" {
            allow_non_loopback = true;
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let slot = match flag {
            "--config" => &mut config,
            "--workflows" => &mut workflows,
            "--db" => &mut db,
            "--listen" => &mut listen,
            "--auth-token-file" => &mut auth_token_file,
            _ => return Err(ServeArgError::Usage),
        };
        let value = match inline {
            Some(value) => value,
            None => iter.next().ok_or(ServeArgError::Usage)?.clone(),
        };
        *slot = Some(value);
    }
    let listen = listen.unwrap_or_else(|| DEFAULT_LISTEN.to_owned());
    let listen = listen
        .parse::<SocketAddr>()
        .map_err(|_| ServeArgError::BadListen(listen))?;
    match (config, workflows, db, auth_token_file) {
        (Some(config), Some(workflows), Some(db), Some(auth_token_file)) => Ok(ServeArgs {
            config: config.into(),
            workflows: workflows.into(),
            db: db.into(),
            auth_token_file: auth_token_file.into(),
            listen,
            allow_non_loopback,
        }),
        _ => Err(ServeArgError::Usage),
    }
}

/// Runs `workcell serve` with the arguments after `serve`. The listening line goes to `out`,
/// everything else to `err`. Exit code 0 is a clean stop, 1 a failure, 2 wrong usage.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    let parsed = match parse_serve_args(args) {
        Ok(parsed) => parsed,
        Err(ServeArgError::Usage) => {
            let _ = writeln!(err, "{SERVE_USAGE}");
            return ExitCode::from(2);
        }
        Err(ServeArgError::BadListen(value)) => {
            let _ = writeln!(err, "--listen must be <addr:port>, got {value:?}");
            let _ = writeln!(err, "{SERVE_USAGE}");
            return ExitCode::from(2);
        }
    };
    match serve(&parsed, out, err) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(err, "error: {error:#}");
            ExitCode::from(1)
        }
    }
}

/// Refuses a non-loopback listen address unless it is allowed explicitly.
fn check_listen(addr: SocketAddr, allow_non_loopback: bool) -> Result<()> {
    if !allow_non_loopback && !addr.ip().to_canonical().is_loopback() {
        bail!(
            "refusing to listen on {addr}: the API would be reachable from the network over plain \
             HTTP; pass --allow-non-loopback to make that choice explicit"
        );
    }
    Ok(())
}

/// The warning to print when the API listens beyond loopback, where it is reachable over plain HTTP.
fn plain_http_warning(addr: SocketAddr) -> Option<String> {
    (!addr.ip().to_canonical().is_loopback()).then(|| {
        "warning: the API listens beyond loopback over plain HTTP; TLS must be provided in front \
         of it"
            .to_owned()
    })
}

/// Reads every `*.yaml` and `*.yml` file directly inside `dir` and keys the workflows by
/// `document.name`. A file that does not parse, or a repeated name, is an error naming the file;
/// a parse error also says the line and column.
pub fn load_workflows(dir: &Path) -> Result<WorkflowMap> {
    let entries = std::fs::read_dir(dir)
        .with_context(|| format!("cannot read workflows directory {}", dir.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        let path = entry
            .with_context(|| format!("cannot read workflows directory {}", dir.display()))?
            .path();
        let yaml = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("yaml") || e.eq_ignore_ascii_case("yml"));
        if yaml && path.is_file() {
            files.push(path);
        }
    }
    files.sort();
    let mut workflows: BTreeMap<String, (PathBuf, Workflow)> = BTreeMap::new();
    for path in files {
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read workflow file {}", path.display()))?;
        let workflow = parse_workflow_located(&text)
            .with_context(|| format!("workflow file {} is not valid", path.display()))?;
        let name = workflow.document.name.clone();
        if let Some((first, _)) = workflows.get(&name) {
            bail!(
                "workflow name `{name}` is used by both {} and {}",
                first.display(),
                path.display()
            );
        }
        workflows.insert(name, (path, workflow));
    }
    Ok(workflows
        .into_iter()
        .map(|(name, (_, workflow))| (name, workflow))
        .collect())
}

/// The two forms of the token file's path for the deny-list: absolute, then canonical. A relative
/// path is resolved against the working directory of `serve`.
fn token_file_paths(file: &Path) -> Result<(PathBuf, PathBuf)> {
    let context = || {
        format!(
            "--auth-token-file: cannot resolve {} to hide it from the sandbox",
            file.display()
        )
    };
    let absolute = std::path::absolute(file).with_context(context)?;
    let canonical = std::fs::canonicalize(file).with_context(context)?;
    Ok((absolute, canonical))
}

/// Under srt, adds the API token file to the paths a harness may not read, so that it cannot read
/// the token even as the same user as `serve`. Both forms of the path are listed when they differ,
/// because the file may be a symlink and whether srt follows one in a denied path is not verified.
/// Without a sandbox there is nothing to add to. A path that is not UTF-8 cannot be listed and is
/// an error, never skipped.
fn deny_token_file(
    environment: &mut HarnessEnvironment,
    absolute: &Path,
    canonical: &Path,
) -> Result<()> {
    let SandboxConfig::Srt { deny_read, .. } = &mut environment.sandbox else {
        return Ok(());
    };
    for path in [absolute, canonical] {
        let Some(entry) = path.to_str() else {
            bail!(
                "--auth-token-file: {} is not valid UTF-8, so it cannot be hidden from the sandbox",
                path.display()
            );
        };
        if !deny_read.iter().any(|listed| listed == entry) {
            deny_read.push(entry.to_owned());
        }
    }
    Ok(())
}

/// Wires the control plane and serves until Ctrl-C or SIGTERM.
// One linear start-up sequence; splitting it would scatter the ordering its comments explain.
#[allow(clippy::too_many_lines)]
fn serve(args: &ServeArgs, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    check_listen(args.listen, args.allow_non_loopback)?;
    let token = Arc::new(ApiToken::from_file(&args.auth_token_file)?);
    let text = std::fs::read_to_string(&args.config)
        .with_context(|| format!("cannot read engine config {}", args.config.display()))?;
    let config = EngineConfig::from_json(&text)
        .and_then(|config| config.validate_for_host().map(|()| config))
        .with_context(|| format!("engine config {} is not usable", args.config.display()))?;
    let mut environment = config.environment();
    if matches!(environment.sandbox, SandboxConfig::Srt { .. }) {
        let (absolute, canonical) = token_file_paths(&args.auth_token_file)?;
        deny_token_file(&mut environment, &absolute, &canonical)?;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    // Before anything that can leave a process behind: a stop signal from here on is held until
    // it is handled, never answered with the default action.
    let mut signals = {
        let _context = runtime.enter();
        StopSignals::install()
    };
    // The model proxy name must resolve to 127.0.0.1 only.
    if let Some(gateway) = config.gateway() {
        match runtime.block_on(unless_stopped(
            &mut signals,
            gateway::check_proxy_host(gateway),
        )) {
            None => return Ok(()),
            Some(checked) => checked?,
        }
    }
    let workflows = Arc::new(load_workflows(&args.workflows)?);
    let log = EventLog::open(&args.db)
        .with_context(|| format!("cannot open event log {}", args.db.display()))?;
    let executor = AcpExecutor::from_agents(config.agent_table(), environment.clone());
    let mut engine = LocalEngine::new(log.clone(), executor);
    // Without a workspace the engine refuses workflows with command steps.
    if let Some(workspace) = &config.workspace {
        // The same environment as agent steps, so the API token file is hidden from commands too.
        let commands = CommandRunner::new(environment, config.command_timeout())
            .with_allowed_domains(config.command_allowed_domains.clone());
        engine = engine.with_commands(commands, PathBuf::from(workspace));
    }
    let engine = Arc::new(engine);
    let registry = RunRegistry::new(engine, log);

    // The gateway is started last of the fallible set-up steps, so nothing after this point can
    // leave it running: it is stopped below on every path. It is launched here, on the main
    // thread, which lives as long as `serve`: its parent-death signal follows this thread.
    let gateway = match config.gateway() {
        Some(gateway) => Some(gateway::Gateway::spawn(gateway)?),
        None => None,
    };
    if let Some(gateway) = &gateway {
        match runtime.block_on(unless_stopped(
            &mut signals,
            gateway.wait_ready(gateway::READY_LIMIT),
        )) {
            None => {
                // An operator stop while the gateway starts: a clean exit, gateway gone.
                gateway.clone().stop();
                return Ok(());
            }
            Some(Err(error)) => {
                gateway.clone().stop();
                return Err(error.into());
            }
            Some(Ok(())) => {}
        }
    }
    // Set when the gateway's death, not a signal, is what stops the server.
    let gateway_ended_serve = Arc::new(AtomicBool::new(false));
    let result = runtime.block_on(async {
        if let Some(gateway) = &gateway {
            gateway.watch();
        }
        // A gateway that dies stops the server the same way a signal does (fail fast).
        let watched = gateway.clone();
        let flag = Arc::clone(&gateway_ended_serve);
        let stop = async move {
            let gateway_exit = async {
                match &watched {
                    Some(gateway) => gateway.wait_exit().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = signals.recv() => {}
                () = gateway_exit => flag.store(true, Ordering::SeqCst),
            }
        };
        let mut stop = Box::pin(stop);
        let resumed = tokio::select! {
            () = &mut stop => None,
            report = registry.resume_interrupted(|name| workflows.get(name).cloned()) => {
                Some(report.context("cannot resume interrupted runs")?)
            }
        };
        let Some(report) = resumed else {
            // Stopped while resuming; the resumed runs are dropped below like any others.
            return Ok(());
        };
        for run_id in &report.resumed {
            let _ = writeln!(err, "resumed run {run_id}");
        }
        for failure in &report.failed {
            let _ = writeln!(
                err,
                "could not resume run {}: {}",
                failure.run_id, failure.message
            );
        }
        if let Some(warning) = plain_http_warning(args.listen) {
            let _ = writeln!(err, "{warning}");
        }
        let listener = tokio::net::TcpListener::bind(args.listen)
            .await
            .with_context(|| format!("cannot listen on {}", args.listen))?;
        let addr = listener
            .local_addr()
            .context("cannot read the bound address")?;
        writeln!(out, "listening on http://{addr}")
            .and_then(|()| out.flush())
            .context("cannot write the listening line")?;
        axum::serve(listener, router(registry, workflows, token))
            .with_graceful_shutdown(stop)
            .await
            .context("the server failed")
    });
    // Dropping the tasks drops the engine futures, which kill the harness children. The runs
    // show as interrupted and are resumed at the next start.
    runtime.shutdown_timeout(SHUTDOWN_GRACE);
    // The gateway goes last: the harnesses are gone, so nothing needs the model proxy any more.
    let died = gateway.as_ref().and_then(gateway::Gateway::died);
    if let Some(gateway) = gateway {
        gateway.stop();
    }
    finish(result, gateway_ended_serve.load(Ordering::SeqCst), died)
}
