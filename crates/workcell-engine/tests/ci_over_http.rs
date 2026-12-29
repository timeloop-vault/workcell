//! The CI example workflow run by the engine (docs/adr/0041-ci-over-http.md, sections 4 to 6):
//! the whole path, and what section 6 assumes of the engine and of jaq. The push step runs under
//! `fake-srt`, so these tests run on Unix only.
#![cfg(unix)]

mod common;

use serde_json::{Value, json};
use workcell_engine::{Engine, EventKind, EventLog, LocalEngine, RunOutcome};

use common::ci::{
    CI_RUN, Ci, LIST, SHA, START, answer, commit, completed, get_run, lines, output, run_list,
    run_status, started, workflow,
};
use common::flow::{count, failed};
use common::http_stub::Reply;
use common::{FakeExecutor, workflow as tasks};

/// The JSON body of a request.
fn body(request: &str) -> Value {
    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test]
async fn the_example_builds_the_pushed_commit() {
    let missing = || answer(404, &json!({ "message": "Not Found" }));
    let mut replies = vec![
        started(),
        missing(),
        missing(),
        run_status("in_progress", None),
    ];
    replies.extend(completed(SHA));
    let ci = Ci::start(vec![commit()], replies);
    // The context is not logged, so a last task returns what the output does not show of it.
    let probe = "  - probe:\n      set: { output: '${ . }', result: '${ $context.result }' }\n";
    let outcome = ci.run("run-1", &workflow(probe)).await;

    let result = json!({ "conclusion": "success", "sha": SHA });
    let probed = json!({ "output": output(true), "result": result });
    assert_eq!(outcome, RunOutcome::Completed { output: probed });
    // The push ran under the `forge-git` profile, to the run's branch.
    let record = ci.srt_record("run-1");
    let argv: Vec<&str> = record["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    assert!(argv.contains(&"BRANCH=cell/run-1"), "{argv:?}");
    assert!(
        argv[2].ends_with("/srt-settings-forge-git.json"),
        "{argv:?}"
    );
    let (forge, build) = ci.finish();
    let version = "x-github-api-version: 2022-11-28";
    let sent = |line: &str| line.eq_ignore_ascii_case(version);
    assert!(build[0].lines().any(sent), "{}", build[0]);
    assert_eq!(
        lines(&forge),
        [format!("GET /repos/acme/app/commits/{SHA} HTTP/1.1")]
    );
    let status = get_run("");
    assert_eq!(
        lines(&build),
        [
            START,
            &status,
            &status,
            &status,
            &status,
            &get_run("/jobs?per_page=20"),
            &get_run("/artifacts?per_page=20"),
        ]
    );
    assert_eq!(
        body(&build[0]),
        json!({
            "ref": "main",
            "return_run_details": true,
            "inputs": {"commit": SHA, "request": "run-1"}
        })
    );
}

#[tokio::test]
async fn the_lookup_finds_the_run_by_the_run_id() {
    // The start gets no reply, so its outcome is unknown.
    let mut replies = vec![
        Reply::Close(Vec::new()),
        run_list(&[(1, "run-10"), (CI_RUN, "run-1")]),
    ];
    replies.extend(completed(SHA));
    let ci = Ci::start(vec![commit()], replies);
    let outcome = ci.run("run-1", &workflow("")).await;
    let output = output(true);
    assert_eq!(outcome, RunOutcome::Completed { output });
    let build = ci.finish().1;
    assert_eq!(lines(&build)[..3], [START, LIST, &get_run("")]);
    assert_eq!(body(&build[0])["inputs"]["request"], "run-1");
}

#[tokio::test]
async fn an_error_in_the_verdict_fails_the_run() {
    let mut replies = vec![started()];
    replies.extend(completed(&"f".repeat(40)));
    let ci = Ci::start(vec![commit()], replies);
    let outcome = ci.run("r", &workflow("")).await;
    let (path, message) = failed(&outcome);
    assert_eq!(path, "/do/6/verdict");
    assert!(
        message.contains("the CI result names another commit"),
        "{message}"
    );
    assert_eq!(count(&ci.log, EventKind::StepFailed, path), 1);
    ci.finish();
}

#[tokio::test]
async fn and_last_and_ltrimstr_behave_as_in_jq() {
    let w = tasks(&["  - a:\n      set:\n        \
                     empty: '${ [] | last }'\n        \
                     last: '${ [1, 2] | last }'\n        \
                     trimmed: '${ \"result sha=ab\" | ltrimstr(\"result sha=\") }'\n        \
                     kept: '${ \"other\" | ltrimstr(\"result sha=\") }'\n        \
                     ands: '${ [false and true, null and true, true and \"x\"] }'\n"
        .to_owned()]);
    let log = EventLog::open_in_memory().unwrap();
    let outcome = LocalEngine::new(log, FakeExecutor::new())
        .run("r", &w, json!({}))
        .await
        .unwrap();
    let output = json!({
        "empty": null,
        "last": 2,
        "trimmed": "ab",
        "kept": "other",
        "ands": [false, false, true]
    });
    assert_eq!(outcome, RunOutcome::Completed { output });
}
