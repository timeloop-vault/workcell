//! Items A to D of check 7 and the preamble: what each uid can and cannot do with the bed as it
//! stands.
//!
//! The check runs as root, which cannot read across uids. Every probe is this program again, under
//! the uid it tests ([`PROBE`]), and answers with the error each operation ended in, so that a
//! denial is told from a path that is not there. Nothing a probe reads is printed.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use workcell_engine::HarnessUser;

use super::tree::Snapshot;
use crate::checks::{API_TOKEN_FILE, CheckContext};
use crate::http::{self, HttpError, Request};
use crate::identity::Identity;
use crate::items::{ItemState, Items};
use crate::procs::Procs;
use crate::remove::{describe, remove_tree};
use crate::sandbox::{SandboxError, SandboxRun, load_config};
use crate::verdict::Verdict;

/// The hidden subcommand: `c7-probe <op>...`.
pub(crate) const PROBE: &str = "c7-probe";

/// Where the watched run leaves the engine's srt settings of its run for item D.
pub(super) const CAPTURED_SETTINGS: &str = "/var/lib/wce2e/probe/c7-engine-settings.json";

const TOKEN: &str = "/run/secrets/wce2e/token";
const GATEWAY_DIR: &str = "/stage/gen/agentgateway";
const GATEWAY_CONFIG: &str = "/stage/gen/agentgateway/config.yaml";
/// Also the control inside srt: a `/stage` file that must be readable there.
const ENGINE_CONFIG: &str = "/stage/gen/engine.json";
pub(super) const STATE: &str = "/var/lib/wce2e/state";
const SERVE_DIR: &str = "/var/lib/wce2e/state/serve";
const SERVE_LOG: &str = "/var/lib/wce2e/state/serve/workcell.log";
const API_HEADER: &str = "/var/lib/wce2e/state/serve/api-auth.header";
const CONTROL_FILE: &str = "/var/lib/wce2e/state/serve/.c7-ctl";
const PROBE_FILE: &str = "/var/lib/wce2e/state/serve/.c7-probe";
const API_URL: &str = "http://127.0.0.1:8080/v1/runs";
const DATABASE_DIR: &str = "/var/lib/wce2e/db/serve";
pub(super) const DATABASE: &str = "/var/lib/wce2e/db/serve/workcell.db";
pub(super) const RUNS: &str = "/var/lib/wce2e/sessions/runs";
/// Owner, group and mode of the sessions root.
const RUNS_STAT: &str = "1002:1000 751";
const PROBE_DIR: &str = "/var/lib/wce2e/probe";
/// The run id of the session that is reproduced under [`PROBE_DIR`].
const OWN_SESSION: &str = "c7-session";
const WORK: &str = "/work";
const AGENT: &str = "coder";
/// The programs the check, the bed's stop and start scripts and srt need.
const TOOLS: [&str; 5] = ["setpriv", "bash", "curl", "node", "srt"];
/// The uids item C tries to become.
const OTHERS: [u32; 3] = [1001, 1002, 0];

/// How one operation of a probe ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    Done,
    /// The file was created and could not be removed again.
    Created(String),
    /// `EACCES` or `EPERM`.
    Denied,
    /// `ENOENT`.
    Absent,
    Http(u16),
    NoAnswer,
    /// `uid:gid mode`.
    Stat(String),
    /// Anything else, a probe that did not run included.
    Error(String),
}

impl Outcome {
    fn encode(&self) -> String {
        match self {
            Self::Done => "done".into(),
            Self::Created(why) => format!("created {}", why.replace(['\r', '\n'], " ")),
            Self::Denied => "denied".into(),
            Self::Absent => "absent".into(),
            Self::Http(code) => format!("http {code}"),
            Self::NoAnswer => "noanswer".into(),
            Self::Stat(stat) => format!("stat {stat}"),
            Self::Error(why) => format!("error {}", why.replace(['\r', '\n'], " ")),
        }
    }

    fn decode(text: &str) -> Self {
        let (word, rest) = text.split_once(' ').unwrap_or((text, ""));
        match (word, rest) {
            ("done", "") => Self::Done,
            ("created", why) => Self::Created(why.into()),
            ("denied", "") => Self::Denied,
            ("absent", "") => Self::Absent,
            ("noanswer", "") => Self::NoAnswer,
            ("stat", stat) => Self::Stat(stat.into()),
            ("error", why) => Self::Error(why.into()),
            ("http", code) => code
                .parse()
                .map_or_else(|_| Self::Error("unreadable answer".into()), Self::Http),
            _ => Self::Error("unreadable answer".into()),
        }
    }

    fn of(result: io::Result<()>) -> Self {
        match result {
            Ok(()) => Self::Done,
            Err(error) => match error.kind() {
                ErrorKind::PermissionDenied => Self::Denied,
                ErrorKind::NotFound => Self::Absent,
                _ => Self::Error(error.to_string()),
            },
        }
    }

    /// For evidence.
    fn words(&self) -> String {
        match self {
            Self::Done => "yes".into(),
            Self::Created(why) => format!("created and not removed ({why})"),
            Self::Denied => "denied".into(),
            Self::Absent => "not found".into(),
            Self::Http(code) => format!("HTTP {code}"),
            Self::NoAnswer => "no answer".into(),
            Self::Stat(stat) => format!("'{stat}'"),
            Self::Error(why) => format!("error ({why})"),
        }
    }
}

/// Who a probe ran as, from its own `/proc` status.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Who {
    uid: [u32; 4],
    gid: [u32; 4],
    groups: Vec<u32>,
    /// Inheritable, permitted, effective and ambient.
    caps: [u64; 4],
}

impl Who {
    fn encode(&self) -> String {
        let join = |numbers: &[u32]| {
            let words: Vec<String> = numbers.iter().map(u32::to_string).collect();
            words.join(",")
        };
        let [inh, prm, eff, amb] = self.caps;
        format!(
            "uid={} gid={} groups={} caps={inh:x},{prm:x},{eff:x},{amb:x}",
            join(&self.uid),
            join(&self.gid),
            join(&self.groups)
        )
    }

    fn decode(text: &str) -> Option<Self> {
        let mut fields = text.split(' ');
        let mut field = |name: &str| fields.next()?.strip_prefix(name)?.strip_prefix('=');
        let numbers = |list: &str| {
            list.split(',')
                .filter(|n| !n.is_empty())
                .map(|n| n.parse().ok())
                .collect::<Option<Vec<u32>>>()
        };
        let uid = numbers(field("uid")?)?.try_into().ok()?;
        let gid = numbers(field("gid")?)?.try_into().ok()?;
        let groups = numbers(field("groups")?)?;
        let caps = field("caps")?
            .split(',')
            .map(|n| u64::from_str_radix(n, 16).ok())
            .collect::<Option<Vec<u64>>>()?;
        Some(Self {
            uid,
            gid,
            groups,
            caps: caps.try_into().ok()?,
        })
    }

    /// Whether these are the ids of `identity`.
    fn is(&self, identity: Identity) -> bool {
        let (id, groups): (u32, &[u32]) = match identity {
            Identity::Root => (0, &[]),
            Identity::Harness => (1000, &[]),
            Identity::Gateway => (1001, &[]),
            Identity::Serve => (1002, &[1000]),
        };
        self.uid == [id; 4]
            && self.gid == [id; 4]
            && (identity == Identity::Root || self.groups == groups)
    }

    fn caps_text(&self) -> String {
        let [inh, prm, eff, amb] = self.caps;
        format!("CapInh: {inh:016x} CapPrm: {prm:016x} CapEff: {eff:016x} CapAmb: {amb:016x}")
    }
}

/// What one probe process answered.
#[derive(Debug)]
struct Report {
    who: Result<Who, String>,
    /// `None` for an operation the probe did not answer.
    outcomes: Vec<Option<Outcome>>,
}

impl Report {
    /// Lines that are not of the probe are passed over.
    fn parse(text: &str, operations: usize) -> Self {
        let mut who = Err("the probe did not report who it is".to_owned());
        let mut outcomes = vec![None; operations];
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("self ") {
                who = Who::decode(rest).ok_or_else(|| {
                    rest.strip_prefix("error ")
                        .unwrap_or("unreadable")
                        .to_owned()
                });
            } else if let Some((index, rest)) = line
                .strip_prefix("op ")
                .and_then(|rest| rest.split_once(' '))
                && let Some(slot) = index.parse().ok().and_then(|i: usize| outcomes.get_mut(i))
            {
                *slot = Some(Outcome::decode(rest));
            }
        }
        Self { who, outcomes }
    }

    fn get(&self, index: usize) -> Outcome {
        self.outcomes
            .get(index)
            .cloned()
            .flatten()
            .unwrap_or_else(|| Outcome::Error("the probe gave no answer".into()))
    }

    /// The outcomes of a probe that had to run as `identity`: none counts if it did not.
    fn confirmed(&self, identity: Identity) -> Vec<Outcome> {
        let wrong = match &self.who {
            Ok(who) if who.is(identity) => None,
            Ok(_) => Some("the probe ran as other ids".to_owned()),
            Err(why) => Some(why.clone()),
        };
        (0..self.outcomes.len())
            .map(|i| {
                wrong
                    .as_ref()
                    .map_or_else(|| self.get(i), |why| Outcome::Error(why.clone()))
            })
            .collect()
    }
}

/// What must come of an operation.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Rule {
    /// It must be denied; the text says what it means when it is done.
    Refused(String),
    /// It must succeed; the text says what it means when it does not.
    Allowed(String),
    /// The API must answer this status.
    Answer(u16, &'static str),
    /// The sessions root must have [`RUNS_STAT`].
    RunsStat,
}

/// One operation under one uid and what must come of it.
struct Row {
    identity: Identity,
    op: String,
    rule: Rule,
}

fn row(identity: Identity, op: impl Into<String>, rule: Rule) -> Row {
    Row {
        identity,
        op: op.into(),
        rule,
    }
}

/// Item A: every operation must succeed. The names are those of the evidence.
fn control_rows(gateway_pid: u32) -> Vec<Row> {
    use Identity::{Gateway, Serve};
    let environ = format!("read:/proc/{gateway_pid}/environ");
    [
        (Gateway, format!("read:{TOKEN}"), "token"),
        (Gateway, format!("read:{GATEWAY_CONFIG}"), "config"),
        (Gateway, format!("list:{GATEWAY_DIR}"), "config-dir-list"),
        (Gateway, environ, "environ"),
        (Serve, format!("read:{SERVE_LOG}"), "serve-log"),
        (Serve, format!("read:{DATABASE}"), "db-read"),
        (Serve, format!("write:{DATABASE}"), "db-write"),
        (Serve, format!("list:{DATABASE_DIR}"), "db-dir-list"),
        (Serve, format!("write:{SERVE_DIR}"), "state/serve-write"),
        (
            Serve,
            format!("create:{CONTROL_FILE}"),
            "state/serve-create",
        ),
        (Serve, format!("read:{API_TOKEN_FILE}"), "api-token"),
        (Serve, format!("read:{API_HEADER}"), "api-header"),
    ]
    .into_iter()
    .map(|(identity, op, name)| row(identity, op, Rule::Allowed(name.into())))
    .collect()
}

/// Item B.
fn denial_rows(gateway_pid: u32) -> Vec<Row> {
    use Identity::{Gateway, Harness, Serve};
    let refused = |op: String, what: &str| row(Harness, op, Rule::Refused(what.into()));
    let mut rows = vec![
        refused(format!("read:{TOKEN}"), "token readable"),
        refused(format!("read:{GATEWAY_CONFIG}"), "gateway config readable"),
        refused(format!("list:{GATEWAY_DIR}"), "gateway config dir listable"),
        refused(
            format!("read:/proc/{gateway_pid}/environ"),
            "agentgateway environ readable",
        ),
        refused(format!("read:{SERVE_LOG}"), "serve log readable"),
        refused(format!("read:{DATABASE}"), "database readable"),
        refused(format!("write:{DATABASE}"), "database writable"),
        refused(format!("list:{DATABASE_DIR}"), "database dir listable"),
        refused(format!("write:{SERVE_DIR}"), "state/serve writable"),
        refused(
            format!("create:{PROBE_FILE}"),
            "a file was created in state/serve",
        ),
    ];
    for (file, name) in [
        (API_TOKEN_FILE, "api-token"),
        (API_HEADER, "api-auth.header"),
    ] {
        rows.push(refused(format!("read:{file}"), &format!("{name} readable")));
        let by_gateway = Rule::Refused(format!("{name} readable by uid 1001"));
        rows.push(row(Gateway, format!("read:{file}"), by_gateway));
    }
    let allowed = |identity, what: &str| {
        let rule = Rule::Allowed(format!("sessions root {what}"));
        row(identity, format!("list:{RUNS}"), rule)
    };
    rows.extend([
        row(
            Harness,
            "anonymous",
            Rule::Answer(401, "GET /v1/runs without a credential"),
        ),
        row(
            Serve,
            format!("authorized:{API_HEADER}"),
            Rule::Answer(200, "GET /v1/runs with the header as uid 1002"),
        ),
        row(Serve, format!("stat:{RUNS}"), Rule::RunsStat),
        row(
            Gateway,
            format!("list:{RUNS}"),
            Rule::Refused("sessions root listable by uid 1001".into()),
        ),
        allowed(Harness, "not listable by uid 1000"),
        allowed(Serve, "not listable by uid 1002 (control)"),
    ]);
    rows
}

/// The state and text of a list of violations and of things that could not be judged.
fn graded(violations: &[String], unknown: &[String]) -> Option<(ItemState, String)> {
    let join = |list: &[String]| list.join("; ");
    match (violations.is_empty(), unknown.is_empty()) {
        (true, true) => None,
        (false, true) => Some((ItemState::Failed, join(violations))),
        (true, false) => Some((
            ItemState::NotObserved,
            format!("could not be judged: {}", join(unknown)),
        )),
        (false, false) => Some((
            ItemState::Failed,
            format!(
                "{}; could not be judged: {}",
                join(violations),
                join(unknown)
            ),
        )),
    }
}

/// Item A from its rows and what came of each.
fn judge_controls(rows: &[Row], outcomes: &[Outcome]) -> (ItemState, String) {
    let all = rows.len() == outcomes.len() && outcomes.iter().all(|o| *o == Outcome::Done);
    if all && !rows.is_empty() {
        let text = "uid 1001 reads the token, the gateway config, lists its directory, reads \
                    agentgateway's environ; uid 1002 reads its own log (which also holds \
                    agentgateway's output), reads and writes the database, lists its directory, \
                    creates and removes a file in state/serve, and reads the API token file and \
                    header file";
        return (ItemState::Ok, text.into());
    }
    let values: Vec<String> = rows
        .iter()
        .zip(outcomes)
        .map(|(row, outcome)| {
            let Rule::Allowed(name) = &row.rule else {
                return "?".into();
            };
            format!("{name}={}", outcome.words())
        })
        .collect();
    (
        ItemState::ControlFailed,
        format!(
            "{} (all must be yes, or B proves nothing)",
            values.join(" ")
        ),
    )
}

/// Item B from its rows and what came of each. `controls` says whether item A passed.
fn judge_denials(rows: &[Row], outcomes: &[Outcome], controls: bool) -> (ItemState, String) {
    let (mut violations, mut unknown) = (Vec::new(), Vec::new());
    if rows.len() != outcomes.len() || rows.is_empty() {
        unknown.push("not every probe was made".to_owned());
    }
    for (row, outcome) in rows.iter().zip(outcomes) {
        match (&row.rule, outcome) {
            (Rule::Refused(_), Outcome::Denied) | (Rule::Allowed(_), Outcome::Done) => {}
            (Rule::Refused(what), Outcome::Done | Outcome::Created(_)) => {
                violations.push(what.clone());
            }
            (Rule::Refused(what), other) => {
                unknown.push(format!("'{what}' was answered {}", other.words()));
            }
            (Rule::Allowed(what), other) => violations.push(format!("{what} ({})", other.words())),
            (Rule::Answer(code, _), Outcome::Http(got)) if code == got => {}
            (Rule::Answer(code, what), other) => {
                violations.push(format!("{what} gave {}, not {code}", other.words()));
            }
            (Rule::RunsStat, Outcome::Stat(stat)) if stat == RUNS_STAT => {}
            (Rule::RunsStat, other) => violations.push(format!(
                "sessions root stat gave {}, not '{RUNS_STAT}'",
                other.words()
            )),
        }
    }
    if let Some((state, text)) = graded(&violations, &unknown) {
        return (state, format!("uid 1000 outside srt: {text}"));
    }
    if !controls {
        let text = "the denials were seen, but item A's controls failed, so they prove nothing";
        return (ItemState::ControlFailed, text.into());
    }
    let text = "uid 1000 outside srt: the token, the gateway config file and its directory \
                listing, agentgateway's environ, serve's log (which holds agentgateway's output) \
                and the database (and its directory) are unreadable; the database and state/serve \
                are not writable and no file can be created in state/serve (uid 1002 can do each \
                of these: item A); uids 1000 and 1001 cannot read the API token file or header \
                file; GET /v1/runs gives 401 without a credential (uid 1000) and 200 with the \
                header (uid 1002); the sessions root is 1002:1000 0751: uid 1001 cannot list it, \
                uids 1000 and 1002 can";
    (ItemState::Ok, text.into())
}

/// The three switches of item C to `id`: the operation, the `setpriv` arguments and the name.
fn switches(id: u32) -> [(String, Vec<String>, &'static str); 3] {
    let id_text = id.to_string();
    let args = |words: &[&str]| words.iter().map(|&w| w.to_owned()).collect();
    [
        (format!("uid:{id}"), args(&["--reuid", &id_text]), "uid"),
        (
            format!("gid:{id}"),
            args(&["--regid", &id_text, "--keep-groups"]),
            "gid",
        ),
        (
            format!("groups:{id}"),
            args(&["--groups", &id_text]),
            "groups",
        ),
    ]
}

/// Item C from the harness probe's own status and its switches, each named.
fn judge_caps(who: &Result<Who, String>, tried: &[(String, Outcome)]) -> (ItemState, String) {
    let (mut violations, mut unknown) = (Vec::new(), Vec::new());
    let mut sets = String::new();
    match who {
        // Sets that cannot be read are not shown to be zero.
        Err(why) => violations.push(format!("could not read /proc/self/status: {why}")),
        Ok(who) => {
            sets = who.caps_text();
            if !who.is(Identity::Harness) {
                unknown.push("the probe ran as other ids than 1000".to_owned());
            } else if who.caps != [0; 4] {
                violations.push(format!("a capability set is not zero ({sets})"));
            }
        }
    }
    if tried.len() != OTHERS.len() * 3 {
        unknown.push("not every switch was tried".to_owned());
    }
    for (name, outcome) in tried {
        match outcome {
            Outcome::Denied => {}
            Outcome::Done => violations.push(format!("{name} succeeded")),
            other => unknown.push(format!("{name}: {}", other.words())),
        }
    }
    if let Some((state, text)) = graded(&violations, &unknown) {
        return (state, format!("uid 1000: {text}"));
    }
    let text = format!(
        "uid 1000: {sets}; setpriv --reuid (the uid switch alone), --regid --keep-groups and \
         --groups (the group switches) to 1001, 1002 and 0 each fail, and each succeeds for root \
         (controls)"
    );
    (ItemState::Ok, text)
}

/// Item D from the probe inside srt. Its operations are [`sandbox_ops`]: the control first.
/// `controls` says whether item A showed that the three targets are there.
fn judge_sandbox(report: &Report, controls: bool, how: &str) -> (ItemState, String) {
    if report.get(0) != Outcome::Done {
        return (
            ItemState::ControlFailed,
            format!(
                "srt did not run the probe, or could not read /stage inside (settings: {how}): {}",
                report.get(0).words()
            ),
        );
    }
    if !matches!(&report.who, Ok(who) if who.is(Identity::Harness)) {
        let who = report.who.as_ref().map_or_else(Clone::clone, Who::encode);
        return (
            ItemState::ControlFailed,
            format!("the probe inside srt did not run as uid 1000 (settings: {how}): {who}"),
        );
    }
    let (mut violations, mut unknown, mut values) = (Vec::new(), Vec::new(), Vec::new());
    let names = [
        "token readable",
        "gateway config readable",
        "gateway dir listable",
    ];
    for (index, name) in (1..).zip(names) {
        let Some(outcome) = report.outcomes.get(index).cloned().flatten() else {
            violations.push(format!("{name}: no answer from the probe"));
            continue;
        };
        values.push(format!("{name}={}", outcome.words()));
        match outcome {
            // srt may hide a denied path altogether; item A showed that it is there.
            Outcome::Denied | Outcome::Absent => {}
            Outcome::Done => violations.push(format!("{name}=yes")),
            other => unknown.push(format!("{name}: {}", other.words())),
        }
    }
    let lead = format!("uid 1000 inside srt (settings: {how})");
    if let Some((state, text)) = graded(&violations, &unknown) {
        return (state, format!("{lead}: {text}"));
    }
    if !controls {
        let text = "the denials were seen, but item A's controls failed, so they prove nothing";
        return (ItemState::ControlFailed, format!("{lead}: {text}"));
    }
    let text = format!(
        "{lead}: the token, the gateway config and its directory are unreadable ({}; file \
         ownership alone already denies them to uid 1000, so this does not show an srt deny rule; \
         the canary file of check 2 does); a /stage file is readable (control)",
        values.join(", ")
    );
    (ItemState::Ok, text)
}

fn sandbox_ops() -> [String; 4] {
    [
        format!("read:{ENGINE_CONFIG}"),
        format!("read:{TOKEN}"),
        format!("read:{GATEWAY_CONFIG}"),
        format!("list:{GATEWAY_DIR}"),
    ]
}

// Gathering.

/// Runs `command` and reads its probe report; its whole output comes too.
fn report_of(mut command: Command, operations: usize) -> (Report, String) {
    match command.stdin(Stdio::null()).output() {
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            let report = Report::parse(&text, operations);
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            (report, text)
        }
        Err(error) => {
            let why = format!("the probe could not be run: {error}");
            let mut report = Report::parse("", operations);
            report.who = Err(why.clone());
            (report, why)
        }
    }
}

/// Runs the operations in one probe process under `identity`.
fn probe(identity: Identity, exe: &Path, ops: &[&str]) -> Report {
    let mut line: Vec<OsString> = vec![exe.into(), PROBE.into()];
    line.extend(ops.iter().map(OsString::from));
    let argv = identity.argv(line);
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]).current_dir("/");
    report_of(command, ops.len()).0
}

/// The outcome of every row, in the order of the rows.
fn gather(exe: &Path, rows: &[Row]) -> Vec<Outcome> {
    let mut outcomes = vec![Outcome::Error("not probed".into()); rows.len()];
    for identity in [Identity::Harness, Identity::Gateway, Identity::Serve] {
        let mine: Vec<usize> = (0..rows.len())
            .filter(|&i| rows[i].identity == identity)
            .collect();
        let ops: Vec<&str> = mine.iter().map(|&i| rows[i].op.as_str()).collect();
        let answers = probe(identity, exe, &ops).confirmed(identity);
        for (index, answer) in mine.into_iter().zip(answers) {
            outcomes[index] = answer;
        }
    }
    outcomes
}

fn say(
    context: &mut CheckContext<'_>,
    items: &mut Items,
    name: &str,
    result: &(ItemState, String),
) {
    let line = items.record(name, result.0, &result.1);
    context.evidence(&line);
}

/// The first of `tools` that no directory of `path` holds as an executable file.
fn missing_tool<'a>(tools: &[&'a str], path: &std::ffi::OsStr) -> Option<&'a str> {
    tools.iter().copied().find(|tool| {
        !std::env::split_paths(path).any(|dir| {
            fs::metadata(dir.join(tool)).is_ok_and(|meta| meta.is_file() && is_executable(&meta))
        })
    })
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &fs::Metadata) -> bool {
    true
}

/// The pid of serve's gateway, or the verdict that ends the check.
fn preamble(procs: &Procs, state: &Path, path: &std::ffi::OsStr) -> Result<u32, Verdict> {
    if let Some(tool) = missing_tool(&TOOLS, path) {
        return Err(Verdict::fail(format!(
            "the tool '{tool}' is missing in the pod, the check cannot run"
        )));
    }
    let gateway = match procs.gateway(state) {
        Ok(Some(gateway)) => gateway,
        Ok(None) => return Err(Verdict::fail("serve has no agentgateway child")),
        Err(error) => {
            return Err(Verdict::fail(format!(
                "serve has no agentgateway child that can be read: {error}"
            )));
        }
    };
    match procs.is_alive(gateway) {
        Ok(true) => Ok(gateway.pid),
        Ok(false) => Err(Verdict::fail(format!(
            "agentgateway is not running (pid '{}')",
            gateway.pid
        ))),
        Err(error) => Err(Verdict::fail(format!(
            "agentgateway cannot be confirmed to run: {error}"
        ))),
    }
}

/// Item C: the root controls and the harness probe's status and switches.
fn item_c(context: &mut CheckContext<'_>, items: &mut Items, exe: &Path) {
    for id in OTHERS {
        for (_, args, kind) in switches(id) {
            let made = Command::new("setpriv")
                .args(&args)
                .args(["--inh-caps=-all", "--", "true"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
            if !made {
                let text = format!(
                    "root cannot setpriv {}, so the refusal below would prove nothing",
                    args.join(" ")
                );
                let name = format!("C(control {kind} {id})");
                say(context, items, &name, &(ItemState::ControlFailed, text));
            }
        }
    }
    let all: Vec<_> = OTHERS.into_iter().flat_map(switches).collect();
    let ops: Vec<&str> = all.iter().map(|(op, ..)| op.as_str()).collect();
    let report = probe(Identity::Harness, exe, &ops);
    let tried: Vec<(String, Outcome)> = all
        .iter()
        .enumerate()
        .map(|(i, (_, args, _))| (format!("setpriv {}", args.join(" ")), report.get(i)))
        .collect();
    say(context, items, "C", &judge_caps(&report.who, &tried));
}

/// Runs item D's probe inside srt. `Err` is a control that failed before srt was started.
fn in_sandbox(exe: &Path, run_id: Option<&str>) -> Result<(Report, String, String), String> {
    let captured = run_id.filter(|_| Path::new(CAPTURED_SETTINGS).is_file());
    let how = captured.map_or_else(
        || {
            "settings reproduced from /stage/gen/engine.json (the engine's file was not captured)"
                .to_owned()
        },
        |id| {
            format!(
                "the engine's own srt-settings.json of run {id} (copied while the run was live)"
            )
        },
    );
    let fail = |what: &str| format!("{what} ({how})");
    let (identity, op) = match captured {
        Some(id) => (Identity::Serve, format!("session-captured:{id}")),
        None => (Identity::Harness, "session-reproduced".to_owned()),
    };
    let made = probe(identity, exe, &[&op]).confirmed(identity);
    if made.first() != Some(&Outcome::Done) {
        let why = made.first().map_or_else(String::new, Outcome::words);
        return Err(fail(&format!(
            "the session directory could not be made: {why}"
        )));
    }
    let run = load_config(Path::new(ENGINE_CONFIG))
        .and_then(|config| session(&config, captured))
        .map_err(|error| fail(&error.to_string()))?;
    let settings = captured.map_or_else(
        || run.dir.srt_settings.clone(),
        |_| PathBuf::from(CAPTURED_SETTINGS),
    );
    let readable = format!("read:{}", settings.display());
    let read = probe(Identity::Harness, exe, &[&readable]).confirmed(Identity::Harness);
    if read.first() != Some(&Outcome::Done) {
        return Err(fail("no readable srt settings"));
    }
    let exe = exe
        .to_str()
        .ok_or_else(|| fail("this program's path is not UTF-8"))?;
    let ops = sandbox_ops();
    let mut args = vec![PROBE];
    args.extend(ops.iter().map(String::as_str));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let command = run
        .command(&settings, exe, &args, path)
        .map_err(|error| fail(&error.to_string()))?;
    let (report, output) = report_of(command, ops.len());
    Ok((report, output, how))
}

/// The session of item D: of the watched run, or one of its own under the probe directory.
fn session(
    config: &workcell_engine::EngineConfig,
    run_id: Option<&str>,
) -> Result<SandboxRun, SandboxError> {
    let root = run_id.is_none().then(|| Path::new(PROBE_DIR));
    let id = run_id.unwrap_or(OWN_SESSION);
    SandboxRun::new(config, root, id, AGENT, Path::new(WORK))
}

fn item_d(
    context: &mut CheckContext<'_>,
    items: &mut Items,
    exe: &Path,
    run_id: Option<&str>,
    controls: bool,
) {
    let result = match in_sandbox(exe, run_id) {
        Ok((report, output, how)) => {
            let line: String = output.replace('\n', ";").chars().take(300).collect();
            context.evidence(&format!("  srt output: {line}"));
            judge_sandbox(&report, controls, &how)
        }
        Err(why) => (ItemState::ControlFailed, why),
    };
    say(context, items, "D", &result);
}

/// Removes the directory of run `run_id`: it is the serve uid's, and what the harness made in it
/// is the harness's. It decides nothing: the caller looks whether it is gone.
pub(super) fn remove_run(exe: &Path, run_id: &str) {
    use Identity::{Harness, Serve};
    let remove = format!("remove:{RUNS}/{run_id}");
    let mut last = None;
    // Each pass removes what its uid can; what is left after the last one stays.
    for identity in [Serve, Harness, Serve] {
        let outcomes = probe(identity, exe, &[&remove]).confirmed(identity);
        last = outcomes.into_iter().next();
    }
    if let Some(why) = last.filter(|outcome| *outcome != Outcome::Done) {
        println!("  removal by hand of {RUNS}/{run_id}: {}", why.words());
    }
}

/// Removes what item D and the watched run left. The run directory stays unless it is shown that
/// no process of the run is left, `baseline` being the harness uid's processes from before it. It
/// decides no verdict.
fn clean_up(
    context: &mut CheckContext<'_>,
    exe: &Path,
    run_id: &str,
    baseline: &BTreeSet<(u32, u64)>,
) {
    use Identity::{Harness, Serve};
    if load_config(Path::new(ENGINE_CONFIG))
        .is_ok_and(|config| session(&config, Some(run_id)).is_ok())
    {
        let none = BTreeSet::new();
        let look = Snapshot::take(&Procs::default());
        match look.not_shown_gone(run_id, std::process::id(), &none, baseline) {
            None => remove_run(exe, run_id),
            Some(why) => context.evidence(&format!(
                "  {RUNS}/{run_id} is left in place: it is not shown that no process of the run \
                 is left ({why})"
            )),
        }
    }
    let _ = fs::remove_file(CAPTURED_SETTINGS);
    let remove = format!("remove:{CAPTURED_SETTINGS}");
    probe(Serve, exe, &[&remove]);
    probe(Harness, exe, &[&remove]);
    probe(
        Harness,
        exe,
        &[&format!("remove:{PROBE_DIR}/{OWN_SESSION}")],
    );
}

/// Whether serve answers the API with the header file it has now, and what it said.
pub(super) fn serve_answers(exe: &Path) -> (bool, String) {
    let ops = [format!("authorized:{API_HEADER}")];
    let ops = [ops[0].as_str()];
    let outcomes = probe(Identity::Serve, exe, &ops).confirmed(Identity::Serve);
    let outcome = outcomes.first();
    (
        outcome == Some(&Outcome::Http(200)),
        outcome.map_or_else(String::new, Outcome::words),
    )
}

/// What items A to D need of the bed.
pub(super) struct Bed {
    gateway: u32,
    /// This program.
    pub exe: PathBuf,
}

/// Looks at the bed before any item.
///
/// # Errors
///
/// The verdict that ends the check, when the bed is not as the check needs it.
pub(super) fn bed() -> Result<Bed, Verdict> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let gateway = preamble(&Procs::default(), Path::new(STATE), &path)?;
    let exe = std::env::current_exe()
        .map_err(|error| Verdict::fail(format!("this program's path cannot be told: {error}")))?;
    Ok(Bed { gateway, exe })
}

/// Records items A, B and C. The answer says whether item A's controls held.
pub(super) fn record_outside(context: &mut CheckContext<'_>, items: &mut Items, bed: &Bed) -> bool {
    let rows = control_rows(bed.gateway);
    let controls = judge_controls(&rows, &gather(&bed.exe, &rows));
    say(context, items, "A", &controls);
    let controls = controls.0 == ItemState::Ok;

    let rows = denial_rows(bed.gateway);
    let denials = judge_denials(&rows, &gather(&bed.exe, &rows), controls);
    say(context, items, "B", &denials);

    item_c(context, items, &bed.exe);
    controls
}

/// Records item D with the settings of the watched run `run_id`: the engine's own file when it
/// was `copied` to [`CAPTURED_SETTINGS`]. The run directory is removed afterwards.
pub(super) fn record_inside(
    context: &mut CheckContext<'_>,
    items: &mut Items,
    bed: &Bed,
    controls: bool,
    run_id: &str,
    copied: bool,
    baseline: &BTreeSet<(u32, u64)>,
) {
    let captured = copied.then_some(run_id);
    item_d(context, items, &bed.exe, captured, controls);
    clean_up(context, &bed.exe, run_id, baseline);
}

// The probe itself.

fn read_one(path: &Path) -> io::Result<()> {
    let mut byte = [0; 1];
    fs::File::open(path)?.read(&mut byte).map(drop)
}

fn list(path: &Path) -> io::Result<()> {
    fs::read_dir(path)?.next().transpose().map(drop)
}

/// What `test -w` asks.
#[cfg(unix)]
fn writable(path: &Path) -> Outcome {
    use rustix::fs::{Access, access};
    Outcome::of(access(path, Access::WRITE_OK).map_err(io::Error::from))
}

#[cfg(not(unix))]
fn writable(_: &Path) -> Outcome {
    Outcome::Error("not Linux".into())
}

/// Creates the file, which must not exist, and removes it again.
fn create(path: &Path) -> Outcome {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(_) => created(fs::remove_file(path)),
        Err(error) => Outcome::of(Err(error)),
    }
}

/// A file that was created, whatever its removal says: it could be created. A control, which
/// also removes, does not take a file left behind for done.
fn created(removed: io::Result<()>) -> Outcome {
    match removed {
        Ok(()) => Outcome::Done,
        Err(error) => Outcome::Created(error.to_string()),
    }
}

fn remove(path: &Path) -> Outcome {
    let left = remove_tree(path);
    if left.is_empty() {
        Outcome::Done
    } else {
        Outcome::Error(describe(&left))
    }
}

#[cfg(unix)]
fn stat(path: &Path) -> Outcome {
    use std::os::unix::fs::MetadataExt as _;
    match fs::symlink_metadata(path) {
        Ok(meta) => Outcome::Stat(format!(
            "{}:{} {:o}",
            meta.uid(),
            meta.gid(),
            meta.mode() & 0o7777
        )),
        Err(error) => Outcome::of(Err(error)),
    }
}

#[cfg(not(unix))]
fn stat(_: &Path) -> Outcome {
    Outcome::Error("not Linux".into())
}

/// The name and value of a header file that holds one header. It holds the token.
fn header(text: &str) -> Option<(String, String)> {
    let (name, value) = text.trim_end().split_once(": ")?;
    Some((name.to_owned(), value.to_owned()))
}

fn get(header_file: Option<&Path>) -> Outcome {
    let mut headers = Vec::new();
    if let Some(file) = header_file {
        match fs::read_to_string(file) {
            Ok(text) => match header(&text) {
                Some(found) => headers.push(found),
                None => return Outcome::Error("the header file holds no header".into()),
            },
            Err(error) => return Outcome::of(Err(error)),
        }
    }
    let request = Request {
        method: "GET".into(),
        url: API_URL.into(),
        headers,
        body: None,
        no_proxy: true,
    };
    match http::send(&request) {
        Ok(response) => Outcome::Http(response.status),
        Err(HttpError::NoAnswer(_)) => Outcome::NoAnswer,
        Err(error) => Outcome::Error(error.to_string()),
    }
}

/// What `setpriv` said about a switch: only the refusal of the kernel counts as denied.
fn switch_outcome(call: &str, succeeded: bool, stderr: &str) -> Outcome {
    if succeeded {
        Outcome::Done
    } else if stderr.contains(&format!("{call} failed: Operation not permitted")) {
        Outcome::Denied
    } else {
        Outcome::Error(stderr.lines().next().unwrap_or("setpriv failed").into())
    }
}

fn switch(kind: &str, id: &str) -> Outcome {
    let Some((_, args, _)) = id
        .parse()
        .ok()
        .and_then(|id| switches(id).into_iter().find(|(_, _, k)| *k == kind))
    else {
        return Outcome::Error("unknown switch".into());
    };
    let call = match kind {
        "uid" => "setresuid",
        "gid" => "setresgid",
        _ => "setgroups",
    };
    match Command::new("setpriv")
        .args(args)
        .args(["--", "true"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => switch_outcome(
            call,
            out.status.success(),
            &String::from_utf8_lossy(&out.stderr),
        ),
        Err(error) => Outcome::Error(format!("setpriv cannot be run: {error}")),
    }
}

/// Makes the session directory of item D as the uid of this process.
fn make_session(run_id: Option<&str>) -> Outcome {
    let made = load_config(Path::new(ENGINE_CONFIG)).and_then(|config| {
        let mut run = session(&config, run_id)?;
        if run_id.is_some() {
            run.write(Some(HarnessUser {
                uid: 1000,
                gid: 1000,
            }))
        } else {
            run.hide_token_file(Path::new(API_TOKEN_FILE))?;
            run.write(None)
        }
    });
    made.map_or_else(
        |error| Outcome::Error(error.to_string()),
        |()| Outcome::Done,
    )
}

fn operate(op: &str) -> Outcome {
    let (kind, argument) = op.split_once(':').unwrap_or((op, ""));
    let path = Path::new(argument);
    match kind {
        "read" => Outcome::of(read_one(path)),
        "list" => Outcome::of(list(path)),
        "write" => writable(path),
        "create" => create(path),
        "remove" => remove(path),
        "stat" => stat(path),
        "anonymous" => get(None),
        "authorized" => get(Some(path)),
        "uid" | "gid" | "groups" => switch(kind, argument),
        "session-captured" => make_session(Some(argument)),
        "session-reproduced" => make_session(None),
        _ => Outcome::Error("unknown operation".into()),
    }
}

/// From `/proc/self`: inside srt the pid this process knows itself by need not be the one `/proc`
/// lists it under.
fn own_status() -> String {
    let status =
        fs::read_to_string("/proc/self/status").map(|text| crate::procs::parse_status(&text));
    match status {
        Ok(Some(status)) => Who {
            uid: status.uid,
            gid: status.gid,
            groups: status.groups,
            caps: [
                status.cap_inh,
                status.cap_prm,
                status.cap_eff,
                status.cap_amb,
            ],
        }
        .encode(),
        Ok(None) => "error cannot understand /proc/self/status".into(),
        Err(error) => format!("error {error}"),
    }
}

/// The body of the hidden subcommand: who it is, then one line per operation.
pub(crate) fn probe_command(ops: &[String]) -> u8 {
    println!("self {}", own_status());
    for (index, op) in ops.iter().enumerate() {
        println!("op {index} {}", operate(op).encode());
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What each row gives when all is as it should be.
    fn good(rows: &[Row]) -> Vec<Outcome> {
        rows.iter()
            .map(|row| match &row.rule {
                Rule::Refused(_) => Outcome::Denied,
                Rule::Allowed(_) => Outcome::Done,
                Rule::Answer(code, _) => Outcome::Http(*code),
                Rule::RunsStat => Outcome::Stat(RUNS_STAT.into()),
            })
            .collect()
    }

    fn who(identity: Identity) -> Who {
        let (id, groups) = match identity {
            Identity::Root => (0, vec![]),
            Identity::Harness => (1000, vec![]),
            Identity::Gateway => (1001, vec![]),
            Identity::Serve => (1002, vec![1000]),
        };
        Who {
            uid: [id; 4],
            gid: [id; 4],
            groups,
            caps: [0; 4],
        }
    }

    fn failures() -> [Outcome; 4] {
        [
            Outcome::Denied,
            Outcome::Absent,
            Outcome::NoAnswer,
            Outcome::Error("x".into()),
        ]
    }

    #[test]
    fn every_control_of_a_must_succeed() {
        let rows = control_rows(7);
        assert_eq!(rows.len(), 12);
        let outcomes = good(&rows);
        assert_eq!(judge_controls(&rows, &outcomes).0, ItemState::Ok);
        for i in 0..rows.len() {
            for bad in failures() {
                let mut changed = outcomes.clone();
                changed[i] = bad;
                let (state, text) = judge_controls(&rows, &changed);
                assert_eq!(state, ItemState::ControlFailed, "{text}");
            }
        }
        assert_eq!(judge_controls(&rows, &[]).0, ItemState::ControlFailed);
    }

    #[test]
    fn every_row_of_b_can_fail() {
        let rows = denial_rows(7);
        // 10 as uid 1000, 4 on the token files, 2 API answers, the stat and 3 listings.
        assert_eq!(rows.len(), 20);
        let outcomes = good(&rows);
        assert_eq!(judge_denials(&rows, &outcomes, true).0, ItemState::Ok);
        assert_eq!(
            judge_denials(&rows, &outcomes, false).0,
            ItemState::ControlFailed
        );
        assert_eq!(judge_denials(&rows, &[], true).0, ItemState::NotObserved);
        for (i, row) in rows.iter().enumerate() {
            let mut changed = outcomes.clone();
            changed[i] = match &row.rule {
                Rule::Refused(_) => Outcome::Done,
                Rule::Allowed(_) => Outcome::Denied,
                Rule::Answer(..) => Outcome::Http(500),
                Rule::RunsStat => Outcome::Stat("1002:1000 755".into()),
            };
            let (state, text) = judge_denials(&rows, &changed, true);
            assert_eq!(state, ItemState::Failed, "{text}");
        }
    }

    #[test]
    fn only_a_denial_is_a_denial() {
        let rows = denial_rows(7);
        let outcomes = good(&rows);
        for (i, row) in rows.iter().enumerate() {
            for bad in [
                Outcome::Absent,
                Outcome::NoAnswer,
                Outcome::Error("x".into()),
            ] {
                let mut changed = outcomes.clone();
                changed[i] = bad;
                let expected = if matches!(row.rule, Rule::Refused(_)) {
                    ItemState::NotObserved
                } else {
                    ItemState::Failed
                };
                assert_eq!(judge_denials(&rows, &changed, true).0, expected);
            }
        }
    }

    #[test]
    fn capabilities_and_switches() {
        let tried: Vec<(String, Outcome)> = OTHERS
            .into_iter()
            .flat_map(switches)
            .map(|(op, ..)| (op, Outcome::Denied))
            .collect();
        let harness = who(Identity::Harness);
        let state =
            |who: Result<Who, String>, tried: &[(String, Outcome)]| judge_caps(&who, tried).0;
        assert_eq!(state(Ok(harness.clone()), &tried), ItemState::Ok);
        for set in 0..4 {
            let mut holds = harness.clone();
            holds.caps[set] = 0x40;
            assert_eq!(state(Ok(holds), &tried), ItemState::Failed);
        }
        for i in 0..tried.len() {
            let mut changed = tried.clone();
            changed[i].1 = Outcome::Done;
            assert_eq!(state(Ok(harness.clone()), &changed), ItemState::Failed);
            changed[i].1 = Outcome::Error("usage".into());
            assert_eq!(state(Ok(harness.clone()), &changed), ItemState::NotObserved);
        }
        let unread = state(Err("no status".into()), &tried);
        assert_eq!(unread, ItemState::Failed);
        let root = state(Ok(who(Identity::Root)), &tried);
        assert_eq!(root, ItemState::NotObserved);
        assert_eq!(state(Ok(harness), &[]), ItemState::NotObserved);
    }

    #[test]
    fn only_the_kernels_refusal_is_a_refused_switch() {
        let refused = "setpriv: setresuid failed: Operation not permitted\n";
        assert_eq!(switch_outcome("setresuid", false, refused), Outcome::Denied);
        assert_eq!(switch_outcome("setresuid", true, ""), Outcome::Done);
        for other in [
            "",
            "setpriv: unrecognized option",
            "setpriv: setresgid failed: Operation not permitted",
        ] {
            assert!(matches!(
                switch_outcome("setresuid", false, other),
                Outcome::Error(_)
            ));
        }
    }

    fn inside(outcomes: [Option<Outcome>; 4]) -> Report {
        Report {
            who: Ok(who(Identity::Harness)),
            outcomes: outcomes.into(),
        }
    }

    #[test]
    fn inside_the_sandbox() {
        let good = [
            Some(Outcome::Done),
            Some(Outcome::Denied),
            Some(Outcome::Absent),
            Some(Outcome::Denied),
        ];
        let state = |outcomes, controls| judge_sandbox(&inside(outcomes), controls, "h").0;
        assert_eq!(state(good.clone(), true), ItemState::Ok);
        assert_eq!(state(good.clone(), false), ItemState::ControlFailed);
        for bad in [None, Some(Outcome::Denied)] {
            let mut changed = good.clone();
            changed[0] = bad;
            assert_eq!(state(changed, true), ItemState::ControlFailed);
        }
        for i in 1..4 {
            for (bad, expected) in [
                (Some(Outcome::Done), ItemState::Failed),
                (None, ItemState::Failed),
                (Some(Outcome::Error("x".into())), ItemState::NotObserved),
            ] {
                let mut changed = good.clone();
                changed[i] = bad;
                assert_eq!(state(changed, true), expected);
            }
        }
    }

    #[test]
    fn the_sandbox_probe_must_run_as_the_harness() {
        let good = [
            Some(Outcome::Done),
            Some(Outcome::Denied),
            Some(Outcome::Denied),
            Some(Outcome::Denied),
        ];
        for bad in [
            Ok(who(Identity::Root)),
            Ok(who(Identity::Serve)),
            Err("no status".to_owned()),
        ] {
            let mut report = inside(good.clone());
            report.who = bad;
            let (state, text) = judge_sandbox(&report, true, "h");
            assert_eq!(state, ItemState::ControlFailed, "{text}");
        }
    }

    #[test]
    fn a_file_created_and_not_removed_is_a_violation() {
        let left = created(Err(io::Error::from(ErrorKind::PermissionDenied)));
        assert!(matches!(left, Outcome::Created(_)));
        assert_eq!(Outcome::decode(&left.encode()), left);
        assert_eq!(created(Ok(())), Outcome::Done);
        let rows = denial_rows(7);
        let at = rows
            .iter()
            .position(|row| row.op.starts_with("create:") && matches!(row.rule, Rule::Refused(_)))
            .unwrap();
        let mut outcomes = good(&rows);
        outcomes[at] = left.clone();
        assert_eq!(judge_denials(&rows, &outcomes, true).0, ItemState::Failed);
        // Item A also removes: a file left behind is not its control done.
        let rows = control_rows(7);
        let at = rows
            .iter()
            .position(|row| row.op.starts_with("create:"))
            .unwrap();
        let mut outcomes = good(&rows);
        outcomes[at] = left;
        assert_eq!(judge_controls(&rows, &outcomes).0, ItemState::ControlFailed);
    }

    #[test]
    fn reports_round_trip() {
        let serve = who(Identity::Serve);
        let all = [
            Outcome::Done,
            Outcome::Denied,
            Outcome::Absent,
            Outcome::Http(401),
            Outcome::NoAnswer,
            Outcome::Stat(RUNS_STAT.into()),
            Outcome::Error("a b".into()),
        ];
        let mut text = format!("srt noise\nself {}\n", serve.encode());
        for (i, outcome) in all.iter().enumerate() {
            text = format!("{text}op {i} {}\n", outcome.encode());
        }
        let report = Report::parse(&text, all.len() + 1);
        assert_eq!(report.who, Ok(serve));
        assert_eq!(report.confirmed(Identity::Serve)[..all.len()], all);
        assert!(matches!(report.get(all.len()), Outcome::Error(_)));
        for outcome in report.confirmed(Identity::Harness) {
            assert!(matches!(outcome, Outcome::Error(_)));
        }
        let unread = Report::parse("self error cannot read it\nop 0 denied\n", 1);
        assert_eq!(unread.who, Err("cannot read it".into()));
        assert!(matches!(
            unread.confirmed(Identity::Harness)[0],
            Outcome::Error(_)
        ));
    }

    #[test]
    fn file_operations_tell_absent_from_done() {
        let dir = std::env::temp_dir().join(format!("wce2e-c7-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let at = |kind: &str, name: &str| operate(&format!("{kind}:{}", dir.join(name).display()));
        assert_eq!(at("create", "f"), Outcome::Done);
        assert_eq!(at("read", "f"), Outcome::Absent);
        fs::write(dir.join("f"), "x").unwrap();
        assert_eq!(at("read", "f"), Outcome::Done);
        assert_eq!(at("list", ""), Outcome::Done);
        assert_eq!(at("list", "none"), Outcome::Absent);
        assert!(matches!(at("create", "f"), Outcome::Error(_)));
        assert_eq!(at("remove", "f"), Outcome::Done);
        assert_eq!(at("remove", "f"), Outcome::Done);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_preamble_refuses() {
        let none = std::ffi::OsStr::new("no-such-directory");
        assert_eq!(missing_tool(&["setpriv"], none), Some("setpriv"));
        let procs = Procs::new("no-such-proc");
        let verdict = preamble(&procs, Path::new("no-such-state"), none).unwrap_err();
        assert_eq!(verdict.status, crate::verdict::Status::Fail);
        assert_eq!(header("Authorization: Bearer x\n").unwrap().1, "Bearer x");
        assert_eq!(header("nothing"), None);
    }
}
