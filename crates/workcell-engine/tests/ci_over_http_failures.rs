//! The CI example workflow when things go wrong (docs/adr/0041-ci-over-http.md, section 4): the
//! poll budget and the cancel, a start whose outcome is unknown, a stop of the engine in
//! mid-start or mid-poll, and a failed build. The push step runs under `fake-srt`, so these tests
//! run on Unix only.
#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::iter::repeat_with;

use serde_json::{Value, json};
use workcell_engine::{EventKind, EventLog, RunOutcome};

use common::ci::{
    CI_RUN, Ci, LIST, SHA, START, answer, artifacts, commit, completed, get_run, jobs, lines,
    output, run_list, run_status, started, workflow,
};
use common::events;
use common::flow::{count, failed};
use common::http_stub::Reply;

/// A last task that returns the output and what the last status read said.
const PROBE: &str = "  - probe:\n      set: { output: '${ . }', ci: '${ $context.ci }' }\n";

fn cancel_line() -> String {
    format!("POST /repos/acme/ci-definitions/actions/runs/{CI_RUN}/cancel HTTP/1.1")
}

/// The request lines of the calls that follow the last poll.
fn after_polls() -> [String; 2] {
    ["/jobs?per_page=20", "/artifacts?per_page=20"].map(get_run)
}

/// `passes` status reads that find the run still going.
fn in_progress(passes: usize) -> impl Iterator<Item = Reply> {
    repeat_with(|| run_status("in_progress", None)).take(passes)
}

fn closed() -> Reply {
    Reply::Close(Vec::new())
}

/// `calls` run lists, each naming `runs`.
fn lists(calls: usize, runs: &'static [(u64, &str)]) -> impl Iterator<Item = Reply> {
    repeat_with(|| run_list(runs)).take(calls)
}

/// The paths of the events of `kind` in run `r` whose step is named `name`.
fn paths(log: &EventLog, kind: EventKind, name: &str) -> Vec<String> {
    events(log, "r")
        .into_iter()
        .filter(|e| e.kind == kind)
        .filter_map(|e| e.step_path)
        .filter(|path| path.rsplit('/').next() == Some(name))
        .collect()
}

/// A run cancelled before its result step: no such step and no artifact.
fn cancelled_jobs() -> [Reply; 2] {
    let steps = json!([{ "name": "build", "conclusion": "cancelled" }]);
    let job = json!({ "name": "build", "conclusion": "cancelled", "steps": steps });
    [
        answer(200, &json!({ "total_count": 1, "jobs": [job] })),
        answer(200, &json!({ "total_count": 0, "artifacts": [] })),
    ]
}

#[tokio::test]
async fn the_poll_budget_cancels_once_and_the_workflow_reads_the_end_of_the_run() {
    // The run either obeys the cancel, or had just finished, so the cancel is refused.
    let cases = [
        (202, "cancelled", cancelled_jobs(), false),
        (409, "success", [jobs(SHA, "success"), artifacts()], true),
    ];
    for (status, conclusion, rest, built) in cases {
        let mut replies = vec![started()];
        replies.extend(in_progress(119));
        replies.push(answer(status, &json!({})));
        replies.push(run_status("completed", Some(conclusion)));
        replies.extend(rest);
        let ci = Ci::start(vec![commit()], replies);
        let outcome = ci.run("r", &workflow(PROBE)).await;

        let ended = json!({ "status": "completed", "conclusion": conclusion });
        let mut verdict = output(built);
        if !built {
            verdict["artifacts"] = json!([]);
        }
        let probed = json!({ "output": verdict, "ci": ended });
        let expected = RunOutcome::Completed { output: probed };
        assert_eq!(outcome, expected, "{status}");

        let (read, cancel, rest) = (get_run(""), cancel_line(), after_polls());
        let mut expected = vec![START];
        // Passes 0 to 118 read, then pass 118 cancels and pass 119 sees the end.
        expected.extend(vec![read.as_str(); 119]);
        expected.extend([cancel.as_str(), &read, &rest[0], &rest[1]]);
        assert_eq!(lines(&ci.finish().1), expected, "{status}");
    }
}

#[tokio::test]
async fn a_run_that_outlasts_the_cancel_fails_at_the_loop_cap() {
    let mut replies = vec![started()];
    replies.extend(in_progress(119));
    replies.push(answer(202, &json!({})));
    replies.extend(in_progress(2));
    let ci = Ci::start(vec![commit()], replies);
    let outcome = ci.run("r", &workflow("")).await;

    let message = "loop cap reached: /do/3/watch ran 121 passes and `while` is still true";
    assert_eq!(failed(&outcome), ("/do/3/watch", message));
    let (read, cancel) = (get_run(""), cancel_line());
    let mut expected = vec![START];
    expected.extend(vec![read.as_str(); 119]);
    expected.extend([cancel.as_str(), &read, &read]);
    assert_eq!(lines(&ci.finish().1), expected);
}

#[tokio::test]
async fn a_start_that_leaves_no_single_run_fails_and_a_rerun_sends_nothing() {
    let refused = || answer(422, &json!({ "message": "Unprocessable" }));
    let none: &[(u64, &str)] = &[(1, "run-10")];
    let two: &[(u64, &str)] = &[(1, "r"), (CI_RUN, "r")];
    let cases = [
        (closed(), none, "0 runs found", Value::Null),
        (closed(), two, "2 runs found", Value::Null),
        (refused(), none, "0 runs found", json!(422)),
    ];
    for (start, runs, message, status) in cases {
        let mut replies = vec![start];
        replies.extend(lists(6, runs));
        let ci = Ci::start(vec![commit()], replies);
        let w = workflow("");
        let first = ci.run("r", &w).await;
        let (path, error) = failed(&first);
        assert!(path.ends_with("/find"), "{path}");
        assert!(error.contains(message), "{error}");

        let dispatched: Vec<_> = events(&ci.log, "r")
            .into_iter()
            .filter(|e| e.kind == EventKind::StepFailed)
            .filter(|e| e.step_path.as_ref().unwrap().ends_with("/dispatch"))
            .map(|e| e.payload["status"].clone())
            .collect();
        assert_eq!(dispatched, [status], "{message}");

        assert_eq!(ci.run("r", &w).await, first, "{message}");
        let (forge, build) = ci.finish();
        assert_eq!(forge.len(), 1);
        let mut expected = vec![START];
        expected.extend([LIST; 6]);
        assert_eq!(lines(&build), expected, "{message}");
    }
}

#[tokio::test]
async fn the_lookup_waits_for_the_run_to_be_listed() {
    let mut replies = vec![closed()];
    replies.extend(lists(2, &[(1, "run-10")]));
    replies.extend(lists(1, &[(CI_RUN, "r")]));
    replies.extend(completed(SHA));
    let ci = Ci::start(vec![commit()], replies);
    let outcome = ci.run("r", &workflow("")).await;

    let output = output(true);
    assert_eq!(outcome, RunOutcome::Completed { output });
    let (read, rest) = (get_run(""), after_polls());
    let expected = [START, LIST, LIST, LIST, &read, &rest[0], &rest[1]];
    assert_eq!(lines(&ci.finish().1), expected);
}

#[tokio::test]
async fn a_last_list_call_that_failed_is_sent_again_on_a_rerun() {
    for last in [answer(500, &json!({})), closed()] {
        let mut replies = vec![closed()];
        replies.extend(lists(5, &[]));
        replies.push(last);
        replies.extend(lists(1, &[(CI_RUN, "r")]));
        replies.extend(completed(SHA));
        let ci = Ci::start(vec![commit()], replies);
        let w = workflow("");
        let first = ci.run("r", &w).await;
        assert!(failed(&first).0.ends_with("/find"), "{first:?}");

        let output = output(true);
        assert_eq!(ci.run("r", &w).await, RunOutcome::Completed { output });
        let (read, rest) = (get_run(""), after_polls());
        let mut expected = vec![START];
        expected.extend([LIST; 7]);
        expected.extend([read.as_str(), &rest[0], &rest[1]]);
        assert_eq!(lines(&ci.finish().1), expected);
    }
}

#[tokio::test]
async fn a_stop_in_mid_poll_resumes_without_repeating_what_is_done() {
    let mut replies = vec![started()];
    replies.extend(in_progress(2));
    replies.push(Reply::Hold);
    replies.extend(completed(SHA));
    let mut ci = Ci::start(vec![commit()], replies);
    let w = workflow("");
    // The start and three status reads, the last of which gets no answer.
    ci.stop_at("r", &w, 4).await;
    let outcome = ci.run("r", &w).await;

    let output = output(true);
    assert_eq!(outcome, RunOutcome::Completed { output });
    assert_eq!(count(&ci.log, EventKind::StepStarted, "/do/0/push"), 1);
    let mut reads = BTreeMap::new();
    for path in paths(&ci.log, EventKind::StepStarted, "read") {
        *reads.entry(path).or_insert(0) += 1;
    }
    // Only the pass in flight at the stop is started twice.
    assert_eq!(reads.into_values().collect::<Vec<_>>(), [1, 1, 2]);

    let (forge, build) = ci.finish();
    assert_eq!(forge.len(), 1);
    let (read, rest) = (get_run(""), after_polls());
    let mut expected = vec![START];
    // Two completed passes, the read in flight, and that read sent again.
    expected.extend([read.as_str(); 4]);
    expected.extend([rest[0].as_str(), &rest[1]]);
    assert_eq!(lines(&build), expected);
}

#[tokio::test]
async fn a_stop_with_the_start_in_flight_looks_the_run_up_and_sends_no_second_start() {
    let mut replies = vec![Reply::Hold, run_list(&[(CI_RUN, "r")])];
    replies.extend(completed(SHA));
    let mut ci = Ci::start(vec![commit()], replies);
    let w = workflow("");
    // The start, which gets no answer.
    ci.stop_at("r", &w, 1).await;
    let outcome = ci.run("r", &w).await;

    let output = output(true);
    assert_eq!(outcome, RunOutcome::Completed { output });
    let failures: Vec<_> = events(&ci.log, "r")
        .into_iter()
        .filter(|e| e.kind == EventKind::StepFailed)
        .map(|e| e.payload["kind"].clone())
        .collect();
    assert_eq!(failures, ["interrupted"]);
    let (read, rest) = (get_run(""), after_polls());
    let expected = [START, LIST, &read, &rest[0], &rest[1]];
    assert_eq!(lines(&ci.finish().1), expected);
}

#[tokio::test]
async fn a_failed_build_of_the_pushed_commit_completes_as_not_built() {
    let replies = vec![
        started(),
        run_status("completed", Some("failure")),
        jobs(SHA, "failure"),
        artifacts(),
    ];
    let ci = Ci::start(vec![commit()], replies);
    let outcome = ci.run("r", &workflow("")).await;

    let output = output(false);
    assert_eq!(outcome, RunOutcome::Completed { output });
    let (read, rest) = (get_run(""), after_polls());
    let expected = [START, &read, &rest[0], &rest[1]];
    assert_eq!(lines(&ci.finish().1), expected);
}
