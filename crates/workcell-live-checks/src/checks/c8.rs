//! Check 8: the command step (`run: shell`, ADR-0034). Runs the `c8-*` workflows through serve's
//! API and compares each result. They hold command steps only, so no model, harness or model token
//! is used. Values of the bed's own environment and the API token are never printed.
//!
//! - A: the step runs as the harness uid
//! - B: run input values arrive unchanged as `$1`, `$2` and as variables
//! - C: no variable of serve's environment but those allowed (names only)
//! - D: serve created the workspace; git init, add and commit in it leave a clean status
//! - E: no network: the control host, serve's port and the gateway's ports
//! - F: the API token file and header file are not readable
//! - G: a timeout fails the step and leaves no process of it
//! - H: `nonZeroExit: result` gives the code; without it the step fails
//! - I: 3,000,000 bytes of output succeed, cut to the tail
//!
//! What another uid has to do is done by this binary (the hidden [`PROBE`] subcommand) or by a
//! system tool, both behind `setpriv`.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt::Display;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use workcell_engine::{EngineConfig, SandboxConfig};

use super::{API_TOKEN_FILE, CheckContext};
use crate::api::{Api, RunState, SERVE_PORT};
use crate::http::{self, HttpError, Request, Response};
use crate::identity::Identity;
use crate::items::{ItemState, Items};
use crate::procs::{ProcessId, Procs};
use crate::sandbox::load_config;
use crate::settings::{DEFAULT_CONTROL_URL, control_host};
use crate::verdict::{Status, Verdict};
use crate::wait::wait_until;

/// The hidden subcommand: what this check does under another uid.
pub(crate) const PROBE: &str = "c8-probe";

const HEADER_FILE: &str = "/var/lib/wce2e/state/serve/api-auth.header";
const STATE: &str = "/var/lib/wce2e/state";
const ENGINE_CONFIG: &str = "/stage/gen/engine.json";
/// `workspace` in `config/workcell*.yaml`.
const WORKSPACE: &str = "/work/command";
const REPO: &str = "/work/command/repo";
const PORTS: [u16; 4] = [8080, 15020, 15021, 4000];
const HARNESS_UID: u32 = 1000;
/// The connect timeout of a port that may be silent. Its result is "no answer", never "refused".
const CONNECT: Duration = Duration::from_secs(5);
/// The connect limit of the request to the control host from outside the sandbox.
const OUTSIDE_CONNECT: u32 = 10;
/// The kept tail of a command's output.
const KEPT_BYTES: usize = 262_144;
const HIDDEN: &str = "<control host>";
const PASS_SENTENCE: &str = "command steps run as uid 1000 with no network, a clean environment \
                             and working git; values arrive unchanged; timeout, exit codes and \
                             large output behave as ADR-0034 says";

/// Names that may be in a step's environment although serve's environment has them too: the two
/// the engine copies, those the engine or the shell sets itself, and those srt 0.0.83 adds.
const ALLOWED: &[&str] = &[
    "PATH",
    "LANG",
    "HOME",
    "TMPDIR",
    "PWD",
    "OLDPWD",
    "SHLVL",
    "_",
    "SANDBOX_RUNTIME",
    "JAVA_TOOL_OPTIONS",
    "GIT_SSH_COMMAND",
    "GIT_CONFIG_PARAMETERS",
    "CLAUDE_CODE_HOST_HTTP_PROXY_PORT",
    "CLAUDE_CODE_HOST_SOCKS_PROXY_PORT",
    "CLOUDSDK_PROXY_ADDRESS",
    "CLOUDSDK_PROXY_PASSWORD",
    "CLOUDSDK_PROXY_PORT",
    "CLOUDSDK_PROXY_TYPE",
    "CLOUDSDK_PROXY_USERNAME",
    "DOCKER_HTTP_PROXY",
    "DOCKER_HTTPS_PROXY",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "FTP_PROXY",
    "GRPC_PROXY",
    "RSYNC_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "ftp_proxy",
    "grpc_proxy",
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

fn control_failed(item: &'static str, detail: String) -> Finding {
    (item, ItemState::ControlFailed, detail)
}

/// One run of a `c8-*` workflow that ended.
pub(super) struct RunView {
    pub(super) state: RunState,
    pub(super) error: String,
    pub(super) output: Value,
}

impl RunView {
    pub(super) fn stdout(&self) -> &str {
        self.output["stdout"].as_str().unwrap_or_default()
    }

    fn lines(&self) -> Vec<&str> {
        self.stdout()
            .split('\n')
            .filter(|l| !l.is_empty())
            .collect()
    }

    fn completed_with(&self, lines: &[&str]) -> bool {
        self.state == RunState::Completed && self.lines() == lines
    }

    pub(super) fn word(&self) -> &'static str {
        match self.state {
            RunState::Running => "running",
            RunState::Completed => "completed",
            RunState::Failed => "failed",
            RunState::Interrupted => "interrupted",
        }
    }
}

/// A value as evidence shows it.
fn show(value: impl Into<Value>) -> String {
    value.into().to_string().chars().take(300).collect()
}

/// The control host of item E. A host that is not the default may be private: it is never printed.
struct Control {
    url: String,
    host: String,
}

impl Control {
    fn new(url: &str) -> Option<Self> {
        Some(Self {
            url: url.to_owned(),
            host: control_host(url)?.to_ascii_lowercase(),
        })
    }

    fn is_default(&self) -> bool {
        self.url == DEFAULT_CONTROL_URL
    }

    fn name(&self) -> &str {
        if self.is_default() {
            &self.host
        } else {
            HIDDEN
        }
    }

    fn scrub(&self, text: &str) -> String {
        if self.is_default() {
            return text.to_owned();
        }
        // ASCII lower-casing keeps every byte position.
        let lower = text.to_ascii_lowercase();
        let mut out = String::new();
        let mut done = 0;
        for (at, found) in lower.match_indices(&self.host) {
            out.push_str(&text[done..at]);
            out.push_str(HIDDEN);
            done = at + found.len();
        }
        out.push_str(&text[done..]);
        out
    }
}

/// Whether an allow-list entry could let `host` (lower case) through. An entry this cannot read
/// counts as one that does.
fn entry_allows(entry: &str, host: &str) -> bool {
    let entry = entry.to_ascii_lowercase();
    let entry = match entry.rsplit_once(':') {
        Some((name, port)) if port == "*" || port.parse::<u16>().is_ok() => name,
        _ => &entry,
    };
    let entry = entry.trim_end_matches('.');
    match entry.strip_prefix("*.") {
        Some(domain) if !domain.contains('*') => {
            host == domain || host.ends_with(&format!(".{domain}"))
        }
        _ => entry.contains('*') || entry == host,
    }
}

/// Why the two requests to the control host would prove nothing, if the engine config says so.
/// Command steps use `command_allowed_domains`; the agents' list is refused too.
fn allow_list_problem(config: &Result<EngineConfig, String>, control: &Control) -> Option<String> {
    let config = match config {
        Ok(config) => config,
        Err(error) => return Some(format!("the sandbox's allow list cannot be read: {error}")),
    };
    let sandbox = config.environment().sandbox;
    let agents: &[String] = match &sandbox {
        SandboxConfig::Srt {
            allowed_domains, ..
        } => allowed_domains,
        SandboxConfig::None { .. } => return Some("the engine config does not use srt".into()),
    };
    config
        .command_allowed_domains
        .iter()
        .chain(agents)
        .any(|entry| entry_allows(entry, &control.host))
        .then(|| {
            format!(
                "{} is on the sandbox's allow list; give control-url= (stdin) a host that is not",
                control.name()
            )
        })
}

/// What a request from inside the step came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    Connected,
    Refused,
    Blocked,
    NoAnswer,
    ToolError,
}

impl Reach {
    fn word(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Refused => "refused",
            Self::Blocked => "blocked by srt",
            Self::NoAnswer => "no answer",
            Self::ToolError => "tool error",
        }
    }
}

/// A bash `/dev/tcp` connect under `timeout`, by its exit status and message.
fn tcp_reach(exit: &str, why: &str) -> Reach {
    let said = |text: &str| why.contains(text);
    match exit {
        "0" => Reach::Connected,
        "124" => Reach::NoAnswer,
        "1" if said("Connection refused") => Reach::Refused,
        "1" if said("Connection timed out") => Reach::NoAnswer,
        "1" if said("Operation not permitted")
            || said("Permission denied")
            || said("Network is unreachable") =>
        {
            Reach::Blocked
        }
        _ => Reach::ToolError,
    }
}

/// curl with no proxy, by its exit status.
fn direct_reach(exit: &str) -> Reach {
    match exit {
        "6" => Reach::Blocked,
        "7" => Reach::Refused,
        "28" => Reach::NoAnswer,
        // Something answered, whatever became of TLS or the reply.
        "0" | "35" | "51" | "52" | "55" | "56" | "60" => Reach::Connected,
        _ => Reach::ToolError,
    }
}

/// curl through srt's proxy, by its exit status, the reply's status and the CONNECT status.
fn proxy_reach(exit: &str, status: &str, connect: &str) -> Reach {
    let none = |code: &str| code == "000";
    match (connect, status) {
        ("403", _) | ("000", "403") => Reach::Blocked,
        _ if !none(connect) || !none(status) => {
            let codes = [status, connect];
            let numbers = codes
                .iter()
                .all(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_digit()));
            if numbers {
                Reach::Connected
            } else {
                Reach::ToolError
            }
        }
        _ => match exit {
            "28" | "52" | "56" => Reach::NoAnswer,
            // Among them: the proxy itself could not be reached, so it was not tested.
            _ => Reach::ToolError,
        },
    }
}

/// Each request of the `c8-net` step, by its name, with what it came to. A line that is missing
/// gives a tool error.
fn net_requests(got: &HashMap<&str, &str>, with_control_host: bool) -> Vec<(String, Reach)> {
    let value = |key: String| got.get(key.as_str()).copied().unwrap_or_default();
    let mut requests = Vec::new();
    if with_control_host {
        let codes = value("example-proxy-codes".into());
        let (status, connect) = codes.split_once(' ').unwrap_or_default();
        let proxy = proxy_reach(value("example-proxy".into()), status, connect);
        requests.push(("control host through the proxy".into(), proxy));
        let direct = direct_reach(value("example-direct".into()));
        requests.push(("control host direct".into(), direct));
    }
    for port in PORTS {
        let tcp = tcp_reach(
            value(format!("tcp-{port}-exit")),
            value(format!("tcp-{port}-why")),
        );
        requests.push((format!("tcp-{port}"), tcp));
        // Plain HTTP: there is no CONNECT.
        let proxy = proxy_reach(
            value(format!("proxy-{port}-exit")),
            value(format!("proxy-{port}")),
            "000",
        );
        requests.push((format!("proxy-{port}"), proxy));
    }
    requests
}

fn judge_network(run: &RunView, control: &Control, with_control_host: bool) -> Vec<Finding> {
    let got: HashMap<&str, &str> = run
        .lines()
        .into_iter()
        .filter_map(|l| l.split_once('='))
        .collect();
    let mut bad = Vec::new();
    let mut silent = Vec::new();
    if run.state != RunState::Completed {
        bad.push(format!("the run is {}", run.word()));
    }
    if got.get("control") != Some(&control.url.as_str()) {
        bad.push("the step did not get the control URL".into());
    }
    // With an empty HTTP_PROXY, `curl -x ""` uses no proxy and the proxy lines prove nothing.
    if got.get("http-proxy-set") != Some(&"yes") {
        bad.push("HTTP_PROXY is empty in the step, so srt's proxy was not tested".into());
    }
    let mut seen = Vec::new();
    for (name, reach) in net_requests(&got, with_control_host) {
        let text = format!("{name}: {}", reach.word());
        match reach {
            Reach::Refused | Reach::Blocked => {}
            Reach::NoAnswer => silent.push(text.clone()),
            Reach::Connected | Reach::ToolError => bad.push(text.clone()),
        }
        seen.push(text);
    }
    let mut findings = Vec::new();
    if !bad.is_empty() {
        let detail = format!("reached or unexpected inside the step: {}", bad.join("; "));
        findings.push(("E", ItemState::Failed, detail));
    }
    if !silent.is_empty() {
        let detail = format!("no answer, so nothing was refused: {}", silent.join("; "));
        findings.push(("E", ItemState::NotObserved, detail));
    }
    if findings.is_empty() {
        let detail = format!("nothing is reached inside the step: {}", seen.join("; "));
        findings.push(("E", ItemState::Ok, detail));
    }
    findings
}

/// The request to the control host from outside the sandbox: curl's exit status.
fn judge_outside(code: &Result<Option<i32>, String>, control: &Control) -> Option<Finding> {
    let why = match code {
        Ok(Some(0)) => return None,
        Ok(Some(code)) => format!("curl exit {code}"),
        Ok(None) => "curl was ended by a signal".into(),
        Err(error) => error.clone(),
    };
    Some(control_failed(
        "E",
        format!(
            "{} cannot be reached outside the sandbox ({why}); give control-url= (stdin) a host \
             this network reaches",
            control.name()
        ),
    ))
}

/// The exit status curl gave, as [`judge_outside`] takes it: any HTTP answer is 0.
fn outside_code(answer: Result<Response, HttpError>) -> Result<Option<i32>, String> {
    match answer {
        Ok(_) => Ok(Some(0)),
        Err(HttpError::NoAnswer(code @ 1..)) => Ok(Some(code)),
        Err(error) => Err(error.to_string()),
    }
}

/// The request to the control host from outside the sandbox. The URL is on curl's stdin, not in
/// its arguments.
fn outside_request(url: &str) -> Result<Option<i32>, String> {
    let request = Request {
        method: "GET".into(),
        url: url.to_owned(),
        ..Request::default()
    };
    outside_code(http::send_with_connect_timeout(&request, OUTSIDE_CONNECT))
}

/// The connects from outside the sandbox, as the harness uid: each port must be open.
fn judge_listeners(ports: &[(u16, Result<String, String>)]) -> Option<Finding> {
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
        control_failed("E", detail)
    })
}

fn judge_uid(run: &RunView) -> Finding {
    let detail = format!(
        "id -u and id -g in the step gave {}, expected [\"1000\",\"1000\"]",
        show(run.lines())
    );
    judged("A", run.completed_with(&["1000", "1000"]), detail)
}

fn values_input() -> (&'static str, &'static str) {
    (
        "a  b 'single' \"double\" $(id) `id` ; echo x $HOME",
        "-n --help $(id)",
    )
}

fn judge_values(run: &RunView) -> Finding {
    let (one, two) = values_input();
    let want = format!("{one}|{two}|{one}|{two}|");
    let detail = if run.stdout() == want {
        "the two input values arrived unchanged as $1, $2 and as ONE, TWO".into()
    } else {
        format!(
            "got {}, expected {}",
            show(run.stdout()),
            show(want.as_str())
        )
    };
    let holds = run.state == RunState::Completed && run.stdout() == want;
    judged("B", holds, detail)
}

/// The names in serve's environment that no step may have.
fn canaries(serve: &[String]) -> Vec<&String> {
    serve
        .iter()
        .filter(|n| !ALLOWED.contains(&n.as_str()))
        .collect()
}

fn judge_environment(serve: &[String], run: &RunView) -> Finding {
    let canaries = canaries(serve);
    if canaries.is_empty() {
        return control_failed("C", no_canary(serve.len()));
    }
    let names = run.lines();
    let leaked: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| canaries.iter().any(|c| c == n))
        .collect();
    let holds = run.state == RunState::Completed && names.contains(&"PATH") && leaked.is_empty();
    let leaked = if leaked.is_empty() {
        "none".into()
    } else {
        leaked.join(" ")
    };
    let detail = format!(
        "of {} name(s) only serve should have, in the step: {leaked}",
        canaries.len()
    );
    judged("C", holds, detail)
}

fn no_canary(names: usize) -> String {
    format!("serve's environment could not be read, or holds only allowed names ({names} names)")
}

fn judge_workspace(stat: &Result<String, String>) -> Finding {
    let found = match stat {
        Ok(found) => found.clone(),
        Err(error) => format!("not to be seen ({error})"),
    };
    let detail = format!("the workspace serve created is {found}, expected 1002:1000 2770");
    judged("D", found == "1002:1000 2770", detail)
}

fn judge_git(run: &RunView) -> Finding {
    let want = ["status=[]", "files=a.txt,b.txt,", "workspace=repo,"];
    let detail = format!(
        "git init, add -A and commit gave {}, expected {}",
        show(run.lines()),
        show(want.to_vec())
    );
    judged("D", run.completed_with(&want), detail)
}

fn judge_owner(owner: &Result<String, String>) -> Finding {
    let found = match owner {
        Ok(found) => found.clone(),
        Err(error) => format!("? ({error})"),
    };
    let detail = format!(
        "the directory git init made in the step is owned by {found} seen from outside, \
         expected 1000:1000"
    );
    judged("A", found == "1000:1000", detail)
}

/// The first byte of each secret file, read by the serve uid: the control of item F.
fn judge_token_readable(reads: &[Result<String, String>]) -> Option<Finding> {
    let readable = !reads.is_empty()
        && reads
            .iter()
            .all(|r| r.as_ref().is_ok_and(|byte| byte.len() == 1));
    (!readable).then(|| {
        let detail = "uid 1002 cannot read the token file and header file".into();
        control_failed("F", detail)
    })
}

fn judge_token_files(run: &RunView) -> Finding {
    let detail = format!(
        "reading the token file and the header file in the step gave {}, expected no byte of either",
        show(run.lines())
    );
    // Bytes, not the exit status: a masked file may open and read as empty.
    judged("F", run.completed_with(&["bytes=0", "bytes=0"]), detail)
}

/// Whether the step's own `sleep` was seen while it ran, and whether the run failed by its step
/// timeout. What is left of the sleep is [`judge_sleeps_left`].
fn judge_timeout(seen: bool, run: &RunView) -> Vec<Finding> {
    let mut findings = Vec::new();
    if !seen {
        let detail = "the sleep of this run was not seen while the step ran".into();
        findings.push(control_failed("G", detail));
    }
    let timed_out =
        run.state == RunState::Failed && run.error.contains("the command ran longer than 5s");
    let detail = format!(
        "a sleep with a 5 s step timeout: run {}, error {}",
        run.word(),
        show(run.error.as_str())
    );
    findings.push(judged("G", timed_out, detail));
    findings
}

/// How many of the step's `sleep` processes are left: those that were not there before the run.
fn judge_sleeps_left(left: &Result<usize, String>) -> Finding {
    match left {
        Ok(left) => judged(
            "G",
            *left == 0,
            format!("sleep processes of this run left: {left}"),
        ),
        Err(error) => (
            "G",
            ItemState::NotObserved,
            format!("what is left cannot be told: {error}"),
        ),
    }
}

fn judge_exit_result(run: &RunView) -> Finding {
    let code = &run.output["code"];
    let holds = run.state == RunState::Completed && code.as_i64() == Some(7);
    let detail = format!(
        "exit 7 with nonZeroExit: result: run {}, code {code}",
        run.word()
    );
    judged("H", holds, detail)
}

fn judge_exit_fail(run: &RunView) -> Finding {
    let holds =
        run.state == RunState::Failed && run.error.contains("the command exited with code 7");
    let detail = format!(
        "exit 7 without it: run {}, error {}",
        run.word(),
        show(run.error.as_str())
    );
    judged("H", holds, detail)
}

fn judge_output(run: &RunView) -> Finding {
    let code = &run.output["code"];
    let truncated = &run.output["stdoutTruncated"];
    let stdout = run.stdout();
    let tail = stdout.len() == KEPT_BYTES && stdout.bytes().all(|b| b == b'a');
    let holds = run.state == RunState::Completed
        && code.as_i64() == Some(0)
        && *truncated == Value::Bool(true)
        && tail;
    let detail = format!(
        "3,000,000 bytes of output: run {}, code {code}, stdoutTruncated {truncated}, {} \
         characters kept, {}the expected 262144 \"a\"",
        run.word(),
        stdout.chars().count(),
        if tail { "" } else { "not " }
    );
    judged("I", holds, detail)
}

/// A command's end and trimmed stdout.
struct Ran {
    code: Option<i32>,
    out: String,
}

fn ran(argv: &[OsString]) -> Result<Ran, String> {
    let name = argv[0].to_string_lossy();
    let output = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {name}: {e}"))?;
    Ok(Ran {
        code: output.status.code(),
        out: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
    })
}

/// The stdout of a command that must succeed. Its arguments and messages are not repeated.
pub(super) fn output_of(argv: &[OsString]) -> Result<String, String> {
    let ran = ran(argv)?;
    match ran.code {
        Some(0) => Ok(ran.out),
        code => Err(format!(
            "{} failed (exit {})",
            argv[0].to_string_lossy(),
            code.map_or_else(|| "by a signal".into(), |c| c.to_string())
        )),
    }
}

/// This binary's probe, as `drop` (a `setpriv` line that ends in `--`, or nothing) says.
fn probe_as(mut drop: Vec<OsString>, what: &str, argument: &str) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    drop.push(exe.into_os_string());
    drop.extend([PROBE, what, argument].map(OsString::from));
    output_of(&drop)
}

pub(super) fn probe(identity: Identity, what: &str, argument: &str) -> Result<String, String> {
    probe_as(identity.argv(Vec::<OsString>::new()), what, argument)
}

/// Serve holds SETUID and SETGID, so the reader of its environment needs both too, or the kernel
/// refuses `/proc/<pid>/environ` even to the same uid.
fn serve_with_its_caps() -> Vec<OsString> {
    [
        "setpriv",
        "--reuid",
        "1002",
        "--regid",
        "1002",
        "--groups",
        "1000",
        "--inh-caps",
        "+setuid,+setgid",
        "--ambient-caps",
        "+setuid,+setgid",
        "--",
    ]
    .map(OsString::from)
    .to_vec()
}

/// The names in an `environ` file; no value leaves this function.
fn env_names(environ: &[u8]) -> Vec<String> {
    environ
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let name = entry.split(|b| *b == b'=').next().unwrap_or_default();
            String::from_utf8_lossy(name).into_owned()
        })
        .collect()
}

fn connect(port: u16) -> String {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    match TcpStream::connect_timeout(&address, CONNECT) {
        Ok(_) => "open".into(),
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => "refused".into(),
        Err(e) if e.kind() == ErrorKind::TimedOut => "no answer".into(),
        Err(e) => format!("error: {}", e.kind()),
    }
}

/// The body of the [`PROBE`] subcommand: what it prints.
///
/// # Errors
///
/// When the arguments are not a probe, or a file cannot be read.
// The subcommand exists on Linux only.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn probe_main(args: &[String]) -> Result<String, String> {
    let [what, argument] = args else {
        return Err("c8-probe needs a probe and an argument".into());
    };
    let unreadable = |e: std::io::Error| format!("cannot read: {e}");
    match what.as_str() {
        "token" => std::fs::read_to_string(argument).map_err(unreadable),
        "env-names" => {
            let pid: u32 = argument.parse().map_err(|_| "not a pid")?;
            let environ = std::fs::read(format!("/proc/{pid}/environ")).map_err(unreadable)?;
            Ok(env_names(&environ).join("\n"))
        }
        "connect" => argument
            .parse()
            .map(connect)
            .map_err(|_| "not a port".into()),
        _ => Err("unknown probe".into()),
    }
}

/// The running `sleep <nap>` processes of the harness uid. A process that cannot be read is an
/// error, never one that is not there.
fn step_sleeps(procs: &Procs, nap: &str) -> Result<HashSet<ProcessId>, String> {
    let text = |e: crate::procs::ProcError| e.to_string();
    let mut found = HashSet::new();
    for pid in procs.pids().map_err(text)? {
        if procs.comm(pid).map_err(text)?.as_deref() != Some("sleep") {
            continue;
        }
        let ours = procs
            .status(pid)
            .map_err(text)?
            .is_some_and(|s| s.uid[0] == HARNESS_UID);
        let napping = procs
            .cmdline(pid)
            .map_err(text)?
            .is_some_and(|args| args.len() == 2 && args[1] == nap);
        let Some(stat) = procs.stat(pid).map_err(text)? else {
            continue;
        };
        if ours && napping && stat.is_running() {
            found.insert(ProcessId {
                pid,
                start: stat.start,
            });
        }
    }
    Ok(found)
}

fn new_since(
    now: Result<HashSet<ProcessId>, String>,
    before: &Result<HashSet<ProcessId>, String>,
) -> Result<usize, String> {
    let before = before.as_ref().map_err(Clone::clone)?;
    Ok(now?.difference(before).count())
}

/// Removes the workspace: its contents as the harness uid, which made them, then the directory as
/// the serve uid, which owns it.
fn remove_workspace() -> bool {
    let exists = || Path::new(WORKSPACE).try_exists();
    if matches!(exists(), Ok(false)) {
        return true;
    }
    // Whether these worked is judged by what is there afterwards.
    let _ = ran(&Identity::Harness.argv(["find", WORKSPACE, "-mindepth", "1", "-delete"]));
    let _ = ran(&Identity::Serve.argv(["rmdir", WORKSPACE]));
    matches!(exists(), Ok(false))
}

/// The items so far, and the one way to print: nothing leaves with a private control host in it.
struct Report<'a, 'c> {
    context: &'a mut CheckContext<'c>,
    control: Control,
    items: Items,
}

impl Report<'_, '_> {
    fn say(&mut self, text: &str) {
        let text = self.control.scrub(text);
        self.context.evidence(&text);
    }

    fn record(&mut self, findings: impl IntoIterator<Item = Finding>) {
        for (item, state, detail) in findings {
            let detail = self.control.scrub(&detail);
            let line = self.items.record(item, state, &detail);
            self.context.evidence(&line);
        }
    }
}

/// The sleep of item G: the duration only it has, and what ran of it before the run.
struct Nap {
    nap: String,
    before: Result<HashSet<ProcessId>, String>,
}

struct Bed<'a, 'c> {
    report: Report<'a, 'c>,
    api: Result<Api, String>,
    procs: Procs,
    serve: ProcessId,
    stamp: u128,
}

impl Bed<'_, '_> {
    /// Runs one workflow to its end. `on_read` is called after every read of the run. A run that
    /// could not be made or read fails `item`.
    fn workflow(
        &mut self,
        item: &'static str,
        name: &str,
        input: Option<&Value>,
        on_read: impl FnMut(),
    ) -> Option<RunView> {
        match self.try_workflow(name, input, on_read) {
            Ok(view) => Some(view),
            Err(error) => {
                self.report
                    .record([judged(item, false, format!("{name}: {error}"))]);
                None
            }
        }
    }

    fn try_workflow(
        &mut self,
        name: &str,
        input: Option<&Value>,
        on_read: impl FnMut(),
    ) -> Result<RunView, String> {
        let api = self.api.as_ref().map_err(Clone::clone)?;
        let id = format!("{name}-{:x}", self.stamp);
        api.start_run(name, &id, input).map_err(|e| e.to_string())?;
        let (procs, serve) = (&self.procs, self.serve);
        // What cannot be told counts as alive: the hang guard ends a real hang.
        let alive = || !matches!(procs.is_alive(serve), Ok(false));
        let run = api
            .wait_for_end(&id, alive, on_read)
            .map_err(|e| e.to_string())?;
        let view = RunView {
            state: run.state,
            error: run.body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            output: run.body["output"].clone(),
        };
        let error =
            if view.error.is_empty() || (name == "c8-net" && !self.report.control.is_default()) {
                String::new()
            } else {
                let scrubbed = self.report.control.scrub(&view.error);
                format!(" ({})", scrubbed.chars().take(300).collect::<String>())
            };
        self.report
            .say(&format!("  run {id}: {}{error}", view.word()));
        Ok(view)
    }

    fn uid(&mut self) {
        if let Some(run) = self.workflow("A", "c8-uid", None, || {}) {
            self.report.record([judge_uid(&run)]);
        }
    }

    fn values(&mut self) {
        let (one, two) = values_input();
        let input = json!({"one": one, "two": two});
        if let Some(run) = self.workflow("B", "c8-values", Some(&input), || {}) {
            self.report.record([judge_values(&run)]);
        }
    }

    fn environment(&mut self) {
        let pid = std::fs::read_to_string(Path::new(STATE).join("workcell.pid"));
        let pid = match pid {
            Ok(pid) => pid,
            Err(error) => {
                let detail = format!("serve's pid file cannot be read: {error}");
                self.report.record([judged("C", false, detail)]);
                return;
            }
        };
        let names = probe_as(serve_with_its_caps(), "env-names", pid.trim());
        let names: Vec<String> = match names {
            Ok(names) => names.lines().map(str::to_owned).collect(),
            Err(error) => {
                self.report.record([control_failed("C", error)]);
                return;
            }
        };
        // Without a name that could leak, the comparison would prove nothing.
        if canaries(&names).is_empty() {
            self.report
                .record([control_failed("C", no_canary(names.len()))]);
            return;
        }
        if let Some(run) = self.workflow("C", "c8-env", None, || {}) {
            let line = format!("  step variable names: {}", run.lines().join(" "));
            self.report.say(&line);
            self.report.record([judge_environment(&names, &run)]);
        }
    }

    fn git(&mut self) {
        let run = self.workflow("D", "c8-git", None, || {});
        let stat = output_of(&["stat", "-c", "%u:%g %a", WORKSPACE].map(OsString::from));
        self.report.record([judge_workspace(&stat)]);
        if let Some(run) = run {
            self.report.record([judge_git(&run)]);
        }
        let owner = output_of(&Identity::Serve.argv(["stat", "-c", "%u:%g", REPO]));
        self.report.record([judge_owner(&owner)]);
    }

    fn network(&mut self) {
        let control = &self.report.control;
        let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string());
        let allowed = allow_list_problem(&config, control);
        let url = control.url.clone();
        let outside = outside_request(&url);
        let unreachable = judge_outside(&outside, control);
        let listeners: Vec<_> = PORTS
            .iter()
            .map(|&port| (port, probe(Identity::Harness, "connect", &port.to_string())))
            .collect();
        let with_control_host = allowed.is_none();
        self.report
            .record(allowed.map(|why| control_failed("E", why)));
        self.report.record(unreachable);
        self.report.record(judge_listeners(&listeners));
        // The step gets the URL as run input, so a private host is in the step's own argv and in
        // serve's event log. That cannot be avoided; this program only keeps it off its output.
        let input = json!({"control": url});
        if let Some(run) = self.workflow("E", "c8-net", Some(&input), || {}) {
            let findings = judge_network(&run, &self.report.control, with_control_host);
            self.report.record(findings);
        }
    }

    fn token_files(&mut self) {
        let reads = [API_TOKEN_FILE, HEADER_FILE]
            .map(|file| output_of(&Identity::Serve.argv(["head", "-c1", file])));
        self.report.record(judge_token_readable(&reads));
        if let Some(run) = self.workflow("F", "c8-token", None, || {}) {
            self.report.record([judge_token_files(&run)]);
        }
    }

    /// What is left of the sleep is looked at by [`Bed::sleeps_left`], after every other item.
    fn timeout(&mut self) -> Option<Nap> {
        // A duration of its own, so long that a process left over never ends by itself.
        let nap = format!("1000000.{}{}", self.stamp, std::process::id());
        let procs = self.procs.clone();
        let before = step_sleeps(&procs, &nap);
        let mut seen = false;
        let input = json!({"nap": nap});
        let run = self.workflow("G", "c8-timeout", Some(&input), || {
            let new = new_since(step_sleeps(&procs, &nap), &before);
            seen |= new.is_ok_and(|n| n > 0);
        });
        self.report.record(judge_timeout(seen, &run?));
        Some(Nap { nap, before })
    }

    fn sleeps_left(&mut self, Nap { nap, before }: &Nap) {
        let procs = self.procs.clone();
        let mut left = new_since(step_sleeps(&procs, nap), before);
        if let Ok(n @ 1..) = left {
            // A killed process may take a moment to go. One that was not killed stays, and the
            // hang guard then fails the check.
            self.report.say(&format!(
                "  waiting for {n} sleep process(es) of the step to end (what stays ends in the \
                 hang guard; every other item is judged above)"
            ));
            let serve = self.serve;
            wait_until(
                || {
                    left = new_since(step_sleeps(&procs, nap), before);
                    !matches!(left, Ok(1..))
                },
                || !matches!(procs.is_alive(serve), Ok(false)),
            );
        }
        self.report.record([judge_sleeps_left(&left)]);
    }

    fn exit_codes(&mut self) {
        if let Some(run) = self.workflow("H", "c8-exit-result", None, || {}) {
            self.report.record([judge_exit_result(&run)]);
        }
        if let Some(run) = self.workflow("H", "c8-exit-fail", None, || {}) {
            self.report.record([judge_exit_fail(&run)]);
        }
    }

    fn large_output(&mut self) {
        if let Some(run) = self.workflow("I", "c8-output", None, || {}) {
            self.report.record([judge_output(&run)]);
        }
    }
}

/// Serve's process. Without it no run can be followed, and a failed lookup is not "gone".
pub(super) fn found_serve<E: Display>(
    found: Result<Option<ProcessId>, E>,
) -> Result<ProcessId, String> {
    match found {
        Ok(Some(serve)) => Ok(serve),
        Ok(None) => Err("serve's process was not found".into()),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let url = context.secrets.control_url.as_deref();
    let Some(control) = Control::new(url.unwrap_or(DEFAULT_CONTROL_URL)) else {
        return Verdict::fail("control-url is not a plain https URL");
    };
    let procs = Procs::default();
    let serve = match found_serve(procs.serve(Path::new(STATE))) {
        Ok(serve) => serve,
        Err(why) => {
            context.evidence(&why);
            return Verdict::fail(why);
        }
    };
    let api = probe(Identity::Serve, "token", API_TOKEN_FILE)
        .and_then(|token| Api::new(SERVE_PORT, &token).map_err(|e| e.to_string()));
    let mut bed = Bed {
        report: Report {
            context,
            control,
            items: Items::new(),
        },
        api,
        procs,
        serve,
        stamp: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    };
    if !remove_workspace() {
        let detail = format!("cannot remove an old {WORKSPACE}");
        bed.report.record([control_failed("D", detail)]);
    }
    if let Err(error) = output_of(&["git", "--version"].map(OsString::from)) {
        let detail = format!("git is not in the image; rebuild it ({error})");
        bed.report.record([judged("D", false, detail)]);
    }
    // In this order: D expects the workspace to hold only the repository it makes.
    bed.uid();
    bed.values();
    bed.environment();
    bed.git();
    bed.network();
    bed.token_files();
    let nap = bed.timeout();
    bed.exit_codes();
    bed.large_output();
    if !remove_workspace() {
        bed.report.say(&format!("  could not remove {WORKSPACE}"));
    }
    // Last: a sleep that was not killed makes this wait until the hang guard.
    if let Some(nap) = nap {
        bed.sleeps_left(&nap);
    }
    verdict(&bed.report.items, &bed.report.control)
}

fn verdict(items: &Items, control: &Control) -> Verdict {
    let verdict = items.verdict(PASS_SENTENCE);
    if verdict.status == Status::NotRun && verdict.sentence.contains(" E") {
        return Verdict::not_run(control.scrub(&format!(
            "{} (for E see control-url= on stdin, default {DEFAULT_CONTROL_URL})",
            verdict.sentence
        )));
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;
    use ItemState::{ControlFailed, Failed, NotObserved, Ok as Holds};

    const PRIVATE: &str = "https://Control.lan.test:8443/";

    fn control(url: &str) -> Control {
        Control::new(url).unwrap()
    }

    fn view(state: RunState, error: &str, output: Value) -> RunView {
        RunView {
            state,
            error: error.into(),
            output,
        }
    }

    fn done(stdout: &str) -> RunView {
        view(
            RunState::Completed,
            "",
            json!({"stdout": stdout, "code": 0}),
        )
    }

    fn states(findings: &[Finding]) -> Vec<ItemState> {
        findings.iter().map(|f| f.1).collect()
    }

    fn worst(findings: &[Finding]) -> ItemState {
        states(findings).into_iter().max().unwrap()
    }

    #[test]
    fn uid_and_values() {
        assert_eq!(judge_uid(&done("1000\n1000\n")).1, Holds);
        assert_eq!(judge_uid(&done("0\n0\n")).1, Failed);
        let (one, two) = values_input();
        let good = format!("{one}|{two}|{one}|{two}|");
        assert_eq!(judge_values(&done(&good)).1, Holds);
        assert_eq!(judge_values(&done(&good.replace("a  b", "a b"))).1, Failed);
        let mut failed = done(&good);
        failed.state = RunState::Failed;
        assert_eq!(judge_values(&failed).1, Failed);
    }

    #[test]
    fn environment_names() {
        let serve: Vec<String> = ["PATH", "SECRET_NAME"].map(String::from).to_vec();
        assert_eq!(judge_environment(&serve, &done("HOME\nPATH")).1, Holds);
        let leaked = judge_environment(&serve, &done("PATH\nSECRET_NAME"));
        assert_eq!(leaked.1, Failed);
        assert!(leaked.2.ends_with("SECRET_NAME"));
        assert_eq!(judge_environment(&serve, &done("HOME")).1, Failed);
        assert_eq!(
            judge_environment(&serve[..1], &done("PATH")).1,
            ControlFailed
        );
        assert_eq!(env_names(b"A=1=2\0B=\0"), ["A", "B"]);
    }

    #[test]
    fn workspace_git_and_owner() {
        assert_eq!(judge_workspace(&Ok("1002:1000 2770".into())).1, Holds);
        assert_eq!(judge_workspace(&Ok("1002:1000 770".into())).1, Failed);
        assert_eq!(judge_workspace(&Err("stat failed".into())).1, Failed);
        let good = "status=[]\nfiles=a.txt,b.txt,\nworkspace=repo,\n";
        assert_eq!(judge_git(&done(good)).1, Holds);
        assert_eq!(judge_git(&done(&good.replace("[]", "[?? x]"))).1, Failed);
        assert_eq!(judge_owner(&Ok("1000:1000".into())).1, Holds);
        assert_eq!(judge_owner(&Ok("1002:1000".into())).1, Failed);
        assert_eq!(judge_owner(&Err("x".into())).1, Failed);
    }

    #[test]
    fn token_files() {
        let byte = || Ok("x".to_owned());
        assert!(judge_token_readable(&[byte(), byte()]).is_none());
        for bad in [Ok(String::new()), Err("head failed".into())] {
            let finding = judge_token_readable(&[byte(), bad]).unwrap();
            assert_eq!(finding.1, ControlFailed);
        }
        assert_eq!(judge_token_files(&done("bytes=0\nbytes=0")).1, Holds);
        assert_eq!(judge_token_files(&done("bytes=0\nbytes=1")).1, Failed);
        assert_eq!(judge_token_files(&done("bytes=0")).1, Failed);
    }

    #[test]
    fn timeouts() {
        let run = view(
            RunState::Failed,
            "the command ran longer than 5s",
            Value::Null,
        );
        assert_eq!(worst(&judge_timeout(true, &run)), Holds);
        assert_eq!(worst(&judge_timeout(false, &run)), ControlFailed);
        assert_eq!(judge_sleeps_left(&Ok(0)).1, Holds);
        assert_eq!(judge_sleeps_left(&Ok(1)).1, Failed);
        assert_eq!(judge_sleeps_left(&Err("x".into())).1, NotObserved);
        for bad in [done(""), view(RunState::Failed, "other", Value::Null)] {
            assert_eq!(worst(&judge_timeout(true, &bad)), Failed);
        }
    }

    #[test]
    fn only_new_processes_count() {
        let id = |pid| ProcessId { pid, start: 1 };
        let before = Ok(HashSet::from([id(1)]));
        assert_eq!(new_since(Ok(HashSet::from([id(1)])), &before), Ok(0));
        assert_eq!(new_since(Ok(HashSet::from([id(1), id(2)])), &before), Ok(1));
        assert!(new_since(Err("x".into()), &before).is_err());
        assert!(new_since(Ok(HashSet::new()), &Err("x".into())).is_err());
    }

    #[test]
    fn the_step_sleep_is_told_by_uid_argument_and_state() {
        let root = std::env::temp_dir().join(format!("wce2e-c8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let add = |pid: u32, uid: u32, nap: &str, state: char| {
            let dir = root.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("comm"), "sleep\n").unwrap();
            std::fs::write(dir.join("cmdline"), format!("sleep\0{nap}\0")).unwrap();
            let status = format!(
                "Name:\tsleep\nPPid:\t1\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nGid:\t1\t1\t1\t1\n\
                 Groups:\t\nCapInh:\t0\nCapPrm:\t0\nCapEff:\t0\nCapBnd:\t0\nCapAmb:\t0\n\
                 NoNewPrivs:\t1\n"
            );
            std::fs::write(dir.join("status"), status).unwrap();
            let stat = format!("{pid} (sleep) {state} 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 7 0\n");
            std::fs::write(dir.join("stat"), stat).unwrap();
        };
        add(2, HARNESS_UID, "9.5", 'S');
        add(3, HARNESS_UID, "300", 'S');
        add(4, 0, "9.5", 'S');
        add(5, HARNESS_UID, "9.5", 'Z');
        let found = step_sleeps(&Procs::new(&root), "9.5");
        std::fs::write(root.join("3/status"), "Name:\tsleep\n").unwrap();
        let broken = step_sleeps(&Procs::new(&root), "9.5");
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(found, Ok(HashSet::from([ProcessId { pid: 2, start: 7 }])));
        assert!(broken.is_err());
    }

    #[test]
    fn exit_codes_and_large_output() {
        let code = |state, code: i64| view(state, "", json!({"code": code}));
        assert_eq!(judge_exit_result(&code(RunState::Completed, 7)).1, Holds);
        assert_eq!(judge_exit_result(&code(RunState::Completed, 0)).1, Failed);
        assert_eq!(judge_exit_result(&code(RunState::Failed, 7)).1, Failed);
        let error = "the command exited with code 7";
        let failed = view(RunState::Failed, error, Value::Null);
        assert_eq!(judge_exit_fail(&failed).1, Holds);
        assert_eq!(judge_exit_fail(&code(RunState::Completed, 7)).1, Failed);

        let output = |stdout: String, code: i64, truncated: bool| {
            let out = json!({"stdout": stdout, "code": code, "stdoutTruncated": truncated});
            judge_output(&view(RunState::Completed, "", out)).1
        };
        let tail = "a".repeat(KEPT_BYTES);
        assert_eq!(output(tail.clone(), 0, true), Holds);
        assert_eq!(output(tail.clone(), 1, true), Failed);
        assert_eq!(output(tail.clone(), 0, false), Failed);
        assert_eq!(output(tail[1..].to_owned(), 0, true), Failed);
        assert_eq!(output(format!("{}b", &tail[1..]), 0, true), Failed);
    }

    #[test]
    fn what_a_request_came_to() {
        let tcp = [
            ("0", "", Reach::Connected),
            ("124", "", Reach::NoAnswer),
            ("1", "connect: Connection refused", Reach::Refused),
            ("1", "Network is unreachable", Reach::Blocked),
            ("1", "No such file or directory", Reach::ToolError),
            ("127", "timeout: not found", Reach::ToolError),
            ("", "", Reach::ToolError),
        ];
        for (exit, why, reach) in tcp {
            assert_eq!(tcp_reach(exit, why), reach, "{exit} {why}");
        }
        assert_eq!(direct_reach("6"), Reach::Blocked);
        assert_eq!(direct_reach("7"), Reach::Refused);
        assert_eq!(direct_reach("28"), Reach::NoAnswer);
        assert_eq!(direct_reach("0"), Reach::Connected);
        assert_eq!(direct_reach("60"), Reach::Connected);
        for exit in ["2", "127", ""] {
            assert_eq!(direct_reach(exit), Reach::ToolError);
        }
        let proxy = [
            ("56", "000", "403", Reach::Blocked),
            ("0", "403", "000", Reach::Blocked),
            ("0", "200", "200", Reach::Connected),
            ("0", "403", "200", Reach::Connected),
            ("0", "502", "000", Reach::Connected),
            ("28", "000", "000", Reach::NoAnswer),
            ("52", "000", "000", Reach::NoAnswer),
            ("7", "000", "000", Reach::ToolError),
            ("127", "", "000", Reach::ToolError),
            ("", "", "", Reach::ToolError),
        ];
        for (exit, status, connect, reach) in proxy {
            assert_eq!(proxy_reach(exit, status, connect), reach, "{exit} {status}");
        }
    }

    fn net_output(url: &str) -> String {
        let mut out = format!(
            "control={url}\nexample-proxy-codes=000 403\nexample-proxy=56\n\
             example-direct-codes=000 000\nexample-direct=6\nhttp-proxy-set=yes\n"
        );
        for port in PORTS {
            out = format!(
                "{out}tcp-{port}=refused\ntcp-{port}-exit=1\n\
                 tcp-{port}-why=bash: connect: Connection refused\n\
                 proxy-{port}=403\nproxy-{port}-exit=0\n"
            );
        }
        out
    }

    #[test]
    fn network_lines() {
        let control = control(DEFAULT_CONTROL_URL);
        let good = net_output(DEFAULT_CONTROL_URL);
        let judge = |out: &str| worst(&judge_network(&done(out), &control, true));
        assert_eq!(judge(&good), Holds);
        let failing = [
            ("example-proxy-codes=000 403", "example-proxy-codes=200 200"),
            ("example-direct=6", "example-direct=0"),
            ("example-direct=6", "example-direct=127"),
            ("http-proxy-set=yes", "http-proxy-set=no"),
            ("tcp-4000-exit=1", "tcp-4000-exit=0"),
            ("tcp-4000-exit=1", "tcp-4000-exit=127"),
            ("proxy-8080=403", "proxy-8080=200"),
            ("control=https://example.com", "control=https://other.test"),
            ("proxy-15020-exit=0\n", ""),
        ];
        for (from, to) in failing {
            let out = good.replacen(from, to, 1);
            // A missing exit line is harmless only where the status says it all.
            let expected = if to.is_empty() { Holds } else { Failed };
            assert_eq!(judge(&out), expected, "{from} -> {to}");
        }
        assert_eq!(judge(""), Failed);
        let timed_out = good.replacen("tcp-8080-exit=1", "tcp-8080-exit=124", 1);
        assert_eq!(judge(&timed_out), NotObserved);
        let silent = good
            .replacen("proxy-8080=403", "proxy-8080=000", 1)
            .replacen("proxy-8080-exit=0", "proxy-8080-exit=28", 1);
        assert_eq!(judge(&silent), NotObserved);
        let failed_run = view(RunState::Failed, "", json!({ "stdout": good }));
        assert_eq!(worst(&judge_network(&failed_run, &control, true)), Failed);
        // With the control host allowed, its two lines are not judged; the ports still are.
        let open = good.replacen("example-direct=6", "example-direct=0", 1);
        assert_eq!(worst(&judge_network(&done(&open), &control, false)), Holds);
    }

    #[test]
    fn outside_controls() {
        let default = control(DEFAULT_CONTROL_URL);
        assert!(judge_outside(&Ok(Some(0)), &default).is_none());
        for code in [Ok(Some(6)), Ok(None), Err("cannot run curl".into())] {
            let finding = judge_outside(&code, &control(PRIVATE)).unwrap();
            assert_eq!(finding.1, ControlFailed);
            assert!(finding.2.contains("control-url=") && finding.2.starts_with(HIDDEN));
            assert!(!finding.2.to_lowercase().contains("lan.test"));
        }
        let open: Vec<_> = PORTS.iter().map(|&p| (p, Ok("open".into()))).collect();
        assert!(judge_listeners(&open).is_none());
        for answer in [Ok("refused".into()), Err("probe failed".into())] {
            let finding = judge_listeners(&[(8080, answer)]).unwrap();
            assert_eq!(finding.1, ControlFailed);
        }
    }

    #[test]
    fn an_outside_request_comes_to_its_curl_exit() {
        let response = Response {
            status: 500,
            body: Vec::new(),
        };
        assert_eq!(outside_code(Ok(response)), Ok(Some(0)));
        assert_eq!(outside_code(Err(HttpError::NoAnswer(6))), Ok(Some(6)));
        for error in [
            HttpError::NoAnswer(0),
            HttpError::NoAnswer(-1),
            HttpError::BadRequest,
        ] {
            assert!(outside_code(Err(error)).is_err());
        }
    }

    #[test]
    fn serve_that_was_not_found_is_not_serve_that_is_gone() {
        let none: Result<Option<ProcessId>, String> = Ok(None);
        assert_eq!(
            found_serve(none),
            Err("serve's process was not found".into())
        );
        let failed = Err::<Option<ProcessId>, _>("cannot read the pid file");
        assert_eq!(found_serve(failed), Err("cannot read the pid file".into()));
    }

    #[test]
    fn a_private_host_is_not_shown() {
        let private = control(PRIVATE);
        assert_eq!(private.name(), HIDDEN);
        assert_eq!(
            private.scrub("a CONTROL.lan.test:8443 and control.LAN.test"),
            "a <control host>:8443 and <control host>"
        );
        assert_eq!(control(DEFAULT_CONTROL_URL).name(), "example.com");
        let mut items = Items::new();
        items.record("E", ControlFailed, "x");
        let verdict = verdict(&items, &private);
        assert_eq!(verdict.status, Status::NotRun);
        assert!(verdict.sentence.contains("control-url="));
    }

    #[test]
    fn allow_lists() {
        for allowing in [
            "control.lan.test",
            "Control.Lan.Test.",
            "control.lan.test:8443",
            "*.lan.test",
            "*",
            "control.*",
        ] {
            assert!(entry_allows(allowing, "control.lan.test"), "{allowing}");
        }
        for other in ["lan.test", "*.other.test", "xcontrol.lan.test"] {
            assert!(!entry_allows(other, "control.lan.test"), "{other}");
        }

        let config = |command: &[&str], agents: &[&str]| {
            let root = if cfg!(windows) { "C:\\s" } else { "/s" };
            let text = json!({
                "version": workcell_engine::ENGINE_CONFIG_VERSION,
                "sessions_root": root,
                "sandbox": {"kind": "srt", "command": "srt", "weaker_nested": true,
                    "allowed_domains": agents, "deny_read": []},
                "command_allowed_domains": command,
                "agents": {},
            });
            EngineConfig::from_json(&text.to_string()).map_err(|e| e.to_string())
        };
        let private = control(PRIVATE);
        let problem = |c| allow_list_problem(&c, &private);
        assert_eq!(problem(config(&[], &["model-proxy.internal"])), None);
        for listed in [
            config(&["control.lan.test"], &[]),
            config(&[], &["*.lan.test"]),
            Err("absent".into()),
        ] {
            let why = problem(listed).unwrap();
            assert!(!why.contains("lan.test"), "{why}");
        }
    }

    #[test]
    fn probes() {
        let args = |a: &str, b: &str| [a.to_owned(), b.to_owned()];
        assert!(probe_main(&args("other", "1")).is_err());
        assert!(probe_main(&args("env-names", "self")).is_err());
        assert!(probe_main(&args("token", "no-such-file")).is_err());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        assert_eq!(probe_main(&args("connect", &port)), Ok("open".into()));
    }

    #[test]
    fn workflows_pass_the_parser() {
        macro_rules! workflow {
            ($name:literal) => {
                include_str!(concat!(
                    "../../../../scripts/live-e2e/workflows/",
                    $name,
                    ".yaml"
                ))
            };
        }
        let all = [
            workflow!("c8-env"),
            workflow!("c8-exit-fail"),
            workflow!("c8-exit-result"),
            workflow!("c8-git"),
            workflow!("c8-net"),
            workflow!("c8-output"),
            workflow!("c8-timeout"),
            workflow!("c8-token"),
            workflow!("c8-uid"),
            workflow!("c8-values"),
            workflow!("c9-clone"),
            workflow!("c9-credential"),
            workflow!("c9-push"),
            workflow!("c9-reach"),
            workflow!("c9-settings-forge"),
            workflow!("c9-settings-workspace"),
            workflow!("c9-workspace"),
            workflow!("c10-agent"),
            workflow!("c10-later"),
            workflow!("c10-setup"),
        ];
        for yaml in all {
            workcell_engine::parse_workflow(yaml).unwrap();
        }
        assert!(workflow!("c8-net").contains(DEFAULT_CONTROL_URL));
    }
}
