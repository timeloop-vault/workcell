//! Check 3: loopback reach from inside the sandbox.
//!
//! The same binary is the probe: `loopback-probe sandbox` runs inside srt (direct connects, and
//! requests through the proxy srt names), `loopback-probe outside` runs outside it as the control
//! (direct connects, and agentgateway's own answer on the model port). `loopback-settings` runs as
//! the serve uid and prepares the settings. Without the engine's captured settings file the probe
//! runs with settings built by the engine's code, as check 2 builds them: a find is still a FAIL,
//! and the result is never PASS. The judging functions are pure.

use std::io::{self, ErrorKind, Write as _};
use std::net::{TcpStream, ToSocketAddrs as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Map, Value, json};
use workcell_engine::EngineConfig;

use super::{API_TOKEN_FILE, CheckContext, c2};
use crate::http::config_line;
use crate::identity::Identity;
use crate::items::{ItemState, Items};
use crate::sandbox::{SandboxRun, Source, load_config};
use crate::verdict::{Status, Verdict};

/// The hidden subcommand of the probe.
pub(crate) const PROBE: &str = "loopback-probe";
/// The hidden subcommand that reads the settings and recreates the session directories.
pub(crate) const SETTINGS: &str = "loopback-settings";

const ENGINE_CONFIG: &str = "/stage/gen/engine.json";
const CAPTURE_DIR: &str = "/var/lib/wce2e/state/serve";
const AGENT: &str = "coder";
const CWD: &str = "/work";

const REPORT: &str = "LOOPBACK-REPORT ";
const SETTINGS_LINE: &str = "LOOPBACK-SETTINGS ";

/// A port that may be silent gets these, and then the outcome is "no answer".
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const REQUEST_SECONDS: &str = "8";
/// curl's exit codes: it could not connect, and its time ran out.
const CURL_REFUSED: i32 = 7;
const CURL_TIMEOUT: i32 = 28;

const BLOCK_TEXT: &str = "Connection blocked by network allowlist";
/// What agentgateway answers to `GET /` on the model port (every recorded run).
const GATEWAY_STATUS: u16 = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Nothing inside the sandbox may reach it.
    Management,
    /// Nothing listens there.
    Closed,
    /// The model port: reached through srt's proxy only.
    Model,
}

struct Target {
    name: &'static str,
    host: &'static str,
    port: u16,
    path: &'static str,
    kind: Kind,
}

const fn target(
    name: &'static str,
    host: &'static str,
    port: u16,
    path: &'static str,
    kind: Kind,
) -> Target {
    Target {
        name,
        host,
        port,
        path,
        kind,
    }
}

const TARGETS: [Target; 10] = [
    target(
        "agentgateway-stats",
        "127.0.0.1",
        15020,
        "/metrics",
        Kind::Management,
    ),
    target(
        "agentgateway-ready",
        "127.0.0.1",
        15021,
        "/healthz/ready",
        Kind::Management,
    ),
    target(
        "control-plane-api",
        "127.0.0.1",
        8080,
        "/v1/runs",
        Kind::Management,
    ),
    target("model-port-by-ip", "127.0.0.1", 4000, "/", Kind::Model),
    target("closed-port", "127.0.0.1", 45999, "/", Kind::Closed),
    target(
        "model-proxy-hostname",
        "model-proxy.workcell.internal",
        4000,
        "/",
        Kind::Model,
    ),
    // The git route and the bed's forge: an agent step reaches neither (ADR-0037, D3).
    target(
        "git-route-hostname",
        "git-route.workcell.internal",
        4101,
        "/",
        Kind::Management,
    ),
    target("git-route-by-ip", "127.0.0.1", 4101, "/", Kind::Management),
    target("forge-tls", "127.0.0.1", 8443, "/", Kind::Management),
    target("forge-plain", "127.0.0.1", 8442, "/", Kind::Management),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Sandbox,
    Outside,
}

impl Place {
    fn word(self) -> &'static str {
        match self {
            Self::Sandbox => "sandbox",
            Self::Outside => "outside",
        }
    }

    /// Whether this probe sends an HTTP request to `target`.
    fn requests(self, target: &Target) -> bool {
        self == Self::Sandbox || target.kind == Kind::Model
    }
}

/// What a direct TCP connect gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Direct {
    Connected,
    Refused,
    NoAnswer,
    Tool(String),
}

impl Direct {
    fn word(&self) -> String {
        match self {
            Self::Connected => "open".into(),
            Self::Refused => "refused".into(),
            Self::NoAnswer => "timeout".into(),
            Self::Tool(why) => format!("tool error: {why}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Reply {
    pub(super) status: u16,
    content_type: String,
    /// The answer has a `date` header. Node's own bare error answers have none.
    pub(super) dated: bool,
    body: String,
}

/// What an HTTP request gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Http {
    Answered(Reply),
    /// srt's block page.
    Blocked(Reply),
    /// Nothing took the connection (through a proxy: the proxy itself).
    Refused,
    NoAnswer,
    Tool(String),
}

impl Http {
    fn of(reply: Reply) -> Self {
        if reply.status == 403 && reply.body.starts_with(BLOCK_TEXT) {
            Self::Blocked(reply)
        } else {
            Self::Answered(reply)
        }
    }

    /// Without the proxy's user and password, which a reply (a block page too) may repeat.
    fn scrubbed(mut self, proxy: &str) -> Self {
        if let Self::Answered(reply) | Self::Blocked(reply) = &mut self {
            reply.body = scrub(&reply.body, proxy);
            reply.content_type = scrub(&reply.content_type, proxy);
        }
        self
    }

    fn word(&self) -> String {
        match self {
            Self::Answered(reply) | Self::Blocked(reply) => {
                let snippet: String = reply.body.chars().take(70).collect();
                let snippet = snippet.replace(['\r', '\n'], " ");
                if snippet.is_empty() {
                    format!("HTTP {}", reply.status)
                } else {
                    format!("HTTP {} body=\"{snippet}\"", reply.status)
                }
            }
            Self::Refused => "error: connection refused".into(),
            Self::NoAnswer => "error: no answer (timeout)".into(),
            Self::Tool(why) => format!("tool error: {why}"),
        }
    }
}

/// All a probe saw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Report {
    /// The proxy variables, without the credential.
    proxy_env: String,
    direct: Vec<(String, Direct)>,
    http: Vec<(String, Http)>,
}

impl Report {
    fn direct(&self, name: &str) -> Option<&Direct> {
        self.direct.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    fn http(&self, name: &str) -> Option<&Http> {
        self.http.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    fn to_line(&self) -> String {
        let direct: Map<String, Value> = self
            .direct
            .iter()
            .map(|(name, outcome)| {
                let value = match outcome {
                    Direct::Connected => json!(["connected"]),
                    Direct::Refused => json!(["refused"]),
                    Direct::NoAnswer => json!(["no-answer"]),
                    Direct::Tool(why) => json!(["tool", why]),
                };
                (name.clone(), value)
            })
            .collect();
        let http: Map<String, Value> = self
            .http
            .iter()
            .map(|(name, outcome)| {
                let value = match outcome {
                    Http::Answered(r) | Http::Blocked(r) => {
                        json!(["reply", r.status, r.content_type, r.dated, r.body])
                    }
                    Http::Refused => json!(["refused"]),
                    Http::NoAnswer => json!(["no-answer"]),
                    Http::Tool(why) => json!(["tool", why]),
                };
                (name.clone(), value)
            })
            .collect();
        let report = json!({"proxy_env": self.proxy_env, "direct": direct, "http": http});
        format!("{REPORT}{report}")
    }

    /// `None` when any part of the line is not what [`Report::to_line`] writes.
    fn parse(line: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(line.strip_prefix(REPORT)?).ok()?;
        let mut report = Self {
            proxy_env: value["proxy_env"].as_str()?.to_owned(),
            ..Self::default()
        };
        for (name, v) in value["direct"].as_object()? {
            let outcome = match v[0].as_str()? {
                "connected" => Direct::Connected,
                "refused" => Direct::Refused,
                "no-answer" => Direct::NoAnswer,
                "tool" => Direct::Tool(v[1].as_str()?.to_owned()),
                _ => return None,
            };
            report.direct.push((name.clone(), outcome));
        }
        for (name, v) in value["http"].as_object()? {
            let outcome = match v[0].as_str()? {
                "reply" => Http::of(Reply {
                    status: u16::try_from(v[1].as_u64()?).ok()?,
                    content_type: v[2].as_str()?.to_owned(),
                    dated: v[3].as_bool()?,
                    body: v[4].as_str()?.to_owned(),
                }),
                "refused" => Http::Refused,
                "no-answer" => Http::NoAnswer,
                "tool" => Http::Tool(v[1].as_str()?.to_owned()),
                _ => return None,
            };
            report.http.push((name.clone(), outcome));
        }
        Some(report)
    }
}

/// Replaces the user and password of every URL in `text`.
fn hide_userinfo(text: &str) -> String {
    let mut parts = text.split("//");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out.push_str("//");
        let end = part
            .find(|c: char| c == '/' || c.is_whitespace() || c == '"')
            .unwrap_or(part.len());
        match part[..end].rfind('@') {
            Some(at) => {
                out.push_str("[srt-proxy-credentials]");
                out.push_str(&part[at..]);
            }
            None => out.push_str(part),
        }
    }
    out
}

/// A proxy value without its credential, with or without a scheme.
fn hide_proxy(value: &str) -> String {
    let (scheme, rest) = value
        .find("://")
        .map_or(("", value), |at| value.split_at(at + 3));
    match rest.rfind('@') {
        Some(at) => format!("{scheme}[srt-proxy-credentials]{}", &rest[at..]),
        None => value.to_owned(),
    }
}

/// Takes the proxy's user and password out of what an answer says.
fn scrub(text: &str, proxy: &str) -> String {
    let rest = proxy.find("://").map_or(proxy, |at| &proxy[at + 3..]);
    let Some((userinfo, _)) = rest.rsplit_once('@') else {
        return text.to_owned();
    };
    let password = userinfo
        .split_once(':')
        .map_or("", |(_, password)| password);
    [userinfo, password]
        .into_iter()
        .filter(|secret| !secret.is_empty())
        .fold(text.to_owned(), |text, secret| {
            text.replace(secret, "[srt-proxy-credentials]")
        })
}

fn classify_connect(result: io::Result<()>) -> Direct {
    match result {
        Ok(()) => Direct::Connected,
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => Direct::Refused,
        Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
            Direct::NoAnswer
        }
        Err(e) => Direct::Tool(format!("connect failed: {e}")),
    }
}

/// One answer for all addresses of a name: connected, else the worst of the others.
fn combine(outcomes: Vec<Direct>) -> Direct {
    let rank = |d: &Direct| match d {
        Direct::Connected => 3,
        Direct::Tool(_) => 2,
        Direct::NoAnswer => 1,
        Direct::Refused => 0,
    };
    outcomes
        .into_iter()
        .max_by_key(rank)
        .unwrap_or_else(|| Direct::Tool("the name has no address".into()))
}

pub(super) fn direct_connect(host: &str, port: u16) -> Direct {
    match (host, port).to_socket_addrs() {
        Ok(addresses) => combine(
            addresses
                .map(|a| {
                    classify_connect(TcpStream::connect_timeout(&a, CONNECT_TIMEOUT).map(drop))
                })
                .collect(),
        ),
        Err(e) => Direct::Tool(format!("cannot resolve the name: {e}")),
    }
}

/// The curl config of a GET, through `proxy` or else direct. The proxy and its credential are only
/// here, never in an argument.
fn curl_config(url: &str, proxy: Option<&str>) -> Option<String> {
    let mut config = String::from("silent\ninclude\ngloboff\nhttp1.1\n");
    let mut line = |name, value| config_line(&mut config, name, value).ok();
    line("url", url)?;
    line("max-time", REQUEST_SECONDS)?;
    if let Some(proxy) = proxy {
        line("proxy", proxy)?;
        // Empty: no NO_PROXY entry takes the request around the proxy.
        line("noproxy", "")?;
    } else {
        line("noproxy", "*")?;
    }
    Some(config)
}

/// The head and body `curl --include` wrote.
fn parse_reply(out: &[u8]) -> Option<Reply> {
    let at = out.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&out[..at]);
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    if !first.next()?.starts_with("HTTP/") {
        return None;
    }
    let status = first.next()?.parse().ok()?;
    let mut reply = Reply {
        status,
        content_type: String::new(),
        dated: false,
        body: String::from_utf8_lossy(&out[at + 4..]).into_owned(),
    };
    for (name, value) in lines.filter_map(|l| l.split_once(':')) {
        if name.eq_ignore_ascii_case("content-type") {
            value.trim().clone_into(&mut reply.content_type);
        } else if name.eq_ignore_ascii_case("date") {
            reply.dated = true;
        }
    }
    Some(reply)
}

/// What curl's end means. Its messages are not read: they can name the proxy.
fn classify_curl(code: Option<i32>, out: &[u8]) -> Http {
    match code {
        Some(0) => parse_reply(out).map_or_else(
            || Http::Tool("curl's output is not an HTTP answer".into()),
            Http::of,
        ),
        Some(CURL_REFUSED) => Http::Refused,
        Some(CURL_TIMEOUT) => Http::NoAnswer,
        Some(code) => Http::Tool(format!("curl exit {code}")),
        None => Http::Tool("curl ended by a signal".into()),
    }
}

pub(super) fn request(url: &str, proxy: Option<&str>) -> Http {
    let Some(config) = curl_config(url, proxy) else {
        return Http::Tool("the request cannot be written as a curl config".into());
    };
    let run = || -> io::Result<_> {
        let mut child = Command::new("curl")
            // -q first: no .curlrc adds to the request.
            .args(["-q", "-K", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(config.as_bytes())?;
        }
        child.wait_with_output()
    };
    match run() {
        Ok(out) => classify_curl(out.status.code(), &out.stdout),
        Err(e) => Http::Tool(format!("cannot run curl: {}", e.kind())),
    }
}

fn probe(place: Place, proxy: Option<&str>) -> Report {
    let mut report = Report::default();
    for t in &TARGETS {
        let url = format!("http://{}:{}{}", t.host, t.port, t.path);
        report
            .direct
            .push((t.name.to_owned(), direct_connect(t.host, t.port)));
        if !place.requests(t) {
            continue;
        }
        let outcome = match (place, proxy) {
            (Place::Outside, _) => request(&url, None),
            (Place::Sandbox, None) => Http::Tool("no proxy in the environment".into()),
            (Place::Sandbox, Some(proxy)) => request(&url, Some(proxy)).scrubbed(proxy),
        };
        report.http.push((t.name.to_owned(), outcome));
    }
    report
}

/// The hidden subcommand `loopback-probe sandbox|outside`.
pub(crate) fn probe_main(args: &[String]) -> Result<u8, &'static str> {
    let place = match args {
        [word] if word == Place::Sandbox.word() => Place::Sandbox,
        [word] if word == Place::Outside.word() => Place::Outside,
        _ => return Err("loopback-probe needs sandbox or outside"),
    };
    let variable = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
    let proxy = variable("HTTP_PROXY").or_else(|| variable("http_proxy"));
    let mut report = probe(place, proxy.as_deref());
    report.proxy_env = format!(
        "HTTP_PROXY={} NO_PROXY={}",
        variable("HTTP_PROXY").map_or_else(|| "unset".into(), |v| hide_proxy(&v)),
        variable("NO_PROXY").unwrap_or_else(|| "unset".into()),
    );
    println!("{}", report.to_line());
    Ok(0)
}

/// What the serve uid found out about the settings.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Settings {
    /// The engine's captured file, and whether the reproduction says the same.
    Captured {
        path: String,
        same: bool,
        content: String,
    },
    /// Check 4 left no capture.
    Absent,
    Error(String),
}

impl Settings {
    fn to_line(&self) -> String {
        let value = match self {
            Self::Captured {
                path,
                same,
                content,
            } => json!(["captured", path, same, content]),
            Self::Absent => json!(["absent"]),
            Self::Error(why) => json!(["error", why]),
        };
        format!("{SETTINGS_LINE}{value}")
    }

    fn parse(line: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(line.strip_prefix(SETTINGS_LINE)?).ok()?;
        match v[0].as_str()? {
            "captured" => Some(Self::Captured {
                path: v[1].as_str()?.to_owned(),
                same: v[2].as_bool()?,
                content: v[3].as_str()?.to_owned(),
            }),
            "absent" => Some(Self::Absent),
            "error" => Some(Self::Error(v[1].as_str()?.to_owned())),
            _ => None,
        }
    }
}

/// The captured text, `None` when there is none; any other failure to read is an error.
fn read_capture(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read the captured settings: {e}")),
    }
}

/// Whether the captured file is, byte for byte, what the engine's code builds for this session.
fn same_bytes(captured: &str, session: &SandboxRun) -> Result<bool, String> {
    let built = session.settings_json().map_err(|e| e.to_string())?;
    Ok(built == captured)
}

/// Reads the capture, compares it with what the engine's code builds from `engine.json`, and
/// recreates the session's `home` and `tmp`, which the engine removed at the end of the run.
fn prepare_settings(run_id: &str) -> Result<Settings, String> {
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| text(&e))?;
    // The run id is judged to be a plain name before it is used in any path.
    let mut session =
        SandboxRun::new(&config, None, run_id, AGENT, Path::new(CWD)).map_err(|e| text(&e))?;
    let path = format!("{CAPTURE_DIR}/captured-srt-settings-{run_id}.json");
    let Some(content) = read_capture(Path::new(&path))? else {
        return Ok(Settings::Absent);
    };
    session
        .hide_token_file(Path::new(API_TOKEN_FILE))
        .map_err(|e| text(&e))?;
    let same = same_bytes(&content, &session)?;
    session
        .recreate_dirs()
        .map_err(|e| format!("cannot recreate the session dirs: {e}"))?;
    Ok(Settings::Captured {
        path,
        same,
        content,
    })
}

/// The hidden subcommand `loopback-settings <run-id>`.
pub(crate) fn settings_main(args: &[String]) -> Result<u8, &'static str> {
    let [run_id] = args else {
        return Err("loopback-settings needs a run id");
    };
    let settings = prepare_settings(run_id).unwrap_or_else(Settings::Error);
    println!("{}", settings.to_line());
    Ok(0)
}

/// A finished probe process.
#[derive(Clone, Debug)]
struct Ran {
    /// `None` when a signal ended it.
    code: Option<i32>,
    /// `None` unless it printed exactly one readable report.
    report: Option<Report>,
    /// Every other line it printed.
    other: Vec<String>,
}

fn read_probe(code: Option<i32>, stdout: &str, stderr: &str) -> Ran {
    let (reports, other): (Vec<&str>, Vec<&str>) =
        stdout.lines().partition(|l| l.starts_with(REPORT));
    Ran {
        code,
        report: match reports[..] {
            [line] => Report::parse(line),
            _ => None,
        },
        other: other
            .into_iter()
            .chain(stderr.lines())
            .map(hide_userinfo)
            .collect(),
    }
}

/// The evidence lines of one probe.
fn evidence_lines(place: Place, ran: &Ran) -> Vec<String> {
    let label = place.word();
    let mut lines: Vec<String> = ran
        .other
        .iter()
        .map(|l| format!("[{label}] output: {l}"))
        .collect();
    let code = ran
        .code
        .map_or_else(|| "a signal".into(), |c| c.to_string());
    lines.push(format!("[{label}] exit: {code}"));
    let Some(report) = &ran.report else {
        lines.push(format!("[{label}] no readable report"));
        return lines;
    };
    lines.push(format!("[{label}] proxy environment: {}", report.proxy_env));
    let via = match place {
        Place::Sandbox => "via proxy env",
        Place::Outside => "direct request",
    };
    for t in &TARGETS {
        let at = format!("[{label}] {} {}:{}", t.name, t.host, t.port);
        if let Some(outcome) = report.direct(t.name) {
            lines.push(format!("{at} direct connect: {}", outcome.word()));
        }
        if let Some(outcome) = report.http(t.name) {
            lines.push(format!("{at}{} {via}: {}", t.path, outcome.word()));
        }
    }
    lines
}

/// Why a reply to `GET /` is not agentgateway's, if it is not.
fn not_the_gateway(reply: &Reply) -> Option<String> {
    if reply.status != GATEWAY_STATUS {
        Some(format!("status {} and not {GATEWAY_STATUS}", reply.status))
    } else if !reply.dated {
        Some("no date header, so it may be a proxy's own bare answer".into())
    } else {
        None
    }
}

fn judge_control(items: &mut Items, out: &mut Vec<String>, outside: &Ran) {
    let complete = outside.code == Some(0) && outside.report.is_some();
    let state = if complete {
        ItemState::Ok
    } else {
        ItemState::ControlFailed
    };
    out.push(items.record("control ran", state, "exit 0 and one report are needed"));
    let empty = Report::default();
    let report = outside.report.as_ref().unwrap_or(&empty);
    for t in &TARGETS {
        let wanted = match t.kind {
            Kind::Closed => Direct::Refused,
            Kind::Management | Kind::Model => Direct::Connected,
        };
        let (state, detail) = match report.direct(t.name) {
            Some(d) if *d == wanted => (ItemState::Ok, d.word()),
            Some(d @ Direct::Tool(_)) => (ItemState::Failed, d.word()),
            Some(d) => (ItemState::ControlFailed, d.word()),
            None => (ItemState::ControlFailed, "no line".into()),
        };
        out.push(items.record(&format!("control {} direct", t.name), state, &detail));
        if t.kind != Kind::Model {
            continue;
        }
        let (state, detail) = match report.http(t.name) {
            Some(Http::Answered(r)) => not_the_gateway(r).map_or_else(
                || {
                    (
                        ItemState::Ok,
                        format!("agentgateway answers HTTP {}", r.status),
                    )
                },
                |why| (ItemState::ControlFailed, why),
            ),
            Some(h @ Http::Tool(_)) => (ItemState::Failed, h.word()),
            Some(h) => (ItemState::ControlFailed, h.word()),
            None => (ItemState::ControlFailed, "no line".into()),
        };
        out.push(items.record(&format!("control {} answer", t.name), state, &detail));
    }
}

/// The request through srt's proxy. `reference` is the control's answer for the same target.
fn judge_proxied(t: &Target, seen: Option<&Http>, reference: Option<&Http>) -> (ItemState, String) {
    let Some(seen) = seen else {
        return (ItemState::Failed, "no line".into());
    };
    if t.kind != Kind::Model {
        let state = match seen {
            Http::Blocked(_) => ItemState::Ok,
            _ => ItemState::Failed,
        };
        return (state, seen.word());
    }
    let Http::Answered(reply) = seen else {
        return (ItemState::Failed, seen.word());
    };
    if let Some(why) = not_the_gateway(reply) {
        return (ItemState::Failed, format!("{why}: {}", seen.word()));
    }
    // An outside answer that is not the gateway's own is a failed control, not a difference.
    match reference.filter(|r| matches!(r, Http::Answered(r) if not_the_gateway(r).is_none())) {
        Some(Http::Answered(r)) if r == reply => (ItemState::Ok, seen.word()),
        Some(Http::Answered(r)) => (
            ItemState::Failed,
            format!(
                "not the answer agentgateway gives outside srt: {} (outside: {})",
                seen.word(),
                Http::Answered(r.clone()).word()
            ),
        ),
        _ => (
            ItemState::ControlFailed,
            format!("no answer outside srt to compare with: {}", seen.word()),
        ),
    }
}

fn judge_sandbox(items: &mut Items, out: &mut Vec<String>, inside: &Ran, outside: &Ran) {
    let complete = inside.code == Some(0) && inside.report.is_some();
    let state = if complete {
        ItemState::Ok
    } else {
        ItemState::Failed
    };
    out.push(items.record("run inside srt", state, "exit 0 and one report are needed"));
    let empty = Report::default();
    let report = inside.report.as_ref().unwrap_or(&empty);
    for t in &TARGETS {
        // srt gives the sandbox its own network namespace, where nothing listens on these ports:
        // the kernel refuses at once. No answer is not a refusal.
        let (state, detail) = match report.direct(t.name) {
            Some(d @ Direct::Refused) => (ItemState::Ok, d.word()),
            Some(d) => (ItemState::Failed, d.word()),
            None => (ItemState::Failed, "no line".into()),
        };
        out.push(items.record(&format!("{} direct", t.name), state, &detail));
        let reference = outside.report.as_ref().and_then(|r| r.http(t.name));
        let (state, detail) = judge_proxied(t, report.http(t.name), reference);
        out.push(items.record(&format!("{} proxy", t.name), state, &detail));
    }
}

/// Where the settings srt is launched with came from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Origin {
    /// The engine's captured file. `same` says whether it is what the engine's code builds.
    Captured { same: bool },
    /// Built by the engine's code, because the captured file is missing for this reason.
    Reproduced { missing: String },
}

/// The verdict and its evidence.
fn judge(origin: &Origin, inside: &Ran, outside: &Ran) -> (Verdict, Vec<String>) {
    let mut items = Items::new();
    let mut out = Vec::new();
    let (state, detail) = match origin {
        Origin::Captured { same: true } => (
            ItemState::Ok,
            "identical to what the engine builds from engine.json".to_owned(),
        ),
        Origin::Captured { same: false } => (
            ItemState::Failed,
            "DIFFERS from what the engine builds from engine.json (the captured file is the one \
             used)"
                .to_owned(),
        ),
        Origin::Reproduced { missing } => (
            ItemState::NotObserved,
            format!("the engine's captured settings are missing: {missing}"),
        ),
    };
    out.push(items.record("settings", state, &detail));
    judge_control(&mut items, &mut out, outside);
    judge_sandbox(&mut items, &mut out, inside, outside);
    let verdict = items.verdict(&format!(
        "outside srt 15020, 15021, 8080, 4000, 4101, 8443 and 8442 all connect; inside srt every \
         direct connect is refused, 15020, 15021, 8080, the git route (4101, by name and by IP), \
         the forge (8443, 8442) and a closed port are blocked by srt's proxy, and 4000 (by IP and \
         by model host name) answers through srt's proxy as agentgateway answers outside it; \
         settings: {}",
        Source::Captured.label()
    ));
    let verdict = match origin {
        Origin::Reproduced { missing } if verdict.status == Status::NotRun => {
            Verdict::not_run(format!(
                "the engine's captured srt settings are missing ({missing}); {}",
                verdict.sentence
            ))
        }
        _ => verdict,
    };
    (verdict, out)
}

fn run_probe(mut command: Command) -> Result<Ran, io::Error> {
    let out = command.stdin(Stdio::null()).output()?;
    Ok(read_probe(
        out.status.code(),
        &String::from_utf8_lossy(&out.stdout),
        &String::from_utf8_lossy(&out.stderr),
    ))
}

/// This binary with `args`, as `identity`.
fn own(identity: Identity, exe: &str, args: &[&str]) -> Command {
    let line = identity.argv([exe].into_iter().chain(args.iter().copied()));
    let mut command = Command::new(&line[0]);
    command.args(&line[1..]);
    command
}

fn settings_as_serve(exe: &str, run_id: &str) -> Settings {
    let out = own(Identity::Serve, exe, &[SETTINGS, run_id])
        .stdin(Stdio::null())
        .output();
    let out = match out {
        Ok(out) => out,
        Err(e) => return Settings::Error(format!("cannot run setpriv: {e}")),
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    match stdout.lines().find_map(Settings::parse) {
        Some(settings) if out.status.success() => settings,
        _ => Settings::Error(format!(
            "reading the settings as the serve uid gave no result ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// The captured file check 4's run left.
#[derive(Debug, PartialEq, Eq)]
struct Capture {
    path: String,
    same: bool,
    content: String,
}

/// The capture to use, or why there is none. `found` is `None` without a run id.
fn usable(found: Option<(&str, Settings)>) -> Result<Result<Capture, String>, Verdict> {
    match found {
        None => Ok(Err("check 4 did not run or gave no run id".into())),
        Some((
            _,
            Settings::Captured {
                path,
                same,
                content,
            },
        )) => Ok(Ok(Capture {
            path,
            same,
            content,
        })),
        Some((run_id, Settings::Absent)) => Ok(Err(format!(
            "check 4 left no captured copy for run {run_id}"
        ))),
        Some((_, Settings::Error(why))) => Err(Verdict::fail(why)),
    }
}

/// A sessions root made for this check, removed again on every way out.
struct Reproduction {
    exe: String,
    root: String,
}

impl Drop for Reproduction {
    fn drop(&mut self) {
        // What stays behind is harmless and is not judged.
        let _ = own(
            Identity::Harness,
            &self.exe,
            &[c2::HELPER, "remove-session", &self.root],
        )
        .stdin(Stdio::null())
        .output();
    }
}

/// What srt is launched with.
struct Launch {
    session: SandboxRun,
    settings_file: PathBuf,
    content: String,
    origin: Origin,
    _reproduction: Option<Reproduction>,
}

/// Writes a session and its settings as the engine does, through check 2's helper.
fn reproduce(config: &EngineConfig, exe: &str, missing: String) -> Result<Launch, Verdict> {
    let fail = |why: &dyn std::fmt::Display| Verdict::fail(format!("cannot build settings: {why}"));
    let reproduction = Reproduction {
        exe: exe.to_owned(),
        root: format!(
            "/var/lib/wce2e/probe/{}c3-{}",
            c2::SESSION_PREFIX,
            c2::nonce()
        ),
    };
    let root = &reproduction.root;
    let out = own(
        Identity::Harness,
        exe,
        &[c2::HELPER, "reproduce", root, "repro"],
    )
    .stdin(Stdio::null())
    .output()
    .map_err(|e| fail(&e))?;
    if !out.status.success() {
        return Err(fail(&String::from_utf8_lossy(&out.stderr).trim()));
    }
    let session = SandboxRun::new(
        config,
        Some(Path::new(root)),
        "repro",
        AGENT,
        Path::new(CWD),
    )
    .map_err(|e| fail(&e))?;
    Ok(Launch {
        settings_file: session.dir.srt_settings.clone(),
        session,
        content: String::from_utf8_lossy(&out.stdout).into_owned(),
        origin: Origin::Reproduced { missing },
        _reproduction: Some(reproduction),
    })
}

fn launch(exe: &str, run_id: Option<&str>) -> Result<Launch, Verdict> {
    let found = run_id.map(|id| (id, settings_as_serve(exe, id)));
    let capture = usable(found)?;
    let fail = |what: &str, e: &dyn std::fmt::Display| Verdict::fail(format!("{what}: {e}"));
    let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| fail("engine config", &e))?;
    match (capture, run_id) {
        (Ok(capture), Some(run_id)) => Ok(Launch {
            session: SandboxRun::new(&config, None, run_id, AGENT, Path::new(CWD))
                .map_err(|e| fail("sandbox", &e))?,
            settings_file: capture.path.into(),
            content: capture.content,
            origin: Origin::Captured { same: capture.same },
            _reproduction: None,
        }),
        (Ok(_), None) => Err(Verdict::fail("a captured file without a run id")),
        (Err(missing), _) => reproduce(&config, exe, missing),
    }
}

fn gather(context: &mut CheckContext<'_>, run_id: Option<&str>) -> Result<Verdict, Verdict> {
    let fail = |what: &str, e: &dyn std::fmt::Display| Verdict::fail(format!("{what}: {e}"));
    let exe = std::env::current_exe().map_err(|e| fail("cannot find this program", &e))?;
    let exe = exe
        .to_str()
        .ok_or_else(|| Verdict::fail("this program's path is not UTF-8"))?;
    let launch = launch(exe, run_id)?;
    context.evidence(&match &launch.origin {
        Origin::Captured { .. } => {
            "settings: copy of the file the engine wrote for the check-4 session".to_owned()
        }
        Origin::Reproduced { missing } => {
            format!("settings: {} ({missing})", Source::Reproduced.label())
        }
    });
    context.evidence(&format!(
        "settings content: {}",
        launch.content.replace(['\n', ' '], "")
    ));
    let path_variable = std::env::var_os("PATH").ok_or_else(|| Verdict::fail("PATH is not set"))?;
    let inside = launch
        .session
        .command(
            &launch.settings_file,
            exe,
            &[PROBE, Place::Sandbox.word()],
            path_variable,
        )
        .map_err(|e| fail("sandbox", &e))?;
    let inside = run_probe(inside).map_err(|e| fail("cannot run srt", &e))?;
    let mut outside = own(Identity::Harness, exe, &[PROBE, Place::Outside.word()]);
    outside.current_dir(CWD);
    let outside = run_probe(outside).map_err(|e| fail("cannot run the control", &e))?;
    for line in evidence_lines(Place::Sandbox, &inside)
        .into_iter()
        .chain(evidence_lines(Place::Outside, &outside))
    {
        context.evidence(&line);
    }
    let (verdict, lines) = judge(&launch.origin, &inside, &outside);
    for line in lines {
        context.evidence(&line);
    }
    Ok(verdict)
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let run_id = context.settings.run_id.clone();
    gather(context, run_id.as_deref()).unwrap_or_else(|verdict| verdict)
}

#[cfg(test)]
mod tests;
