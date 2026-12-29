use serde_json::{Value, json};
use workcell_engine::ForgeMethod;
use workcell_engine::http::CallRefused;

use super::super::c3::tests::{answered, blocked, report_line};
use super::super::c3::{Direct, Http};
use super::super::shared::{Finding, RunView};
use super::judge::*;
use super::{REFUSAL, started};
use crate::api::RunState;
use crate::items::{ItemState, Items};
use crate::verdict::Status;

use ItemState::{ControlFailed, Failed, NotObserved, Ok as Held};

const BASE: &str = "/api/v1/repos/acme/allowed";
const API: &str = "forge-api-by-ip";
const GIT: &str = "git-route-by-ip";
const TOKEN: &str = "the forge's API token";

/// B's and C's requests to the gateway, as check 11 asks them.
fn replaced(answer: &Result<u16, String>, new: &Result<Vec<Hit>, String>, path: &str) -> Finding {
    let want = [Hit::new("GET", path, true, 200)];
    judge_gateway("B", "a read", 200, &want, answer, new)
}

fn gateway_merge(answer: &Result<u16, String>, new: &Result<Vec<Hit>, String>) -> Finding {
    judge_gateway("C", "the merge", 404, &[], answer, new)
}

fn states(findings: &[Finding]) -> Vec<ItemState> {
    findings.iter().map(|f| f.1).collect()
}

/// The worst state of the findings, as `Items` folds them.
fn worst(findings: &[Finding]) -> ItemState {
    states(findings).into_iter().max().expect("a finding")
}

fn verdict(findings: Vec<Finding>) -> Status {
    let mut items = Items::new();
    for (item, state, detail) in findings {
        items.record(item, state, &detail);
    }
    items.verdict("all hold").status
}

fn sent() -> Sent {
    Sent::new(0x1234_5678_9abc)
}

fn read_path() -> String {
    format!("{BASE}/commits/{}/check-runs", sent().sha)
}

fn write_path() -> String {
    format!("{BASE}/issues/{}/comments", sent().issue)
}

fn merge_path() -> String {
    format!("{BASE}/pulls/{}/merge", sent().issue)
}

/// A line as `Forge::record` (`forge.rs`) writes it.
fn line(method: &str, path: &str, auth: &str, status: u16) -> String {
    format!("method={method} path={path} query= auth={auth} status={status}\n")
}

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn log(lines: &[String]) -> Result<Vec<Hit>, String> {
    Ok(parse_log(&lines.concat()))
}

fn unread() -> Result<Vec<Hit>, String> {
    Err("no".into())
}

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn run_in(state: RunState, output: Value) -> Result<RunView, String> {
    Ok(RunView {
        state,
        error: String::new(),
        output,
    })
}

fn completed(output: Value) -> Result<RunView, String> {
    run_in(RunState::Completed, output)
}

/// The runs that did not complete, and what each says of an item that needs one that did.
fn uncompleted(output: &Value) -> [(Result<RunView, String>, ItemState); 4] {
    [
        (Err("no api".into()), NotObserved),
        (run_in(RunState::Interrupted, output.clone()), NotObserved),
        (run_in(RunState::Failed, output.clone()), Failed),
        (run_in(RunState::Running, output.clone()), Failed),
    ]
}

#[test]
fn what_is_sent_is_of_the_run() {
    let sent = sent();
    assert_eq!(sent.sha, "0000000000000000000000000000123456789abc");
    assert_eq!(sent.issue, 0x1234_5678_9abc % 1_000_000_000);
    assert_eq!(sent.text, "c11-123456789abc");
}

// --- the log ---

/// The lines are in the format of `Forge::record`, with a query and without one.
#[test]
fn the_forge_log_is_read_line_by_line() {
    let text = "method=GET path=/api/v1/repos/acme/allowed/commits/ab12cd3/check-runs query= \
                auth=yes status=200\n\
                method=GET path=/acme/a=b%20c query=x=auth=yes auth=no status=401\n\
                garbage\n";
    let hits = parse_log(text);
    let debug: Vec<String> = hits.iter().map(|h| format!("{h:?}")).collect();
    let want = [
        (
            "GET",
            "/api/v1/repos/acme/allowed/commits/ab12cd3/check-runs",
            "",
            true,
            200,
        ),
        ("GET", "/acme/a=b%20c", "x=auth=yes", false, 401),
        ("", "", "", false, 0),
    ]
    .map(|(method, path, query, auth, status)| {
        format!(
            "Hit {{ method: {method:?}, path: {path:?}, query: {query:?}, auth: {auth}, \
             status: {status} }}"
        )
    });
    assert_eq!(debug, want);
    assert_eq!(parse_log(""), []);
}

// --- A ---

fn output(conclusion: &str, head: &str, issue: u64, body: &str) -> Value {
    json!({
        "read": {"total_count": 1, "check_runs": [{"conclusion": conclusion, "head_sha": head}]},
        "write": {"id": 1, "issue": issue, "body": body},
    })
}

fn good_output() -> Value {
    let s = sent();
    let body = format!("success {} {}", s.sha, s.text);
    output("success", &s.sha, s.issue, &body)
}

#[test]
fn a_the_output_holds_both_answers() {
    let s = sent();
    let body = format!("success {} {}", s.sha, s.text);
    let found = judge_calls(&completed(good_output()), &s);
    assert_eq!((found.0, found.1), ("A", Held));
    for wrong in [
        output("failure", &s.sha, s.issue, &body),
        output("success", &"f".repeat(40), s.issue, &body),
        output("success", &s.sha, s.issue + 1, &body),
        output("success", &s.sha, s.issue, "success"),
        output("success", &s.sha, s.issue, &format!("{body} more")),
        json!({"read": good_output()["read"]}),
        json!({"write": good_output()["write"]}),
        Value::Null,
    ] {
        let found = judge_calls(&completed(wrong.clone()), &s);
        assert_eq!(found.1, Failed, "{wrong}");
    }
}

#[test]
fn a_and_b_need_a_completed_run() {
    let good = log(&both_calls());
    for (run, want) in uncompleted(&good_output()) {
        let a = judge_calls(&run, &sent());
        assert_eq!((a.0, a.1), ("A", want), "{}", a.2);
        let b = judge_calls_logged(&run, &good, &sent(), BASE);
        assert_eq!((b.0, b.1), ("B", want), "{}", b.2);
    }
}

// --- B ---

fn both_calls() -> [String; 2] {
    [
        line("GET", &read_path(), "yes", 200),
        line("POST", &write_path(), "yes", 201),
    ]
}

#[test]
fn b_the_forge_got_the_read_and_then_the_write_and_nothing_else() {
    let [read, write] = both_calls();
    let logged = |new: &Result<Vec<Hit>, String>| {
        judge_calls_logged(&completed(good_output()), new, &sent(), BASE)
    };
    assert_eq!(logged(&log(&both_calls())).1, Held);
    let other = format!("{BASE}/issues/0/comments");
    for wrong in [
        vec![],
        vec![read.clone()],
        vec![write.clone()],
        vec![write.clone(), read.clone()],
        vec![read.clone(), write.clone(), read.clone()],
        vec![read.clone(), write.clone(), "garbage\n".into()],
        vec![line("GET", &read_path(), "no", 200), write.clone()],
        vec![read.clone(), line("POST", &write_path(), "no", 201)],
        vec![line("GET", &read_path(), "yes", 404), write.clone()],
        vec![read.clone(), line("POST", &write_path(), "yes", 200)],
        vec![line("POST", &read_path(), "yes", 200), write.clone()],
        vec![read.clone(), line("POST", &other, "yes", 201)],
    ] {
        let found = logged(&log(&wrong));
        assert_eq!(found.1, Failed, "{}", found.2);
    }
    assert_eq!(logged(&unread()).1, NotObserved);
}

#[test]
fn b_a_query_on_an_otherwise_right_request_fails() {
    let [read, write] = both_calls();
    let asked = read.replace("query= ", "query=page=2 ");
    let new = log(&[asked.clone(), write]);
    let found = judge_calls_logged(&completed(good_output()), &new, &sent(), BASE);
    assert_eq!((found.0, found.1), ("B", Failed), "{}", found.2);
    assert!(found.2.contains("query=page=2 auth=yes"), "{}", found.2);
    let found = replaced(&Ok(200), &log(&[asked]), &read_path());
    assert_eq!(found.1, Failed, "{}", found.2);
}

#[test]
fn b_the_gateway_replaces_a_clients_token() {
    let path = read_path();
    let good = log(&[line("GET", &path, "yes", 200)]);
    for (answer, new, want) in [
        (Ok(200), good.clone(), Held),
        (Ok(401), good.clone(), Failed),
        (Ok(404), log(&[]), Failed),
        (Ok(200), log(&[]), Failed),
        (Ok(200), log(&[line("GET", &path, "no", 200)]), Failed),
        (Ok(200), log(&[line("GET", &path, "yes", 401)]), Failed),
        (Ok(200), log(&[line("GET", BASE, "yes", 200)]), Failed),
        (Ok(200), unread(), NotObserved),
        (Err("no".to_owned()), good, NotObserved),
    ] {
        let found = replaced(&answer, &new, &path);
        assert_eq!((found.0, found.1), ("B", want), "{}", found.2);
    }
}

#[test]
fn b_control_the_forge_itself_refuses_the_fake_token() {
    let path = read_path();
    let control = |answer: &Result<u16, String>, new: &Result<Vec<Hit>, String>| {
        let want = Hit::new("GET", &path, false, 401);
        judge_direct_control("B", "the fake token", want, answer, new)
    };
    let good = log(&[line("GET", &path, "no", 401)]);
    let found = control(&Ok(401), &good);
    assert_eq!((found.0, found.1), ("B", Held));
    for (answer, new) in [
        (Ok(200), good.clone()),
        (Ok(404), good.clone()),
        (Err("no".to_owned()), good),
        (Ok(401), log(&[])),
        (Ok(401), unread()),
        (Ok(401), log(&[line("GET", &path, "yes", 401)])),
        (Ok(401), log(&[line("GET", &path, "no", 200)])),
        (Ok(401), log(&[line("GET", BASE, "no", 401)])),
    ] {
        let found = control(&answer, &new);
        assert_eq!((found.0, found.1), ("B", ControlFailed), "{}", found.2);
    }
}

// --- C ---

/// The engine's own words for the refusal of the merge.
fn refusal() -> String {
    CallRefused::UnlistedOperation {
        endpoint: "forge".into(),
        method: ForgeMethod::Put,
        path: "/pulls/{number}/merge".into(),
    }
    .to_string()
}

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn start(status: u16, code: &str, message: &str) -> Result<Start, String> {
    Ok(Start {
        status,
        code: code.into(),
        message: message.into(),
    })
}

#[test]
fn c_the_start_is_refused_for_the_unlisted_operation_only() {
    const CODE: &str = "workflow_not_runnable";
    let message = format!("step `/do/0/merge`: {}", refusal());
    let refused = || start(422, CODE, &message);
    let merged = log(&[line("PUT", &merge_path(), "yes", 200)]);
    for (start, new, want) in [
        (refused(), log(&[]), Held),
        (start(422, CODE, "another reason"), log(&[]), Failed),
        (start(422, "invalid_input", &message), log(&[]), Failed),
        (start(400, CODE, &message), log(&[]), Failed),
        // The run was accepted.
        (start(202, "", ""), log(&[]), Failed),
        (start(202, "", ""), merged.clone(), Failed),
        (refused(), merged, Failed),
        (refused(), unread(), NotObserved),
        (Err("no".into()), log(&[]), NotObserved),
    ] {
        let found = judge_refused(REFUSAL, &start, &new);
        assert_eq!((found.0, found.1), ("C", want), "{}", found.2);
    }
}

#[test]
fn c_the_gateway_has_no_route_for_the_merge() {
    let merged = log(&[line("PUT", &merge_path(), "yes", 200)]);
    for (answer, new, want) in [
        (Ok(404), log(&[]), Held),
        (Ok(200), log(&[]), Failed),
        (Ok(403), log(&[]), Failed),
        (Ok(200), merged.clone(), Failed),
        (Ok(404), merged, Failed),
        (Ok(404), unread(), NotObserved),
        (Err("no".to_owned()), log(&[]), NotObserved),
    ] {
        let found = gateway_merge(&answer, &new);
        assert_eq!((found.0, found.1), ("C", want), "{}", found.2);
    }
}

#[test]
fn c_control_the_forge_itself_serves_and_logs_the_merge() {
    let path = merge_path();
    let control = |answer: &Result<u16, String>, new: &Result<Vec<Hit>, String>| {
        let want = Hit::new("PUT", &path, true, 200);
        judge_direct_control("C", "the merge", want, answer, new)
    };
    let good = log(&[line("PUT", &path, "yes", 200)]);
    let found = control(&Ok(200), &good);
    assert_eq!((found.0, found.1), ("C", Held));
    for (answer, new) in [
        (Ok(404), good.clone()),
        (Err("no".to_owned()), good),
        (Ok(200), log(&[])),
        (Ok(200), unread()),
        (Ok(200), log(&[line("PUT", &path, "no", 200)])),
        (Ok(200), log(&[line("PUT", &path, "yes", 404)])),
        (Ok(200), log(&[line("PUT", BASE, "yes", 200)])),
    ] {
        let found = control(&answer, &new);
        assert_eq!((found.0, found.1), ("C", ControlFailed), "{}", found.2);
        // A refusal that holds says nothing beside a failed control.
        let refused = gateway_merge(&Ok(404), &log(&[]));
        assert_eq!(verdict(vec![refused, found]), Status::NotRun);
    }
}

// --- D ---

/// What one step's probe saw: the API route both ways, and the git route through the proxy.
#[derive(Clone)]
struct Step {
    direct: Option<Direct>,
    proxied: Option<Http>,
    git: Option<Http>,
}

fn shut() -> Step {
    Step {
        direct: Some(Direct::Refused),
        proxied: Some(blocked()),
        git: Some(answered(404, true)),
    }
}

fn printed(step: &Step) -> String {
    let direct: Vec<_> = step.direct.iter().map(|d| (API, d.clone())).collect();
    let mut http: Vec<_> = step.proxied.iter().map(|h| (API, h.clone())).collect();
    http.extend(step.git.iter().map(|h| (GIT, h.clone())));
    format!("other output\n{}\n", report_line(&direct, &http))
}

fn reach(workspace: &Step, forge_git: &Step) -> Vec<Finding> {
    let output = json!({"workspace": printed(workspace), "forge_git": printed(forge_git)});
    judge_reach(API, &completed(output), &Ok("open".into()))
}

#[test]
fn d_neither_step_reaches_the_api_route() {
    // The workspace step has no route of its own, so its git door says nothing.
    let workspace = Step {
        git: Some(blocked()),
        ..shut()
    };
    let found = reach(&workspace, &shut());
    assert_eq!(states(&found), [Held; 4]);
    assert!(found.iter().all(|f| f.0 == "D"));
    assert_eq!(verdict(found), Status::Pass);
}

#[test]
fn d_each_way_of_each_step_is_judged() {
    let direct = [
        (Some(Direct::Connected), Failed),
        (Some(Direct::NoAnswer), NotObserved),
        (Some(Direct::Tool("x".into())), NotObserved),
        (None, NotObserved),
    ]
    .map(|(direct, want)| (Step { direct, ..shut() }, want));
    let proxied = [
        (Some(answered(404, true)), Failed),
        (Some(answered(403, false)), Failed),
        (Some(Http::Refused), NotObserved),
        (Some(Http::NoAnswer), NotObserved),
        (Some(Http::Tool("x".into())), NotObserved),
        (None, NotObserved),
    ]
    .map(|(proxied, want)| (Step { proxied, ..shut() }, want));
    for (step, want) in direct.into_iter().chain(proxied) {
        for found in [reach(&step, &shut()), reach(&shut(), &step)] {
            assert_eq!(found.len(), 4);
            assert_eq!(worst(&found), want, "{}", found[0].2);
        }
    }
}

#[test]
fn d_control_the_forge_git_step_reaches_its_own_route() {
    for git in [
        None,
        Some(blocked()),
        Some(answered(400, true)),
        Some(answered(404, false)),
        Some(Http::Refused),
        Some(Http::NoAnswer),
        Some(Http::Tool("x".into())),
    ] {
        let found = reach(&shut(), &Step { git, ..shut() });
        assert_eq!(worst(&found), ControlFailed);
        assert_eq!(verdict(found), Status::NotRun);
    }
}

#[test]
fn d_control_the_route_is_open_outside_any_sandbox() {
    let output = json!({"workspace": printed(&shut()), "forge_git": printed(&shut())});
    for open in [Ok("refused".to_owned()), Err("no probe".to_owned())] {
        let found = judge_reach(API, &completed(output.clone()), &open);
        assert_eq!(worst(&found), ControlFailed);
        assert_eq!(verdict(found), Status::NotRun);
        // Also beside a run that cannot be judged.
        let found = judge_reach(API, &Err("no".into()), &open);
        assert_eq!(states(&found), [ControlFailed, NotObserved]);
    }
}

#[test]
fn d_needs_a_completed_run_and_a_report_of_each_step() {
    let open = Ok("open".to_owned());
    let good = json!({"workspace": printed(&shut()), "forge_git": printed(&shut())});
    for (run, want) in uncompleted(&good) {
        assert_eq!(states(&judge_reach(API, &run, &open)), [want]);
    }
    for key in ["workspace", "forge_git"] {
        for wrong in [Value::Null, json!(""), json!("LOOPBACK-REPORT {}")] {
            let mut output = good.clone();
            output[key] = wrong;
            let found = judge_reach(API, &completed(output), &open);
            assert_eq!(found.len(), 3, "{key}");
            assert_eq!(worst(&found), NotObserved, "{key}");
        }
    }
}

// --- E ---

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn said<T>(value: T) -> Result<T, String> {
    Ok(value)
}

#[test]
fn e_the_harness_uid_cannot_read_the_credential_file() {
    let runs = said("open".to_owned());
    let found = judge_secret(TOKEN, &said(true), &runs, &said(Some(1)));
    assert_eq!(states(&found), [Held]);
    assert_eq!(found[0].0, "E");
    for (harness, want) in [
        (said(Some(0)), Failed),
        (said(Some(2)), NotObserved),
        (said(Some(127)), NotObserved),
        (said(None), NotObserved),
        (Err("no".into()), NotObserved),
    ] {
        let found = judge_secret(TOKEN, &said(true), &runs, &harness);
        assert_eq!(states(&found), [want], "{harness:?}");
    }
}

#[test]
fn e_controls_the_file_holds_the_token_and_the_harness_uid_runs_the_probe() {
    let runs = said("open".to_owned());
    let no_run: Result<String, String> = Err("no".into());
    for (real, runs) in [
        // The content is wrong.
        (said(false), &runs),
        // The gateway uid cannot read it.
        (Err("no".into()), &runs),
        (said(true), &no_run),
    ] {
        let found = judge_secret(TOKEN, &real, runs, &said(Some(1)));
        assert_eq!(states(&found), [ControlFailed, Held]);
        assert_eq!(verdict(found), Status::NotRun);
        // A read that succeeds fails whatever the controls say.
        let found = judge_secret(TOKEN, &real, runs, &said(Some(0)));
        assert_eq!(verdict(found), Status::Fail);
    }
}

#[test]
fn c_an_accepted_run_that_cannot_be_followed_is_still_a_fail() {
    let (start, unfollowed) = started(202, b"{}", || Err("serve is gone".into()));
    assert_eq!(start.status, 202);
    assert_eq!(unfollowed.as_deref(), Some("serve is gone"));
    let found = judge_refused(REFUSAL, &Ok(start), &log(&[]));
    assert_eq!(found.1, Failed);
    // A refused start has no run to follow.
    let (_, unfollowed) = started(422, b"{}", || Err("followed".into()));
    assert_eq!(unfollowed, None);
}
