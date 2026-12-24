//! Rows written past the plain agent run: the registry's `run_failed`, and a command step.

use std::future::pending;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use tokio::sync::Notify;
use workcell_engine::{
    Engine, EventLog, LocalEngine, RunRegistry, StepError, StepExecutor, StepOutput, StepRequest,
};

use crate::common::{agent, workflow};
use crate::rows::{self, TempDir};

/// Reports that a step was reached and never answers.
#[derive(Clone, Default)]
struct Stalled(Arc<Notify>);

impl StepExecutor for Stalled {
    async fn execute(&self, _request: StepRequest) -> Result<StepOutput, StepError> {
        self.0.notify_one();
        pending().await
    }
}

/// A run that stopped inside its step, and a registry that cannot resume it.
async fn record_refused_resume(db: &Path, run_id: &str) {
    let log = EventLog::open(db).unwrap();
    let stalled = Stalled::default();
    let engine = Arc::new(LocalEngine::new(log.clone(), stalled.clone()));
    let w = workflow(&[agent("work")]);
    tokio::select! {
        outcome = engine.run(run_id, &w, json!({})) => panic!("the run ended: {outcome:?}"),
        () = stalled.0.notified() => {}
    }
    let report = RunRegistry::new(engine, log)
        .resume_interrupted(|_| None)
        .await
        .unwrap();
    assert_eq!(report.failed.len(), 1);
}

#[tokio::test]
async fn a_refused_resume_stores_the_fixture_rows() {
    let dir = TempDir::new("resume-refused");
    let db = dir.path("fresh.sqlite3");
    record_refused_resume(&db, "resume-refused").await;
    rows::assert_matches_fixture(&dir, &db, "resume-refused");
}

/// A command step runs `sh`, so these rows are only made on Unix.
#[cfg(unix)]
pub(crate) mod command {
    use std::path::Path;
    use std::time::Duration;

    use serde_json::{Value, json};
    use workcell_engine::command::CommandRunner;
    use workcell_engine::{
        Engine, EventLog, GitRouteConfig, HarnessEnvironment, LocalEngine, RunOutcome,
        SandboxConfig, Workflow,
    };

    use crate::common::flow::task_at;
    use crate::common::{FakeExecutor, workflow};
    use crate::rows::{self, TempDir};

    /// A time limit the command cannot reach.
    const NO_LIMIT: Duration = Duration::from_hours(24);

    pub(crate) fn command_step() -> (Workflow, Value) {
        let body = "run:\n  shell:\n    command: 'printf \"%s %s\" \"$GREETING\" \"$1\"'\n    \
                    arguments: ['${ .name }']\n    environment: { GREETING: hello }";
        (
            workflow(&[task_at(2, "greet", body)]),
            json!({ "name": "world" }),
        )
    }

    /// A `forge-git` step with a time limit, whose non-zero exit is part of its result.
    fn forge_step() -> (Workflow, Value) {
        let body = "run:\n  shell:\n    command: 'printf refused; exit 3'\n\
                    timeout: { after: { hours: 24 } }\n\
                    metadata: { profile: forge-git, nonZeroExit: result }";
        (workflow(&[task_at(2, "fetch", body)]), json!({}))
    }

    /// An engine with the sandbox and git route that `forge-git` needs. The stand-in `srt` only
    /// runs the command; nothing listens on the route.
    fn forge_engine(dir: &TempDir, db: &Path) -> LocalEngine<FakeExecutor> {
        let sandbox = SandboxConfig::Srt {
            command: env!("CARGO_BIN_EXE_fake-srt").to_owned(),
            weaker_nested: false,
            allowed_domains: Vec::new(),
            deny_read: Vec::new(),
            model_loopback_port: None,
        };
        let route = GitRouteConfig {
            host: "git-route.workcell.internal".to_owned(),
            port: 4101,
        };
        engine(dir, db, sandbox, Some(route))
    }

    fn engine(
        dir: &TempDir,
        db: &Path,
        sandbox: SandboxConfig,
        route: Option<GitRouteConfig>,
    ) -> LocalEngine<FakeExecutor> {
        let environment = HarnessEnvironment {
            sessions_root: dir.path("sessions"),
            sandbox,
            harness_user: None,
        };
        let runner = CommandRunner::new(environment, NO_LIMIT).with_git_route(route);
        LocalEngine::new(EventLog::open(db).unwrap(), FakeExecutor::new())
            .with_commands(runner, dir.path("work"))
    }

    #[tokio::test]
    async fn stores_the_fixture_rows() {
        let dir = TempDir::new("command");
        let db = dir.path("fresh.sqlite3");
        let (w, input) = command_step();
        engine(&dir, &db, SandboxConfig::None {}, None)
            .run("command", &w, input)
            .await
            .unwrap();
        rows::assert_matches_fixture(&dir, &db, "command");
    }

    #[tokio::test]
    async fn a_forge_git_step_stores_the_fixture_rows() {
        let dir = TempDir::new("command-forge");
        let db = dir.path("fresh.sqlite3");
        let (w, input) = forge_step();
        forge_engine(&dir, &db)
            .run("command-forge", &w, input)
            .await
            .unwrap();
        rows::assert_matches_fixture(&dir, &db, "command-forge");
    }

    #[tokio::test]
    async fn a_finished_command_run_is_returned_from_the_log() {
        for (run_id, (w, input)) in [("command", command_step()), ("command-forge", forge_step())] {
            let dir = TempDir::new("command-finished");
            let db = rows::fixture_db(&dir);
            let before = rows::all_rows(&db);
            let outcome = forge_engine(&dir, &db)
                .run(run_id, &w, input)
                .await
                .unwrap();
            assert!(matches!(outcome, RunOutcome::Completed { .. }), "{run_id}");
            assert_eq!(rows::all_rows(&db), before, "{run_id}");
        }
    }
}
