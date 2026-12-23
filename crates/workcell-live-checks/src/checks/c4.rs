//! Check 4: a real harness step through the engine (hello).
//!
//! Runs as the serve uid: it reads serve's token file, database and log. While the run is live it
//! copies the engine's srt settings for checks 2 and 3. In opencode mode it also counts the
//! chat-completions requests agentgateway logged during the run, and leaves them for check 5.

use std::fmt::Write as _;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use workcell_engine::acp::SessionDir;
use workcell_engine::{Event, EventKind};

use super::{API_TOKEN_FILE, CheckContext};
use crate::api::{Api, ApiError, RunState, SERVE_PORT, read_events};
use crate::procs::Procs;
use crate::settings::Mode;
use crate::verdict::Verdict;

const STATE: &str = "/var/lib/wce2e/state";
const SERVE_DIR: &str = "/var/lib/wce2e/state/serve";
const DATABASE: &str = "/var/lib/wce2e/db/serve/workcell.db";
const SESSIONS_ROOT: &str = "/var/lib/wce2e/sessions/runs";
const SERVE_LOG: &str = "/var/lib/wce2e/state/serve/workcell.log";
const WORK_DIR: &str = "/work";
const HELLO: &str = "hello.txt";
/// The line `workflows/hello.yaml` asks for.
const HELLO_LINE: &str = "hello from workcell";
const HARNESS_UID: u32 = 1000;
const OPENCODE: &str = "/usr/local/bin/opencode";
const GATEWAY_LINE: &str = "agentgateway: ";
const EXPECTED: [EventKind; 8] = [
    EventKind::RunStarted,
    EventKind::StepStarted,
    EventKind::SessionStarted,
    EventKind::PromptSent,
    EventKind::PermissionDecided,
    EventKind::TurnEnded,
    EventKind::StepCompleted,
    EventKind::RunCompleted,
];

/// Where the evidence check 4 leaves for check 5 is.
pub(super) fn evidence_path(run_id: &str) -> PathBuf {
    Path::new(SERVE_DIR).join(format!("c5-evidence-{run_id}.txt"))
}

/// Where checks 2 and 3 look for the copy of the engine's srt settings.
fn captured_path(run_id: &str) -> PathBuf {
    Path::new(SERVE_DIR).join(format!("captured-srt-settings-{run_id}.json"))
}

/// What is known about `hello.txt` before the run. Only `Absent` lets the check pass.
#[derive(Debug, PartialEq, Eq)]
enum Before {
    Absent,
    Present,
    Unknown(String),
}

/// Absent only when the directory was listed in full and does not hold the file.
fn before_run(dir: &Path, name: &str) -> Before {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => return Before::Unknown(error.to_string()),
    };
    for entry in entries {
        match entry {
            Ok(entry) if entry.file_name() == name => return Before::Present,
            Ok(_) => {}
            Err(error) => return Before::Unknown(error.to_string()),
        }
    }
    Before::Absent
}

/// `hello.txt` after the run.
#[derive(Debug, PartialEq, Eq)]
enum Hello {
    Missing,
    NotAFile,
    // Only Unix has an owner to read; elsewhere the check builds but never runs.
    #[cfg_attr(not(unix), allow(dead_code))]
    File {
        uid: u32,
        content: Vec<u8>,
    },
    Unknown(String),
}

#[cfg(unix)]
fn owned_file(path: &Path, metadata: &std::fs::Metadata) -> Hello {
    use std::os::unix::fs::MetadataExt as _;
    match std::fs::read(path) {
        Ok(content) => Hello::File {
            uid: metadata.uid(),
            content,
        },
        Err(error) => Hello::Unknown(error.to_string()),
    }
}

#[cfg(not(unix))]
fn owned_file(_: &Path, _: &std::fs::Metadata) -> Hello {
    Hello::Unknown("no owner on this system".into())
}

fn after_run(path: &Path) -> Hello {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => owned_file(path, &metadata),
        Ok(_) => Hello::NotAFile,
        Err(error) if error.kind() == ErrorKind::NotFound => Hello::Missing,
        Err(error) => Hello::Unknown(error.to_string()),
    }
}

/// One line that is the asked one. The prompt ends its sentence right after the line, so a final
/// period and trailing white space are both allowed; nothing else is.
fn is_hello_line(content: &[u8]) -> bool {
    std::str::from_utf8(content).is_ok_and(|text| {
        let line = text.trim_end();
        line.strip_suffix('.').unwrap_or(line) == HELLO_LINE
    })
}

/// The first expected kind that does not follow the ones before it.
fn missing_kinds(kinds: &[EventKind]) -> Vec<&'static str> {
    let mut rest = kinds;
    let mut missing = Vec::new();
    for expected in EXPECTED {
        match rest.iter().position(|kind| *kind == expected) {
            Some(at) => rest = &rest[at + 1..],
            None => missing.push(expected.as_str()),
        }
    }
    missing
}

/// The first number of the version text is major 2.
fn is_opencode_2(version: &str) -> bool {
    version
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .strip_prefix("2.")
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

#[derive(Debug)]
struct Observed {
    /// The version text, in opencode mode.
    opencode: Option<String>,
    before: Before,
    state: RunState,
    kinds: Vec<EventKind>,
    hello: Hello,
}

fn state_word(state: RunState) -> &'static str {
    match state {
        RunState::Running => "running",
        RunState::Completed => "completed",
        RunState::Failed => "failed",
        RunState::Interrupted => "interrupted",
    }
}

fn hello_problem(hello: &Hello) -> Option<String> {
    match hello {
        Hello::Missing => Some("hello.txt does not exist".into()),
        Hello::NotAFile => Some("hello.txt is not a regular file".into()),
        Hello::Unknown(why) => Some(format!("hello.txt could not be read ({why})")),
        Hello::File { uid, content } => {
            if *uid != HARNESS_UID {
                Some(format!(
                    "hello.txt is owned by uid {uid}, not the harness uid {HARNESS_UID}"
                ))
            } else if is_hello_line(content) {
                None
            } else {
                Some(format!(
                    "hello.txt ({} bytes) is not the single line '{HELLO_LINE}'",
                    content.len()
                ))
            }
        }
    }
}

fn judge(mode: Mode, seen: &Observed) -> Verdict {
    let version = seen.opencode.as_deref().unwrap_or("unknown");
    if mode == Mode::Opencode && !is_opencode_2(version) {
        return Verdict::fail(format!(
            "{OPENCODE} reports \"{version}\", which is not 2.x; Workcell supports only opencode \
             2.x"
        ));
    }
    let missing = missing_kinds(&seen.kinds);
    let problem = hello_problem(&seen.hello);
    if seen.state != RunState::Completed || !missing.is_empty() || problem.is_some() {
        let order = if missing.is_empty() {
            "true".to_owned()
        } else {
            format!("false (missing or out of order: {})", missing.join(", "))
        };
        return Verdict::fail(format!(
            "run state={}, events in order={order}, {}",
            state_word(seen.state),
            problem.unwrap_or_else(|| "hello.txt as asked".into())
        ));
    }
    match &seen.before {
        Before::Present => Verdict::not_run(
            "hello.txt was already there before the run, so it does not show what this run wrote",
        ),
        Before::Unknown(why) => Verdict::not_run(format!(
            "it could not be confirmed that hello.txt was absent before the run ({why})"
        )),
        Before::Absent => {
            let who = match mode {
                Mode::Claude => "Claude Code".to_owned(),
                Mode::Opencode => format!("opencode {version}"),
            };
            Verdict::pass(format!(
                "{who} wrote hello.txt with the asked line through the engine; run completed and \
                 the eight expected events appear in order"
            ))
        }
    }
}

fn opencode_version() -> String {
    let home = Path::new(SERVE_DIR).join("oc-version-home");
    let text = std::fs::create_dir_all(&home).and_then(|()| {
        Command::new(OPENCODE)
            .arg("--version")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
            .env("OPENCODE_DISABLE_MODELS_FETCH", "1")
            .output()
    });
    match text {
        Ok(output) if output.status.success() => {
            last_line(&String::from_utf8_lossy(&output.stdout))
        }
        Ok(output) => format!("unknown ({})", output.status),
        Err(error) => format!("unknown ({})", error.kind()),
    }
}

fn last_line(text: &str) -> String {
    let line = text.trim().lines().last().unwrap_or_default();
    line.chars().take(60).collect()
}

/// Copies the live settings file, once it is whole, to where other uids can read it. It holds no
/// secret.
fn capture(live: &Path, to: &Path) -> Result<(), String> {
    let bytes = std::fs::read(live).map_err(|error| match error.kind() {
        ErrorKind::NotFound => "the engine's file was not seen".to_owned(),
        _ => format!("the engine's file cannot be read: {error}"),
    })?;
    serde_json::from_slice::<Value>(&bytes)
        .map_err(|_| "the engine's file was not whole JSON".to_owned())?;
    write_readable(to, &bytes).map_err(|error| format!("the copy cannot be written: {error}"))
}

fn write_readable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))?;
    }
    Ok(())
}

/// agentgateway's log lines that mention a chat-completions request.
#[derive(Debug, Default, PartialEq, Eq)]
struct ChatLines {
    /// Path `.../chat/completions` with a 2xx `http.status`.
    successful: usize,
    other_status: usize,
    no_status: usize,
}

fn chat_lines(log: &[u8]) -> ChatLines {
    let mut lines = ChatLines::default();
    for line in String::from_utf8_lossy(log).lines() {
        if !line.starts_with(GATEWAY_LINE) || !line.contains("chat/completions") {
            continue;
        }
        let field = |name: &str| {
            line.split_whitespace()
                .find_map(|word| word.strip_prefix(name))
                .map(|value| value.trim_matches('"'))
        };
        let path = field("http.path=").is_some_and(|path| path.ends_with("/chat/completions"));
        match field("http.status=").and_then(|status| status.parse::<u16>().ok()) {
            Some(200..=299) if path => lines.successful += 1,
            Some(_) => lines.other_status += 1,
            None => lines.no_status += 1,
        }
    }
    lines
}

/// The chat lines written after the first `before` bytes. `None` when that cannot be told: the log
/// shrank, or holds no agentgateway line at all, so it is not where the gateway writes.
fn chat_lines_since(before: usize, after: &[u8]) -> Option<ChatLines> {
    let new = after.get(before..)?;
    String::from_utf8_lossy(after)
        .lines()
        .any(|line| line.starts_with(GATEWAY_LINE))
        .then(|| chat_lines(new))
}

fn count_line(count: Option<&ChatLines>) -> String {
    let counted = count.map_or_else(
        || "log not readable".to_owned(),
        |lines| {
            format!(
                "{} with a successful status, {} with another status, {} with no status (the log \
                 line names no run; the count is of lines written while this run ran)",
                lines.successful, lines.other_status, lines.no_status
            )
        },
    );
    format!("agentgateway log lines mentioning chat/completions during the run: {counted}")
}

fn evidence_text(version: &str, state: RunState, count: Option<&ChatLines>) -> String {
    let oc2 = if is_opencode_2(version) { "yes" } else { "no" };
    let lines = count.map_or_else(|| "-1".to_owned(), |c| c.successful.to_string());
    format!(
        "version={version}\noc2={oc2}\nstate={}\nchat_lines={lines}\n",
        state_word(state)
    )
}

fn new_run_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    format!("e2e-{}", base36(millis))
}

fn base36(mut number: u128) -> String {
    let mut digits = Vec::new();
    loop {
        let digit = u32::try_from(number % 36).unwrap_or_default();
        digits.extend(char::from_digit(digit, 36));
        number /= 36;
        if number == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

fn failed_to_run(context: &mut CheckContext<'_>, why: &str) -> Verdict {
    context.evidence(&format!("error: {why}"));
    Verdict::fail("the check itself failed to run")
}

fn event_lines(events: &[Event]) -> Vec<String> {
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    let mut lines = vec![format!("event kinds in order: {}", kinds.join(" > "))];
    for event in events {
        if matches!(event.kind, EventKind::StepFailed | EventKind::RunFailed) {
            let mut line = format!("{} payload: ", event.kind.as_str());
            let payload: String = event.payload.to_string().chars().take(400).collect();
            let _ = write!(line, "{payload}");
            lines.push(line);
        }
    }
    lines
}

fn look_before(context: &mut CheckContext<'_>, hello_path: &Path) -> Before {
    let before = before_run(Path::new(WORK_DIR), HELLO);
    context.evidence(&format!(
        "{} before the run: {}",
        hello_path.display(),
        match &before {
            Before::Absent => "absent".to_owned(),
            Before::Present => "still there".to_owned(),
            Before::Unknown(why) => format!("unknown ({why})"),
        }
    ));
    before
}

/// The evidence lines about the events and the file.
fn report(context: &mut CheckContext<'_>, seen: &Observed, hello_path: &Path) {
    let missing = missing_kinds(&seen.kinds);
    context.evidence(&match missing.first() {
        None => "expected event kinds in order: yes".to_owned(),
        Some(first) => {
            format!("expected event kinds in order: no, first one missing or out of order: {first}")
        }
    });
    match &seen.hello {
        Hello::File { uid, content } => {
            context.evidence(&format!(
                "{} exists: yes, {} bytes, owner uid {uid}",
                hello_path.display(),
                content.len()
            ));
            let text: String = String::from_utf8_lossy(content).chars().take(80).collect();
            context.evidence(&format!("{} content: {text:?}", hello_path.display()));
        }
        other => context.evidence(&format!("{}: {other:?}", hello_path.display())),
    }
}

/// Counts the gateway's chat lines of this run and leaves them for check 5.
fn leave_evidence(
    context: &mut CheckContext<'_>,
    run_id: &str,
    version: &str,
    state: RunState,
    log_before: Option<usize>,
) {
    let count = log_before.and_then(|before| {
        let after = std::fs::read(SERVE_LOG).ok()?;
        chat_lines_since(before, &after)
    });
    context.evidence(&count_line(count.as_ref()));
    let text = evidence_text(version, state, count.as_ref());
    if let Err(error) = write_readable(&evidence_path(run_id), text.as_bytes()) {
        context.evidence(&format!(
            "the evidence for check 5 was not written: {error}"
        ));
    }
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let mode = context.settings.mode;
    let opencode = (mode == Mode::Opencode).then(opencode_version);
    if let Some(version) = &opencode {
        context.evidence(&format!("{OPENCODE} --version: {version}"));
    }
    let log_before = opencode
        .as_ref()
        .and_then(|_| std::fs::read(SERVE_LOG).ok())
        .map(|log| log.len());
    let hello_path = Path::new(WORK_DIR).join(HELLO);
    let before = look_before(context, &hello_path);
    let run_id = new_run_id();
    context.report_run_id(&run_id);

    let api = match Api::from_token_file(SERVE_PORT, Path::new(API_TOKEN_FILE)) {
        Ok(api) => api,
        Err(error) => return failed_to_run(context, &error.to_string()),
    };
    let procs = Procs::default();
    let serve = match procs.serve(Path::new(STATE)) {
        Ok(Some(serve)) => serve,
        Ok(None) => return failed_to_run(context, "serve's process was not found"),
        Err(error) => return failed_to_run(context, &error.to_string()),
    };
    let live = match SessionDir::locate(Path::new(SESSIONS_ROOT), &run_id, "coder") {
        Ok(dir) => dir.srt_settings,
        Err(error) => return failed_to_run(context, &error.to_string()),
    };
    if let Err(error) = api.start_run("hello", &run_id, None) {
        context.evidence(&format!("POST /v1/runs: {error}"));
        return Verdict::fail("the control plane did not accept the run");
    }
    context.evidence("POST /v1/runs: HTTP 202");

    let started = Instant::now();
    // The engine deletes the session directory when the run ends, so copy while it runs.
    let copy = captured_path(&run_id);
    let mut captured = capture(&live, &copy);
    let end = api.wait_for_end(
        &run_id,
        // A process that cannot be read is not shown to be gone.
        || procs.is_alive(serve).unwrap_or(true),
        || {
            if captured.is_err() {
                captured = capture(&live, &copy);
            }
        },
    );
    context.evidence(&match &captured {
        Ok(()) => format!(
            "engine srt settings captured during the run: yes, {}",
            copy.display()
        ),
        Err(why) => format!("engine srt settings captured during the run: no ({why})"),
    });
    let end = match end {
        Ok(end) => end,
        Err(error @ ApiError::Status { status, .. }) => {
            context.evidence(&format!("GET /v1/runs/{run_id}: {error}"));
            return Verdict::fail(format!("reading the run state gave HTTP {status}, not 200"));
        }
        Err(error) => return failed_to_run(context, &error.to_string()),
    };
    context.evidence(&format!(
        "run state after {} s: {}",
        started.elapsed().as_secs(),
        state_word(end.state)
    ));
    let steps: String = end.body["steps"].to_string().chars().take(300).collect();
    context.evidence(&format!("steps: {steps}"));

    let events = match read_events(Path::new(DATABASE), &run_id) {
        Ok(events) => events,
        Err(error) => return failed_to_run(context, &error.to_string()),
    };
    for line in event_lines(&events) {
        context.evidence(&line);
    }
    let seen = Observed {
        opencode,
        before,
        state: end.state,
        kinds: events.iter().map(|e| e.kind).collect(),
        hello: after_run(&hello_path),
    };
    report(context, &seen, &hello_path);
    if let Some(version) = &seen.opencode {
        leave_evidence(context, &run_id, version, seen.state, log_before);
    }
    judge(mode, &seen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verdict::Status;

    fn good() -> Observed {
        let mut kinds = EXPECTED.to_vec();
        kinds.insert(4, EventKind::ToolCallUnasked);
        Observed {
            opencode: None,
            before: Before::Absent,
            state: RunState::Completed,
            kinds,
            hello: file(HARNESS_UID, "hello from workcell"),
        }
    }

    fn file(uid: u32, content: &str) -> Hello {
        Hello::File {
            uid,
            content: content.into(),
        }
    }

    fn judged(change: impl FnOnce(&mut Observed)) -> Status {
        let mut seen = good();
        change(&mut seen);
        judge(Mode::Claude, &seen).status
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wlc-c4-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_good_run_passes() {
        assert_eq!(judged(|_| {}), Status::Pass);
    }

    #[test]
    fn state_and_events() {
        for state in [RunState::Failed, RunState::Interrupted, RunState::Running] {
            assert_eq!(judged(|seen| seen.state = state), Status::Fail);
        }
        for expected in EXPECTED {
            let status = judged(|seen| seen.kinds.retain(|k| *k != expected));
            assert_eq!(status, Status::Fail, "{}", expected.as_str());
        }
        assert_eq!(judged(|seen| seen.kinds.swap(0, 1)), Status::Fail);
    }

    #[test]
    fn hello_file() {
        let bad = [
            Hello::Missing,
            Hello::NotAFile,
            Hello::Unknown("denied".into()),
            file(1002, "hello from workcell"),
            file(0, "hello from workcell"),
            file(HARNESS_UID, ""),
            file(HARNESS_UID, "hello"),
            file(HARNESS_UID, "Hello from workcell"),
            file(HARNESS_UID, "hello from workcell\nmore"),
        ];
        for hello in bad {
            let shown = format!("{hello:?}");
            assert_eq!(judged(|seen| seen.hello = hello), Status::Fail, "{shown}");
        }
        for good in ["hello from workcell\n", "hello from workcell.\r\n"] {
            assert_eq!(
                judged(|seen| seen.hello = file(HARNESS_UID, good)),
                Status::Pass,
                "{good:?}"
            );
        }
    }

    #[test]
    fn the_file_after_the_run() {
        let dir = scratch("after");
        assert_eq!(after_run(&dir.join(HELLO)), Hello::Missing);
        assert_eq!(after_run(&dir), Hello::NotAFile);
        std::fs::write(dir.join(HELLO), "x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let uid = std::fs::metadata(&dir).unwrap().uid();
            assert_eq!(after_run(&dir.join(HELLO)), file(uid, "x"));
            std::os::unix::fs::symlink(dir.join(HELLO), dir.join("link")).unwrap();
            assert_eq!(after_run(&dir.join("link")), Hello::NotAFile);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stale_file_never_passes() {
        for before in [Before::Present, Before::Unknown("denied".into())] {
            assert_eq!(judged(|seen| seen.before = before), Status::NotRun);
        }
        assert_eq!(
            judged(|seen| {
                seen.before = Before::Present;
                seen.state = RunState::Failed;
            }),
            Status::Fail
        );
        let dir = scratch("before");
        assert_eq!(before_run(&dir, HELLO), Before::Absent);
        std::fs::write(dir.join(HELLO), "old").unwrap();
        assert_eq!(before_run(&dir, HELLO), Before::Present);
        // A directory that cannot be listed is not an absent file.
        assert!(matches!(
            before_run(&dir.join("none"), HELLO),
            Before::Unknown(_)
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_opencode_2() {
        for good in ["opencode v2.6.6", "2.0.0"] {
            assert!(is_opencode_2(good), "{good}");
        }
        for bad in ["", "1.2.3", "v12.0", "2", "2.x", "unknown (exit status: 1)"] {
            assert!(!is_opencode_2(bad), "{bad}");
        }
        let mut seen = good();
        seen.opencode = Some("opencode v1.9.0".into());
        assert_eq!(judge(Mode::Opencode, &seen).status, Status::Fail);
        seen.opencode = Some("opencode v2.6.6".into());
        assert_eq!(judge(Mode::Opencode, &seen).status, Status::Pass);
        assert_eq!(last_line("warning\n2.1.0\n\n"), "2.1.0");
    }

    fn line(path: &str, status: &str) -> String {
        format!(
            "agentgateway: 2026-01-01T00:00:00Z\tinfo\trequest gateway=a/b http.method=POST \
             http.path={path} http.version=HTTP/1.1 {status} duration=1ms\n"
        )
    }

    #[test]
    fn only_successful_new_lines_count() {
        let chat = "/v1/chat/completions";
        let old = line(chat, "http.status=200");
        let mut log = old.clone();
        for status in [
            "http.status=200",
            "http.status=401",
            "http.status=502",
            "x=1",
        ] {
            log += &line(chat, status);
        }
        log += &line("/v1/models", "http.status=200");
        log += "serve: chat/completions http.status=200\n";
        let counted = chat_lines_since(old.len(), log.as_bytes()).unwrap();
        assert_eq!(
            counted,
            ChatLines {
                successful: 1,
                other_status: 2,
                no_status: 1,
            }
        );
        assert_eq!(
            chat_lines_since(old.len(), old.as_bytes()),
            Some(ChatLines::default())
        );
        // A shrunk log, and one with no gateway line, say nothing.
        assert_eq!(chat_lines_since(old.len() + 1, old.as_bytes()), None);
        assert_eq!(chat_lines_since(0, b"listening on\n"), None);
        assert!(count_line(None).ends_with("log not readable"));
    }

    #[test]
    fn evidence_for_check_5() {
        let count = ChatLines {
            successful: 3,
            other_status: 1,
            no_status: 0,
        };
        assert_eq!(
            evidence_text("opencode v2.6.6", RunState::Completed, Some(&count)),
            "version=opencode v2.6.6\noc2=yes\nstate=completed\nchat_lines=3\n"
        );
        assert!(evidence_text("1.0", RunState::Failed, None).ends_with("chat_lines=-1\n"));
    }

    #[test]
    fn capture_takes_a_whole_file_and_says_why_not() {
        let dir = scratch("capture");
        let (live, copy) = (dir.join("live.json"), dir.join("copy.json"));
        assert!(capture(&live, &copy).unwrap_err().contains("not seen"));
        std::fs::write(&live, "{\"a\":").unwrap();
        assert!(capture(&live, &copy).unwrap_err().contains("whole"));
        assert!(!copy.exists());
        std::fs::write(&live, "{}").unwrap();
        capture(&live, &copy).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"{}");
        assert!(capture(&live, &dir.join("no/copy.json")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn run_ids_are_plain() {
        assert_eq!(base36(0), "0");
        assert_eq!(base36(36 * 36 + 35), "10z");
        assert!(new_run_id().starts_with("e2e-"));
    }
}
