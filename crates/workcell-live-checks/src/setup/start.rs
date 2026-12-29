//! `start`: `workcell serve` under its own uid (ADR-0022), which starts agentgateway itself.
//!
//! `start` runs [`INNER`] under the hang guard and redacts all it prints. Check 7 runs [`INNER`]
//! itself: it is under the guard of its check already, and `run` redacts its lines. Neither
//! hands a secret to it, as starting serve needs none.
//!
//! The git forge (`forge.rs`) is up before serve is started.
//!
//! Readiness has no deadline: it ends when the gateway and serve answer, or when one is gone.

use std::ffi::OsString;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use super::{drop_to, find_on_path, forge, sys};
use crate::api::{Api, ApiError};
use crate::checks::API_TOKEN_FILE;
use crate::checks::c7::helper;
use crate::http::{self, HttpError, Request};
use crate::identity::{Identity, serve_with_caps};
use crate::procs::{ProcError, Procs};
use crate::redact::Redactor;
use crate::run::Output;
use crate::settings::Mode;
use crate::verdict::ChildExit;
use crate::wait::wait_until;

/// The hidden subcommand that does the start.
pub(crate) const INNER: &str = "start-inner";
/// Hidden: makes one directory, run as the uid that shall own it.
pub(crate) const MKDIR: &str = "start-mkdir";
/// Hidden: makes the API token files, run as the serve uid.
pub(crate) const TOKEN: &str = "start-token";
/// Hidden: opens serve's log, as the serve uid, and becomes serve.
pub(crate) const SERVE_LOG: &str = "start-serve-log";

const GATEWAY: u32 = 1001;
const SERVE: u32 = 1002;
const HARNESS: u32 = 1000;

const STATE: &str = "/var/lib/wce2e/state";
const DB_ROOT: &str = "/var/lib/wce2e/db";
const SESSIONS: &str = "/var/lib/wce2e/sessions";
const PROBE_DIR: &str = "/var/lib/wce2e/probe";
const WORK: &str = "/work";
const SERVE_DIR: &str = "/var/lib/wce2e/state/serve";
const DB_DIR: &str = "/var/lib/wce2e/db/serve";
const DB: &str = "/var/lib/wce2e/db/serve/workcell.db";
const SESSIONS_ROOT: &str = "/var/lib/wce2e/sessions/runs";
const BIN_DIR: &str = "/var/lib/wce2e/state/bin";
const PID_FILE: &str = "/var/lib/wce2e/state/workcell.pid";
const LOG: &str = "/var/lib/wce2e/state/serve/workcell.log";
const HEADER: &str = "/var/lib/wce2e/state/serve/api-auth.header";
const SECRET: &str = "/run/secrets/wce2e/token";
pub(crate) const FORGE_SECRET: &str = "/run/secrets/wce2e/forge-basic";
const FORGE_API_SECRET: &str = "/run/secrets/wce2e/forge-api";
const CI_START_SECRET: &str = "/run/secrets/wce2e/ci-start";
const GATEWAY_CONFIG: &str = "/stage/gen/agentgateway/config.yaml";
const ENGINE_CONFIG: &str = "/stage/gen/engine.json";
const WORKFLOWS: &str = "/stage/workflows";
const OPENCODE: &str = "/usr/local/bin/opencode";
/// The files that must be there before anything is done.
const STAGED: [&str; 4] = [
    "/stage/bin/agentgateway",
    "/stage/bin/workcell",
    ENGINE_CONFIG,
    "/stage/workflows/hello.yaml",
];
const BINARIES: [&str; 2] = ["agentgateway", "workcell"];
const PORT: u16 = 8080;
const READY_URL: &str = "http://127.0.0.1:15021/healthz/ready";
/// A connection to the gateway that is not made within this is no answer, and is asked again.
const CONNECT_SECONDS: u32 = 5;

/// The arguments of [`INNER`].
#[must_use]
pub fn inner_args(mode: Mode, restart: bool) -> Vec<String> {
    let mut args = vec![INNER.to_owned(), "--mode".into(), mode.word().into()];
    if restart {
        args.push("--restart".into());
    }
    args
}

/// What was found before anything is done.
#[derive(Clone, Debug)]
// Each is one independent observation, and each has its own refusal.
#[allow(clippy::struct_excessive_bools)]
pub struct Facts {
    pub euid: Option<u32>,
    pub setpriv: bool,
    /// The pid file holds the pid of a process that is there.
    pub already_started: bool,
    /// Files of [`STAGED`] that are not there.
    pub missing: Vec<String>,
    pub gateway_reads_config: bool,
    pub gateway_reads_token: bool,
    pub gateway_reads_forge_secret: bool,
    pub gateway_reads_forge_api_secret: bool,
    pub gateway_reads_ci_start_secret: bool,
    pub opencode_executable: bool,
    /// Where `claude` is on the `PATH`.
    pub claude: Option<OsString>,
}

/// Why nothing may be started, if anything.
#[must_use]
pub fn refusal(facts: &Facts, mode: Mode) -> Option<String> {
    let why = if facts.euid != Some(0) {
        format!(
            "must run as uid 0 (the unit starts as root and drops from here); got uid {}",
            facts
                .euid
                .map_or_else(|| "unknown".into(), |u| u.to_string())
        )
    } else if !facts.setpriv {
        "setpriv (util-linux) is missing".into()
    } else if facts.already_started {
        format!("already started ({PID_FILE} holds a live pid); run stop first")
    } else if let Some(file) = facts.missing.first() {
        format!("missing {file}")
    } else if !facts.gateway_reads_config {
        format!("gateway uid cannot read {GATEWAY_CONFIG}")
    } else if !facts.gateway_reads_token {
        format!("gateway uid cannot read {SECRET}")
    } else if !facts.gateway_reads_forge_secret {
        format!("gateway uid cannot read {FORGE_SECRET}")
    } else if !facts.gateway_reads_forge_api_secret {
        format!("gateway uid cannot read {FORGE_API_SECRET}")
    } else if !facts.gateway_reads_ci_start_secret {
        format!("gateway uid cannot read {CI_START_SECRET}")
    } else if mode == Mode::Opencode && !facts.opencode_executable {
        format!("missing or not executable {OPENCODE}")
    } else if mode == Mode::Claude && facts.claude.is_none() {
        "claude not found on PATH".into()
    } else {
        return None;
    };
    Some(why)
}

/// The pid a pid file holds, if it holds nothing else.
#[must_use]
pub fn pid_of(text: &str) -> Option<u32> {
    let text = text.trim_end_matches('\n');
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// The text of the token file and of the curl header file.
#[must_use]
pub fn token_files(random: &[u8; 32]) -> (String, String) {
    let hex = random
        .iter()
        .fold(String::new(), |hex, b| format!("{hex}{b:02x}"));
    (format!("{hex}\n"), format!("Authorization: Bearer {hex}\n"))
}

/// The command that becomes `workcell serve`: uid 1002, group 1002 plus the harness group,
/// `SETUID` and `SETGID` kept as inheritable and ambient. `exe` is this program, which opens the
/// log as that uid.
#[must_use]
pub fn serve_argv(exe: &Path) -> Vec<OsString> {
    let after = [
        SERVE_LOG.to_owned(),
        LOG.to_owned(),
        format!("{BIN_DIR}/workcell"),
        "serve".into(),
        "--config".into(),
        ENGINE_CONFIG.into(),
        "--workflows".into(),
        WORKFLOWS.into(),
        "--db".into(),
        DB.into(),
        "--listen".into(),
        format!("127.0.0.1:{PORT}"),
        "--auth-token-file".into(),
        API_TOKEN_FILE.into(),
    ];
    let program = std::iter::once(OsString::from(exe)).chain(after.map(OsString::from));
    let mut argv: Vec<OsString> = ["setsid", "nohup"].map(OsString::from).to_vec();
    argv.extend(serve_with_caps(program));
    argv
}

/// One look at what was started.
#[derive(Clone, Debug)]
pub struct Look {
    pub serve_alive: bool,
    /// The status of `GET /v1/runs`, or `None` without an answer.
    pub api: Option<u16>,
    /// The gateway child of serve; looked for once serve answers.
    pub gateway: Result<Option<u32>, String>,
    /// The status of the gateway's readiness, or `None` without an answer.
    pub healthz: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readiness {
    Wait,
    Ready { gateway: u32 },
    Failed(String),
}

#[must_use]
pub fn readiness(look: &Look) -> Readiness {
    use Readiness::{Failed, Ready, Wait};
    if !look.serve_alive {
        return Failed("workcell serve exited".into());
    }
    match look.api {
        None => return Wait,
        Some(200) => {}
        Some(status) => return Failed(format!("GET /v1/runs answered HTTP {status}")),
    }
    match &look.gateway {
        Err(why) => Failed(format!("the gateway cannot be looked for: {why}")),
        Ok(None) => Failed(format!(
            "serve answers, but it has no agentgateway child (uid {GATEWAY})"
        )),
        Ok(Some(gateway)) if look.healthz == Some(200) => Ready { gateway: *gateway },
        Ok(Some(_)) => Wait,
    }
}

/// Why the start failed; `tail` when serve was started, so that its log may say why.
struct Failure {
    why: String,
    tail: bool,
}

fn early(why: impl Into<String>) -> Failure {
    Failure {
        why: why.into(),
        tail: false,
    }
}

fn late(why: impl Into<String>) -> Failure {
    Failure {
        why: why.into(),
        tail: true,
    }
}

/// The last lines of serve's log, read as the uid that owns it: root may not.
fn log_tail() -> Vec<String> {
    let argv = [
        "setpriv",
        "--reuid",
        "1002",
        "--regid",
        "1002",
        "--groups",
        "1002",
        "--inh-caps=-all",
        "--",
        "tail",
        "-n",
        "30",
        LOG,
    ];
    let mut lines = vec![format!("--- tail of {LOG}")];
    match Command::new(argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => {
            for bytes in [out.stdout, out.stderr] {
                lines.extend(String::from_utf8_lossy(&bytes).lines().map(str::to_owned));
            }
        }
        Err(error) => lines.push(format!("(the log could not be read: {error})")),
    }
    lines
}

fn status_of(argv: &[OsString]) -> Result<bool, Failure> {
    Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .status()
        .map(|status| status.success())
        .map_err(|e| early(format!("cannot run {}: {e}", argv[0].to_string_lossy())))
}

fn is_file(path: &str) -> Result<bool, Failure> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(meta.is_file()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(early(format!("cannot look at {path}: {e}"))),
    }
}

fn already_started() -> Result<bool, Failure> {
    let text = match std::fs::read_to_string(PID_FILE) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(early(format!("cannot read {PID_FILE}: {e}"))),
    };
    holds_live(&Procs::default(), &text).map_err(|e| early(e.to_string()))
}

/// Whether the pid of the pid file is that of a process that runs. A zombie is gone: process 1 of
/// a pod reaps nothing, so a dead serve stays one.
fn holds_live(procs: &Procs, text: &str) -> Result<bool, ProcError> {
    let Some(pid) = pid_of(text) else {
        return Ok(false);
    };
    Ok(procs.stat(pid)?.is_some_and(|stat| stat.is_running()))
}

fn gather(mode: Mode) -> Result<Facts, Failure> {
    let path = std::env::var("PATH").unwrap_or_default();
    let found = |name: &str| find_on_path(&path, name, sys::is_executable);
    let mut facts = Facts {
        euid: sys::euid(),
        setpriv: found("setpriv").is_some(),
        already_started: false,
        missing: Vec::new(),
        gateway_reads_config: false,
        gateway_reads_token: false,
        gateway_reads_forge_secret: false,
        gateway_reads_forge_api_secret: false,
        gateway_reads_ci_start_secret: false,
        opencode_executable: mode == Mode::Opencode && sys::is_executable(Path::new(OPENCODE)),
        claude: found("claude").map(Into::into),
    };
    // Nothing more can be looked at without these two.
    if facts.euid != Some(0) || !facts.setpriv {
        return Ok(facts);
    }
    facts.already_started = already_started()?;
    for file in STAGED {
        if !is_file(file)? {
            facts.missing.push(file.to_owned());
        }
    }
    let as_gateway =
        |test: &str, file: &str| status_of(&drop_to(GATEWAY, GATEWAY, ["test", test, file]));
    facts.gateway_reads_config = as_gateway("-f", GATEWAY_CONFIG)?;
    facts.gateway_reads_token = as_gateway("-r", SECRET)?;
    facts.gateway_reads_forge_secret = as_gateway("-r", FORGE_SECRET)?;
    facts.gateway_reads_forge_api_secret = as_gateway("-r", FORGE_API_SECRET)?;
    facts.gateway_reads_ci_start_secret = as_gateway("-r", CI_START_SECRET)?;
    Ok(facts)
}

fn this_program() -> Result<std::path::PathBuf, Failure> {
    std::env::current_exe().map_err(|e| early(format!("this program's path cannot be told: {e}")))
}

fn mode_bits(path: &str, mode: u32) -> Result<(), Failure> {
    sys::set_mode(Path::new(path), mode).map_err(|e| early(format!("cannot chmod {path}: {e}")))
}

/// Creates `dir` as `uid:gid`: root has no `CAP_CHOWN`, so its owner has to make it.
fn mkdir_as(exe: &Path, uid: u32, gid: u32, mode: u32, dir: &str) -> Result<(), Failure> {
    let command: [OsString; 5] = [
        exe.into(),
        MKDIR.into(),
        gid.to_string().into(),
        format!("{mode:o}").into(),
        dir.into(),
    ];
    if status_of(&drop_to(uid, gid, command))? {
        Ok(())
    } else {
        Err(early(format!("cannot create {dir} as uid {uid}")))
    }
}

/// The directories and the copy of the binaries, on a first start.
fn prepare(exe: &Path) -> Result<(), Failure> {
    // The mount roots are root's and setgid; open them so each owner can make its subdirectory,
    // then tighten them.
    let roots = [STATE, DB_ROOT, SESSIONS];
    for dir in roots {
        mode_bits(dir, 0o1777)?;
    }
    std::fs::create_dir_all(BIN_DIR).map_err(|e| early(format!("cannot create {BIN_DIR}: {e}")))?;
    // Evidence of the checks. 0755: the harness uid reads the captured srt settings there.
    mkdir_as(exe, SERVE, SERVE, 0o755, SERVE_DIR)?;
    // The event log database: the serve uid alone.
    mkdir_as(exe, SERVE, SERVE, 0o700, DB_DIR)?;
    // Group r-x for the harness group, x for others: bubblewrap needs read on every parent of a
    // bind destination.
    mkdir_as(exe, SERVE, HARNESS, 0o751, SESSIONS_ROOT)?;
    for dir in roots {
        mode_bits(dir, 0o755)?;
    }
    // The scratch dir of the checks and the work dir stay open to every uid, sticky.
    mode_bits(PROBE_DIR, 0o1777)?;
    mode_bits(WORK, 0o1777)?;
    for name in BINARIES {
        let to = format!("{BIN_DIR}/{name}");
        std::fs::copy(format!("/stage/bin/{name}"), &to)
            .map_err(|e| early(format!("cannot copy {name}: {e}")))?;
        mode_bits(&to, 0o755)?;
    }
    Ok(())
}

fn launch(exe: &Path, mode: Mode, claude: Option<&OsString>) -> Result<Child, Failure> {
    let argv = serve_argv(exe);
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(WORK)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    // The engine passes these names on to the harness (harnesses.opencode.env); no update or
    // model-list fetch.
    if mode == Mode::Opencode {
        command
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
            .env("OPENCODE_DISABLE_MODELS_FETCH", "1");
    } else if let Some(claude) = claude {
        command.env("CLAUDE_CODE_EXECUTABLE", claude);
    }
    command
        .spawn()
        .map_err(|e| early(format!("cannot start workcell serve: {e}")))
}

fn healthz() -> Result<Option<u16>, String> {
    let request = Request {
        method: "GET".into(),
        url: READY_URL.into(),
        no_proxy: true,
        ..Request::default()
    };
    match http::send_with_connect_timeout(&request, CONNECT_SECONDS) {
        Ok(response) => Ok(Some(response.status)),
        Err(HttpError::NoAnswer(_)) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn look(serve: &mut Child, api: &Api) -> Result<Look, String> {
    let serve_alive = serve.try_wait().map_err(|e| e.to_string())?.is_none();
    let status = match api.list_status(CONNECT_SECONDS) {
        Ok(status) => Some(status),
        Err(ApiError::Http(HttpError::NoAnswer(_))) => None,
        Err(error) => return Err(error.to_string()),
    };
    let mut look = Look {
        serve_alive,
        api: status,
        gateway: Ok(None),
        healthz: None,
    };
    if status == Some(200) {
        look.gateway = Procs::default()
            .gateway(Path::new(STATE))
            .map(|found| found.map(|process| process.pid))
            .map_err(|e| e.to_string());
        look.healthz = healthz()?;
    }
    Ok(look)
}

/// Waits until serve and the gateway answer, or one is gone. Returns the gateway's pid.
fn wait_ready(serve: &mut Child) -> Result<u32, Failure> {
    let token = helper::call(Identity::Serve, helper::TOKEN, &[API_TOKEN_FILE]).map_err(late)?;
    let api = Api::new(PORT, &token).map_err(|e| late(e.to_string()))?;
    let mut ready = Readiness::Wait;
    // `readiness` judges a serve that is gone, so there is no second watch here.
    wait_until(
        || {
            ready = look(serve, &api).map_or_else(Readiness::Failed, |l| readiness(&l));
            ready != Readiness::Wait
        },
        || true,
    );
    match ready {
        Readiness::Ready { gateway } => Ok(gateway),
        Readiness::Failed(why) => Err(late(why)),
        Readiness::Wait => Err(late("serve was not seen to get ready")),
    }
}

fn start(mode: Mode, restart: bool) -> Result<(), Failure> {
    sys::set_umask();
    let facts = gather(mode)?;
    if let Some(why) = refusal(&facts, mode) {
        return Err(early(why));
    }
    match std::fs::remove_file(PID_FILE) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            return Err(early(format!("cannot remove {PID_FILE}: {e}")));
        }
        _ => {}
    }
    let exe = this_program()?;
    if !restart {
        prepare(&exe)?;
        // Before serve: agentgateway reads the trust store, with the forge's CA, when it starts.
        forge::start(&exe).map_err(early)?;
    }
    // A fresh API token on every start. The value is never an argument, a variable or output.
    let token: [OsString; 4] = [
        exe.clone().into(),
        TOKEN.into(),
        API_TOKEN_FILE.into(),
        HEADER.into(),
    ];
    if !status_of(&drop_to(SERVE, SERVE, token))? {
        return Err(early(format!(
            "cannot create the API token files in {SERVE_DIR} as uid {SERVE}"
        )));
    }
    let mut serve = launch(&exe, mode, facts.claude.as_ref())?;
    std::fs::write(PID_FILE, format!("{}\n", serve.id()))
        .map_err(|e| late(format!("cannot write {PID_FILE}: {e}")))?;
    let gateway = wait_ready(&mut serve)?;
    println!(
        "workcell serve pid {} (uid {SERVE}), its agentgateway child pid {gateway} (uid {GATEWAY})",
        serve.id()
    );
    println!("workcell: http://127.0.0.1:{PORT}  log (serve and agentgateway): {LOG}");
    println!("agentgateway ready: HTTP 200");
    println!("GET /v1/runs: HTTP 200");
    Ok(())
}

/// [`INNER`].
pub(crate) fn inner(mode: Mode, restart: bool) -> u8 {
    let Err(failure) = start(mode, restart) else {
        return 0;
    };
    println!("start: {}", failure.why);
    if failure.tail {
        for line in log_tail() {
            println!("{line}");
        }
    }
    1
}

/// `start`: [`INNER`] under the hang guard, every line redacted.
pub(crate) fn run(mode: Mode, restart: bool, redactor: &Redactor, out: &mut dyn io::Write) -> u8 {
    let mut output = Output::new(redactor, out);
    let exit = sys::guarded(Identity::Root, &inner_args(mode, restart), &mut |line| {
        output.emit(line);
    });
    match exit {
        Ok(ChildExit::Code(code)) => u8::try_from(code).unwrap_or(1),
        Ok(ChildExit::HangGuard) => {
            output.text("start: stopped by the hang guard; serve never got ready");
            for line in log_tail() {
                output.text(&line);
            }
            1
        }
        Ok(other) => {
            output.text(&format!("start: did not end by itself ({other:?})"));
            1
        }
        Err(error) => {
            output.text(&format!("start: could not be run: {error}"));
            1
        }
    }
}

/// [`MKDIR`]: `<gid> <octal mode> <dir>`.
pub(crate) fn mkdir(args: &[String]) -> io::Result<()> {
    let [gid, mode, dir] = args else {
        return Err(ErrorKind::InvalidInput.into());
    };
    let gid = gid.parse().map_err(|_| ErrorKind::InvalidInput)?;
    let mode = u32::from_str_radix(mode, 8).map_err(|_| ErrorKind::InvalidInput)?;
    sys::set_umask();
    std::fs::create_dir_all(dir)?;
    sys::chgrp(Path::new(dir), gid)?;
    sys::set_mode(Path::new(dir), mode)
}

/// [`TOKEN`]: `<token file> <header file>`.
pub(crate) fn token(args: &[String]) -> io::Result<()> {
    let [token, header] = args else {
        return Err(ErrorKind::InvalidInput.into());
    };
    for file in [token, header] {
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    let mut random = [0; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    let (token_text, header_text) = token_files(&random);
    sys::create_private(Path::new(token))?.write_all(token_text.as_bytes())?;
    sys::create_private(Path::new(header))?.write_all(header_text.as_bytes())
}

/// [`SERVE_LOG`]: `<log> <program> [<argument>...]`. Returns only on failure.
pub(crate) fn serve_log(args: &[String]) -> io::Error {
    let [log, program, rest @ ..] = args else {
        return ErrorKind::InvalidInput.into();
    };
    // serve's log holds agentgateway's output too: nobody but uid 1002 reads it.
    let files = sys::create_private(Path::new(log)).and_then(|f| Ok((f.try_clone()?, f)));
    match files {
        Ok((out, err)) => sys::exec(Command::new(program).args(rest).stdout(out).stderr(err)),
        Err(error) => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Facts {
        Facts {
            euid: Some(0),
            setpriv: true,
            already_started: false,
            missing: Vec::new(),
            gateway_reads_config: true,
            gateway_reads_token: true,
            gateway_reads_forge_secret: true,
            gateway_reads_forge_api_secret: true,
            gateway_reads_ci_start_secret: true,
            opencode_executable: true,
            claude: Some("/usr/bin/claude".into()),
        }
    }

    #[test]
    fn every_refusal() {
        for mode in [Mode::Claude, Mode::Opencode] {
            assert_eq!(refusal(&good(), mode), None);
        }
        let refused = |mode, change: &dyn Fn(&mut Facts), part: &str| {
            let mut facts = good();
            change(&mut facts);
            let why = refusal(&facts, mode).unwrap_or_default();
            assert!(why.contains(part), "{why:?} has no {part:?}");
        };
        let c = Mode::Claude;
        refused(c, &|f| f.euid = Some(1000), "got uid 1000");
        refused(c, &|f| f.euid = None, "got uid unknown");
        refused(c, &|f| f.setpriv = false, "setpriv");
        refused(c, &|f| f.already_started = true, "already started");
        refused(
            c,
            &|f| f.missing = vec!["/stage/x".into()],
            "missing /stage/x",
        );
        refused(c, &|f| f.gateway_reads_config = false, GATEWAY_CONFIG);
        refused(c, &|f| f.gateway_reads_token = false, SECRET);
        refused(
            c,
            &|f| f.gateway_reads_forge_api_secret = false,
            FORGE_API_SECRET,
        );
        refused(
            c,
            &|f| f.gateway_reads_ci_start_secret = false,
            CI_START_SECRET,
        );
        refused(c, &|f| f.claude = None, "claude not found");
        refused(Mode::Opencode, &|f| f.opencode_executable = false, OPENCODE);
    }

    #[test]
    fn a_pid_file_that_names_a_zombie_is_stale() {
        let root = workcell_testkit::TempDir::new("start-zombie");
        let procs = Procs::new(root.path());
        std::fs::create_dir(root.join("7")).unwrap();
        for (state, live) in [('S', true), ('Z', false), ('X', false)] {
            let stat = format!("7 (workcell) {state} 1 7 7{} 100 0\n", " 0".repeat(15));
            std::fs::write(root.join("7/stat"), stat).unwrap();
            assert_eq!(holds_live(&procs, "7\n").unwrap(), live, "{state}");
        }
        assert!(!holds_live(&procs, "8\n").unwrap());
    }

    #[test]
    fn a_pid_file_holds_digits_only() {
        assert_eq!(pid_of("42\n"), Some(42));
        for junk in ["", "\n", "4 2", "-1", "+1", "x", "99999999999"] {
            assert_eq!(pid_of(junk), None, "{junk:?}");
        }
    }

    #[test]
    fn token_and_header() {
        let mut random = [0; 32];
        random[0] = 0xab;
        random[31] = 1;
        let (token, header) = token_files(&random);
        assert_eq!(token.len(), 65);
        assert!(token.starts_with("ab00") && token.ends_with("01\n"));
        assert_eq!(header, format!("Authorization: Bearer {token}"));
    }

    #[test]
    fn serve_runs_with_the_arguments_of_the_start_script() {
        let argv: Vec<String> = serve_argv(Path::new("/stage/bin/lc"))
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv.join(" "),
            "setsid nohup setpriv --reuid 1002 --regid 1002 --groups 1000 \
             --inh-caps +setuid,+setgid --ambient-caps +setuid,+setgid -- \
             /stage/bin/lc start-serve-log /var/lib/wce2e/state/serve/workcell.log \
             /var/lib/wce2e/state/bin/workcell serve --config /stage/gen/engine.json \
             --workflows /stage/workflows --db /var/lib/wce2e/db/serve/workcell.db \
             --listen 127.0.0.1:8080 --auth-token-file /var/lib/wce2e/state/serve/api-token"
        );
    }

    #[test]
    fn inner_arguments() {
        assert_eq!(
            inner_args(Mode::Opencode, true),
            ["start-inner", "--mode", "opencode", "--restart"]
        );
        assert_eq!(inner_args(Mode::Claude, false).len(), 3);
    }

    #[test]
    fn ready_only_when_both_answer() {
        let ready = Look {
            serve_alive: true,
            api: Some(200),
            gateway: Ok(Some(7)),
            healthz: Some(200),
        };
        assert_eq!(readiness(&ready), Readiness::Ready { gateway: 7 });
        let judged = |change: &dyn Fn(&mut Look)| {
            let mut look = ready.clone();
            change(&mut look);
            readiness(&look)
        };
        assert_eq!(judged(&|l| l.api = None), Readiness::Wait);
        for not_ready in [None, Some(503)] {
            assert_eq!(judged(&|l| l.healthz = not_ready), Readiness::Wait);
        }
        let failed = |change: &dyn Fn(&mut Look), part: &str| {
            let got = judged(change);
            assert!(
                matches!(&got, Readiness::Failed(why) if why.contains(part)),
                "{got:?}"
            );
        };
        failed(&|l| l.serve_alive = false, "serve exited");
        failed(&|l| l.api = Some(401), "HTTP 401");
        failed(&|l| l.gateway = Ok(None), "no agentgateway child");
        failed(&|l| l.gateway = Err("x".into()), "cannot be looked for");
    }
}
