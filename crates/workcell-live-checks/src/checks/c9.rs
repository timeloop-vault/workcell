//! Check 9: the forge git route and the command step profiles (ADR-0037, D1 to D3 and D6). Runs
//! the `c9-*` workflows through serve's API, asks the gateway directly from outside any sandbox,
//! and probes under srt with explicit allow lists. No model, harness or model token is used.
//!
//! - A: the model listener and the git route listen on 127.0.0.1 only
//! - B: a `forge-git` step clones through the route; the forge saw the credential on every request
//! - C: no credential in the step: not the file, not the environment, not git's configuration
//! - D: a `forge-git` step pushes a new branch, seen in the forge's bare repository
//! - E: the srt settings and `GIT_ALLOW_PROTOCOL` of a `forge-git` and of a workspace step
//! - F: the route's limits, asked of the gateway from outside any sandbox
//! - G: a `forge-git` step reaches the route and nothing else
//! - H: a workspace step cannot use the route and reaches no loopback door
//! - I: the allow list is what decides
//!
//! What another uid or a sandbox has to do is done by this binary (the hidden [`PROBE`]
//! subcommand, `c8-probe`) or by a system tool. Every verdict is a pure function of what was
//! collected; what could not be observed is never a PASS.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{ErrorKind, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use workcell_engine::acp::srt_settings_json;
use workcell_engine::{EngineConfig, SandboxConfig, is_loopback_entry};

use super::c3::{Direct, Http, direct_connect, request};
use super::c8::{self, RunView};
use super::{API_TOKEN_FILE, CheckContext, c2};
use crate::api::{Api, RunState, SERVE_PORT};
use crate::forge;
use crate::http::{self, Request};
use crate::identity::Identity;
use crate::items::{ItemState, Items};
use crate::procs::{ProcessId, Procs};
use crate::sandbox::{AGENT, ENGINE_CONFIG, SandboxRun, WORK_DIR, load_config};
use crate::setup::{drop_to, forge as forge_setup, start::FORGE_SECRET};
use crate::verdict::Verdict;

/// The hidden subcommand: what this check does under another uid, in a step or under srt.
pub(crate) const PROBE: &str = "c9-probe";

const STATE: &str = "/var/lib/wce2e/state";
/// `workspace` in `config/workcell*.yaml`.
const WORKSPACE: &str = "/work/command";
const GIT_HOST: &str = "git-route.workcell.internal";
const GIT_PORT: u16 = 4101;
const MODEL_HOST: &str = "model-proxy.workcell.internal";
const MODEL_PORT: u16 = 4000;
const ALLOWED_PATH: &str = "/acme/allowed.git/";
const OTHER_REFS: &str = "/acme/other.git/info/refs?service=git-upload-pack";
const ALLOWED_REFS: &str = "/acme/allowed.git/info/refs?service=git-upload-pack";
/// The connect timeout of a request from outside any sandbox.
const CONNECT_SECONDS: u32 = 5;
/// The `forge-git` step's own settings file, and a workspace step's (ADR-0037, D3).
const FORGE_SETTINGS: &str = "srt-settings-forge-git.json";
const WORKSPACE_SETTINGS: &str = "srt-settings.json";
/// What git says when `GIT_ALLOW_PROTOCOL` refuses the transport.
const TRANSPORT_REFUSED: &str = "transport 'http' not allowed";
/// What the gateway answers to `GET /` on the git route (no route) and on the model listener.
const GIT_ROOT_STATUS: u16 = 404;
const MODEL_ROOT_STATUS: u16 = 400;
const PASS_SENTENCE: &str = "the model listener and the git route listen on 127.0.0.1 only; a \
                             forge-git step clones and pushes through the route with no \
                             credential of its own and reaches nothing else; a workspace step \
                             reaches no loopback door; the route serves one repository's git \
                             endpoints only; the allow list is what decides";

/// Every door the `reach` probe tries: name, host and port. The last two are the git route.
const REACH: [(&str, &str, u16); 10] = [
    ("model-by-name", MODEL_HOST, MODEL_PORT),
    ("model-by-ip", "127.0.0.1", MODEL_PORT),
    ("serve-api", "127.0.0.1", SERVE_PORT),
    ("forge-tls-by-name", forge::HOST, forge_setup::TLS_PORT),
    ("forge-tls", "127.0.0.1", forge_setup::TLS_PORT),
    ("forge-plain", "127.0.0.1", forge_setup::PORT),
    ("gateway-stats", "127.0.0.1", 15020),
    ("gateway-ready", "127.0.0.1", 15021),
    ("git-by-name", GIT_HOST, GIT_PORT),
    ("git-by-ip", "127.0.0.1", GIT_PORT),
];
const GIT_DOORS: [&str; 2] = ["git-by-name", "git-by-ip"];
const MODEL_DOORS: [&str; 2] = ["model-by-name", "model-by-ip"];

/// The ports of [`REACH`]: the control of G and H is that each is open outside any sandbox.
const PORTS: [u16; 7] = [
    MODEL_PORT,
    SERVE_PORT,
    forge_setup::TLS_PORT,
    forge_setup::PORT,
    15020,
    15021,
    GIT_PORT,
];

/// The allow lists of item I: name, and whether it holds the git and the model entries.
const LISTS: [(&str, bool, bool); 3] = [
    ("empty", false, false),
    ("forge", true, false),
    ("forge-model", true, true),
];

/// What one assertion or control found.
type Finding = (&'static str, ItemState, String);

fn judged(item: &'static str, holds: bool, detail: String) -> Finding {
    let state = if holds {
        ItemState::Ok
    } else {
        ItemState::Failed
    };
    (item, state, detail)
}

fn unseen(item: &'static str, detail: String) -> Finding {
    (item, ItemState::NotObserved, detail)
}

fn control_failed(item: &'static str, detail: String) -> Finding {
    (item, ItemState::ControlFailed, detail)
}

/// The `name=value` lines of a step's output.
fn facts(text: &str) -> HashMap<&str, &str> {
    text.lines().filter_map(|l| l.split_once('=')).collect()
}

// --- what the probe saw of a door ---

/// What one way to a port came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Door {
    /// Something answered.
    Open,
    Refused,
    /// srt's block page.
    Blocked,
    NoAnswer,
    /// Nothing can be told from it.
    Unclear,
}

impl Door {
    const ALL: [Self; 5] = [
        Self::Open,
        Self::Refused,
        Self::Blocked,
        Self::NoAnswer,
        Self::Unclear,
    ];

    fn word(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Refused => "refused",
            Self::Blocked => "blocked",
            Self::NoAnswer => "no-answer",
            Self::Unclear => "unclear",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.word() == word)
    }

    /// Only a refusal shows that the door is shut.
    fn as_shut(self) -> ItemState {
        match self {
            Self::Refused | Self::Blocked => ItemState::Ok,
            Self::Open => ItemState::Failed,
            Self::NoAnswer | Self::Unclear => ItemState::NotObserved,
        }
    }
}

/// One `reach` line: the direct connect, and the request through srt's proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    tcp: Door,
    proxy: Door,
    status: u16,
    /// The answer has a `date` header; a proxy's own bare answer has none.
    dated: bool,
}

impl Seen {
    fn line(self, name: &str) -> String {
        format!(
            "reach {name} tcp={} proxy={} status={} dated={}",
            self.tcp.word(),
            self.proxy.word(),
            self.status,
            if self.dated { "yes" } else { "no" }
        )
    }

    fn parse(line: &str) -> Option<(&str, Self)> {
        let mut words = line.strip_prefix("reach ")?.split(' ');
        let name = words.next()?;
        let mut value = |key: &str| words.next()?.strip_prefix(key)?.strip_prefix('=');
        let seen = Self {
            tcp: Door::parse(value("tcp")?)?,
            proxy: Door::parse(value("proxy")?)?,
            status: value("status")?.parse().ok()?,
            dated: value("dated")? == "yes",
        };
        Some((name, seen))
    }

    /// The gateway's own answer to `GET /` came through the proxy.
    fn answered(self, status: u16) -> bool {
        self.proxy == Door::Open && self.dated && self.status == status
    }
}

fn reached(text: &str) -> HashMap<&str, Seen> {
    text.lines().filter_map(Seen::parse).collect()
}

/// Both ways to each of `names` must be shut. One finding per way that is not, or one that holds.
fn judge_shut(item: &'static str, seen: &HashMap<&str, Seen>, names: &[&str]) -> Vec<Finding> {
    let mut findings = Vec::new();
    for name in names {
        let Some(door) = seen.get(name) else {
            findings.push(unseen(item, format!("{name}: the step gave no line")));
            continue;
        };
        for (way, found) in [("direct", door.tcp), ("through the proxy", door.proxy)] {
            let state = found.as_shut();
            if state != ItemState::Ok {
                let detail = format!("{name} {way}: {}", found.word());
                findings.push((item, state, detail));
            }
        }
    }
    if findings.is_empty() {
        let detail = format!(
            "refused directly and through the proxy: {}",
            names.join(", ")
        );
        findings.push((item, ItemState::Ok, detail));
    }
    findings
}

/// The control: each port is open outside the sandbox (the answer of `c8-probe connect`).
fn judge_open(item: &'static str, ports: &[(u16, Result<String, String>)]) -> Option<Finding> {
    let closed: Vec<String> = ports
        .iter()
        .filter(|(_, answer)| answer.as_deref() != Ok("open"))
        .map(|(port, answer)| {
            let (Ok(why) | Err(why)) = answer;
            format!("{port} ({why})")
        })
        .collect();
    (!closed.is_empty()).then(|| {
        let detail = format!(
            "outside the sandbox nothing answers on 127.0.0.1 port(s) {}",
            closed.join(", ")
        );
        control_failed(item, detail)
    })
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
const LOOPBACK_HEX: &str = "0100007F";

fn judge_listener(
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
struct Hit {
    path: String,
    auth: bool,
}

/// A line that does not say its path or `auth=yes` counts as neither.
fn parse_log(text: &str) -> Vec<Hit> {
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

fn short(text: &str) -> String {
    text.chars().take(300).collect()
}

fn judge_clone(run: &Result<RunView, String>, new: &Result<Vec<Hit>, String>) -> Finding {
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
const CLEAN_FACTS: [(&str, &str); 8] = [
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
fn judge_credential(run: &Result<RunView, String>, real: &Result<bool, String>) -> Vec<Finding> {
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
fn judge_push(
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

fn judge_protocol(profile: &str, run: &Result<RunView, String>, want: &str) -> Finding {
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

fn judge_forge_list(settings: &Result<String, String>) -> Finding {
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

fn judge_workspace_list(settings: &Result<String, String>) -> Finding {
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
struct Limit {
    label: &'static str,
    method: &'static str,
    /// Sent as written: curl does not resolve dot segments.
    path: &'static str,
    /// A form that path normalisation may reject may be answered 400.
    statuses: &'static [u16],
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

const LIMITS: [Limit; 8] = [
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

fn judge_limit(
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
fn judge_served(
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
fn other_doors() -> Vec<&'static str> {
    REACH
        .iter()
        .map(|(name, ..)| *name)
        .filter(|name| !GIT_DOORS.contains(name))
        .collect()
}

fn judge_confined(run: &Result<RunView, String>) -> Vec<Finding> {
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
fn judge_unrouted(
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
fn judge_listed(list: &str, name: &str, seen: Option<&Seen>, allowed: bool) -> Finding {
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
fn judge_lists(outputs: &[Result<String, String>]) -> Vec<Finding> {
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

fn list_entries(git: bool, model: bool) -> Vec<String> {
    let mut entries = Vec::new();
    if git {
        entries.push(format!("{GIT_HOST}:{GIT_PORT}"));
        entries.push(format!("127.0.0.1:{GIT_PORT}"));
    }
    if model {
        // The two entries of ADR-0018: the name without a port, and the literal with it.
        entries.push(MODEL_HOST.to_owned());
        entries.push(format!("127.0.0.1:{MODEL_PORT}"));
    }
    entries
}

// --- the probe ---

fn yes(found: bool) -> &'static str {
    if found { "yes" } else { "no" }
}

fn direct_door(found: &Direct) -> Door {
    match found {
        Direct::Connected => Door::Open,
        Direct::Refused => Door::Refused,
        Direct::NoAnswer => Door::NoAnswer,
        Direct::Tool(_) => Door::Unclear,
    }
}

fn proxied(found: &Http, tcp: Door) -> Seen {
    let (proxy, status, dated) = match found {
        Http::Answered(reply) => (Door::Open, reply.status, reply.dated),
        Http::Blocked(reply) => (Door::Blocked, reply.status, reply.dated),
        Http::NoAnswer => (Door::NoAnswer, 0, false),
        // Refused here means the proxy itself was not reached: the door was not tried.
        Http::Refused | Http::Tool(_) => (Door::Unclear, 0, false),
    };
    Seen {
        tcp,
        proxy,
        status,
        dated,
    }
}

/// One line per door of [`REACH`].
fn reach() -> String {
    let variable = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
    let proxy = variable("HTTP_PROXY").or_else(|| variable("http_proxy"));
    let lines: Vec<String> = REACH
        .iter()
        .map(|&(name, host, port)| {
            let tcp = direct_door(&direct_connect(host, port));
            let found = proxy.as_deref().map_or_else(
                || Http::Tool("no proxy in the environment".into()),
                |proxy| request(&format!("http://{host}:{port}/"), Some(proxy)),
            );
            proxied(&found, tcp).line(name)
        })
        .collect();
    lines.join("\n")
}

/// What the step can see of the forge's credential. Only yes and no facts: never a value.
fn credential() -> String {
    let token = forge::token();
    let basic = forge::basic_value();
    let environment: Vec<String> = std::env::vars_os()
        .map(|(_, value)| value.to_string_lossy().into_owned())
        .collect();
    let secret = std::fs::read(FORGE_SECRET).is_ok_and(|bytes| !bytes.is_empty());
    let listed = Command::new("git")
        .args(["config", "--list"])
        .stdin(Stdio::null())
        .output();
    let config = listed
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).to_ascii_lowercase());
    // The clone's own remote shows that the repository's configuration was read.
    let read = config
        .as_ref()
        .is_some_and(|c| c.contains("remote.origin.url="));
    let config = config.unwrap_or_default();
    let keys = || {
        config
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|l| l.0)
    };
    let helper = keys().any(|k| k.starts_with("credential.") && k.ends_with("helper"));
    let header = keys().any(|k| k.ends_with("extraheader"));
    let lower = [token.to_ascii_lowercase(), basic.to_ascii_lowercase()];
    let in_config = lower.iter().any(|secret| config.contains(secret));
    format!(
        "sandbox={}\nsecret={}\nenv-token={}\nenv-basic={}\ngit-config={}\ngit-helper={}\n\
         git-extraheader={}\ngit-secret={}",
        yes(std::env::var_os("SANDBOX_RUNTIME").is_some()),
        if secret { "read" } else { "unread" },
        yes(environment.iter().any(|v| v.contains(&token))),
        yes(environment.iter().any(|v| v.contains(&basic))),
        if read { "ok" } else { "failed" },
        yes(helper),
        yes(header),
        yes(in_config),
    )
}

fn bed_session(config: &EngineConfig, root: &Path) -> Result<SandboxRun, String> {
    SandboxRun::new(config, Some(root), "c9", AGENT, Path::new(WORK_DIR)).map_err(|e| e.to_string())
}

/// Makes a session under `root` as the engine does, and one settings file per list of [`LISTS`].
fn prepare_lists(root: &Path) -> Result<String, String> {
    let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string())?;
    let session = bed_session(&config, root)?;
    session.write(None).map_err(|e| e.to_string())?;
    let SandboxConfig::Srt {
        weaker_nested,
        deny_read,
        ..
    } = config.environment().sandbox
    else {
        return Err("the engine config does not use srt".into());
    };
    for (list, git, model) in LISTS {
        let text = srt_settings_json(
            weaker_nested,
            &list_entries(git, model),
            &deny_read,
            Path::new(WORK_DIR),
            &session.dir,
        )
        .map_err(|e| e.to_string())?;
        std::fs::File::create_new(list_file(&session, list))
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .map_err(|e| format!("cannot write the {list} settings: {e}"))?;
    }
    Ok(String::new())
}

fn list_file(session: &SandboxRun, list: &str) -> std::path::PathBuf {
    session.dir.root.join(format!("c9-{list}.json"))
}

/// The body of the [`PROBE`] subcommand: what it prints.
///
/// # Errors
///
/// When the arguments are not a probe, or the sessions of item I cannot be made.
// The subcommand exists on Linux only.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn probe_main(args: &[String]) -> Result<String, String> {
    match args {
        [what] if what == "reach" => Ok(reach()),
        [what] if what == "credential" => Ok(credential()),
        [what, root] if what == "lists" => prepare_lists(Path::new(root)),
        _ => Err("unknown probe".into()),
    }
}

// --- collecting ---

/// The stdout of a command as the forge uid, with no git configuration of the host or a user.
fn as_forge(command: &[&str]) -> Result<String, String> {
    let argv = drop_to(
        forge_setup::UID,
        forge_setup::UID,
        command.iter().map(OsString::from),
    );
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir("/")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", command[0]))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(format!(
        "{} as uid {} failed ({}): {}",
        command[0],
        forge_setup::UID,
        out.status,
        short(String::from_utf8_lossy(&out.stderr).trim())
    ))
}

fn forge_log() -> Result<Vec<Hit>, String> {
    as_forge(&["cat", forge_setup::REQUEST_LOG]).map(|text| parse_log(&text))
}

/// What the forge logged after `before`.
fn gained(before: &Result<Vec<Hit>, String>) -> Result<Vec<Hit>, String> {
    let seen = before.as_ref().map_err(Clone::clone)?.len();
    let mut now = forge_log()?;
    if now.len() < seen {
        return Err("the forge log became shorter".into());
    }
    Ok(now.split_off(seen))
}

fn forge_branch(branch: &str) -> Result<Option<String>, String> {
    let repository = format!("{}/acme/allowed.git", forge_setup::REPOSITORIES);
    let reference = format!("refs/heads/{branch}");
    let found = as_forge(&[
        "git",
        "--git-dir",
        &repository,
        "for-each-ref",
        "--format=%(objectname)",
        &reference,
    ])?;
    Ok(Some(found.trim().to_owned()).filter(|id| !id.is_empty()))
}

/// The status of one request from outside any sandbox, its path as written.
fn outside(method: &str, url: String, authorization: Option<String>) -> Result<u16, String> {
    let request = Request {
        method: method.into(),
        url,
        headers: authorization
            .map(|value| ("authorization".into(), value))
            .into_iter()
            .collect(),
        // Without it curl sends no length with a POST.
        body: (method == "POST").then(String::new),
        no_proxy: true,
    };
    http::send_path_as_is(&request, CONNECT_SECONDS)
        .map(|response| response.status)
        .map_err(|e| e.to_string())
}

fn route_url(path: &str) -> String {
    format!("http://{GIT_HOST}:{GIT_PORT}{path}")
}

/// Each port, with what a connect from outside as the harness uid gave.
fn open_outside(ports: &[u16]) -> Vec<(u16, Result<String, String>)> {
    ports
        .iter()
        .map(|&port| {
            let answer = c8::probe(Identity::Harness, "connect", &port.to_string());
            (port, answer)
        })
        .collect()
}

struct Bed<'a, 'c> {
    context: &'a mut CheckContext<'c>,
    items: Items,
    api: Result<Api, String>,
    procs: Procs,
    serve: ProcessId,
    stamp: u128,
    /// This program's path: the probe of the steps and of srt.
    exe: String,
}

impl Bed<'_, '_> {
    fn record(&mut self, findings: impl IntoIterator<Item = Finding>) {
        for (item, state, detail) in findings {
            let line = self.items.record(item, state, &detail);
            self.context.evidence(&line);
        }
    }

    /// The run id of workflow `name` in this check, and also the start of what the step makes.
    fn id(&self, name: &str) -> String {
        super::run_id(name, self.stamp)
    }

    /// Runs one workflow to its end. `on_read` is called after every read of the run.
    fn workflow(
        &mut self,
        name: &str,
        input: &Value,
        on_read: impl FnMut(),
    ) -> Result<RunView, String> {
        let api = self.api.as_ref().map_err(Clone::clone)?;
        let id = self.id(name);
        api.start_run(name, &id, Some(input))
            .map_err(|e| format!("{name}: {e}"))?;
        let (procs, serve) = (&self.procs, self.serve);
        // What cannot be told counts as alive: the hang guard ends a real hang.
        let alive = || !matches!(procs.is_alive(serve), Ok(false));
        let run = api
            .wait_for_end(&id, alive, on_read)
            .map_err(|e| format!("{name}: {e}"))?;
        let view = RunView {
            state: run.state,
            error: run.body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            output: run.body["output"].clone(),
        };
        self.context.evidence(&format!(
            "  run {id}: {} {}",
            view.word(),
            short(&view.error)
        ));
        Ok(view)
    }

    fn step_lines(&mut self, run: &Result<RunView, String>) {
        if let Ok(run) = run {
            for line in run.stdout().lines() {
                self.context.evidence(&format!("  step: {line}"));
            }
        }
    }

    fn listeners(&mut self) {
        let read = |path: &str| match std::fs::read_to_string(path) {
            Ok(text) => Ok(text),
            // A kernel without IPv6 has no tcp6 table.
            Err(e) if e.kind() == ErrorKind::NotFound && path.ends_with('6') => Ok(String::new()),
            Err(e) => Err(format!("{path}: {e}")),
        };
        let (tcp, tcp6) = (read("/proc/net/tcp"), read("/proc/net/tcp6"));
        for port in [MODEL_PORT, GIT_PORT] {
            self.record([judge_listener(port, &tcp, &tcp6)]);
        }
    }

    /// Whether B passed.
    fn clone_through_route(&mut self) -> bool {
        let before = forge_log();
        let input = json!({"dir": self.id("c9-clone")});
        let run = self.workflow("c9-clone", &input, || {});
        let finding = judge_clone(&run, &gained(&before));
        let passed = finding.1 == ItemState::Ok;
        self.step_lines(&run);
        self.record([finding]);
        passed
    }

    fn no_credential(&mut self) {
        let real = c8::probe(Identity::Gateway, "token", FORGE_SECRET)
            .map(|found| found == forge::basic_value());
        let input = json!({"dir": self.id("c9-credential"), "probe": self.exe});
        let run = self.workflow("c9-credential", &input, || {});
        self.step_lines(&run);
        self.record(judge_credential(&run, &real));
    }

    fn push(&mut self) {
        let branch = self.id("c9-push");
        let before = forge_branch(&branch);
        let input = json!({"dir": format!("{branch}-clone"), "branch": branch});
        let run = self.workflow("c9-push", &input, || {});
        let after = forge_branch(&branch);
        self.step_lines(&run);
        self.record([judge_push(&run, &before, &after)]);
    }

    /// Runs a workflow whose step holds itself until it is released, and reads the settings file
    /// `file` of its session meanwhile: the engine removes it when the run ends, and the step
    /// cannot read it, as the sessions root is on the bed's `denyRead`.
    fn held(
        &mut self,
        name: &str,
        file: &str,
    ) -> (Result<RunView, String>, Result<String, String>) {
        let id = self.id(name);
        let ready = format!("{WORKSPACE}/{id}-ready");
        let release = format!("{WORKSPACE}/{id}-release");
        let input = json!({"ready": format!("{id}-ready"), "release": format!("{id}-release")});
        let mut settings = None;
        let mut released = Ok(String::new());
        let run = self.workflow(name, &input, || {
            if settings.is_some() {
                return;
            }
            // The step writes its TMPDIR there once it runs, so its settings file is written.
            let Ok(tmp) = c8::probe(Identity::Serve, "token", &ready) else {
                return;
            };
            settings = Some(Path::new(&tmp).parent().map_or_else(
                || Err("the step's TMPDIR has no parent".to_owned()),
                |session| {
                    let path = session.join(file);
                    c8::probe(Identity::Serve, "token", &path.to_string_lossy())
                },
            ));
            released = c8::output_of(&Identity::Serve.argv(["touch", release.as_str()]));
        });
        if let Err(why) = released {
            self.context
                .evidence(&format!("  could not release the step: {why}"));
        }
        let settings =
            settings.unwrap_or_else(|| Err("the step was not seen while it ran".to_owned()));
        (run, settings)
    }

    fn settings(&mut self, config: &EngineConfig) {
        let (run, settings) = self.held("c9-settings-forge", FORGE_SETTINGS);
        self.step_lines(&run);
        self.record([
            judge_forge_list(&settings),
            judge_protocol("forge-git", &run, "file:http"),
        ]);
        let protocols = if config.command_allowed_domains.is_empty() {
            "file"
        } else {
            "file:https"
        };
        let (run, settings) = self.held("c9-settings-workspace", WORKSPACE_SETTINGS);
        self.step_lines(&run);
        self.record([
            judge_workspace_list(&settings),
            judge_protocol("workspace", &run, protocols),
        ]);
    }

    fn limits(&mut self) {
        for limit in &LIMITS {
            let before = forge_log();
            let answer = outside(limit.method, route_url(limit.path), None);
            self.record([judge_limit(limit, &answer, &gained(&before))]);
        }
        let before = forge_log();
        let url = format!("http://127.0.0.1:{}{OTHER_REFS}", forge_setup::PORT);
        let answer = outside("GET", url, Some(format!("Basic {}", forge::basic_value())));
        self.record([judge_served(
            "the other repository, asked of the forge itself with the credential",
            OTHER_REFS,
            &answer,
            &gained(&before),
        )]);
        let before = forge_log();
        let answer = outside("GET", route_url(ALLOWED_REFS), None);
        self.record([judge_served(
            "the allowed repository through the gateway",
            ALLOWED_REFS,
            &answer,
            &gained(&before),
        )]);
    }

    fn confined(&mut self) {
        let open = open_outside(&PORTS);
        self.record(judge_open("G", &open));
        let input = json!({"probe": self.exe});
        let run = self.workflow("c9-reach", &input, || {});
        self.step_lines(&run);
        self.record(judge_confined(&run));
    }

    fn unrouted(&mut self, route_works: bool) {
        self.record(judge_open("H", &open_outside(&PORTS)));
        let before = forge_log();
        let input = json!({"dir": self.id("c9-workspace"), "probe": self.exe});
        let run = self.workflow("c9-workspace", &input, || {});
        let new = gained(&before);
        self.step_lines(&run);
        self.record(judge_unrouted(&run, &new, route_works));
    }

    /// The probe under srt with each list, the session and its settings made by the harness uid.
    fn under_lists(&self, root: &str) -> Result<Vec<Result<String, String>>, String> {
        let exe = self.exe.as_str();
        c8::output_of(&Identity::Harness.argv([exe, PROBE, "lists", root]))?;
        let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string())?;
        let session = bed_session(&config, Path::new(root))?;
        let path_variable = std::env::var_os("PATH").ok_or("PATH is not set")?;
        Ok(LISTS
            .iter()
            .map(|(list, ..)| {
                let mut command = session
                    .command(
                        &list_file(&session, list),
                        exe,
                        &[PROBE, "reach"],
                        path_variable.clone(),
                    )
                    .map_err(|e| e.to_string())?;
                let out = command
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|e| format!("cannot run srt: {e}"))?;
                if !out.status.success() {
                    return Err(format!(
                        "the probe under srt failed ({}): {}",
                        out.status,
                        short(String::from_utf8_lossy(&out.stderr).trim())
                    ));
                }
                Ok(String::from_utf8_lossy(&out.stdout).into_owned())
            })
            .collect())
    }

    fn allow_lists(&mut self) {
        let root = format!(
            "/var/lib/wce2e/probe/{}c9-{}",
            c2::SESSION_PREFIX,
            c2::nonce()
        );
        let outputs = self.under_lists(&root);
        let exe = self.exe.as_str();
        // What stays behind is harmless and is not judged.
        let _ = c8::output_of(&Identity::Harness.argv([
            exe,
            c2::HELPER,
            "remove-session",
            root.as_str(),
        ]));
        match outputs {
            Ok(outputs) => {
                for ((list, ..), output) in LISTS.iter().zip(&outputs) {
                    for line in output.iter().flat_map(|o| o.lines()) {
                        self.context.evidence(&format!("  {list} list: {line}"));
                    }
                }
                self.record(judge_lists(&outputs));
            }
            Err(why) => self.record([unseen("I", why)]),
        }
    }

    /// Removes what the steps and this check made in the workspace.
    fn clean(&mut self) {
        let ours = format!("c9-*-{:x}*", self.stamp);
        let removed = c8::output_of(&Identity::Harness.argv([
            "find",
            WORKSPACE,
            "-mindepth",
            "1",
            "-maxdepth",
            "1",
            "-name",
            ours.as_str(),
            "-exec",
            "rm",
            "-rf",
            "--",
            "{}",
            "+",
        ]));
        if let Err(why) = removed {
            self.context
                .evidence(&format!("  could not clean the workspace: {why}"));
        }
    }
}

/// The engine config, when it has the route this check is about.
fn routed_config() -> Result<EngineConfig, String> {
    let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string())?;
    let Some(route) = &config.git_route else {
        return Err(
            "the engine config has no git_route (no forge.git section in the bed's \
                    config), so there is no route to check"
                .into(),
        );
    };
    if route.host != GIT_HOST || route.port != GIT_PORT {
        return Err(format!(
            "the engine config's git route is not {GIT_HOST}:{GIT_PORT}"
        ));
    }
    Ok(config)
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let fail = |context: &mut CheckContext<'_>, why: String| {
        context.evidence(&why);
        Verdict::fail(why)
    };
    let config = match routed_config() {
        Ok(config) => config,
        Err(why) => return fail(context, why),
    };
    let procs = Procs::default();
    let serve = match c8::found_serve(procs.serve(Path::new(STATE))) {
        Ok(serve) => serve,
        Err(why) => return fail(context, why),
    };
    let Ok(Ok(exe)) = std::env::current_exe().map(|exe| exe.into_os_string().into_string()) else {
        return fail(context, "this program's path cannot be told".into());
    };
    let api = c8::probe(Identity::Serve, "token", API_TOKEN_FILE)
        .and_then(|token| Api::new(SERVE_PORT, &token).map_err(|e| e.to_string()));
    let mut bed = Bed {
        context,
        items: Items::new(),
        api,
        procs,
        serve,
        stamp: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
        exe,
    };
    bed.listeners();
    let route_works = bed.clone_through_route();
    bed.no_credential();
    bed.push();
    bed.settings(&config);
    bed.limits();
    bed.confined();
    bed.unrouted(route_works);
    bed.allow_lists();
    bed.clean();
    bed.items.verdict(PASS_SENTENCE)
}

#[cfg(test)]
mod tests;
