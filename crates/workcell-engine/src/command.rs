//! The command runner: one shell command of a workflow command step, in its own sandbox with no
//! harness and no secrets (docs/adr/0024-a-workcell-runs-one-task.md, point 4). Its network is
//! that of the step's profile (docs/adr/0037, D1): by default none unless the config names hosts
//! for command steps, and for `forge-git` the git route alone.
//!
//! The session directory, the environment, the srt wrapping, the drop to the harness uid and the
//! process group are the ones agent steps use ([`crate::acp`]). All command steps of a run share
//! the session directory `<sessions_root>/<run_id>/_command/`, with one srt settings file for
//! each profile.
//!
//! The process tree, srt included, is started in the session's `start` directory, because srt
//! puts mask files into the directory it is started in. [`WORKSPACE_WRAPPER`] then changes into
//! the workspace inside the sandbox.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_process::Stdio;
use futures_lite::{AsyncRead, AsyncReadExt};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::acp::process::{Ended, spawn_group};
use crate::acp::session::{harness_user_command, owned_path_env, safe_directory_env};
use crate::acp::{
    LaunchSpec, SessionDir, SessionError, is_engine_owned_name, session_env, wrap_command,
};
use crate::config::{GitRouteConfig, HarnessEnvironment, SandboxConfig};
use crate::executor::StepError;
use crate::model::{NonZeroExit, SandboxProfile};
use crate::profile::Profile;

/// The session directory name of command steps, in the place of an agent name. The engine config
/// refuses an agent with this name.
pub const COMMAND_SESSION_NAME: &str = "_command";

/// The srt settings file of `forge-git` command steps, next to
/// [`crate::acp::SRT_SETTINGS_FILE`], which holds the `workspace` profile.
const FORGE_GIT_SRT_SETTINGS_FILE: &str = "srt-settings-forge-git.json";

/// How much of each output stream is kept: the last bytes. It caps the bytes held while reading
/// and then the length of the stream as a JSON string (without the quotes), which is what the
/// engine's step result limit counts: a control byte takes up to six bytes there.
pub const OUTPUT_TAIL_BYTES: usize = 256 * 1024;

/// Under srt, the most the script, the arguments, the step variables, [`WORKSPACE_WRAPPER`] and
/// the workspace path may hold together. srt hands the whole command line to its inner shell as
/// one argument, and the kernel limits one argument to 131,072 bytes; the rest of that is left for
/// quoting and srt's own wrapping.
pub const SRT_COMMAND_LIMIT_BYTES: usize = 100_000;

/// The script of the shell that changes into the workspace and then becomes the command. `$1` is
/// the workspace and the rest is the command: no run value is ever part of this text. `-P` makes
/// `pwd` name the real directory. Right before it becomes the command it writes [`START_MARKER`] to
/// stderr, and it exits without running the command when that write fails. A process tree that ends without it (the sandbox or `setpriv` failed, or the `cd` did)
/// is a failed step whatever the step says about exit codes.
pub const WORKSPACE_WRAPPER: &str = "cd -P -- \"$1\" || { \
    echo 'workcell: cannot enter the workspace' >&2; exit 125; }; shift; \
    echo 'workcell: command started' >&2 || exit 125; exec \"$@\"";

/// The line [`WORKSPACE_WRAPPER`] writes to stderr before the command. Its first occurrence
/// anywhere in the stream counts, and exactly those bytes are taken out of the stored stderr: the
/// launchers (srt, bubblewrap, `setpriv`) may have written output before it, with or without a last
/// newline. Nothing the workflow or an agent controls runs before the wrapper, so the first
/// occurrence can only be the wrapper's.
///
/// Its first byte occurs nowhere else in it, which [`Tail::find_marker`] relies on.
const START_MARKER: &[u8] = b"workcell: command started\n";

/// How much of stderr the error of a failed command carries: the last bytes.
const ERROR_STDERR_BYTES: usize = 2048;

/// How long to wait for the output readers after the process group is gone. Only a process that
/// left the group can still hold a pipe open.
const DRAIN_WAIT: Duration = Duration::from_secs(2);

/// Git settings that shut out system and user config, hooks, the fsmonitor, prompts and every
/// transport but local files (there is no network by default; [`launch_spec`] adds `https` when
/// hosts are allowed, or `http` for the git route). The repository's own config still applies
/// apart from the two keys named here.
const HARDENING_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_COUNT", "2"),
    ("GIT_CONFIG_KEY_0", "core.hooksPath"),
    ("GIT_CONFIG_VALUE_0", "/dev/null"),
    ("GIT_CONFIG_KEY_1", "core.fsmonitor"),
    ("GIT_CONFIG_VALUE_1", "false"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_ALLOW_PROTOCOL", "file"),
];

/// How many `GIT_CONFIG_KEY_n` pairs [`HARDENING_ENV`] holds: the number of the next one.
const HARDENING_GIT_PAIRS: usize = 2;

/// The shell that runs the script.
const SHELL: &str = "/bin/sh";

/// Whether a command step may not set the variable `name`: the engine owns it, it is one of the
/// git hardening variables, or it starts with `GIT_CONFIG`. ASCII case is ignored.
#[must_use]
pub fn is_reserved_env_name(name: &str) -> bool {
    is_engine_owned_name(name)
        || HARDENING_ENV
            .iter()
            .any(|(reserved, _)| reserved.eq_ignore_ascii_case(name))
        || name
            .get(.."GIT_CONFIG".len())
            .is_some_and(|start| start.eq_ignore_ascii_case("GIT_CONFIG"))
}

/// A letter or underscore, then letters, digits or underscores: the rule of the workflow parser.
fn is_variable_name(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// One command to run. Every value is already evaluated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRequest {
    /// The run the step belongs to.
    pub run_id: String,
    /// The working directory: an absolute path of an existing directory. Writable in the sandbox.
    pub workspace: PathBuf,
    /// The script text, run by `sh -c`.
    pub command: String,
    /// What the script sees as `$1`, `$2` and so on.
    pub arguments: Vec<String>,
    /// The step's variables. Reserved names ([`is_reserved_env_name`]) are refused.
    pub environment: BTreeMap<String, String>,
    /// The step's own time limit; the runner's default when `None`.
    pub timeout: Option<Duration>,
    /// What a non-zero exit status means.
    pub non_zero_exit: NonZeroExit,
    /// The sandbox profile the command runs under.
    pub profile: SandboxProfile,
}

/// Runs command steps.
#[derive(Debug, Clone)]
pub struct CommandRunner {
    environment: HarnessEnvironment,
    default_timeout: Duration,
    allowed_domains: Vec<String>,
    git_route: Option<GitRouteConfig>,
    /// What a test changes about the command's process. The field does not exist outside tests.
    #[cfg(all(test, unix))]
    seam: TestSeam,
}

/// Test seam: applied to the process of each command right after it is started. `None` leaves the
/// production behaviour.
#[cfg(all(test, unix))]
#[derive(Debug, Clone, Default)]
struct TestSeam {
    /// The time limit passes when this is notified.
    limit_expiry: Option<Arc<tokio::sync::Notify>>,
    term_grace: Option<Duration>,
    kill_grace: Option<Duration>,
}

#[cfg(all(test, unix))]
impl TestSeam {
    fn apply(&self, process: &mut crate::acp::process::HarnessProcess) {
        if let Some(expired) = &self.limit_expiry {
            process.set_limit_expiry(Arc::clone(expired));
        }
        if let Some(grace) = self.term_grace {
            process.set_term_grace(grace);
        }
        if let Some(grace) = self.kill_grace {
            process.set_kill_grace(grace);
        }
    }
}

impl CommandRunner {
    /// A runner with the engine's session root, sandbox and harness user, and the time limit of a
    /// step that names none.
    #[must_use]
    pub fn new(environment: HarnessEnvironment, default_timeout: Duration) -> Self {
        Self {
            environment,
            default_timeout,
            allowed_domains: Vec::new(),
            git_route: None,
            #[cfg(all(test, unix))]
            seam: TestSeam::default(),
        }
    }

    /// The hosts `workspace` commands may reach; none by default. Only srt enforces the list: with
    /// no sandbox the network is open whatever it holds.
    #[must_use]
    pub fn with_allowed_domains(mut self, allowed_domains: Vec<String>) -> Self {
        self.allowed_domains = allowed_domains;
        self
    }

    /// The git route `forge-git` commands reach; none by default, and such a command is then
    /// refused.
    #[must_use]
    pub fn with_git_route(mut self, git_route: Option<GitRouteConfig>) -> Self {
        self.git_route = git_route;
        self
    }

    /// Whether the config names a git route.
    pub(crate) fn has_git_route(&self) -> bool {
        self.git_route.is_some()
    }

    /// The session root, sandbox and harness user the runner was made with.
    pub(crate) fn environment(&self) -> &HarnessEnvironment {
        &self.environment
    }

    /// Run one command to its end and return
    /// `{"code", "stdout", "stderr", "stdoutTruncated", "stderrTruncated"}`. Dropping the future
    /// kills the command's process group. Must run inside a tokio runtime with the time driver.
    ///
    /// # Errors
    ///
    /// A [`StepError`] of kind `TimedOut` when the time limit passed. Of kind `Failed` when a
    /// variable name is reserved or not a name, the profile is `forge-git` and there is no git
    /// route or no sandbox, the workspace is not an absolute existing
    /// directory, under srt the command is longer than [`SRT_COMMAND_LIMIT_BYTES`], the session
    /// cannot be prepared, the command cannot be started or stopped, the process ended before the
    /// script was started, it was ended by a signal, or it exited non-zero under
    /// [`NonZeroExit::Fail`].
    pub async fn run(&self, request: &CommandRequest) -> Result<Value, StepError> {
        for name in request.environment.keys() {
            if !is_variable_name(name) {
                return Err(StepError::failed(format!(
                    "`{name}` is not an environment variable name"
                )));
            }
            if is_reserved_env_name(name) {
                return Err(StepError::failed(format!(
                    "`{name}` is reserved: a command step cannot set it"
                )));
            }
        }
        let profile = self.profile(request.profile)?;
        if matches!(self.environment.sandbox, SandboxConfig::Srt { .. }) {
            let size = command_bytes(request);
            if size > SRT_COMMAND_LIMIT_BYTES {
                return Err(StepError::failed(format!(
                    "the script, arguments and environment of the command, with the workspace \
                     path and the engine's wrapper, are {size} bytes, over the limit of \
                     {SRT_COMMAND_LIMIT_BYTES} bytes under srt"
                )));
            }
        }
        let workspace = &request.workspace;
        if !workspace.is_absolute() || !workspace.is_dir() {
            return Err(StepError::failed(format!(
                "the workspace is not an absolute path of an existing directory: {}",
                workspace.display()
            )));
        }

        let user = self.environment.harness_user;
        let sandbox = self.sandbox(profile);
        let session =
            |e| StepError::failed(format!("cannot prepare the command session directory: {e}"));
        let mut dir = SessionDir::locate(
            &self.environment.sessions_root,
            &request.run_id,
            COMMAND_SESSION_NAME,
        )
        .map_err(session)?;
        if request.profile == SandboxProfile::ForgeGit {
            dir.srt_settings = dir.root.join(FORGE_GIT_SRT_SETTINGS_FILE);
        }
        dir.prepare_as(&[], user).map_err(session)?;
        let start = dir.prepare_start_dir(user).map_err(session)?;
        dir.write_srt_settings_with(&sandbox, workspace, Some(&start), user)
            .map_err(session)?;
        let owned = owned_path_env(&dir).map_err(session)?;

        // git takes srt's proxy variables by itself; only the transport has to be allowed.
        let protocols = match request.profile {
            SandboxProfile::Workspace if self.allowed_domains.is_empty() => None,
            // Hosts are allowed, so git over HTTPS to them has to work.
            SandboxProfile::Workspace => Some("file:https"),
            // The git route is plain HTTP on loopback.
            SandboxProfile::ForgeGit => Some("file:http"),
        };
        let spec = launch_spec(request, protocols).map_err(session)?;
        // Only the base names are looked up: the spec passes nothing through.
        let env = session_env(&spec, &owned, |name| std::env::var(name).ok());
        let (program, args) = wrap_command(&sandbox, &spec, &dir);
        let (program, args) = match user {
            Some(user) => harness_user_command(user, &program, &args),
            None => (program, args),
        };

        let (process, pipes) = spawn_group(&program, &args, &env, &start, user, Stdio::null())
            .map_err(|e| StepError::failed(format!("cannot start the command: {e}")))?;
        #[cfg(all(test, unix))]
        let process = {
            let mut process = process;
            self.seam.apply(&mut process);
            process
        };
        let stdout = pipes.stdout.map(|p| Capture::start(p, Tail::default()));
        let stderr = pipes
            .stderr
            .map(|p| Capture::start(p, Tail::expecting_marker()));
        let limit = request.timeout.unwrap_or(self.default_timeout);
        let ended = process.run_to_end(limit).await;
        let (stdout, stderr) = tokio::join!(finish(stdout), finish(stderr));
        outcome(ended, limit, request, &stdout, &stderr)
    }

    /// The profile with its parts of the config. `forge-git` without a git route, or without a
    /// sandbox that would keep it to the route, is refused.
    fn profile(&self, profile: SandboxProfile) -> Result<Profile<'_>, StepError> {
        match profile {
            SandboxProfile::Workspace => Ok(Profile::Workspace {
                command_allowed_domains: &self.allowed_domains,
            }),
            SandboxProfile::ForgeGit => {
                if matches!(self.environment.sandbox, SandboxConfig::None {}) {
                    return Err(StepError::failed(
                        "the `forge-git` profile needs the srt sandbox",
                    ));
                }
                match &self.git_route {
                    Some(git_route) => Ok(Profile::ForgeGit { git_route }),
                    None => Err(StepError::failed(
                        "the `forge-git` profile needs a git route, and none is configured",
                    )),
                }
            }
        }
    }

    /// The configured sandbox with the profile's allow list, whatever agents may reach.
    fn sandbox(&self, profile: Profile<'_>) -> SandboxConfig {
        let mut sandbox = self.environment.sandbox.clone();
        if let SandboxConfig::Srt {
            allowed_domains, ..
        } = &mut sandbox
        {
            *allowed_domains = profile.allowed_domains();
        }
        sandbox
    }
}

/// What [`SRT_COMMAND_LIMIT_BYTES`] counts: the wrapper's script, the workspace path, the script,
/// the arguments and `NAME=VALUE` of each step variable.
fn command_bytes(request: &CommandRequest) -> usize {
    WORKSPACE_WRAPPER.len()
        + request.workspace.as_os_str().len()
        + request.command.len()
        + request.arguments.iter().map(String::len).sum::<usize>()
        + request
            .environment
            .iter()
            .map(|(name, value)| name.len() + 1 + value.len())
            .sum::<usize>()
}

/// The command inside the sandbox: `/bin/sh -c <WORKSPACE_WRAPPER> sh <workspace>`, then
/// `/bin/sh -c <command> sh <arguments...>`, the latter behind `env NAME=VALUE...` when the step
/// has variables. The shell is named by its path, so a step's `PATH` does not choose
/// it. The variables are set there, inside the sandbox, and not on the wrappers: a step's
/// `PATH`, `NODE_OPTIONS` or `LD_PRELOAD` would otherwise steer srt or `setpriv`, which run outside
/// it. Git also gets the workspace as a `safe.directory`: with a harness user the engine owns the
/// directory and git, running as another user, would refuse the repository. `protocols` replaces
/// the transports git may use when the step's profile has a network.
fn launch_spec(
    request: &CommandRequest,
    protocols: Option<&str>,
) -> Result<LaunchSpec, SessionError> {
    let mut args: Vec<String> = request
        .environment
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    let program = if args.is_empty() {
        SHELL
    } else {
        args.push(SHELL.to_owned());
        "env"
    };
    args.extend(["-c".to_owned(), request.command.clone(), "sh".to_owned()]);
    args.extend(request.arguments.iter().cloned());
    let mut env_fixed: BTreeMap<String, String> = HARDENING_ENV
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    env_fixed.extend(safe_directory_env(HARDENING_GIT_PAIRS, &request.workspace)?);
    if let Some(protocols) = protocols {
        // Other transports stay off: they are not needed and some of them run a command.
        env_fixed.insert("GIT_ALLOW_PROTOCOL".to_owned(), protocols.to_owned());
    }
    let mut wrapped = vec![
        "-c".to_owned(),
        WORKSPACE_WRAPPER.to_owned(),
        "sh".to_owned(),
        // Not lossy: `safe_directory_env` above refused a path that is not UTF-8.
        request.workspace.to_string_lossy().into_owned(),
        program.to_owned(),
    ];
    wrapped.extend(args);
    Ok(LaunchSpec {
        command: SHELL.to_owned(),
        args: wrapped,
        env_passthrough: Vec::new(),
        env_fixed,
    })
}

/// Turn how the command ended and what it wrote into the step's result.
fn outcome(
    ended: Ended,
    limit: Duration,
    request: &CommandRequest,
    stdout: &Output,
    stderr: &Output,
) -> Result<Value, StepError> {
    if ended.timed_out {
        let mut message = format!("the command ran longer than {limit:?}");
        if let Err(e) = ended.status {
            message = format!("{message}; {e}");
        }
        return Err(StepError::timed_out(message));
    }
    let status = ended
        .status
        .map_err(|e| StepError::failed(format!("the command's exit status is unknown: {e}")))?;
    if !stderr.started {
        return Err(StepError::failed(format!(
            "the command did not start: the sandbox or launcher ended first ({status}){}",
            stderr_end(&stderr.text)
        )));
    }
    let Some(code) = status.code() else {
        return Err(StepError::failed(format!(
            "the command was ended by a signal ({status}){}",
            stderr_end(&stderr.text)
        )));
    };
    if code != 0 && request.non_zero_exit == NonZeroExit::Fail {
        return Err(StepError::failed(format!(
            "the command exited with code {code}{}",
            stderr_end(&stderr.text)
        )));
    }
    Ok(json!({
        "code": code,
        "stdout": stdout.text,
        "stderr": stderr.text,
        "stdoutTruncated": stdout.truncated,
        "stderrTruncated": stderr.truncated,
    }))
}

/// The end of stderr for an error message, or nothing when the command wrote none.
fn stderr_end(stderr: &str) -> String {
    if stderr.is_empty() {
        return String::new();
    }
    let mut start = stderr.len().saturating_sub(ERROR_STDERR_BYTES);
    while !stderr.is_char_boundary(start) {
        start += 1;
    }
    format!("; stderr ends: {}", &stderr[start..])
}

/// The last [`OUTPUT_TAIL_BYTES`] bytes of a stream.
#[derive(Debug, Default)]
struct Tail {
    bytes: Vec<u8>,
    truncated: bool,
    /// The search for [`START_MARKER`].
    marker: Marker,
}

/// Where the search for [`START_MARKER`] stands.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Marker {
    /// The stream is not searched.
    #[default]
    NotExpected,
    /// The last bytes held are this many bytes of the start of the marker.
    Matching(usize),
    /// The marker was read and taken out. Nothing more is searched.
    Found,
}

/// What one stream of a finished command held.
#[derive(Debug, Default, PartialEq, Eq)]
struct Output {
    text: String,
    truncated: bool,
    /// Whether the stream held [`START_MARKER`], whose first occurrence `text` does not hold.
    started: bool,
}

impl Tail {
    /// The tail of a stream that should hold [`START_MARKER`].
    fn expecting_marker() -> Self {
        Self {
            marker: Marker::Matching(0),
            ..Self::default()
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        let held = self.bytes.len();
        self.bytes.extend_from_slice(chunk);
        // Before the cut below, so the whole chunk is searched.
        if let Some(end) = self.find_marker(chunk) {
            let end = held + end;
            self.bytes.drain(end - START_MARKER.len()..end);
        }
        // A partly read marker may yet be taken out, so it does not count against the cap.
        let pending = match self.marker {
            Marker::Matching(n) => n,
            Marker::NotExpected | Marker::Found => 0,
        };
        if self.bytes.len() - pending > OUTPUT_TAIL_BYTES {
            let excess = self.bytes.len() - pending - OUTPUT_TAIL_BYTES;
            self.bytes.drain(..excess);
            self.truncated = true;
        }
    }

    /// Carry the search for the marker over `chunk`, which may start or end inside it. When the
    /// marker ends in this chunk, the number of bytes of the chunk up to and including it.
    fn find_marker(&mut self, chunk: &[u8]) -> Option<usize> {
        for (index, &byte) in chunk.iter().enumerate() {
            self.marker = match self.marker {
                Marker::NotExpected | Marker::Found => return None,
                Marker::Matching(n) if START_MARKER[n] == byte => {
                    if n + 1 == START_MARKER.len() {
                        self.marker = Marker::Found;
                        return Some(index + 1);
                    }
                    Marker::Matching(n + 1)
                }
                // The first byte occurs only once in the marker, so after a mismatch the only
                // match that can be under way is one that starts at this byte.
                Marker::Matching(_) => Marker::Matching(usize::from(byte == START_MARKER[0])),
            };
        }
        None
    }

    /// Lossy UTF-8. After a cut, the rest of a character the cut went through is left out. Then
    /// trimmed from the front to [`OUTPUT_TAIL_BYTES`] as a JSON string.
    fn output(&self) -> Output {
        let start = if self.truncated {
            // A character has at most three continuation bytes (`10xxxxxx`).
            self.bytes
                .iter()
                .take(3)
                .take_while(|&&b| b & 0b1100_0000 == 0b1000_0000)
                .count()
        } else {
            0
        };
        let text = String::from_utf8_lossy(&self.bytes[start..]);
        let cut = json_tail_start(&text, OUTPUT_TAIL_BYTES);
        Output {
            text: text[cut..].to_owned(),
            truncated: self.truncated || cut > 0,
            started: self.marker == Marker::Found,
        }
    }
}

/// Where the longest end of `text` that takes at most `cap` bytes inside a JSON string starts. The
/// sizes are the ones `serde_json` writes.
fn json_tail_start(text: &str, cap: usize) -> usize {
    let mut size = 0;
    for (index, character) in text.char_indices().rev() {
        size += match character {
            '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
            '\0'..='\u{1f}' => 6,
            _ => character.len_utf8(),
        };
        if size > cap {
            return index + character.len_utf8();
        }
    }
    0
}

/// A task reading one pipe to its end. Dropping it stops the task.
struct Capture {
    tail: Arc<Mutex<Tail>>,
    task: JoinHandle<()>,
}

impl Capture {
    fn start(mut pipe: impl AsyncRead + Unpin + Send + 'static, tail: Tail) -> Self {
        let tail = Arc::new(Mutex::new(tail));
        let shared = Arc::clone(&tail);
        let task = tokio::spawn(async move {
            let mut buffer = vec![0u8; 16 * 1024];
            loop {
                match pipe.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    // A poisoned lock means the other side panicked; the bytes are still usable.
                    Ok(n) => shared
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(&buffer[..n]),
                }
            }
        });
        Self { tail, task }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Wait [`DRAIN_WAIT`] for the reader to reach the end, then take what it has.
async fn finish(capture: Option<Capture>) -> Output {
    let Some(mut capture) = capture else {
        return Output::default();
    };
    let _ = tokio::time::timeout(DRAIN_WAIT, &mut capture.task).await;
    capture
        .tail
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .output()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tail_keeps_the_last_bytes_and_flags_the_cut() {
        let mut tail = Tail::default();
        tail.push(&vec![b'a'; OUTPUT_TAIL_BYTES]);
        assert!(!tail.output().truncated);
        tail.push(b"end");
        let output = tail.output();
        assert!(output.truncated);
        assert_eq!(output.text.len(), OUTPUT_TAIL_BYTES);
        assert!(output.text.ends_with("aend"));
    }

    #[test]
    fn a_character_the_cut_goes_through_is_left_out() {
        // Two, three and four byte characters, cut after their first byte.
        for character in ["é", "€", "𝄞"] {
            let mut tail = Tail::default();
            tail.push(character.as_bytes());
            let rest = OUTPUT_TAIL_BYTES - (character.len() - 1);
            tail.push(&vec![b'z'; rest]);
            let output = tail.output();
            assert!(output.truncated);
            assert_eq!(output.text, "z".repeat(rest), "{character}");
        }
    }

    #[test]
    fn output_that_was_not_cut_is_only_converted_lossily() {
        let mut tail = Tail::default();
        tail.push(&[0x80, b'a', 0xff]);
        assert_eq!(tail.output().text, "\u{fffd}a\u{fffd}");
    }

    #[test]
    fn the_cut_counts_the_bytes_of_the_json_string() {
        let text = "a\"\\\n\r\t\u{8}\u{c}\0\u{1f}\u{7f}é€𝄞";
        let size = serde_json::to_string(text).unwrap().len() - 2;
        assert_eq!(json_tail_start(text, size), 0);
        assert_eq!(json_tail_start(text, size - 1), 1);
        // Fewer raw bytes than the cap, but not as a JSON string.
        let mut tail = Tail::default();
        tail.push(&vec![0; 100_000]);
        let output = tail.output();
        assert!(output.truncated);
        assert_eq!(output.text.len(), OUTPUT_TAIL_BYTES / 6);
    }

    #[test]
    fn the_error_carries_the_end_of_stderr_on_a_character_boundary() {
        assert_eq!(stderr_end(""), "");
        let long = format!("{}{}", "é".repeat(2000), "!");
        let end = stderr_end(&long);
        assert!(end.ends_with("é!"));
        assert!(end.len() <= "; stderr ends: ".len() + ERROR_STDERR_BYTES);
    }

    #[test]
    fn reserved_names() {
        for name in [
            "HOME",
            "tmpdir",
            "GIT_TERMINAL_PROMPT",
            "git_allow_protocol",
            "GIT_CONFIG",
            "GIT_CONFIG_KEY_7",
            "Git_Config_Parameters",
        ] {
            assert!(is_reserved_env_name(name), "{name}");
        }
        for name in ["PATH", "GIT_AUTHOR_NAME", "GIT", "EXAMPLE", ""] {
            assert!(!is_reserved_env_name(name), "{name}");
        }
        for (name, _) in HARDENING_ENV {
            assert!(is_reserved_env_name(name), "{name}");
        }
    }

    #[test]
    fn the_wrapper_writes_the_marker_that_is_looked_for_right_before_the_command() {
        let line = std::str::from_utf8(START_MARKER).unwrap().trim_end();
        assert!(
            WORKSPACE_WRAPPER.ends_with(&format!("echo '{line}' >&2 || exit 125; exec \"$@\""))
        );
    }

    #[test]
    fn the_first_byte_of_the_marker_occurs_only_once_in_it() {
        assert!(!START_MARKER[1..].contains(&START_MARKER[0]));
    }

    /// The output of a searched stream read in these chunks.
    fn searched(chunks: &[&[u8]]) -> Output {
        let mut tail = Tail::expecting_marker();
        for chunk in chunks {
            tail.push(chunk);
        }
        tail.output()
    }

    #[test]
    fn the_marker_is_found_wherever_the_stream_is_split() {
        let stream = [b"warning\n", START_MARKER, b"after\n"].concat();
        let expected = Output {
            text: "warning\nafter\n".to_owned(),
            truncated: false,
            started: true,
        };
        for split in 0..=stream.len() {
            let (first, second) = stream.split_at(split);
            assert_eq!(searched(&[first, second]), expected, "split at {split}");
        }
        let bytes: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(searched(&bytes), expected);
    }

    #[test]
    fn the_marker_is_found_after_more_output_than_is_kept() {
        let early = b"launcher line\n".repeat(OUTPUT_TAIL_BYTES / 14 * 2);
        assert!(early.len() > OUTPUT_TAIL_BYTES);
        let mut chunks: Vec<&[u8]> = early.chunks(16 * 1024).collect();
        let (first, second) = START_MARKER.split_at(7);
        chunks.extend([first, second, b"after\n".as_slice()]);
        let output = searched(&chunks);
        assert!(output.started);
        assert!(output.truncated);
        assert!(output.text.ends_with("launcher line\nafter\n"));
        assert!(!output.text.contains("workcell:"));
    }

    #[test]
    fn a_long_first_line_does_not_stop_the_search() {
        let long = vec![b'x'; OUTPUT_TAIL_BYTES + 100];
        let mut chunks: Vec<&[u8]> = long.chunks(16 * 1024).collect();
        chunks.extend([b"\n".as_slice(), START_MARKER, b"after\n".as_slice()]);
        let output = searched(&chunks);
        assert!(output.started);
        assert!(output.text.ends_with("x\nafter\n"));
        assert!(!output.text.contains("workcell:"));
    }

    #[test]
    fn a_marker_right_after_text_without_a_newline_is_detected() {
        let expected = Output {
            text: "warnafter\n".to_owned(),
            truncated: false,
            started: true,
        };
        let stream = [b"warn".as_slice(), START_MARKER, b"after\n"].concat();
        assert_eq!(searched(&[&stream]), expected);
        assert_eq!(searched(&[b"warn", START_MARKER, b"after\n"]), expected);
    }

    #[test]
    fn the_search_starts_again_after_a_partial_marker() {
        // Broken off by another byte, and by the first byte of the marker itself.
        for before in ["work and ", "workcell: comm"] {
            let output = searched(&[before.as_bytes(), START_MARKER]);
            assert!(output.started, "{before}");
            assert_eq!(output.text, before);
        }
    }

    #[test]
    fn a_partly_read_marker_does_not_count_against_the_cap() {
        let mut early = vec![b'a'; OUTPUT_TAIL_BYTES];
        early[OUTPUT_TAIL_BYTES - 1] = b'\n';
        let (first, second) = START_MARKER.split_at(7);
        let mut tail = Tail::expecting_marker();
        tail.push(&early);
        tail.push(first);
        tail.push(second);
        assert_eq!(tail.marker, Marker::Found);
        assert!(!tail.truncated);
        assert_eq!(tail.bytes, early);
    }

    #[test]
    fn variable_names() {
        for name in ["A", "_x1"] {
            assert!(is_variable_name(name), "{name}");
        }
        for name in ["", "1A", "A=B", "HOME=/x", "-i", "A B", "A\0"] {
            assert!(!is_variable_name(name), "{name}");
        }
    }

    /// The time limit with a real process. The tests make the limit pass themselves, once the
    /// script has said it is ready.
    #[cfg(unix)]
    mod time_limit {
        use std::path::Path;

        use tokio::sync::Notify;

        use super::*;
        use crate::executor::StepErrorKind;

        /// A time, as a limit or a grace, that no test run reaches.
        const NEVER: Duration = Duration::from_hours(24);

        /// One test's directories, removed on drop.
        struct Rig {
            dir: PathBuf,
        }

        impl Rig {
            fn new(test: &str) -> Self {
                let dir = std::env::temp_dir().join(format!(
                    "workcell-command-limit-{test}-{}",
                    std::process::id()
                ));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(dir.join("work")).unwrap();
                Self { dir }
            }

            fn workspace(&self) -> PathBuf {
                self.dir.join("work")
            }

            fn runner(&self, seam: TestSeam) -> CommandRunner {
                let mut runner = CommandRunner::new(
                    HarnessEnvironment {
                        sessions_root: self.dir.join("sessions"),
                        sandbox: SandboxConfig::None {},
                        harness_user: None,
                    },
                    NEVER,
                );
                runner.seam = seam;
                runner
            }

            fn request(&self, command: &str) -> CommandRequest {
                CommandRequest {
                    run_id: "r1".to_owned(),
                    workspace: self.workspace(),
                    command: command.to_owned(),
                    arguments: Vec::new(),
                    environment: BTreeMap::new(),
                    timeout: Some(NEVER),
                    non_zero_exit: NonZeroExit::Result,
                    profile: SandboxProfile::Workspace,
                }
            }
        }

        impl Drop for Rig {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }

        /// Kills the helper `sleep` of a script if the test fails before it saw it gone.
        struct Helper(Option<String>);

        impl Drop for Helper {
            fn drop(&mut self) {
                if let Some(pid) = &self.0 {
                    let _ = std::process::Command::new("kill")
                        .args(["-KILL", pid])
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }
        }

        /// Wait for a script to write a whole line with a pid to `file`.
        async fn read_pid(file: &Path) -> String {
            loop {
                if let Ok(text) = std::fs::read_to_string(file)
                    && text.ends_with('\n')
                {
                    return text.trim().to_owned();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        /// Wait for the process to end. A zombie counts as gone.
        async fn gone(pid: &str) {
            loop {
                let signalled = std::process::Command::new("kill")
                    .args(["-0", pid])
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success());
                let zombie = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .is_ok_and(|stat| stat.contains(") Z"));
                if !signalled || zombie {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        #[tokio::test]
        async fn the_time_limit_ends_the_whole_group() {
            let rig = Rig::new("group");
            let expired = Arc::new(Notify::new());
            let runner = rig.runner(TestSeam {
                limit_expiry: Some(Arc::clone(&expired)),
                term_grace: None,
                kill_grace: Some(NEVER),
            });
            // The shell and its grandchild both ignore TERM, so only the KILL ends them. A
            // grandchild that ends without writing `pid` ends the step, which fails the test.
            let request = rig.request(
                "trap '' TERM; sh -c 'sleep 86400 & echo $! > pid; wait' & wait; [ -s pid ] || exit 1; sleep 86400",
            );
            let pid_file = rig.workspace().join("pid");
            let run = runner.run(&request);
            tokio::pin!(run);
            let pid = tokio::select! {
                result = &mut run => panic!("the command ended before the limit: {result:?}"),
                pid = read_pid(&pid_file) => pid,
            };
            let mut helper = Helper(Some(pid.clone()));
            let started = tokio::time::Instant::now();
            expired.notify_one();
            let err = run.await.unwrap_err();
            // Both ignore TERM, so the KILL came only after the grace.
            let elapsed = started.elapsed();
            assert!(elapsed >= crate::acp::process::TERM_GRACE, "{elapsed:?}");
            assert_eq!(err.kind, StepErrorKind::TimedOut);
            assert_eq!(
                err.message,
                format!("the command ran longer than {NEVER:?}")
            );
            gone(&pid).await;
            helper.0 = None;
        }

        #[tokio::test]
        async fn the_time_limit_sends_term_first() {
            let rig = Rig::new("term");
            let expired = Arc::new(Notify::new());
            // No KILL follows a TERM that did nothing: the step ends only if the trap runs.
            let runner = rig.runner(TestSeam {
                limit_expiry: Some(Arc::clone(&expired)),
                term_grace: Some(NEVER),
                kill_grace: Some(NEVER),
            });
            let request = rig.request(
                "trap 'echo got > term; exit 0' TERM; sleep 86400 & echo $! > ready; wait",
            );
            let ready = rig.workspace().join("ready");
            let run = runner.run(&request);
            tokio::pin!(run);
            let pid = tokio::select! {
                result = &mut run => panic!("the command ended before the limit: {result:?}"),
                pid = read_pid(&ready) => pid,
            };
            let mut helper = Helper(Some(pid.clone()));
            expired.notify_one();
            let err = run.await.unwrap_err();
            assert_eq!(err.kind, StepErrorKind::TimedOut);
            assert!(rig.workspace().join("term").exists());
            gone(&pid).await;
            helper.0 = None;
        }
    }
}
