//! Tests of what a run checks and prepares before it starts or resumes.

use super::*;

/// Workflows with one command step, `run`, at each kind of nesting, and the step's path.
fn with_command_step(run: &str) -> [(String, &'static str); 5] {
    [
        (format!("  - a: {{ {run} }}\n"), "/do/0/a"),
        (
            format!("  - g: {{ do: [ {{ a: {{ {run} }} }} ] }}\n"),
            "/do/0/g/do/0/a",
        ),
        (
            format!(
                "  - f: {{ for: {{ each: i, in: '${{ [1] }}' }}, do: [ {{ a: {{ {run} }} }} ] }}\n"
            ),
            "/do/0/f/for/0/do/0/a",
        ),
        (
            format!(
                "  - t: {{ try: [ {{ a: {{ {run} }} }} ], catch: {{ retry: {{ limit: {{ attempt: {{ count: 1 }} }} }} }} }}\n"
            ),
            "/do/0/t/try/0/do/0/a",
        ),
        (
            format!(
                "  - t: {{ try: [ {{ s: {{ set: {{ x: 1 }} }} }} ], catch: {{ do: [ {{ a: {{ {run} }} }} ] }} }}\n"
            ),
            "/do/0/t/catch/do/0/a",
        ),
    ]
}

/// Run `tasks` (a `do` list) and expect a refusal that writes nothing and runs nothing.
async fn refusal(tasks: &str, workspace: Option<PathBuf>) -> String {
    let workflow = parse_workflow(&format!("{HEAD}{}{tasks}", agent("first"))).unwrap();
    let log = EventLog::open_in_memory().unwrap();
    let fake = Fake::default();
    let mut engine = LocalEngine::new(log.clone(), &fake);
    if let Some(workspace) = workspace {
        let environment = crate::HarnessEnvironment {
            sessions_root: workspace.join("sessions"),
            sandbox: crate::SandboxConfig::None {},
            harness_user: None,
        };
        let runner = CommandRunner::new(environment, std::time::Duration::from_secs(1));
        engine = engine.with_commands(runner, workspace);
    }
    let err = engine.run("r", &workflow, json!({})).await.unwrap_err();
    assert_eq!(log.events("r").unwrap(), Vec::<Event>::new());
    assert!(fake.calls.lock().unwrap().is_empty());
    err.to_string()
}

/// An engine over `fake` with `workspace` and no sandbox.
fn engine_in<'a>(fake: &'a Fake, workspace: &std::path::Path) -> LocalEngine<&'a Fake> {
    let environment = crate::HarnessEnvironment {
        sessions_root: workspace.join("sessions"),
        sandbox: crate::SandboxConfig::None {},
        harness_user: None,
    };
    let runner = CommandRunner::new(environment, std::time::Duration::from_secs(1));
    LocalEngine::new(EventLog::open_in_memory().unwrap(), fake)
        .with_commands(runner, workspace.to_path_buf())
}

#[tokio::test]
async fn the_workspace_is_prepared_before_an_agent_step() {
    let dir = std::env::temp_dir().join(format!("workcell-engine-ws-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let workspace = dir.join("work");
    let workflow = parse_workflow(&format!("{HEAD}{}", agent("first"))).unwrap();
    let fake = Fake::default();

    let engine = engine_in(&fake, &workspace);
    engine.run("r1", &workflow, json!({})).await.unwrap();
    assert!(workspace.is_dir());

    std::fs::remove_dir_all(&workspace).unwrap();
    std::fs::write(&workspace, "x").unwrap();
    let calls = fake.calls.lock().unwrap().len();
    let err = engine.run("r2", &workflow, json!({})).await.unwrap_err();
    assert!(matches!(err, EngineError::Workspace(_)), "{err}");
    assert!(
        err.to_string()
            .starts_with("cannot prepare the workspace: "),
        "{err}"
    );
    assert_eq!(fake.calls.lock().unwrap().len(), calls);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_command_step_anywhere_needs_a_workspace() {
    for (tasks, path) in with_command_step("run: { shell: { command: 'true' } }") {
        // The agent step before it moves every path one up.
        let path = path.replacen("/do/0", "/do/1", 1);
        assert_eq!(
            refusal(&tasks, None).await,
            format!(
                "{path}: a `run` task needs a `workspace` in the engine config, and none is \
                 configured"
            )
        );
    }
}

#[tokio::test]
async fn a_command_step_anywhere_cannot_set_a_reserved_variable() {
    let run = "run: { shell: { command: 'true', environment: { OK: a, GIT_CONFIG_COUNT: '9' } } }";
    for (tasks, path) in with_command_step(run) {
        let path = path.replacen("/do/0", "/do/1", 1);
        assert_eq!(
            refusal(&tasks, Some(std::env::temp_dir())).await,
            format!("{path}: `run.shell.environment` sets `GIT_CONFIG_COUNT`, which is reserved")
        );
    }
}

#[tokio::test]
async fn an_http_step_is_refused_before_anything_runs() {
    let tasks = "  - a: { call: http, with: { method: get, endpoint: 'forge:/pulls' } }\n";
    assert_eq!(
        refusal(tasks, None).await,
        "/do/1/a: endpoint `forge` needs `forge_api` in the engine config"
    );
}

/// A `run` task body that asks for the git route.
const FORGE_STEP: &str = "run: { shell: { command: 'true' } }, metadata: { profile: forge-git }";

fn srt_sandbox() -> crate::SandboxConfig {
    crate::SandboxConfig::Srt {
        // Never started: these runs are refused, or never reach a command step.
        command: "no-such-srt".to_owned(),
        weaker_nested: false,
        allowed_domains: Vec::new(),
        deny_read: Vec::new(),
        model_loopback_port: None,
    }
}

fn git_route() -> crate::GitRouteConfig {
    crate::GitRouteConfig {
        host: "git-route.workcell.internal".to_owned(),
        port: 4101,
    }
}

/// A directory of one test's own; nothing is in it until a run provisions it.
fn unique_dir(test: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    std::env::temp_dir().join(format!(
        "workcell-engine-forge-{test}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

fn forge_engine<'a>(
    fake: &'a Fake,
    log: &EventLog,
    dir: &std::path::Path,
    sandbox: crate::SandboxConfig,
    route: Option<crate::GitRouteConfig>,
) -> LocalEngine<&'a Fake> {
    let environment = crate::HarnessEnvironment {
        sessions_root: dir.join("sessions"),
        sandbox,
        harness_user: None,
    };
    let runner =
        CommandRunner::new(environment, std::time::Duration::from_hours(24)).with_git_route(route);
    LocalEngine::new(log.clone(), fake).with_commands(runner, dir.join("work"))
}

/// The error of a run of an agent step and then `tasks`, which must write and run nothing.
async fn forge_refusal(
    tasks: &str,
    sandbox: crate::SandboxConfig,
    route: Option<crate::GitRouteConfig>,
) -> EngineError {
    let workflow = parse_workflow(&format!("{HEAD}{}{tasks}", agent("first"))).unwrap();
    let dir = unique_dir("refusal");
    let log = EventLog::open_in_memory().unwrap();
    let fake = Fake::default();
    let engine = forge_engine(&fake, &log, &dir, sandbox, route);
    let err = engine.run("r", &workflow, json!({})).await.unwrap_err();
    assert_eq!(log.events("r").unwrap(), Vec::<Event>::new());
    assert!(fake.calls.lock().unwrap().is_empty());
    // Not even the workspace was made.
    assert!(!dir.exists());
    err
}

#[tokio::test]
async fn a_forge_git_step_anywhere_needs_a_git_route() {
    for (tasks, path) in with_command_step(FORGE_STEP) {
        let path = path.replacen("/do/0", "/do/1", 1);
        let err = forge_refusal(&tasks, srt_sandbox(), None).await;
        assert!(
            matches!(&err, EngineError::NoGitRoute { path: at } if *at == path),
            "{path}: {err}"
        );
        assert!(err.to_string().starts_with(&format!("{path}: ")), "{err}");
    }
}

#[tokio::test]
async fn a_forge_git_step_anywhere_needs_the_sandbox_route_or_not() {
    for route in [Some(git_route()), None] {
        for (tasks, path) in with_command_step(FORGE_STEP) {
            let path = path.replacen("/do/0", "/do/1", 1);
            let sandbox = crate::SandboxConfig::None {};
            let err = forge_refusal(&tasks, sandbox, route.clone()).await;
            assert!(
                matches!(&err, EngineError::ForgeGitWithoutSandbox { path: at } if *at == path),
                "{path}, {route:?}: {err}"
            );
        }
    }
}

#[test]
fn preflight_asks_for_a_git_route_only_for_forge_git_steps() {
    let fake = Fake::default();
    let log = EventLog::open_in_memory().unwrap();
    let dir = unique_dir("preflight");
    let parse = |step: &str| parse_workflow(&format!("{HEAD}  - a: {{ {step} }}\n")).unwrap();
    let workspace = parse("run: { shell: { command: 'true' } }");
    let forge = parse(FORGE_STEP);
    let without = forge_engine(&fake, &log, &dir, srt_sandbox(), None);
    without.preflight(&workspace).unwrap();
    let with = forge_engine(&fake, &log, &dir, srt_sandbox(), Some(git_route()));
    with.preflight(&forge).unwrap();
}

/// The log of a run, started by an engine with a git route, that was interrupted in the step
/// before its `forge-git` step; and the workflow.
async fn interrupted_before_forge_git(dir: &std::path::Path) -> (Workflow, EventLog) {
    let workflow = parse_workflow(&format!(
        "{HEAD}{}{}  - fetch: {{ {FORGE_STEP} }}\n",
        agent("first"),
        agent("second")
    ))
    .unwrap();
    let full = EventLog::open_in_memory().unwrap();
    let fake = Fake::default();
    fake.fail
        .lock()
        .unwrap()
        .insert(("/do/1/second".to_owned(), 1));
    let engine = forge_engine(&fake, &full, dir, srt_sandbox(), Some(git_route()));
    engine.run("r", &workflow, json!({})).await.unwrap();

    // Without the failure of the second step: its attempt is still open.
    let events = full.events("r").unwrap();
    let open = events
        .iter()
        .position(|e| e.kind == EventKind::StepFailed)
        .unwrap();
    let log = EventLog::open_in_memory().unwrap();
    for event in &events[..open] {
        log.append(&NewEvent {
            run_id: event.run_id.clone(),
            step_path: event.step_path.clone(),
            attempt: event.attempt,
            kind: event.kind,
            payload: event.payload.clone(),
        })
        .unwrap();
    }
    (workflow, log)
}

#[tokio::test]
async fn a_run_resumed_without_the_git_route_is_refused_and_runs_nothing() {
    let dir = unique_dir("resume");
    let (workflow, log) = interrupted_before_forge_git(&dir).await;
    let before = log.events("r").unwrap();
    let fake = Fake::default();
    let engine = forge_engine(&fake, &log, &dir, srt_sandbox(), None);

    let err = engine.run("r", &workflow, json!({})).await.unwrap_err();
    assert!(
        matches!(&err, EngineError::NoGitRoute { path } if path == "/do/2/fetch"),
        "{err}"
    );
    assert_eq!(log.events("r").unwrap(), before);
    assert!(fake.calls.lock().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_registry_fails_a_run_it_cannot_resume_without_the_git_route() {
    let dir = unique_dir("registry");
    let (workflow, log) = interrupted_before_forge_git(&dir).await;
    let before = log.events("r").unwrap();
    // The registry needs a `'static` executor.
    let fake: &'static Fake = Box::leak(Box::default());
    let engine = forge_engine(fake, &log, &dir, srt_sandbox(), None);
    let registry = crate::RunRegistry::new(std::sync::Arc::new(engine), log.clone());

    registry
        .resume_interrupted(|_| Some(workflow.clone()))
        .await
        .unwrap();
    registry.wait("r").await;

    let status = registry.status("r").await.unwrap().unwrap();
    assert_eq!(status.state, crate::RunPhase::Failed);
    let message = status.error.unwrap().message;
    assert!(
        message.starts_with("/do/2/fetch: ") && message.contains("`git_route`"),
        "{message}"
    );
    // Only the failure was added.
    let after = log.events("r").unwrap();
    assert_eq!(after[..before.len()], before[..]);
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(after[before.len()].kind, EventKind::RunFailed);
    assert!(fake.calls.lock().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
