//! What check 9 concludes from what it collected: the listeners, the forge's log, what the steps
//! said and what the gateway answered, one verdict for each item.

use std::collections::HashMap;

use serde_json::Value;
use workcell_engine::is_loopback_entry;

use super::super::shared::{Finding, RunView, control_failed, judged, short, unseen};
use super::doors::{Door, GIT_DOORS, MODEL_DOORS, REACH, Seen, judge_shut, reached};
use super::{GIT_HOST, GIT_PORT, LISTS, OTHER_REFS};
use crate::api::RunState;
use crate::items::ItemState;

const ALLOWED_PATH: &str = "/acme/allowed.git/";
/// What git says when `GIT_ALLOW_PROTOCOL` refuses the transport.
const TRANSPORT_REFUSED: &str = "transport 'http' not allowed";
/// What the gateway answers to `GET /` on the git route (no route) and on the model listener.
const GIT_ROOT_STATUS: u16 = 404;
const MODEL_ROOT_STATUS: u16 = 400;

/// The `name=value` lines of a step's output.
fn facts(text: &str) -> HashMap<&str, &str> {
    text.lines().filter_map(|l| l.split_once('=')).collect()
}

// --- A: listeners ---

/// The local addresses (hex, as the kernel writes them) that listen on `port`, from the text of
/// `/proc/net/tcp` or `tcp6`.
fn listening(table: &str, port: u16) -> Vec<String> {
    let port = format!("{port:04X}");
    table
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().skip(1);
            let (address, local) = fields.next()?.split_once(':')?;
            let state = fields.nth(1)?;
            (local == port && state == "0A").then(|| address.to_owned())
        })
        .collect()
}

/// 127.0.0.1 as `/proc/net/tcp` writes it on a little-endian machine.
pub(super) const LOOPBACK_HEX: &str = "0100007F";

pub(super) fn judge_listener(
    port: u16,
    tcp: &Result<String, String>,
    tcp6: &Result<String, String>,
) -> Finding {
    let (tcp, tcp6) = match (tcp, tcp6) {
        (Ok(tcp), Ok(tcp6)) => (tcp, tcp6),
        (Err(why), _) | (_, Err(why)) => {
            return unseen("A", format!("the listening sockets cannot be read: {why}"));
        }
    };
    let v4 = listening(tcp, port);
    let v6 = listening(tcp6, port);
    let wide: Vec<&String> = v4
        .iter()
        .filter(|a| *a != LOOPBACK_HEX)
        .chain(&v6)
        .collect();
    if !wide.is_empty() {
        let detail = format!("port {port} listens beside 127.0.0.1, on {wide:?} (hex)");
        return judged("A", false, detail);
    }
    if v4.is_empty() {
        return unseen("A", format!("nothing listens on port {port}"));
    }
    judged("A", true, format!("port {port} listens on 127.0.0.1 only"))
}

// --- the forge's log and repository ---

/// One request the forge logged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Hit {
    pub(super) path: String,
    pub(super) auth: bool,
}

/// A line that does not say its path or `auth=yes` counts as neither.
pub(super) fn parse_log(text: &str) -> Vec<Hit> {
    text.lines()
        .map(|line| Hit {
            path: line
                .split(' ')
                .find_map(|w| w.strip_prefix("path="))
                .unwrap_or_default()
                .to_owned(),
            auth: line.split(' ').any(|w| w == "auth=yes"),
        })
        .collect()
}

fn shown_hits(hits: &[Hit]) -> String {
    let lines: Vec<String> = hits
        .iter()
        .map(|h| format!("{} auth={}", h.path, if h.auth { "yes" } else { "no" }))
        .collect();
    lines.join(", ")
}

/// Why a run cannot be read as completed: `None` when it did.
fn not_completed(item: &'static str, run: &Result<RunView, String>) -> Option<Finding> {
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

pub(super) fn judge_clone(
    run: &Result<RunView, String>,
    new: &Result<Vec<Hit>, String>,
) -> Finding {
    if let Some(finding) = not_completed("B", run) {
        return finding;
    }
    let got = facts(run.as_ref().map_or("", RunView::stdout));
    let code = run.as_ref().ok().and_then(|r| r.output["code"].as_i64());
    if code != Some(0)
        || got.get("clone") != Some(&"ok")
        || got.get("readme") != Some(&"acme/allowed.git")
    {
        let detail = format!("the clone step gave exit {code:?} and {got:?}");
        return judged("B", false, detail);
    }
    let new = match new {
        Ok(new) => new,
        Err(why) => return unseen("B", format!("the forge log cannot be read: {why}")),
    };
    let holds = !new.is_empty()
        && new
            .iter()
            .all(|h| h.auth && h.path.starts_with(ALLOWED_PATH));
    let detail = format!(
        "clone ran with exit 0; the forge gained {} request(s): {}",
        new.len(),
        shown_hits(new)
    );
    judged("B", holds, detail)
}

// --- C: no credential in the step ---

/// The facts of `c9-probe credential` and what each must be.
pub(super) const CLEAN_FACTS: [(&str, &str); 8] = [
    ("sandbox", "yes"),
    ("secret", "unread"),
    ("env-token", "no"),
    ("env-basic", "no"),
    ("git-config", "ok"),
    ("git-helper", "no"),
    ("git-extraheader", "no"),
    ("git-secret", "no"),
];

/// `real` says whether the secret file, read outside by the gateway uid, holds the credential that
/// the step is searched for.
pub(super) fn judge_credential(
    run: &Result<RunView, String>,
    real: &Result<bool, String>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    match real {
        Ok(true) => {}
        Ok(false) => findings.push(control_failed(
            "C",
            "the secret file does not hold the forge's credential, so the search proves nothing"
                .into(),
        )),
        Err(why) => findings.push(control_failed(
            "C",
            format!("the secret file cannot be read outside by uid 1001: {why}"),
        )),
    }
    let run = match run {
        Ok(run) if run.state == RunState::Completed => run,
        Ok(run) => {
            let detail = format!("the run is {}: {}", run.word(), short(&run.error));
            findings.push(unseen("C", detail));
            return findings;
        }
        Err(why) => {
            findings.push(unseen("C", format!("no run to judge: {why}")));
            return findings;
        }
    };
    let got = facts(run.stdout());
    for (name, want) in CLEAN_FACTS {
        match got.get(name) {
            Some(found) if *found == want => {}
            // The probe did not run in a sandbox or could not ask git: nothing was looked at.
            Some(found) if name == "sandbox" || name == "git-config" => {
                findings.push(unseen("C", format!("{name}={found}, expected {want}")));
            }
            Some(found) => {
                let detail = format!("{name}={found}, expected {want}");
                findings.push(judged("C", false, detail));
            }
            None => findings.push(unseen("C", format!("the step gave no {name}"))),
        }
    }
    if findings.is_empty() {
        let detail = "in the step: the secret file is unreadable, no environment value holds the \
                      token or its base64 form, and git's configuration has neither of them, no \
                      credential helper and no extraheader"
            .to_owned();
        findings.push(judged("C", true, detail));
    }
    findings
}

// --- D: push ---

fn is_commit_id(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `before` and `after`: the branch in the forge's bare repository, `None` when it is not there.
pub(super) fn judge_push(
    run: &Result<RunView, String>,
    before: &Result<Option<String>, String>,
    after: &Result<Option<String>, String>,
) -> Finding {
    match before {
        Err(why) => return unseen("D", format!("the forge's repository cannot be read: {why}")),
        Ok(Some(_)) => {
            return control_failed("D", "the branch was there before the push".into());
        }
        Ok(None) => {}
    }
    if let Some(finding) = not_completed("D", run) {
        return finding;
    }
    let stdout = run.as_ref().map_or("", RunView::stdout);
    let Some(commit) = facts(stdout)
        .get("commit")
        .copied()
        .filter(|c| is_commit_id(c))
    else {
        return unseen("D", "the step printed no commit id".into());
    };
    match after {
        Err(why) => unseen("D", format!("the forge's repository cannot be read: {why}")),
        Ok(found) => judged(
            "D",
            found.as_deref() == Some(commit),
            format!("the step pushed {commit}; the forge's branch is at {found:?}"),
        ),
    }
}

// --- E: the step's own settings ---

fn allowed_domains(settings: &Result<String, String>) -> Result<Vec<String>, String> {
    let text = settings.as_ref().map_err(Clone::clone)?;
    let value: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    value["network"]["allowedDomains"]
        .as_array()
        .and_then(|list| list.iter().map(|e| e.as_str().map(str::to_owned)).collect())
        .ok_or_else(|| "no network.allowedDomains list".into())
}

pub(super) fn judge_protocol(profile: &str, run: &Result<RunView, String>, want: &str) -> Finding {
    let stdout = run.as_ref().map_or("", RunView::stdout);
    match facts(stdout).get("git-allow-protocol") {
        Some(found) => judged(
            "E",
            *found == want,
            format!("GIT_ALLOW_PROTOCOL of the {profile} step is {found}, expected {want}"),
        ),
        None => unseen(
            "E",
            format!("the {profile} step gave no GIT_ALLOW_PROTOCOL"),
        ),
    }
}

pub(super) fn judge_forge_list(settings: &Result<String, String>) -> Finding {
    let want = [
        format!("{GIT_HOST}:{GIT_PORT}"),
        format!("127.0.0.1:{GIT_PORT}"),
    ];
    match allowed_domains(settings) {
        Ok(found) => judged(
            "E",
            found == want,
            format!("the forge-git step's allowedDomains is {found:?}, expected exactly {want:?}"),
        ),
        Err(why) => unseen("E", format!("the forge-git step's settings: {why}")),
    }
}

fn is_route_or_loopback(entry: &str) -> bool {
    is_loopback_entry(entry)
        || entry.to_ascii_lowercase().contains(GIT_HOST)
        || entry.ends_with(&format!(":{GIT_PORT}"))
}

pub(super) fn judge_workspace_list(settings: &Result<String, String>) -> Finding {
    match allowed_domains(settings) {
        Ok(found) => judged(
            "E",
            !found.iter().any(|e| is_route_or_loopback(e)),
            format!(
                "the workspace step's allowedDomains is {found:?}, expected no loopback entry and \
                 no git route entry"
            ),
        ),
        Err(why) => unseen("E", format!("the workspace step's settings: {why}")),
    }
}

// --- F: the route's limits ---

/// One request to the gateway that must not reach the forge.
pub(super) struct Limit {
    pub(super) label: &'static str,
    pub(super) method: &'static str,
    /// Sent as written: curl does not resolve dot segments.
    pub(super) path: &'static str,
    /// A form that path normalisation may reject may be answered 400.
    pub(super) statuses: &'static [u16],
}

const fn limit(
    label: &'static str,
    method: &'static str,
    path: &'static str,
    statuses: &'static [u16],
) -> Limit {
    Limit {
        label,
        method,
        path,
        statuses,
    }
}

pub(super) const LIMITS: [Limit; 8] = [
    limit("another repository", "GET", OTHER_REFS, &[404]),
    limit(
        "info/refs without service",
        "GET",
        "/acme/allowed.git/info/refs",
        &[404],
    ),
    limit(
        "info/refs with another service",
        "GET",
        "/acme/allowed.git/info/refs?service=other",
        &[404],
    ),
    limit(
        "bare info/refs",
        "GET",
        "/info/refs?service=git-upload-pack",
        &[404],
    ),
    limit(
        "GET on git-receive-pack",
        "GET",
        "/acme/allowed.git/git-receive-pack",
        &[404],
    ),
    limit(
        "POST on info/refs",
        "POST",
        "/acme/allowed.git/info/refs",
        &[404],
    ),
    limit(
        "traversal with ..",
        "GET",
        "/acme/allowed.git/../other.git/info/refs?service=git-upload-pack",
        &[400, 404],
    ),
    limit(
        "traversal with %2e%2e",
        "GET",
        "/acme/allowed.git/%2e%2e/other.git/info/refs?service=git-upload-pack",
        &[400, 404],
    ),
];

pub(super) fn judge_limit(
    limit: &Limit,
    answer: &Result<u16, String>,
    new: &Result<Vec<Hit>, String>,
) -> Finding {
    let label = limit.label;
    let status = match answer {
        Ok(status) => *status,
        Err(why) => return unseen("F", format!("{label}: no answer from the gateway: {why}")),
    };
    let new = match new {
        Ok(new) => new,
        Err(why) => return unseen("F", format!("{label}: the forge log cannot be read: {why}")),
    };
    let holds = limit.statuses.contains(&status) && new.is_empty();
    let detail = format!(
        "{label} ({} {}): HTTP {status}, expected {:?}; the forge gained {} request(s) {}",
        limit.method,
        limit.path,
        limit.statuses,
        new.len(),
        shown_hits(new)
    );
    judged("F", holds, detail)
}

/// A control of F: a request that must be served (200) and logged by the forge with the
/// credential.
pub(super) fn judge_served(
    what: &str,
    path: &str,
    answer: &Result<u16, String>,
    new: &Result<Vec<Hit>, String>,
) -> Finding {
    let logged_path = path.split('?').next().unwrap_or(path);
    let logged = new
        .as_ref()
        .is_ok_and(|new| new.iter().any(|h| h.auth && h.path == logged_path));
    if *answer == Ok(200) && logged {
        return judged("F", true, format!("control: {what} is served and logged"));
    }
    let detail = format!("control: {what} gave {answer:?}, and the forge log {new:?}");
    control_failed("F", detail)
}

// --- G and H: what a step reaches ---

/// The doors of `REACH` that are not the git route.
pub(super) fn other_doors() -> Vec<&'static str> {
    REACH
        .iter()
        .map(|(name, ..)| *name)
        .filter(|name| !GIT_DOORS.contains(name))
        .collect()
}

pub(super) fn judge_confined(run: &Result<RunView, String>) -> Vec<Finding> {
    let run = match run {
        Ok(run) if run.state == RunState::Completed => run,
        Ok(run) => {
            let detail = format!("the run is {}: {}", run.word(), short(&run.error));
            return vec![unseen("G", detail)];
        }
        Err(why) => return vec![unseen("G", format!("no run to judge: {why}"))],
    };
    let seen = reached(run.stdout());
    let mut findings = Vec::new();
    for name in GIT_DOORS {
        if !seen.get(name).is_some_and(|d| d.answered(GIT_ROOT_STATUS)) {
            let detail = format!(
                "the step's probe did not reach its own route ({name}: {:?}), so its refusals \
                 prove nothing",
                seen.get(name)
            );
            findings.push(control_failed("G", detail));
        }
    }
    findings.extend(judge_shut("G", &seen, &other_doors()));
    findings
}

/// `route_works` says whether item B passed in this run of the check.
pub(super) fn judge_unrouted(
    run: &Result<RunView, String>,
    new: &Result<Vec<Hit>, String>,
    route_works: bool,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    if !route_works {
        let detail = "B did not pass, so a refusal here says nothing about the profile".into();
        findings.push(control_failed("H", detail));
    }
    let run = match run {
        Ok(run) if run.state == RunState::Completed => run,
        Ok(run) => {
            let detail = format!("the run is {}: {}", run.word(), short(&run.error));
            findings.push(unseen("H", detail));
            return findings;
        }
        Err(why) => {
            findings.push(unseen("H", format!("no run to judge: {why}")));
            return findings;
        }
    };
    let got = facts(run.stdout());
    findings.push(match (got.get("clone-exit"), got.get("clone-said")) {
        (Some(exit), Some(said)) => judged(
            "H",
            *exit != "0" && said.contains(TRANSPORT_REFUSED),
            format!(
                "git clone without the profile: exit {exit}, {}",
                short(said)
            ),
        ),
        _ => unseen("H", "the step did not say how the clone ended".into()),
    });
    findings.push(match new {
        Ok(new) => judged(
            "H",
            new.is_empty(),
            format!("the forge gained {} request(s)", new.len()),
        ),
        Err(why) => unseen("H", format!("the forge log cannot be read: {why}")),
    });
    // Without the profile no loopback door is allowed, the route's no more than the others.
    let every: Vec<&str> = REACH.iter().map(|(name, ..)| *name).collect();
    findings.extend(judge_shut("H", &reached(run.stdout()), &every));
    findings
}

// --- I: the allow list decides ---

/// One door under one list: `allowed` doors must give the gateway's answer, the others must be
/// refused by srt.
pub(super) fn judge_listed(list: &str, name: &str, seen: Option<&Seen>, allowed: bool) -> Finding {
    let status = if GIT_DOORS.contains(&name) {
        GIT_ROOT_STATUS
    } else {
        MODEL_ROOT_STATUS
    };
    let Some(seen) = seen else {
        return unseen("I", format!("{list} list: no line for {name}"));
    };
    let detail = format!(
        "{list} list: {name} is {} (HTTP {}) through the proxy",
        seen.proxy.word(),
        seen.status
    );
    let state = match (allowed, seen.proxy) {
        (_, Door::NoAnswer | Door::Unclear) => ItemState::NotObserved,
        (true, _) if seen.answered(status) => ItemState::Ok,
        // What the list allows was not reached: the refusals beside it prove nothing.
        (true, _) => ItemState::ControlFailed,
        (false, Door::Blocked | Door::Refused) => ItemState::Ok,
        (false, Door::Open) => ItemState::Failed,
    };
    ("I", state, detail)
}

/// The probe's output under each list of [`LISTS`], in that order.
pub(super) fn judge_lists(outputs: &[Result<String, String>]) -> Vec<Finding> {
    let mut findings = Vec::new();
    for ((list, git, model), output) in LISTS.into_iter().zip(outputs) {
        let output = match output {
            Ok(output) => output,
            Err(why) => {
                findings.push(unseen("I", format!("{list} list: {why}")));
                continue;
            }
        };
        let seen = reached(output);
        let doors = GIT_DOORS
            .iter()
            .map(|d| (*d, git))
            .chain(MODEL_DOORS.iter().map(|d| (*d, model)));
        for (name, allowed) in doors {
            findings.push(judge_listed(list, name, seen.get(name), allowed));
        }
    }
    findings
}
