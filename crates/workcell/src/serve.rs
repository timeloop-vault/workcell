//! The `serve` subcommand: loads the engine config and the workflows, wires config -> engine ->
//! ACP executor -> run registry, resumes interrupted runs and serves the REST API.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use workcell_engine::{
    EngineConfig, EventLog, LocalEngine, RunRegistry, Workflow, acp::AcpExecutor, parse_workflow,
};

use crate::api::{WorkflowMap, router};

/// Resolves when the process should stop: Ctrl-C everywhere, and SIGTERM on Unix, which is the
/// normal stop signal in a container. A handler that cannot be installed is reported on stderr
/// and the other signal still works; with neither, the server keeps serving.
async fn shutdown_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            eprintln!("workcell: cannot listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                term.recv().await;
            }
            Err(error) => {
                eprintln!(
                    "workcell: cannot listen for SIGTERM, only Ctrl-C stops the server: {error}"
                );
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests;

/// The usage text of `serve`.
pub const SERVE_USAGE: &str = "usage: workcell serve --config <engine.json> --workflows <dir> \
--db <file> [--listen <addr:port>] [--allow-non-loopback]";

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
    match (config, workflows, db) {
        (Some(config), Some(workflows), Some(db)) => Ok(ServeArgs {
            config: config.into(),
            workflows: workflows.into(),
            db: db.into(),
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
            "refusing to listen on {addr}: the API has no authentication and is for loopback \
             only; pass --allow-non-loopback to override"
        );
    }
    Ok(())
}

/// Reads every `*.yaml` and `*.yml` file directly inside `dir` and keys the workflows by
/// `document.name`. A file that does not parse, or a repeated name, is an error naming the file.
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
        let workflow = parse_workflow(&text)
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

/// Wires the control plane and serves until Ctrl-C.
fn serve(args: &ServeArgs, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    check_listen(args.listen, args.allow_non_loopback)?;
    let text = std::fs::read_to_string(&args.config)
        .with_context(|| format!("cannot read engine config {}", args.config.display()))?;
    let config = EngineConfig::from_json(&text)
        .and_then(|config| config.validate_for_host().map(|()| config))
        .with_context(|| format!("engine config {} is not usable", args.config.display()))?;
    let workflows = Arc::new(load_workflows(&args.workflows)?);
    let log = EventLog::open(&args.db)
        .with_context(|| format!("cannot open event log {}", args.db.display()))?;
    let executor = AcpExecutor::from_agents(config.agent_table(), config.environment());
    let engine = Arc::new(LocalEngine::new(log.clone(), executor));
    let registry = RunRegistry::new(engine, log);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let result = runtime.block_on(async {
        let report = registry
            .resume_interrupted(|name| workflows.get(name).cloned())
            .await
            .context("cannot resume interrupted runs")?;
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
        let listener = tokio::net::TcpListener::bind(args.listen)
            .await
            .with_context(|| format!("cannot listen on {}", args.listen))?;
        let addr = listener
            .local_addr()
            .context("cannot read the bound address")?;
        writeln!(out, "listening on http://{addr}")
            .and_then(|()| out.flush())
            .context("cannot write the listening line")?;
        axum::serve(listener, router(registry, workflows))
            .with_graceful_shutdown(shutdown_signal())
            .await
            .context("the server failed")
    });
    // Dropping the tasks drops the engine futures, which kill the harness children. The runs
    // show as interrupted and are resumed at the next start.
    runtime.shutdown_timeout(SHUTDOWN_GRACE);
    result
}
