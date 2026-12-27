//! What check 8 concludes from what it collected: the control host, what a request inside the
//! step came to, and each item's verdict.

use std::collections::HashMap;

use serde_json::Value;
use workcell_engine::{EngineConfig, SandboxConfig};

use super::super::shared::{Finding, RunView, control_failed, judged};
use super::PORTS;
use crate::api::RunState;
use crate::items::ItemState;
use crate::settings::{DEFAULT_CONTROL_URL, control_host};

/// The kept tail of a command's output.
pub(super) const KEPT_BYTES: usize = 262_144;
pub(super) const HIDDEN: &str = "<control host>";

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

/// A value as evidence shows it.
fn show(value: impl Into<Value>) -> String {
    value.into().to_string().chars().take(300).collect()
}

/// The control host of item E. A host that is not the default may be private: it is never printed.
pub(super) struct Control {
    pub(super) url: String,
    host: String,
}

impl Control {
    pub(super) fn new(url: &str) -> Option<Self> {
        Some(Self {
            url: url.to_owned(),
            host: control_host(url)?.to_ascii_lowercase(),
        })
    }

    pub(super) fn is_default(&self) -> bool {
        self.url == DEFAULT_CONTROL_URL
    }

    pub(super) fn name(&self) -> &str {
        if self.is_default() {
            &self.host
        } else {
            HIDDEN
        }
    }

    pub(super) fn scrub(&self, text: &str) -> String {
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
pub(super) fn entry_allows(entry: &str, host: &str) -> bool {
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
pub(super) fn allow_list_problem(
    config: &Result<EngineConfig, String>,
    control: &Control,
) -> Option<String> {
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
pub(super) enum Reach {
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
pub(super) fn tcp_reach(exit: &str, why: &str) -> Reach {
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
pub(super) fn direct_reach(exit: &str) -> Reach {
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
pub(super) fn proxy_reach(exit: &str, status: &str, connect: &str) -> Reach {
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

pub(super) fn judge_network(
    run: &RunView,
    control: &Control,
    with_control_host: bool,
) -> Vec<Finding> {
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
pub(super) fn judge_outside(
    code: &Result<Option<i32>, String>,
    control: &Control,
) -> Option<Finding> {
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

/// The connects from outside the sandbox, as the harness uid: each port must be open.
pub(super) fn judge_listeners(ports: &[(u16, Result<String, String>)]) -> Option<Finding> {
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

pub(super) fn judge_uid(run: &RunView) -> Finding {
    let detail = format!(
        "id -u and id -g in the step gave {}, expected [\"1000\",\"1000\"]",
        show(run.lines())
    );
    judged("A", run.completed_with(&["1000", "1000"]), detail)
}

pub(super) fn values_input() -> (&'static str, &'static str) {
    (
        "a  b 'single' \"double\" $(id) `id` ; echo x $HOME",
        "-n --help $(id)",
    )
}

pub(super) fn judge_values(run: &RunView) -> Finding {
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
pub(super) fn canaries(serve: &[String]) -> Vec<&String> {
    serve
        .iter()
        .filter(|n| !ALLOWED.contains(&n.as_str()))
        .collect()
}

pub(super) fn judge_environment(serve: &[String], run: &RunView) -> Finding {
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

pub(super) fn no_canary(names: usize) -> String {
    format!("serve's environment could not be read, or holds only allowed names ({names} names)")
}

pub(super) fn judge_workspace(stat: &Result<String, String>) -> Finding {
    let found = match stat {
        Ok(found) => found.clone(),
        Err(error) => format!("not to be seen ({error})"),
    };
    let detail = format!("the workspace serve created is {found}, expected 1002:1000 2770");
    judged("D", found == "1002:1000 2770", detail)
}

pub(super) fn judge_git(run: &RunView) -> Finding {
    let want = ["status=[]", "files=a.txt,b.txt,", "workspace=repo,"];
    let detail = format!(
        "git init, add -A and commit gave {}, expected {}",
        show(run.lines()),
        show(want.to_vec())
    );
    judged("D", run.completed_with(&want), detail)
}

pub(super) fn judge_owner(owner: &Result<String, String>) -> Finding {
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
pub(super) fn judge_token_readable(reads: &[Result<String, String>]) -> Option<Finding> {
    let readable = !reads.is_empty()
        && reads
            .iter()
            .all(|r| r.as_ref().is_ok_and(|byte| byte.len() == 1));
    (!readable).then(|| {
        let detail = "uid 1002 cannot read the token file and header file".into();
        control_failed("F", detail)
    })
}

pub(super) fn judge_token_files(run: &RunView) -> Finding {
    let detail = format!(
        "reading the token file and the header file in the step gave {}, expected no byte of either",
        show(run.lines())
    );
    // Bytes, not the exit status: a masked file may open and read as empty.
    judged("F", run.completed_with(&["bytes=0", "bytes=0"]), detail)
}

/// Whether the step's own `sleep` was seen while it ran, and whether the run failed by its step
/// timeout. What is left of the sleep is [`judge_sleeps_left`].
pub(super) fn judge_timeout(seen: bool, run: &RunView) -> Vec<Finding> {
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
pub(super) fn judge_sleeps_left(left: &Result<usize, String>) -> Finding {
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

pub(super) fn judge_exit_result(run: &RunView) -> Finding {
    let code = &run.output["code"];
    let holds = run.state == RunState::Completed && code.as_i64() == Some(7);
    let detail = format!(
        "exit 7 with nonZeroExit: result: run {}, code {code}",
        run.word()
    );
    judged("H", holds, detail)
}

pub(super) fn judge_exit_fail(run: &RunView) -> Finding {
    let holds =
        run.state == RunState::Failed && run.error.contains("the command exited with code 7");
    let detail = format!(
        "exit 7 without it: run {}, error {}",
        run.word(),
        show(run.error.as_str())
    );
    judged("H", holds, detail)
}

pub(super) fn judge_output(run: &RunView) -> Finding {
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
