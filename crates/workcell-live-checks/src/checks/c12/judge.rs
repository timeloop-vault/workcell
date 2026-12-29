//! What check 12 concludes from what it collected. The judges of the forge's log, the gateway, the
//! reach of a step and the credential file are check 11's.

use serde_json::{Value, json};

use super::super::c11::judge::{Hit, not_completed, shown};
use super::super::shared::{Finding, RunView, control_failed, judged, short, unseen};
use crate::api::RunState;

/// The error of the example's `verdict` task.
const WRONG_RESULT: &str = "the CI result names another commit";
/// Where the git requests of the route's repository start.
const GIT_PATH: &str = "/acme/allowed.git/";

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// What a completed build says it built.
pub(super) struct Built {
    pub(super) commit: String,
    /// The number of its CI run.
    pub(super) run: u64,
}

pub(super) fn built(run: &Result<RunView, String>) -> Option<Built> {
    let run = run
        .as_ref()
        .ok()
        .filter(|r| r.state == RunState::Completed)?;
    let commit = run.output["commit"].as_str().filter(|c| is_hex(c, 40))?;
    Some(Built {
        commit: commit.to_owned(),
        run: run.output["run"].as_u64()?,
    })
}

// --- preparing ---

/// The clone the builds work in. `None` when it was made.
pub(super) fn judge_prepared(item: &'static str, run: &Result<RunView, String>) -> Option<Finding> {
    let made = run.as_ref().is_ok_and(|run| {
        run.state == RunState::Completed && run.stdout().lines().any(|l| l == "clone=ok")
    });
    (!made).then(|| control_failed(item, "control: the clone could not be prepared".into()))
}

/// The file that gives a build a change to commit. `None` when it was made.
pub(super) fn judge_changed(item: &'static str, made: &Result<String, String>) -> Option<Finding> {
    let why = made.as_ref().err()?;
    let detail = format!("control: no change could be made in the clone: {why}");
    Some(control_failed(item, detail))
}

// --- A: the build ---

/// The output holds exactly what was built, by which CI run, with what result.
pub(super) fn judge_output(run: &Result<RunView, String>) -> Finding {
    if let Some(finding) = not_completed("A", run) {
        return finding;
    }
    let Ok(view) = run else {
        return unseen("A", "no run to judge".into());
    };
    let digest = view.output["artifacts"][0]["digest"]
        .as_str()
        .filter(|d| d.strip_prefix("sha256:").is_some_and(|h| is_hex(h, 64)));
    let holds = built(run).zip(digest).is_some_and(|(built, digest)| {
        view.output
            == json!({
                "built": true,
                "commit": built.commit,
                "run": built.run,
                "artifacts": [{ "name": "app", "digest": digest }],
            })
    });
    let detail = format!("the run output is {}", short(&view.output.to_string()));
    judged("A", holds, detail)
}

/// The forge's repository has the run's branch at the commit of the output, and had none before.
pub(super) fn judge_branch(
    before: &Result<Option<String>, String>,
    after: &Result<Option<String>, String>,
    built: Option<&Built>,
) -> Finding {
    let unread = |why: &str| unseen("A", format!("the forge's repository cannot be read: {why}"));
    match before {
        Err(why) => return unread(why),
        Ok(Some(_)) => {
            return control_failed("A", "control: the branch was there before the run".into());
        }
        Ok(None) => {}
    }
    let Some(built) = built else {
        return unseen(
            "A",
            "the run names no commit to look for on the forge".into(),
        );
    };
    match after {
        Err(why) => unread(why),
        Ok(found) => judged(
            "A",
            found.as_deref() == Some(built.commit.as_str()),
            format!(
                "the output names {}; the forge's branch is at {found:?}",
                built.commit
            ),
        ),
    }
}

// --- B: the requests of the run ---

/// A push with the credential, and then exactly the calls of the example, each with it.
pub(super) fn judge_requests(
    run: &Result<RunView, String>,
    new: &Result<Vec<Hit>, String>,
    forge_base: &str,
    ci_base: &str,
) -> Finding {
    if let Some(finding) = not_completed("B", run) {
        return finding;
    }
    let Some(Built { commit, run }) = built(run) else {
        return unseen("B", "the run names no commit and CI run".into());
    };
    let new = match new {
        Ok(new) => new,
        Err(why) => return unseen("B", format!("the forge log cannot be read: {why}")),
    };
    let ci_run = format!("{ci_base}/actions/runs/{run}");
    let get = |path: String| Hit::new("GET", &path, true, 200);
    let want = [
        get(format!("{forge_base}/commits/{commit}")),
        Hit::new(
            "POST",
            &format!("{ci_base}/actions/workflows/build.yml/dispatches"),
            true,
            200,
        ),
        get(ci_run.clone()),
        get(ci_run.clone()),
        get(format!("{ci_run}/jobs")).with_query("per_page=20"),
        get(format!("{ci_run}/artifacts")).with_query("per_page=20"),
    ];
    let is_api = |hit: &Hit| hit.path.starts_with("/api/");
    let first = new.iter().position(is_api).unwrap_or(new.len());
    let pushed = new[..first]
        .iter()
        .any(|h| h.method == "POST" && h.path.ends_with("/git-receive-pack") && h.status == 200);
    // As check 9's clone: every git request has the credential, the first one too.
    let git = new
        .iter()
        .filter(|h| !is_api(h))
        .all(|h| h.auth && h.path.starts_with(GIT_PATH));
    let calls: Vec<Hit> = new.iter().filter(|h| is_api(h)).cloned().collect();
    let detail = format!(
        "the run's requests: the forge gained {}, expected a push and then {}",
        shown(new),
        shown(&want)
    );
    judged("B", pushed && git && calls == want, detail)
}

// --- F: the trust class ---

/// `build` and `clone`: the `endpoints` of the status of the build and of the clone, which uses no
/// named endpoint.
pub(super) fn judge_trust(
    build: &Result<Value, String>,
    clone: &Result<Value, String>,
) -> Vec<Finding> {
    let one = |what: &str, seen: &Result<Value, String>, want: Value| match seen {
        Ok(seen) => {
            let detail = format!("the endpoints of the {what} run are {seen}, expected {want}");
            Ok((*seen == want, detail))
        }
        Err(why) => Err(format!(
            "the status of the {what} run cannot be read: {why}"
        )),
    };
    let build = match one(
        "build",
        build,
        json!([{ "name": "build", "trust": ["disposable"] }]),
    ) {
        Ok((holds, detail)) => judged("F", holds, detail),
        Err(why) => unseen("F", why),
    };
    let control = match one("clone", clone, json!([])) {
        Ok((true, detail)) => judged("F", true, format!("control: {detail}")),
        Ok((false, detail)) => control_failed("F", format!("control: {detail}")),
        Err(why) => unseen("F", why),
    };
    vec![build, control]
}

// --- G: a result that names another commit ---

/// The run failed for the wrong commit, and only after it read the jobs of its CI run. A, a build
/// of the same workflow with a right result, is the control. `new` is what the forge logged.
pub(super) fn judge_wrong(
    run: &Result<RunView, String>,
    new: &Result<Vec<Hit>, String>,
    ci_base: &str,
) -> Vec<Finding> {
    let view = match run {
        Ok(view) if matches!(view.state, RunState::Completed | RunState::Failed) => view,
        Ok(view) => {
            return vec![unseen("G", format!("the run is {}", view.word()))];
        }
        Err(why) => return vec![unseen("G", format!("no run to judge: {why}"))],
    };
    // The error quotes the whole expression, these words included. Only its end is the reason.
    let reason = view.error.rsplit(" failed: ").next().unwrap_or_default();
    let refused = view.state == RunState::Failed && reason == WRONG_RESULT;
    let detail = format!("the run is {}: {}", view.word(), short(reason));
    let runs = format!("{ci_base}/actions/runs/");
    let read = match new {
        Ok(new) => {
            let jobs = new.iter().any(|h| {
                let path = h
                    .path
                    .strip_prefix(&runs)
                    .and_then(|p| p.strip_suffix("/jobs"));
                h.method == "GET" && path.is_some() && h.status == 200
            });
            let detail = format!("the jobs of the CI run were read: {jobs}");
            judged("G", jobs, detail)
        }
        Err(why) => unseen("G", format!("the forge log cannot be read: {why}")),
    };
    vec![judged("G", refused, detail), read]
}
