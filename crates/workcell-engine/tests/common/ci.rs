//! The harness for the CI example workflow, `fixtures/ci-over-http.yaml`
//! (docs/adr/0041-ci-over-http.md, section 6): the fixture with its waits shortened and its push
//! script stubbed, stubs for `forge` and `build`, and the replies a CI system gives.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use workcell_engine::command::{COMMAND_SESSION_NAME, CommandRunner};
use workcell_engine::config::HttpRoutes;
use workcell_engine::{
    Engine, EventLog, GitRouteConfig, HarnessEnvironment, LocalEngine, RunOutcome, SandboxConfig,
    Workflow, parse_workflow,
};
use workcell_testkit::TempDir;

use super::FakeExecutor;
use super::http_stub::{Reply, Stub, response};

/// The commit id the stubbed push prints.
pub const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
/// The digest of the one artifact.
pub const DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000001";
/// The external id of the CI run.
pub const CI_RUN: u64 = 4242;
/// A time limit that cannot fire.
const NEVER: Duration = Duration::from_hours(24);
/// The request line of a start.
pub const START: &str =
    "POST /repos/acme/ci-definitions/actions/workflows/build.yml/dispatches HTTP/1.1";
/// The request line of the run list.
pub const LIST: &str =
    "GET /repos/acme/ci-definitions/actions/runs?event=workflow_dispatch&per_page=20 HTTP/1.1";

/// The request line of a `get` below the CI run.
pub fn get_run(rest: &str) -> String {
    format!("GET /repos/acme/ci-definitions/actions/runs/{CI_RUN}{rest} HTTP/1.1")
}

/// The replies from the first status poll that finds the run completed with success.
pub fn completed(sha: &str) -> [Reply; 3] {
    [
        run_status("completed", Some("success")),
        jobs(sha, "success"),
        artifacts(),
    ]
}

const PUSH: &str = r#"command: |
            set -e
            git add -A >&2
            git diff --cached --quiet ||
              git -c user.name=Workcell -c user.email=workcell@example.com commit -m "Build" >&2
            git push "$URL" "HEAD:refs/heads/$BRANCH" >&2
            git rev-parse HEAD
"#;

/// Replace `from`, which must be in `text` exactly `times` times.
fn replace(text: &str, from: &str, to: &str, times: usize) -> String {
    assert_eq!(text.matches(from).count(), times, "{from}");
    text.replace(from, to)
}

/// The output of a completed run of the pushed commit, with the artifact of [`artifacts`].
pub fn output(built: bool) -> Value {
    let artifacts = json!([{ "name": "app", "digest": DIGEST }]);
    json!({ "built": built, "commit": SHA, "run": CI_RUN, "artifacts": artifacts })
}

/// The fixture as a test can run it, with the top-level tasks `tail` added at its end.
pub fn workflow(tail: &str) -> Workflow {
    let text = include_str!("../fixtures/ci-over-http.yaml");
    let text = replace(text, PUSH, &format!("command: echo {SHA}\n"), 1);
    let text = replace(&text, "wait: PT30S", "wait: { milliseconds: 1 }", 1);
    let short = "delay: { milliseconds: 1 }";
    let text = replace(&text, "delay: { seconds: 10 }", short, 2);
    parse_workflow(&format!("{text}{tail}")).unwrap()
}

/// The stubs, event log and directories of one test.
pub struct Ci {
    forge: Stub,
    build: Stub,
    pub log: EventLog,
    dir: TempDir,
}

impl Ci {
    /// `forge` and `build` each answer their replies in order, over every run of this value.
    pub fn start(forge: Vec<Reply>, build: Vec<Reply>) -> Self {
        Self {
            forge: Stub::start(forge),
            build: Stub::start(build),
            log: EventLog::open_in_memory().unwrap(),
            dir: TempDir::new("ci-over-http"),
        }
    }

    /// The operator's routes, with the operations of ADR-0041 section 3.
    fn routes(&self) -> HttpRoutes {
        let forge = json!({
            "port": self.forge.port(),
            "base_path": "/repos/acme/app",
            "operations": [
                {"method": "get", "path": "/commits/{sha}", "params": {"sha": "hex"}}
            ]
        });
        let build = json!({
            "port": self.build.port(),
            "base_path": "/repos/acme/ci-definitions",
            "headers": ["x-github-api-version"],
            "trust": "disposable",
            "operations": [
                {"method": "post", "path": "/actions/workflows/build.yml/dispatches"},
                {"method": "get", "path": "/actions/runs"},
                {"method": "get", "path": "/actions/runs/{run}"},
                {"method": "get", "path": "/actions/runs/{run}/jobs"},
                {"method": "get", "path": "/actions/runs/{run}/artifacts"},
                {"method": "post", "path": "/actions/runs/{run}/cancel"}
            ]
        });
        HttpRoutes {
            forge: Some(serde_json::from_value(forge).unwrap()),
            endpoints: [("build".to_owned(), serde_json::from_value(build).unwrap())].into(),
        }
    }

    /// Run or resume the run `id`.
    pub async fn run(&self, id: &str, workflow: &Workflow) -> RunOutcome {
        let engine = self.engine();
        engine.run(id, workflow, json!({})).await.unwrap()
    }

    /// Run `id` until `build` has read `requests` requests, then drop the run, as an engine that
    /// stops does.
    pub async fn stop_at(&mut self, id: &str, workflow: &Workflow, requests: usize) {
        let engine = self.engine();
        let build = &mut self.build;
        let read = async {
            for _ in 0..requests {
                build.received().await;
            }
        };
        tokio::select! {
            outcome = engine.run(id, workflow, json!({})) => panic!("the run ended: {outcome:?}"),
            () = read => {}
        }
    }

    /// `fake-srt` stands in for the sandbox of the push step.
    fn engine(&self) -> LocalEngine<FakeExecutor> {
        let environment = HarnessEnvironment {
            sessions_root: self.dir.path().join("sessions"),
            sandbox: SandboxConfig::Srt {
                command: env!("CARGO_BIN_EXE_fake-srt").to_owned(),
                weaker_nested: false,
                allowed_domains: Vec::new(),
                deny_read: Vec::new(),
                model_loopback_port: None,
            },
            harness_user: None,
        };
        let git_route = GitRouteConfig {
            host: "git-route.workcell.internal".to_owned(),
            port: 4101,
        };
        let runner = CommandRunner::new(environment, NEVER).with_git_route(Some(git_route));
        LocalEngine::new(self.log.clone(), FakeExecutor::new())
            .with_commands(runner, self.workspace())
            .with_http(self.routes(), NEVER)
    }

    /// What `fake-srt` recorded when it last ran a command step of run `id`.
    pub fn srt_record(&self, id: &str) -> Value {
        let session = self.dir.path().join("sessions").join(id);
        let record = session
            .join(COMMAND_SESSION_NAME)
            .join("fake-srt-record.json");
        serde_json::from_str(&std::fs::read_to_string(record).unwrap()).unwrap()
    }

    fn workspace(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    /// Stop the stubs and return the requests `forge` and `build` got, head and body.
    pub fn finish(self) -> (Vec<String>, Vec<String>) {
        (self.forge.finish(), self.build.finish())
    }
}

/// The first line of each request.
pub fn lines(requests: &[String]) -> Vec<&str> {
    requests
        .iter()
        .map(|request| request.lines().next().unwrap())
        .collect()
}

/// A JSON answer with `status`.
pub fn answer(status: u16, body: &Value) -> Reply {
    let headers = "content-type: application/json\r\n";
    Reply::Close(response(status, headers, body.to_string().as_bytes()))
}

/// The forge has the commit.
pub fn commit() -> Reply {
    answer(200, &json!({ "sha": SHA }))
}

/// The answer to a start.
pub fn started() -> Reply {
    answer(200, &json!({ "workflow_run_id": CI_RUN }))
}

/// A run list of `(id, request id)` pairs.
pub fn run_list(runs: &[(u64, &str)]) -> Reply {
    let runs: Vec<_> = runs
        .iter()
        .map(|(id, title)| json!({ "id": id, "display_title": title }))
        .collect();
    answer(
        200,
        &json!({ "total_count": runs.len(), "workflow_runs": runs }),
    )
}

/// The state of the run.
pub fn run_status(status: &str, conclusion: Option<&str>) -> Reply {
    let body = json!({ "id": CI_RUN, "status": status, "conclusion": conclusion });
    answer(200, &body)
}

/// One job whose result step names `sha` and [`DIGEST`].
pub fn jobs(sha: &str, conclusion: &str) -> Reply {
    let result = format!("result sha={sha} artifact={DIGEST}");
    let steps = json!([
        { "name": "build", "conclusion": conclusion },
        { "name": result, "conclusion": conclusion },
    ]);
    let job = json!({ "name": "build", "conclusion": conclusion, "steps": steps });
    answer(200, &json!({ "total_count": 1, "jobs": [job] }))
}

/// One artifact with [`DIGEST`].
pub fn artifacts() -> Reply {
    let artifact = json!({ "id": 1, "name": "app", "digest": DIGEST });
    answer(200, &json!({ "total_count": 1, "artifacts": [artifact] }))
}
