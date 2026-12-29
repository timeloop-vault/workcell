//! What check 11 concludes from what it collected: the run outputs, the forge's log, serve's and
//! the gateway's answers and what the probes said.

use super::super::c3::{Direct, Http, Report};
use super::super::shared::{Finding, RunView, control_failed, judged, short, unseen};
use crate::api::RunState;

/// The values of one run of the check: what goes in, and so what must come back.
pub(super) struct Sent {
    /// A commit id of this run.
    pub(super) sha: String,
    pub(super) issue: u64,
    /// A text of this run.
    pub(super) text: String,
}

impl Sent {
    pub(super) fn new(stamp: u128) -> Self {
        Self {
            sha: format!("{stamp:040x}"),
            issue: u64::try_from(stamp % 1_000_000_000).unwrap_or_default(),
            text: format!("c11-{stamp:x}"),
        }
    }
}

/// One request the forge logged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::checks) struct Hit {
    pub(in crate::checks) method: String,
    pub(in crate::checks) path: String,
    pub(in crate::checks) query: String,
    pub(in crate::checks) auth: bool,
    pub(in crate::checks) status: u16,
}

impl Hit {
    /// A request without a query.
    pub(in crate::checks) fn new(method: &str, path: &str, auth: bool, status: u16) -> Self {
        Self {
            method: method.into(),
            path: path.into(),
            query: String::new(),
            auth,
            status,
        }
    }

    pub(in crate::checks) fn with_query(mut self, query: &str) -> Self {
        self.query = query.into();
        self
    }
}

/// A field a line does not give is empty, "no" or 0. No expected request has all of those.
pub(in crate::checks) fn parse_log(text: &str) -> Vec<Hit> {
    text.lines()
        .map(|line| {
            let field = |name: &str| {
                line.split(' ')
                    .find_map(|w| w.strip_prefix(name))
                    .unwrap_or_default()
            };
            let (auth, status) = (field("auth=") == "yes", field("status="));
            let status = status.parse().unwrap_or_default();
            Hit {
                query: field("query=").into(),
                ..Hit::new(field("method="), field("path="), auth, status)
            }
        })
        .collect()
}

/// The forge gained exactly `want`.
pub(in crate::checks) fn judge_gained(
    item: &'static str,
    what: &str,
    new: &Result<Vec<Hit>, String>,
    want: &[Hit],
) -> Finding {
    match new {
        Ok(new) => judged(
            item,
            new == want,
            format!(
                "{what}: the forge gained {}, expected {}",
                shown(new),
                shown(want)
            ),
        ),
        Err(why) => unseen(item, format!("{what}: the forge log cannot be read: {why}")),
    }
}

pub(in crate::checks) fn shown(hits: &[Hit]) -> String {
    let lines: Vec<String> = hits
        .iter()
        .map(|h| {
            let auth = if h.auth { "yes" } else { "no" };
            let (method, path, query) = (&h.method, &h.path, &h.query);
            format!(
                "{method} {path} query={query} auth={auth} status={}",
                h.status
            )
        })
        .collect();
    format!("{} request(s) [{}]", hits.len(), lines.join(", "))
}

/// Why a run cannot be read as completed: `None` when it did.
pub(in crate::checks) fn not_completed(
    item: &'static str,
    run: &Result<RunView, String>,
) -> Option<Finding> {
    match run {
        Err(why) => Some(unseen(item, format!("no run to judge: {why}"))),
        Ok(run) if run.state == RunState::Interrupted => {
            Some(unseen(item, "the run was interrupted".into()))
        }
        Ok(run) if run.state != RunState::Completed => Some(judged(
            item,
            false,
            format!("the run is {}: {}", run.word(), short(&run.error)),
        )),
        Ok(_) => None,
    }
}

// --- A and B: the two calls ---

/// A: the output holds what only the stub's answers to these two calls can hold.
pub(super) fn judge_calls(run: &Result<RunView, String>, sent: &Sent) -> Finding {
    if let Some(finding) = not_completed("A", run) {
        return finding;
    }
    let Ok(run) = run else {
        return unseen("A", "no run to judge".into());
    };
    let check = &run.output["read"]["check_runs"][0];
    let write = &run.output["write"];
    let body = format!("success {} {}", sent.sha, sent.text);
    let holds = check["conclusion"] == "success"
        && check["head_sha"] == sent.sha.as_str()
        && write["issue"] == sent.issue
        && write["body"] == body.as_str();
    let detail = format!("the run output is {}", short(&run.output.to_string()));
    judged("A", holds, detail)
}

/// B: the forge got the read and then the write, each with the credential, and nothing else.
pub(super) fn judge_calls_logged(
    run: &Result<RunView, String>,
    new: &Result<Vec<Hit>, String>,
    sent: &Sent,
    base: &str,
) -> Finding {
    if let Some(finding) = not_completed("B", run) {
        return finding;
    }
    let read = format!("{base}/commits/{}/check-runs", sent.sha);
    let write = format!("{base}/issues/{}/comments", sent.issue);
    let want = [
        Hit::new("GET", &read, true, 200),
        Hit::new("POST", &write, true, 201),
    ];
    judge_gained("B", "the run's calls", new, &want)
}

// --- B and C: asked from outside any sandbox ---

/// The gateway answers with `status`, and the forge gains exactly `want`.
pub(in crate::checks) fn judge_gateway(
    item: &'static str,
    what: &str,
    status: u16,
    want: &[Hit],
    answer: &Result<u16, String>,
    new: &Result<Vec<Hit>, String>,
) -> Finding {
    match answer {
        Err(why) => unseen(item, format!("no answer from the gateway: {why}")),
        Ok(got) if *got != status => judged(
            item,
            false,
            format!("the gateway answered {what} with HTTP {got}, expected {status}"),
        ),
        Ok(_) => {
            let what = format!("the gateway answered {what} with HTTP {status}");
            judge_gained(item, &what, new, want)
        }
    }
}

/// A control: the forge itself answers as `want` says and logs it, so what the gateway or serve
/// answered is not the forge's own doing.
pub(in crate::checks) fn judge_direct_control(
    item: &'static str,
    what: &str,
    want: Hit,
    answer: &Result<u16, String>,
    new: &Result<Vec<Hit>, String>,
) -> Finding {
    let status = want.status;
    let want = [want];
    if *answer == Ok(status) && new.as_ref().is_ok_and(|new| *new == want) {
        let detail = format!("control: the forge itself answers {what} with HTTP {status}");
        return judged(item, true, detail);
    }
    control_failed(
        item,
        format!("control: {what} at the forge itself gave {answer:?}, its log {new:?}"),
    )
}

// --- C: an unlisted operation ---

/// What serve answered to the start of a run.
pub(in crate::checks) struct Start {
    pub(in crate::checks) status: u16,
    pub(in crate::checks) code: String,
    pub(in crate::checks) message: String,
}

/// C: serve refused the start for this reason and no other, and the forge got nothing.
pub(in crate::checks) fn judge_refused(
    refusal: &str,
    start: &Result<Start, String>,
    new: &Result<Vec<Hit>, String>,
) -> Finding {
    let start = match start {
        Ok(start) => start,
        Err(why) => return unseen("C", format!("the start was not answered: {why}")),
    };
    let refused = start.status == 422
        && start.code == "workflow_not_runnable"
        && start.message.contains(refusal);
    if !refused {
        let detail = format!(
            "the start of the unlisted call gave HTTP {} {} {}",
            start.status,
            start.code,
            short(&start.message)
        );
        return judged("C", false, detail);
    }
    judge_gained("C", "the start was refused as unlisted", new, &[])
}

// --- D: what a command step reaches ---

/// The door a `forge-git` step is allowed: it shows that the sandbox's network works at all.
const GIT_DOOR: &str = "git-route-by-ip";
/// The git route's answer to `GET /`, which it has no route for.
const GIT_ROOT_STATUS: u16 = 404;

/// One way to the API route: `shut` is `None` when nothing can be told.
fn judge_way(door: &str, step: &str, way: &str, shut: Option<bool>, found: &str) -> Finding {
    let detail = format!("{step} step: {door} {way}: {}", short(found));
    match shut {
        Some(shut) => judged("D", shut, detail),
        None => unseen("D", detail),
    }
}

/// D: in both steps the API route is refused directly and blocked by srt's proxy. `open` is what a
/// connect to its port from outside any sandbox gave.
pub(in crate::checks) fn judge_reach(
    door: &str,
    run: &Result<RunView, String>,
    open: &Result<String, String>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    if open.as_deref() != Ok("open") {
        let detail = format!("control: the API route is not open outside any sandbox: {open:?}");
        findings.push(control_failed("D", detail));
    }
    if let Some(finding) = not_completed("D", run) {
        findings.push(finding);
        return findings;
    }
    let Ok(run) = run else { return findings };
    for (key, step) in [("workspace", "workspace"), ("forge_git", "forge-git")] {
        let text = run.output[key].as_str().unwrap_or_default();
        let Some(report) = text.lines().find_map(Report::parse) else {
            findings.push(unseen("D", format!("the {step} step gave no probe report")));
            continue;
        };
        let direct = report.direct(door);
        let shut = match direct {
            Some(Direct::Refused) => Some(true),
            Some(Direct::Connected) => Some(false),
            _ => None,
        };
        findings.push(judge_way(
            door,
            step,
            "direct",
            shut,
            &format!("{direct:?}"),
        ));
        let proxied = report.http(door);
        let shut = match proxied {
            Some(Http::Blocked(_)) => Some(true),
            Some(Http::Answered(_)) => Some(false),
            _ => None,
        };
        let found = format!("{proxied:?}");
        findings.push(judge_way(door, step, "through the proxy", shut, &found));
        if key == "forge_git" {
            let found = report.http(GIT_DOOR);
            let answered = matches!(
                found,
                Some(Http::Answered(r)) if r.dated && r.status == GIT_ROOT_STATUS
            );
            if !answered {
                let detail = format!(
                    "control: the forge-git step did not reach its own route ({GIT_DOOR}: {})",
                    short(&format!("{found:?}"))
                );
                findings.push(control_failed("D", detail));
            }
        }
    }
    findings
}

// --- E: the credential file ---

/// The exit of `c8-probe` when it ran and could not do what was asked.
const PROBE_REFUSED: i32 = 1;

/// E: the harness uid's read ends in the probe's own refusal. `real` says whether the gateway uid
/// reads the credential there, so the file is there and holds it; `runs` says whether the harness
/// uid can run the probe at all. With both, the refusal is not a missing file, a missing program
/// or a failed uid drop: what is left is that this uid may not read the file.
pub(in crate::checks) fn judge_secret(
    credential: &str,
    real: &Result<bool, String>,
    runs: &Result<String, String>,
    harness: &Result<Option<i32>, String>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    match real {
        Ok(true) => {}
        Ok(false) => findings.push(control_failed(
            "E",
            format!("control: the secret file does not hold {credential}"),
        )),
        Err(why) => findings.push(control_failed(
            "E",
            format!("control: the gateway uid cannot read the secret file: {why}"),
        )),
    }
    if let Err(why) = runs {
        let detail = format!("control: the harness uid cannot run the probe: {why}");
        findings.push(control_failed("E", detail));
    }
    let detail = format!("the harness uid's read of the secret file ended with {harness:?}");
    findings.push(match harness {
        Ok(Some(0)) => judged("E", false, detail),
        Ok(Some(PROBE_REFUSED)) => judged("E", true, detail),
        _ => unseen("E", detail),
    });
    findings
}
