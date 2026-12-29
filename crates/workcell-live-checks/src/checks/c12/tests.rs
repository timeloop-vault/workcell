use serde_json::{Value, json};
use workcell_engine::ForgeMethod;
use workcell_engine::http::CallRefused;

use super::super::c3::tests::{answered, blocked, report_line};
use super::super::c3::{Direct, Http};
use super::super::c11::judge::{judge_reach, parse_log};
use super::super::shared::{Finding, RunView};
use super::judge::*;
use super::{BUILD_DOOR, REFUSAL};
use crate::api::RunState;
use crate::items::ItemState;

use ItemState::{ControlFailed, Failed, NotObserved, Ok as Held};

const FORGE: &str = "/api/v1/repos/acme/allowed";
const CI: &str = "/api/v3/repos/acme/ci";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const RUN: u64 = 4201;
const WRONG: &str = "the CI result names another commit";

fn states(findings: &[Finding]) -> Vec<ItemState> {
    findings.iter().map(|f| f.1).collect()
}

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn view(state: RunState, error: &str, output: Value) -> Result<RunView, String> {
    Ok(RunView {
        state,
        error: error.into(),
        output,
    })
}

fn completed(output: Value) -> Result<RunView, String> {
    view(RunState::Completed, "", output)
}

fn digest() -> String {
    format!("sha256:{}", "a".repeat(64))
}

fn good_output() -> Value {
    json!({
        "built": true,
        "commit": COMMIT,
        "run": RUN,
        "artifacts": [{ "name": "app", "digest": digest() }],
    })
}

/// The good output with one key set.
fn with(key: &str, value: Value) -> Value {
    let mut output = good_output();
    output[key] = value;
    output
}

/// The runs that did not complete, and what each says of an item that needs one that did.
fn uncompleted() -> [(Result<RunView, String>, ItemState); 3] {
    [
        (Err("no run".into()), NotObserved),
        (view(RunState::Interrupted, "", good_output()), NotObserved),
        (view(RunState::Failed, "why", good_output()), Failed),
    ]
}

#[test]
fn the_refusal_is_the_engines_words() {
    let words = CallRefused::UnlistedOperation {
        endpoint: "build".into(),
        method: ForgeMethod::Post,
        path: "/actions/runs/{run}/force-cancel".into(),
    }
    .to_string();
    assert_eq!(REFUSAL, words);
}

// --- built and A ---

#[test]
fn built_takes_a_commit_and_a_run_of_a_completed_run_only() {
    let found = built(&completed(good_output())).expect("built");
    assert_eq!((found.commit.as_str(), found.run), (COMMIT, RUN));
    for output in [
        with("commit", json!("0123abc")),
        with("commit", json!(COMMIT.to_uppercase())),
        with("commit", Value::Null),
        with("run", json!("4201")),
        with("run", json!(-1)),
        with("run", Value::Null),
    ] {
        assert!(built(&completed(output.clone())).is_none(), "{output}");
    }
    for (run, _) in uncompleted() {
        assert!(built(&run).is_none());
    }
}

#[test]
fn a_the_output_is_exactly_what_was_built() {
    let found = judge_output(&completed(good_output()));
    assert_eq!((found.0, found.1), ("A", Held), "{}", found.2);
    let artifact = json!({ "name": "app", "digest": digest() });
    let artifacts = |digest: &str| json!([{ "name": "app", "digest": digest }]);
    for output in [
        with("built", json!(false)),
        with("built", json!("true")),
        with("commit", json!("0123abc")),
        with("run", json!("4201")),
        with("artifacts", json!([])),
        with("artifacts", json!([{ "name": "app" }])),
        with("artifacts", artifacts("sha256:abc")),
        with("artifacts", artifacts(&"a".repeat(64))),
        with("artifacts", json!([{ "name": "lib", "digest": digest() }])),
        with("artifacts", json!([artifact, artifact])),
        with("extra", json!(1)),
        Value::Null,
    ] {
        let found = judge_output(&completed(output.clone()));
        assert_eq!(found.1, Failed, "{output}");
    }
    for (run, want) in uncompleted() {
        assert_eq!(judge_output(&run).1, want);
    }
}

#[test]
fn a_and_g_need_the_clone_and_a_change_in_it() {
    let printed = |text: &str| completed(json!({ "stdout": text }));
    assert_eq!(judge_prepared("A", &printed("x\nclone=ok\n")), None);
    for run in [
        printed("clone=failed"),
        view(RunState::Failed, "why", json!({ "stdout": "clone=ok" })),
        Err("no run".into()),
    ] {
        let found = judge_prepared("G", &run).expect("a finding");
        assert_eq!((found.0, found.1), ("G", ControlFailed));
    }
    assert_eq!(judge_changed("A", &Ok(String::new())), None);
    let found = judge_changed("G", &Err("no".into())).expect("a finding");
    assert_eq!((found.0, found.1), ("G", ControlFailed));
}

#[test]
fn a_the_forge_gains_the_branch_at_the_commit() {
    let none = || Ok(None);
    let at = |id: &str| Ok(Some(id.to_owned()));
    let unread = || Err("no".to_owned());
    let good = built(&completed(good_output()));
    let other = "f".repeat(40);
    for (before, after, want) in [
        (none(), at(COMMIT), Held),
        (none(), at(&other), Failed),
        (none(), none(), Failed),
        (at(COMMIT), at(COMMIT), ControlFailed),
        (at(&other), at(COMMIT), ControlFailed),
        (unread(), at(COMMIT), NotObserved),
        (none(), unread(), NotObserved),
    ] {
        let found = judge_branch(&before, &after, good.as_ref());
        assert_eq!((found.0, found.1), ("A", want), "{}", found.2);
    }
    assert_eq!(judge_branch(&none(), &at(COMMIT), None).1, NotObserved);
}

// --- B ---

/// A line as `Forge::record` (`forge.rs`) writes it.
fn line(method: &str, path: &str, query: &str, auth: &str, status: u16) -> String {
    format!("method={method} path={path} query={query} auth={auth} status={status}\n")
}

fn get(path: &str, query: &str) -> String {
    line("GET", path, query, "yes", 200)
}

/// The push, then the six calls of the example.
fn good_log() -> Vec<String> {
    let run = format!("{CI}/actions/runs/{RUN}");
    let dispatch = format!("{CI}/actions/workflows/build.yml/dispatches");
    vec![
        get("/acme/allowed.git/info/refs", "service=git-receive-pack"),
        line("POST", "/acme/allowed.git/git-receive-pack", "", "yes", 200),
        get(&format!("{FORGE}/commits/{COMMIT}"), ""),
        line("POST", &dispatch, "", "yes", 200),
        get(&run, ""),
        get(&run, ""),
        get(&format!("{run}/jobs"), "per_page=20"),
        get(&format!("{run}/artifacts"), "per_page=20"),
    ]
}

fn requests(run: &Result<RunView, String>, log: &[String]) -> Finding {
    judge_requests(run, &Ok(parse_log(&log.concat())), FORGE, CI)
}

#[test]
fn b_a_push_and_then_exactly_the_calls_of_the_example() {
    let run = completed(good_output());
    let found = requests(&run, &good_log());
    assert_eq!((found.0, found.1), ("B", Held), "{}", found.2);

    let replaced = |at: usize, from: &str, to: &str| {
        let mut log = good_log();
        let new = log[at].replacen(from, to, 1);
        assert_ne!(new, log[at], "{from} is not in line {at}");
        log[at] = new;
        log
    };
    let moved = |from: usize, to: usize| {
        let mut log = good_log();
        let line = log.remove(from);
        log.insert(to, line);
        log
    };
    let without = |at: usize| {
        let mut log = good_log();
        log.remove(at);
        log
    };
    let added = |line: String| [good_log(), vec![line]].concat();
    let cancel = format!("{CI}/actions/runs/{RUN}/cancel");
    let mut wrong = vec![
        ("no push", without(1)),
        ("push after the first call", moved(1, 2)),
        ("push refused", replaced(1, "status=200", "status=403")),
        ("push without auth", replaced(1, "auth=yes", "auth=no")),
        ("git without auth", replaced(0, "auth=yes", "auth=no")),
        ("another repository", replaced(0, "allowed", "other")),
        ("a cancel", added(line("POST", &cancel, "", "yes", 202))),
        ("a second start", added(good_log()[3].clone())),
        ("wrong order", moved(3, 2)),
        ("artifacts before jobs", moved(7, 6)),
        ("call without auth", replaced(4, "auth=yes", "auth=no")),
        ("wrong status", replaced(3, "status=200", "status=201")),
        ("jobs without query", replaced(6, "per_page=20", "")),
        ("another CI run", replaced(5, "4201", "4202")),
    ];
    wrong.extend((2..8).map(|at| ("a call missing", without(at))));
    for (what, log) in wrong {
        let found = requests(&run, &log);
        assert_eq!(found.1, Failed, "{what}: {}", found.2);
    }
}

#[test]
fn b_needs_a_completed_run_its_values_and_the_log() {
    for (run, want) in uncompleted() {
        assert_eq!(requests(&run, &good_log()).1, want);
    }
    let unnamed = completed(with("run", Value::Null));
    assert_eq!(requests(&unnamed, &good_log()).1, NotObserved);
    let run = completed(good_output());
    let found = judge_requests(&run, &Err("no".into()), FORGE, CI);
    assert_eq!((found.0, found.1), ("B", NotObserved));
}

// --- D ---

/// Both steps print that `shut` is closed to them and `open` is not.
fn reach(shut: &str, open: &str) -> Vec<Finding> {
    let direct = [(shut, Direct::Refused), (open, Direct::Connected)];
    let http: [(&str, Http); 3] = [
        (shut, blocked()),
        (open, answered(404, true)),
        ("git-route-by-ip", answered(404, true)),
    ];
    let printed = report_line(&direct, &http);
    let output = json!({ "workspace": printed, "forge_git": printed });
    judge_reach(BUILD_DOOR, &completed(output), &Ok("open".into()))
}

#[test]
fn d_the_door_judged_is_the_endpoints_and_not_the_forge_apis() {
    assert_eq!(
        states(&reach("ci-endpoint-by-ip", "forge-api-by-ip")),
        [Held; 4]
    );
    assert_eq!(
        states(&reach("forge-api-by-ip", "ci-endpoint-by-ip")),
        [Failed; 4]
    );
}

// --- F ---

#[test]
fn f_the_build_names_the_endpoint_and_its_class_and_the_clone_none() {
    let one = json!({ "name": "build", "trust": ["disposable"] });
    let good = || Ok(json!([one]));
    let none = || Ok(json!([]));
    let is = |value: Value| Ok::<_, String>(value);
    let unread = || Err("no".to_owned());
    for (build, clone, want) in [
        (good(), none(), [Held, Held]),
        (
            is(json!([{ "name": "build", "trust": ["persistent"] }])),
            none(),
            [Failed, Held],
        ),
        (
            is(json!([{ "name": "build", "trust": ["disposable", "persistent"] }])),
            none(),
            [Failed, Held],
        ),
        (is(json!([one, one])), none(), [Failed, Held]),
        (none(), none(), [Failed, Held]),
        (is(Value::Null), none(), [Failed, Held]),
        (unread(), none(), [NotObserved, Held]),
        (good(), good(), [Held, ControlFailed]),
        (good(), is(Value::Null), [Held, ControlFailed]),
        (good(), unread(), [Held, NotObserved]),
    ] {
        let found = judge_trust(&build, &clone);
        assert!(found.iter().all(|f| f.0 == "F"));
        assert_eq!(states(&found), want, "{build:?} {clone:?}");
    }
}

// --- G ---

#[test]
fn g_the_run_fails_for_the_wrong_commit_after_it_read_the_jobs() {
    let failed = |error: &str| view(RunState::Failed, error, Value::Null);
    // The engine's error quotes the expression, which holds the words too, and then says why.
    let quoted = |why: &str| {
        failed(&format!(
            "expression in `set`: expression `if $a then error(\"{WRONG}\") end` failed: {why}"
        ))
    };
    let right = || quoted(WRONG);
    let jobs = format!("{CI}/actions/runs/{RUN}/jobs");
    let log = |lines: &[String]| Ok::<_, String>(parse_log(&lines.concat()));
    let read = || log(&[get(&jobs, "per_page=20")]);
    let not_found = log(&[line("GET", &jobs, "per_page=20", "yes", 404)]);
    let run_only = log(&[get(&format!("{CI}/actions/runs/{RUN}"), "")]);
    for (run, new, want) in [
        (right(), read(), [Held, Held]),
        (completed(good_output()), read(), [Failed, Held]),
        (failed("another error"), read(), [Failed, Held]),
        (quoted("cannot compare"), read(), [Failed, Held]),
        (
            view(RunState::Completed, WRONG, Value::Null),
            read(),
            [Failed, Held],
        ),
        (right(), run_only, [Held, Failed]),
        (right(), log(&[]), [Held, Failed]),
        (right(), not_found, [Held, Failed]),
        (right(), Err("no".into()), [Held, NotObserved]),
    ] {
        let found = judge_wrong(&run, &new, CI);
        assert!(found.iter().all(|f| f.0 == "G"));
        assert_eq!(states(&found), want, "{}", found[0].2);
    }
    for run in [
        view(RunState::Interrupted, WRONG, Value::Null),
        view(RunState::Running, "", Value::Null),
        Err("no run".into()),
    ] {
        assert_eq!(states(&judge_wrong(&run, &read(), CI)), [NotObserved]);
    }
}

// --- the workflows and the stub ---

/// The stub CI system names another commit for a request id that holds its
/// `WRONG_COMMIT_MARKER`. The constant is private to `forge`, so this repeats its value.
#[test]
fn g_only_the_run_of_the_wrong_build_asks_for_a_wrong_result() {
    let stamp = u128::from(u64::MAX);
    assert!(super::super::run_id("c12-wrong", stamp).contains("wrong"));
    assert!(!super::super::run_id("c12-build", stamp).contains("wrong"));
}

#[test]
fn the_beds_workflow_is_the_example_with_the_beds_adaptations_only() {
    const BED: &str = include_str!("../../../../../scripts/live-e2e/workflows/c12-build.yaml");
    const EXAMPLE: &str =
        include_str!("../../../../workcell-engine/tests/fixtures/ci-over-http.yaml");
    const HELP: &str = "scripts/live-e2e/workflows/c12-build.yaml is not the example of \
                        crates/workcell-engine/tests/fixtures/ci-over-http.yaml with the bed's \
                        adaptations: carry a change of the example over to the bed's file (or, for \
                        a new adaptation, add it to this test)";
    let body = |text: &str| text[text.find("\ndocument:\n").expect(HELP)..].to_owned();
    let mut undone = body(BED);
    for (bed, example) in [
        ("namespace: live-e2e\n", "namespace: example\n"),
        ("name: c12-build\n", "name: ci-over-http\n"),
        ("            cd \"$DIR\"\n", ""),
        ("            DIR: '${ $workflow.input.dir }'\n", ""),
        ("4101/acme/allowed.git\n", "4101/acme/app.git\n"),
        ("wait: PT1S }", "wait: PT30S }"),
    ] {
        assert_eq!(undone.matches(bed).count(), 1, "{bed:?}: {HELP}");
        undone = undone.replacen(bed, example, 1);
    }
    assert_eq!(undone, body(EXAMPLE), "{HELP}");
}
