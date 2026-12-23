//! Starting and supervising the harness child process.
//!
//! The engine spawns the child itself instead of letting the protocol crate do it, because the
//! crate's launcher can add environment variables but cannot clear the inherited ones. Anything
//! in the engine's own environment would reach the harness (docs/adr/0003-no-secrets-in-the-
//! sandbox.md). Here the child starts with a cleared environment and gets only what the caller
//! passes: [`super::session`] builds that environment (base names, the harness's own names, and
//! the engine-owned session variables) and the final command line, and [`spawn`] only runs them,
//! in the step's working directory.
//!
//! Lifetime: the child must not outlive the step on any path. [`HarnessProcess`] kills it when
//! dropped, so a dropped `execute` future takes the child down. On a normal finish the caller
//! closes stdin and calls [`HarnessProcess::finish`], which waits a short grace period and then
//! ends whatever is left.
//!
//! - Unix: the child leads its own process group and signals go to the whole group, so a
//!   harness that started helpers takes them down too. `finish` first polls (every
//!   [`POLL_INTERVAL`]) whether the leader has exited, without reaping it: [`EXIT_GRACE`] for an
//!   exit by itself. If it is still running, the group gets SIGTERM and the leader gets
//!   [`TERM_GRACE`] to exit. On every path the group then gets SIGKILL, while the leader is
//!   still an unreaped zombie or still running. Its id, and so the group id, is reserved until
//!   it is reaped, so the signal cannot reach an unrelated group. Only after that is the
//!   leader reaped. So a helper never outlives the harness, also when the leader exits by
//!   itself or on SIGTERM and the helper ignores SIGTERM. A drop cannot wait, so it sends
//!   SIGKILL to the group at once, while the leader is not reaped. Signals and the exit check
//!   go through `rustix`, a safe wrapper, because `unsafe` is forbidden.
//! - Windows: only the child itself is killed. Killing a whole tree needs a job object, which
//!   needs `unsafe` or a new dependency; a grandchild that the harness started can outlive it.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::{Command as StdCommand, ExitStatus};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use futures_lite::AsyncReadExt;
use tokio::task::JoinHandle;

#[cfg(unix)]
use super::session::harness_user_command;
use crate::config::HarnessUser;

/// How long a child gets to exit by itself once its stdin is closed.
pub const EXIT_GRACE: Duration = Duration::from_secs(1);

/// How long the leader gets to exit after SIGTERM before the group is killed (Unix).
#[cfg(unix)]
pub const TERM_GRACE: Duration = Duration::from_secs(2);

/// How long the final wait for the leader gets after SIGKILL before the harness counts as
/// unstoppable (Unix). Without a harness user the direct kill makes the wait return at once.
#[cfg(unix)]
const KILL_GRACE: Duration = Duration::from_secs(2);

/// How often the leader is checked for an exit while a grace period runs (Unix).
#[cfg(unix)]
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How much of the child's stderr is kept: the last bytes.
pub const STDERR_TAIL_BYTES: usize = 64 * 1024;

/// How long to wait for the stderr reader after the child is gone.
const DRAIN_WAIT: Duration = Duration::from_millis(500);

/// The environment a child starts with. [`super::session::session_env`] builds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildEnv {
    /// Everything the child gets. Values are never logged.
    pub vars: BTreeMap<String, String>,
    /// The base names that were found and passed, apart from those the spec sets itself.
    pub base: Vec<String>,
}

/// A launched harness: the process guard and its two protocol pipes.
pub struct Spawned {
    /// Kills the child when dropped.
    pub process: HarnessProcess,
    /// The child's stdin, for the protocol.
    pub stdin: ChildStdin,
    /// The child's stdout, for the protocol.
    pub stdout: ChildStdout,
}

/// Start `command` with `args` in the working directory `cwd`, with a cleared environment: `env`
/// and nothing else. The command is final: the caller has already wrapped it in the sandbox
/// when one is configured.
///
/// Must run inside a tokio runtime, because it starts the task that drains stderr. The runtime
/// must also have the time driver enabled: [`HarnessProcess::finish`] uses `tokio::time::timeout`,
/// which panics without it.
///
/// `harness_user` is set when the command runs under another uid (a `setpriv` drop): the engine
/// then cannot signal the group directly, so signals go through the same drop (Unix).
pub fn spawn(
    command: &str,
    args: &[String],
    env: &ChildEnv,
    cwd: &Path,
    harness_user: Option<HarnessUser>,
) -> io::Result<Spawned> {
    let (mut process, pipes) = spawn_group(command, args, env, cwd, harness_user, Stdio::piped())?;
    let tail = Arc::clone(&process.tail);
    process.drain = pipes.stderr.map(|mut stderr| {
        tokio::spawn(async move {
            let mut buffer = [0u8; 4096];
            loop {
                match stderr.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => push_tail(&tail, &buffer[..n]),
                }
            }
        })
    });
    match (pipes.stdin, pipes.stdout) {
        (Some(stdin), Some(stdout)) => Ok(Spawned {
            process,
            stdin,
            stdout,
        }),
        _ => Err(io::Error::other("the child's pipes are missing")),
    }
}

/// The pipes of a child started by [`spawn_group`]. `stdin` is set only when it was piped.
pub(crate) struct Pipes {
    pub(crate) stdin: Option<ChildStdin>,
    pub(crate) stdout: Option<ChildStdout>,
    pub(crate) stderr: Option<ChildStderr>,
}

/// [`spawn`] without the stderr drain: stdout and stderr are piped and handed to the caller,
/// stdin is what the caller says. Lifetime and signals are the same.
pub(crate) fn spawn_group(
    command: &str,
    args: &[String],
    env: &ChildEnv,
    cwd: &Path,
    harness_user: Option<HarnessUser>,
    stdin: Stdio,
) -> io::Result<(HarnessProcess, Pipes)> {
    #[cfg(not(unix))]
    let _ = harness_user;
    let mut std_command = StdCommand::new(command);
    std_command
        .args(args)
        .env_clear()
        .envs(&env.vars)
        .current_dir(cwd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, so the whole group can be killed.
        std_command.process_group(0);
    }
    let mut command = Command::from(std_command);
    command
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    // The guard owns the child from here on, so an early return by a caller kills it.
    let pipes = Pipes {
        stdin: child.stdin.take(),
        stdout: child.stdout.take(),
        stderr: child.stderr.take(),
    };
    #[cfg(unix)]
    let group = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    let process = HarnessProcess {
        child,
        #[cfg(unix)]
        group,
        #[cfg(unix)]
        harness_user,
        tail: Arc::new(Mutex::new(Vec::new())),
        drain: None,
        reaped: false,
        done: false,
        exit_grace: EXIT_GRACE,
        #[cfg(unix)]
        term_grace: TERM_GRACE,
        #[cfg(unix)]
        kill_grace: KILL_GRACE,
        drain_wait: DRAIN_WAIT,
        #[cfg(test)]
        skip_direct_kill: false,
        #[cfg(all(test, unix))]
        limit_expiry: None,
    };
    Ok((process, pipes))
}

/// How a run under a time limit ended ([`HarnessProcess::run_to_end`]).
pub(crate) struct Ended {
    /// The limit passed and the engine ended the child.
    pub(crate) timed_out: bool,
    /// The leader's exit status. An error when it is unknown or the child could not be stopped.
    pub(crate) status: io::Result<ExitStatus>,
}

/// Keep the last [`STDERR_TAIL_BYTES`] bytes.
fn push_tail(tail: &Mutex<Vec<u8>>, bytes: &[u8]) {
    // A poisoned lock means the other side panicked; the bytes are still usable.
    let mut tail = tail
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    tail.extend_from_slice(bytes);
    if tail.len() > STDERR_TAIL_BYTES {
        let excess = tail.len() - STDERR_TAIL_BYTES;
        tail.drain(..excess);
    }
}

/// How the child ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    /// Set when the child exited by itself, within the grace period, without success: its exit
    /// status. `None` after a clean exit and after the engine had to kill it.
    pub abnormal: Option<String>,
    /// The last bytes the child wrote to stderr. It can hold anything, so it must stay out of
    /// event payloads. Empty unless the child exited abnormally.
    pub stderr_tail: String,
    /// Set when the harness could not be stopped: it outlived SIGKILL and [`KILL_GRACE`]. The
    /// caller must fail the step. Always `None` on Windows.
    pub stuck: Option<StuckHarness>,
}

/// A harness process group that survived the kill. The leader is left behind unreaped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StuckHarness {
    /// The leader's process id, which is also the group id.
    pub pid: u32,
    /// True when the kill helper (or the direct kill) reported a failure; false when the signal
    /// was delivered as far as the engine can tell and the harness simply did not die.
    pub signal_failed: bool,
}

/// The program and arguments that signal the process group `pgid` as `user`:
/// `setpriv <drop flags> -- kill -<signal> -- -<pgid>`. `signal` is `TERM` or `KILL`.
#[cfg(unix)]
pub(crate) fn group_signal_command(
    user: HarnessUser,
    signal: &str,
    pgid: i32,
) -> (String, Vec<String>) {
    let args = [format!("-{signal}"), "--".to_owned(), format!("-{pgid}")];
    harness_user_command(user, "kill", &args)
}

/// What the non-reaping exit check found.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeaderState {
    Running,
    /// Exited, not reaped: its id is still reserved.
    ExitedUnreaped,
    /// Not ours any more (already reaped, or the state is unknown): never signal the group.
    Gone,
}

/// Map the `waitid` result (`true` = a status is ready) to a [`LeaderState`].
#[cfg(unix)]
fn leader_state(result: Result<bool, rustix::io::Errno>) -> LeaderState {
    match result {
        Ok(true) => LeaderState::ExitedUnreaped,
        Ok(false) => LeaderState::Running,
        Err(_) => LeaderState::Gone,
    }
}

/// The guard around a harness child process. Dropping it kills the child.
pub struct HarnessProcess {
    child: Child,
    #[cfg(unix)]
    group: Option<rustix::process::Pid>,
    /// The uid the harness runs as, when it differs from the engine's.
    #[cfg(unix)]
    harness_user: Option<HarnessUser>,
    tail: Arc<Mutex<Vec<u8>>>,
    drain: Option<JoinHandle<()>>,
    /// Set once the leader has been waited on and reaped. Its id can then be reused by an
    /// unrelated process, so the group is not signalled any more.
    reaped: bool,
    /// Set once the child is dealt with, so a later drop does not signal again.
    done: bool,
    /// How long the child gets to exit by itself. [`EXIT_GRACE`] in production; only tests
    /// change it ([`HarnessProcess::set_exit_grace`]).
    exit_grace: Duration,
    /// How long the leader gets after SIGTERM. [`TERM_GRACE`] in production; only tests change
    /// it ([`HarnessProcess::set_term_grace`]).
    #[cfg(unix)]
    term_grace: Duration,
    /// How long the final wait gets after SIGKILL. [`KILL_GRACE`] in production; only tests
    /// change it ([`HarnessProcess::set_kill_grace`]).
    #[cfg(unix)]
    kill_grace: Duration,
    /// How long the stderr reader gets after the child is gone. [`DRAIN_WAIT`] in production;
    /// only tests change it ([`HarnessProcess::set_drain_wait`]).
    drain_wait: Duration,
    /// Test seam: skip the engine's direct `kill` of the leader, so that with a failing group
    /// helper nothing ends the harness and the stuck branch can be reached. Never set in
    /// production code; the field does not exist outside tests.
    #[cfg(test)]
    skip_direct_kill: bool,
    /// Test seam: when notified, the limit of [`HarnessProcess::run_to_end`] has passed. The
    /// field does not exist outside tests.
    #[cfg(all(test, unix))]
    limit_expiry: Option<Arc<tokio::sync::Notify>>,
}

impl HarnessProcess {
    /// Send `signal` (TERM or KILL) to the group. Returns whether it was delivered as far as the
    /// engine can tell: the direct `kill` succeeded, or the helper started and exited 0. Drop
    /// ignores the result. Without a harness user this is a direct `kill`. With one, the engine
    /// gets EPERM, so the helper runs `kill` after a drop to the harness uid. Callers keep the
    /// guards (group known, leader not reaped).
    ///
    /// The helper is waited for synchronously, also from `Drop`, which cannot await: it is one
    /// short `kill` call (bounded, tens of milliseconds), so the block is acceptable and the
    /// group is dead before the guard returns.
    #[cfg(unix)]
    fn signal_group(&self, group: rustix::process::Pid, signal: rustix::process::Signal) -> bool {
        match self.harness_user {
            None => rustix::process::kill_process_group(group, signal).is_ok(),
            Some(user) => {
                let name = if signal == rustix::process::Signal::TERM {
                    "TERM"
                } else {
                    "KILL"
                };
                let (program, args) = group_signal_command(user, name, group.as_raw_pid());
                StdCommand::new(program)
                    .args(args)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
            }
        }
    }

    /// Send the kill to the group (Unix, only while the leader is not reaped) and the child.
    /// Returns false when the group kill was attempted and not delivered.
    fn signal(&mut self) -> bool {
        #[cfg(unix)]
        let delivered = if let (Some(group), false) = (self.group, self.reaped) {
            // While the leader is not reaped its id stays reserved, even if it has exited, so
            // the id cannot belong to an unrelated group. After the reap it could.
            self.signal_group(group, rustix::process::Signal::KILL)
        } else {
            true
        };
        #[cfg(not(unix))]
        let delivered = true;
        // An error means the child already exited (or, with a harness user, EPERM).
        #[cfg(test)]
        if self.skip_direct_kill {
            return delivered;
        }
        let _ = self.child.kill();
        delivered
    }

    /// Test seam: change the wait for an exit by itself (default [`EXIT_GRACE`]).
    #[cfg(test)]
    pub(crate) fn set_exit_grace(&mut self, grace: Duration) {
        self.exit_grace = grace;
    }

    /// Test seam: change the wait after SIGTERM (default [`TERM_GRACE`]).
    #[cfg(all(test, unix))]
    pub(crate) fn set_term_grace(&mut self, grace: Duration) {
        self.term_grace = grace;
    }

    /// Test seam: change the wait for the stderr reader (default [`DRAIN_WAIT`]).
    #[cfg(test)]
    pub(crate) fn set_drain_wait(&mut self, wait: Duration) {
        self.drain_wait = wait;
    }

    /// Test seam: change the wait after SIGKILL (default [`KILL_GRACE`]) so a stuck harness is
    /// reported quickly.
    #[cfg(all(test, unix))]
    pub(crate) fn set_kill_grace(&mut self, grace: Duration) {
        self.kill_grace = grace;
    }

    /// Test seam: make the limit of [`HarnessProcess::run_to_end`] pass when `expired` is
    /// notified.
    #[cfg(all(test, unix))]
    pub(crate) fn set_limit_expiry(&mut self, expired: Arc<tokio::sync::Notify>) {
        self.limit_expiry = Some(expired);
    }

    /// Test seam: skip the engine's direct `kill` of the leader (see `skip_direct_kill`).
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))] // only the Unix stuck-harness tests use it
    pub(crate) fn set_skip_direct_kill(&mut self, skip: bool) {
        self.skip_direct_kill = skip;
    }

    /// Whether the leader has exited, checked without reaping it, so its id stays reserved.
    ///
    /// When `waitid` fails (ECHILD: something else already reaped the leader; anything else:
    /// unknown state) the leader counts as exited and as reaped. Its id may then belong to an
    /// unrelated group, so the group is not signalled any more; the child itself still is.
    #[cfg(unix)]
    fn exited_unreaped(&mut self) -> bool {
        use rustix::process::{WaitId, WaitIdOptions, waitid};
        match self.group {
            Some(pid) => {
                let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
                let state = leader_state(waitid(WaitId::Pid(pid), options).map(|s| s.is_some()));
                if state == LeaderState::Gone {
                    self.reaped = true;
                }
                state != LeaderState::Running
            }
            // No usable id: fall back to the reaping check.
            None => self.child.try_status().is_ok_and(|status| status.is_some()),
        }
    }

    /// Poll until the leader has exited or `grace` has passed. True when it has exited.
    #[cfg(unix)]
    async fn exited_within(&mut self, grace: Duration) -> bool {
        // Elapsed time, not a deadline: adding a very long limit to an instant would panic.
        let started = tokio::time::Instant::now();
        loop {
            if self.exited_unreaped() {
                return true;
            }
            if started.elapsed() >= grace {
                return false;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// [`Self::exited_within`] the limit of [`Self::run_to_end`], which a test can make pass at a
    /// moment it chooses.
    #[cfg(unix)]
    async fn exited_within_limit(&mut self, limit: Duration) -> bool {
        #[cfg(test)]
        if let Some(expired) = self.limit_expiry.take() {
            return tokio::select! {
                exited = self.exited_within(limit) => exited,
                () = expired.notified() => false,
            };
        }
        self.exited_within(limit).await
    }

    /// Send SIGTERM to the group and give the leader [`TERM_GRACE`] to exit, without reaping
    /// it. The kill that follows in `stop` catches whatever ignored the signal.
    #[cfg(unix)]
    async fn terminate(&mut self) {
        let Some(group) = self.group else { return };
        // The leader is not reaped here, so its id is still reserved.
        self.signal_group(group, rustix::process::Signal::TERM);
        self.exited_within(self.term_grace).await;
    }

    /// Unix: wait for the leader, end the group, reap the leader. Returns the abnormal status,
    /// and the failure when the harness survived SIGKILL for [`KILL_GRACE`]; the leader is then
    /// left unreaped (the child handle reaps it in the background if it ever dies).
    #[cfg(unix)]
    async fn stop(&mut self) -> (Option<String>, Option<StuckHarness>) {
        let by_itself = self.exited_within(self.exit_grace).await;
        if !by_itself {
            self.terminate().await;
        }
        // The leader is exited but not reaped, or still running: the group id is reserved, so
        // the kill reaches helpers and nothing else.
        let delivered = self.signal();
        match tokio::time::timeout(self.kill_grace, self.child.status()).await {
            Ok(Ok(status)) => {
                self.reaped = true;
                // An exit after the engine's own signal is not abnormal.
                (
                    (by_itself && !status.success()).then(|| status.to_string()),
                    None,
                )
            }
            Ok(Err(error)) => {
                // The state of the leader is unknown (something else may have reaped it): its id
                // may be reused, so the group is not signalled any more.
                self.reaped = true;
                (Some(format!("the exit status is unknown: {error}")), None)
            }
            Err(_) => (
                None,
                Some(StuckHarness {
                    pid: self.child.id(),
                    signal_failed: !delivered,
                }),
            ),
        }
    }

    /// Windows: wait for the child to exit by itself; end it if it does not.
    #[cfg(not(unix))]
    async fn stop(&mut self) -> (Option<String>, Option<StuckHarness>) {
        let abnormal = match tokio::time::timeout(self.exit_grace, self.child.status()).await {
            Ok(Ok(status)) => {
                self.reaped = true;
                (!status.success()).then(|| status.to_string())
            }
            Ok(Err(error)) => Some(format!("the exit status is unknown: {error}")),
            // Still running after the grace period: the engine ends it, which is not abnormal.
            Err(_) => None,
        };
        (abnormal, None)
    }

    /// Wait up to `limit` for the leader to exit by itself. Past it: SIGTERM to the group,
    /// [`TERM_GRACE`], then SIGKILL. The group also gets SIGKILL after an exit in time, before
    /// the leader is reaped, so nothing it left in its group keeps running.
    #[cfg(unix)]
    pub(crate) async fn run_to_end(mut self, limit: Duration) -> Ended {
        let timed_out = !self.exited_within_limit(limit).await;
        if timed_out {
            self.terminate().await;
        }
        self.signal();
        let status =
            if let Ok(status) = tokio::time::timeout(self.kill_grace, self.child.status()).await {
                self.reaped = true;
                status
            } else {
                Err(io::Error::other(format!(
                    "the process group {} could not be stopped",
                    self.child.id()
                )))
            };
        self.done = true;
        Ended { timed_out, status }
    }

    /// Windows (development only): wait up to `limit`, then kill the child.
    #[cfg(not(unix))]
    pub(crate) async fn run_to_end(mut self, limit: Duration) -> Ended {
        let (timed_out, status) =
            if let Ok(status) = tokio::time::timeout(limit, self.child.status()).await {
                (false, status)
            } else {
                // An error means the child already exited.
                let _ = self.child.kill();
                (true, self.child.status().await)
            };
        self.reaped = true;
        self.done = true;
        Ended { timed_out, status }
    }

    fn kill(&mut self) {
        self.signal();
        if let Some(drain) = &self.drain {
            drain.abort();
        }
    }

    /// Finish after the protocol connection is closed (and so the child's stdin): give the
    /// child [`EXIT_GRACE`] to exit by itself, then end it. Unix: SIGTERM to the group with
    /// [`TERM_GRACE`], and always SIGKILL to the group before the leader is reaped.
    pub async fn finish(mut self) -> Exit {
        let (abnormal, stuck) = self.stop().await;
        // Windows: ends the child. Unix: the group was killed in `stop`; once the leader is
        // reaped this does not signal the group again. When `stop` reported the harness stuck, the
        // KILL already went out once (a synchronous helper spawn with a harness user) and did not
        // work, so nothing is sent again: the group KILL goes out at most once per finish.
        if stuck.is_none() {
            self.signal();
        }
        let mut stderr_tail = String::new();
        if abnormal.is_some() {
            if let Some(mut drain) = self.drain.take() {
                // The pipe closes when the child and its helpers are gone. The handle stays
                // here, so the task is aborted below even when the wait times out.
                let _ = tokio::time::timeout(self.drain_wait, &mut drain).await;
                drain.abort();
            }
            let tail = self
                .tail
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            stderr_tail = String::from_utf8_lossy(&tail).into_owned();
        }
        if let Some(drain) = &self.drain {
            drain.abort();
        }
        self.done = true;
        Exit {
            abnormal,
            stderr_tail,
            stuck,
        }
    }
}

impl Drop for HarnessProcess {
    fn drop(&mut self) {
        if !self.done {
            self.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // No test here has a time limit of its own. Each waits for the event itself (an exit, the end
    // of a pipe, a line of output); a hang is stopped by the CI job timeout. So the helpers in the
    // scripts sleep for a day: in a test run only a signal ends them, and one that a broken product
    // fails to kill still ends by itself.

    /// A grace period that never ends a test's child: only the event under test can end the wait.
    const NEVER: Duration = Duration::from_hours(24);

    #[cfg(unix)]
    #[test]
    fn group_signal_command_has_the_exact_argv() {
        let user = HarnessUser {
            uid: 4242,
            gid: 4343,
        };
        for signal in ["TERM", "KILL"] {
            let (program, args) = group_signal_command(user, signal, 777);
            assert_eq!(program, "setpriv");
            let want: Vec<String> = [
                "--reuid",
                "4242",
                "--regid",
                "4343",
                "--clear-groups",
                "--inh-caps=-all",
                "--ambient-caps=-all",
                "--",
                "kill",
                &format!("-{signal}"),
                "--",
                "-777",
            ]
            .map(str::to_owned)
            .to_vec();
            assert_eq!(args, want);
        }
    }

    #[cfg(unix)]
    #[test]
    fn waitid_results_map_to_leader_states() {
        use rustix::io::Errno;
        assert_eq!(leader_state(Ok(false)), LeaderState::Running);
        assert_eq!(leader_state(Ok(true)), LeaderState::ExitedUnreaped);
        assert_eq!(leader_state(Err(Errno::CHILD)), LeaderState::Gone);
        assert_eq!(leader_state(Err(Errno::INVAL)), LeaderState::Gone);
    }

    #[tokio::test]
    async fn the_stderr_tail_of_an_abnormal_exit_is_kept() {
        #[cfg(windows)]
        let (command, args) = ("cmd", ["/C", "echo marker 1>&2 & exit 3"]);
        #[cfg(unix)]
        let (command, args) = ("sh", ["-c", "echo marker >&2; exit 3"]);
        let args = args.map(str::to_owned);
        let vars = crate::acp::SESSION_BASE_ENV
            .iter()
            .filter_map(|name| Some(((*name).to_owned(), std::env::var(name).ok()?)))
            .collect();
        let env = ChildEnv {
            vars,
            base: Vec::new(),
        };
        let cwd = std::env::temp_dir();
        let spawned = spawn(command, &args, &env, &cwd, None).expect("the shell starts");
        let Spawned {
            mut process,
            stdin,
            stdout,
        } = spawned;
        // Only the shell's own exit and the end of its stderr can end the waits.
        process.set_exit_grace(NEVER);
        #[cfg(unix)]
        process.set_kill_grace(NEVER);
        process.set_drain_wait(NEVER);
        drop(stdin);
        drop(stdout);
        let exit = process.finish().await;
        assert!(exit.abnormal.is_some(), "{exit:?}");
        assert!(exit.stderr_tail.contains("marker"), "{exit:?}");
    }

    #[cfg(unix)]
    fn unix_env() -> ChildEnv {
        let vars = crate::acp::SESSION_BASE_ENV
            .iter()
            .filter_map(|name| Some(((*name).to_owned(), std::env::var(name).ok()?)))
            .collect();
        ChildEnv {
            vars,
            base: Vec::new(),
        }
    }

    /// Start `sh -c script` and read the helper pid it prints on its first line.
    #[cfg(unix)]
    async fn spawn_script(script: &str) -> (HarnessProcess, ChildStdin, ChildStdout, i32) {
        spawn_script_as(script, None).await
    }

    /// [`spawn_script`] with a `harness_user`, so signals go through `setpriv` (the script itself
    /// runs as the test's own uid: the drop is not applied to it).
    #[cfg(unix)]
    async fn spawn_script_as(
        script: &str,
        user: Option<HarnessUser>,
    ) -> (HarnessProcess, ChildStdin, ChildStdout, i32) {
        let args = ["-c".to_owned(), script.to_owned()];
        let cwd = std::env::temp_dir();
        let Spawned {
            process,
            stdin,
            mut stdout,
        } = spawn("sh", &args, &unix_env(), &cwd, user).expect("the shell starts");
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        // A script that ends without printing closes the pipe, and the parse below fails.
        while stdout.read(&mut byte).await.expect("stdout reads") == 1 && byte[0] != b'\n' {
            line.push(byte[0]);
        }
        let pid = String::from_utf8_lossy(&line)
            .trim()
            .parse()
            .expect("a pid");
        (process, stdin, stdout, pid)
    }

    /// What the script wrote after its first line, up to the end of its stdout.
    #[cfg(unix)]
    async fn rest_of(stdout: &mut ChildStdout) -> String {
        let mut rest = String::new();
        stdout
            .read_to_string(&mut rest)
            .await
            .expect("stdout reads");
        rest
    }

    /// Whether the process still runs. A zombie that nobody reaped counts as gone.
    #[cfg(unix)]
    fn is_alive(pid: i32) -> bool {
        let signalled = StdCommand::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        let zombie = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|stat| stat.contains(") Z"));
        signalled && !zombie
    }

    /// Wait until the process is gone. No deadline: a process that survives hangs the test.
    #[cfg(unix)]
    async fn wait_gone(pid: i32) {
        while is_alive(pid) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_that_exits_on_sigterm_is_ended_by_the_terminate_step() {
        let script = "trap 'echo term; exit 0' TERM; sleep 86400 & echo $!; wait";
        let (mut process, stdin, mut stdout, helper) = spawn_script(script).await;
        // No KILL can follow before the leader has exited.
        process.set_term_grace(NEVER);
        process.set_kill_grace(NEVER);
        drop(stdin);
        let exit = process.finish().await;
        assert!(exit.abnormal.is_none(), "{exit:?}");
        assert_eq!(
            rest_of(&mut stdout).await,
            "term\n",
            "SIGTERM did not end it"
        );
        wait_gone(helper).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_that_ignores_sigterm_is_killed_after_the_term_grace() {
        let script = "trap '' TERM; sleep 86400 & echo $!; wait";
        let (mut process, stdin, _stdout, helper) = spawn_script(script).await;
        // The wait after SIGKILL must see the exit, however long that takes.
        process.set_kill_grace(NEVER);
        drop(stdin);
        let started = std::time::Instant::now();
        let exit = process.finish().await;
        assert!(exit.abnormal.is_none(), "{exit:?}");
        assert!(exit.stuck.is_none(), "{exit:?}");
        assert!(started.elapsed() >= EXIT_GRACE + TERM_GRACE, "{exit:?}");
        wait_gone(helper).await;
    }

    // The tests below put a stub `setpriv` first on PATH. PATH is process-wide and cannot be
    // changed without `unsafe` (edition 2024), and the other tests run in threads of this
    // process. So each "outer" test re-runs this test binary, filtered to one "inner" test, as a
    // child process with PATH set through `Command::env`. An inner test does nothing unless
    // `WC_STUB_DIR` is set, so a plain `cargo test` run passes it trivially.

    #[cfg(unix)]
    const STUB_DIR_ENV: &str = "WC_STUB_DIR";
    #[cfg(unix)]
    const STUB_USER: HarnessUser = HarnessUser {
        uid: 4242,
        gid: 4343,
    };

    // The stubs are committed executables, one `setpriv` per directory under
    // `tests/fixtures/stub-setpriv`. A test must not write an executable and then run it: a child
    // that another test thread forks meanwhile holds the file open for writing, and the exec fails
    // with "text file busy". Each stub records its arguments (one line per call) in `argv.log` in
    // `WC_STUB_DIR`.

    /// Runs what follows `--` as the test's own uid.
    #[cfg(unix)]
    const STUB_PASS: &str = "pass";
    /// Fails without doing anything.
    #[cfg(unix)]
    const STUB_FAIL: &str = "fail";
    /// Exits 0 without sending anything: "delivered" to the engine, but the harness does not die.
    #[cfg(unix)]
    const STUB_NOOP: &str = "noop";

    /// Re-run the inner test `name` in a child of this binary with a stub `setpriv` first on PATH.
    #[cfg(unix)]
    fn run_inner_with_stub(name: &str, stub: &str) {
        let dir = std::env::temp_dir().join(format!(
            "workcell-stub-{}-{}",
            std::process::id(),
            name.replace("::", "-")
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("stub dir");
        let stub_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/stub-setpriv")
            .join(stub);
        let path = format!(
            "{}:{}",
            stub_path.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = StdCommand::new(std::env::current_exe().expect("test binary path"))
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env("PATH", path)
            .env(STUB_DIR_ENV, &dir)
            .output()
            .expect("the test binary re-runs");
        let _ = std::fs::remove_dir_all(&dir);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "inner test {name} failed\n{stdout}\n{stderr}"
        );
    }

    /// Sends SIGKILL to a pid when dropped.
    #[cfg(unix)]
    struct KillOnDrop(i32);

    #[cfg(unix)]
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = StdCommand::new("kill")
                .args(["-KILL", &self.0.to_string()])
                .status();
        }
    }

    #[cfg(unix)]
    fn stub_dir() -> Option<std::path::PathBuf> {
        std::env::var_os(STUB_DIR_ENV).map(std::path::PathBuf::from)
    }

    #[cfg(unix)]
    fn stub_calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("argv.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[cfg(unix)]
    fn expected_call(signal: &str, pgid: i32) -> String {
        let (program, args) = group_signal_command(STUB_USER, signal, pgid);
        assert_eq!(program, "setpriv");
        args.join(" ")
    }

    #[cfg(unix)]
    #[test]
    fn stopping_a_harness_with_a_user_signals_term_then_kill_through_setpriv() {
        run_inner_with_stub(
            "acp::process::tests::inner_term_then_kill_through_the_stub",
            STUB_PASS,
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inner_term_then_kill_through_the_stub() {
        let Some(dir) = stub_dir() else { return };
        let script = "trap '' TERM; sleep 86400 & echo $!; wait";
        let (mut process, stdin, _stdout, helper) = spawn_script_as(script, Some(STUB_USER)).await;
        let leader = i32::try_from(process.child.id()).expect("a pid");
        process.set_kill_grace(NEVER);
        drop(stdin);
        let exit = process.finish().await;
        let calls = stub_calls(&dir);
        let leader_alive = is_alive(leader);
        assert!(exit.abnormal.is_none() && exit.stuck.is_none(), "{exit:?}");
        assert_eq!(
            calls,
            [expected_call("TERM", leader), expected_call("KILL", leader)]
        );
        assert!(!leader_alive, "the leader survived");
        // Last: without the group KILL this waits for the helper, which would hide the above.
        wait_gone(helper).await;
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_setpriv_is_not_a_delivered_signal_and_finish_does_not_hang() {
        run_inner_with_stub(
            "acp::process::tests::inner_failing_stub_is_bounded_and_not_delivered",
            STUB_FAIL,
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inner_failing_stub_is_bounded_and_not_delivered() {
        let Some(dir) = stub_dir() else { return };
        let script = "trap '' TERM; sleep 86400 & echo $!; wait";
        let (mut process, stdin, _stdout, helper) = spawn_script_as(script, Some(STUB_USER)).await;
        // Only the direct kill ends the leader, and the final wait must see that exit.
        process.set_kill_grace(NEVER);
        // Ends the helper by its pid on any exit, also when an assert below fails.
        let helper_guard = KillOnDrop(helper);
        let leader = i32::try_from(process.child.id()).expect("a pid");
        let group = process.group.expect("a group");
        assert!(
            !process.signal_group(group, rustix::process::Signal::TERM),
            "a helper that exits non-zero must not count as delivered"
        );
        assert!(is_alive(leader), "the failed signal still ended the leader");
        drop(stdin);
        // The leader ignores SIGTERM and its helper sleeps for a day: `finish` returns only because
        // the engine stops waiting after the term grace and kills the leader itself.
        let exit = process.finish().await;
        let calls = stub_calls(&dir);
        // The group kill never arrived, so the helper is still there: end it by its pid.
        let helper_left = is_alive(helper);
        drop(helper_guard);
        // Only the engine's own direct kill of the leader works here (same uid), so the leader
        // dies and nothing is stuck; the group signals all went to the failing stub.
        assert!(exit.stuck.is_none(), "{exit:?}");
        assert!(
            helper_left,
            "the failing stub must not have killed the group"
        );
        assert_eq!(
            calls,
            [
                expected_call("TERM", leader),
                expected_call("TERM", leader),
                expected_call("KILL", leader)
            ]
        );
        wait_gone(helper).await;
    }

    /// Spawn the stuck-harness script under the stub with no direct kill and a short grace, run
    /// `finish`, and return the exit, the stub calls and the leader pid. The leader and its helper
    /// are killed by pid at the end, also when an assert fails.
    ///
    /// Nothing here can end the leader, so `finish` returning while the leader still runs proves
    /// that the engine bounds its final wait. An unbounded wait would hang the test.
    #[cfg(unix)]
    async fn finish_a_stuck_harness(dir: &Path) -> (Exit, Vec<String>, i32) {
        let script = "trap '' TERM; sleep 86400 & echo $!; wait";
        let (mut process, stdin, _stdout, helper) = spawn_script_as(script, Some(STUB_USER)).await;
        let leader = i32::try_from(process.child.id()).expect("a pid");
        // Created right after the spawn: whatever happens below, nothing is left running.
        let _leader_guard = KillOnDrop(leader);
        let _helper_guard = KillOnDrop(helper);
        process.set_skip_direct_kill(true);
        process.set_kill_grace(Duration::from_millis(300));
        drop(stdin);
        let exit = process.finish().await;
        assert!(
            is_alive(leader),
            "the leader must still run after a stuck stop"
        );
        (exit, stub_calls(dir), leader)
    }

    #[cfg(unix)]
    #[test]
    fn a_harness_that_survives_a_failing_kill_helper_is_reported_stuck_and_bounded() {
        run_inner_with_stub(
            "acp::process::tests::inner_stuck_with_a_failing_helper",
            STUB_FAIL,
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inner_stuck_with_a_failing_helper() {
        let Some(dir) = stub_dir() else { return };
        let (exit, calls, leader) = finish_a_stuck_harness(&dir).await;
        let stuck = exit.stuck.as_ref().expect("the harness is reported stuck");
        assert_eq!(i64::from(stuck.pid), i64::from(leader));
        assert!(stuck.signal_failed, "{exit:?}");
        assert!(exit.abnormal.is_none(), "{exit:?}");
        // One TERM from `terminate`, and exactly one KILL: the two redundant sends are gone.
        assert_eq!(
            calls,
            [expected_call("TERM", leader), expected_call("KILL", leader)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_harness_that_survives_a_delivered_kill_is_reported_stuck_without_a_failed_signal() {
        run_inner_with_stub(
            "acp::process::tests::inner_stuck_with_a_delivering_helper",
            STUB_NOOP,
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inner_stuck_with_a_delivering_helper() {
        let Some(dir) = stub_dir() else { return };
        let (exit, calls, leader) = finish_a_stuck_harness(&dir).await;
        let stuck = exit.stuck.as_ref().expect("the harness is reported stuck");
        assert_eq!(i64::from(stuck.pid), i64::from(leader));
        assert!(!stuck.signal_failed, "{exit:?}");
        assert_eq!(
            calls,
            [expected_call("TERM", leader), expected_call("KILL", leader)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_passing_setpriv_counts_as_delivered() {
        run_inner_with_stub(
            "acp::process::tests::inner_passing_stub_is_delivered",
            STUB_PASS,
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inner_passing_stub_is_delivered() {
        let Some(dir) = stub_dir() else { return };
        let script = "trap '' TERM; sleep 86400 & echo $!; wait";
        let (mut process, stdin, _stdout, helper) = spawn_script_as(script, Some(STUB_USER)).await;
        process.set_kill_grace(NEVER);
        let leader = i32::try_from(process.child.id()).expect("a pid");
        let group = process.group.expect("a group");
        let delivered = process.signal_group(group, rustix::process::Signal::KILL);
        assert!(delivered);
        wait_gone(helper).await;
        assert_eq!(stub_calls(&dir), [expected_call("KILL", leader)]);
        drop(stdin);
        let exit = process.finish().await;
        assert!(exit.stuck.is_none(), "{exit:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_setpriv_is_not_a_delivered_signal() {
        // No stub: an empty PATH makes the helper unstartable, which must read as "not delivered".
        let output = StdCommand::new(std::env::current_exe().expect("test binary path"))
            .args([
                "--exact",
                "acp::process::tests::inner_missing_helper_is_not_delivered",
                "--nocapture",
            ])
            .env("PATH", "/nonexistent-workcell-dir")
            .env(STUB_DIR_ENV, "unused")
            .output()
            .expect("the test binary re-runs");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inner_missing_helper_is_not_delivered() {
        if stub_dir().is_none() {
            return;
        }
        // `sh` and `sleep` need PATH, so spawn by absolute path through a script that does not.
        let args = ["-c".to_owned(), "read line".to_owned()];
        let Spawned {
            mut process, stdin, ..
        } = spawn(
            "/bin/sh",
            &args,
            &unix_env(),
            &std::env::temp_dir(),
            Some(STUB_USER),
        )
        .expect("the shell starts");
        process.set_kill_grace(NEVER);
        let group = process.group.expect("a group");
        assert!(!process.signal_group(group, rustix::process::Signal::TERM));
        drop(stdin);
        let exit = process.finish().await;
        assert!(exit.stuck.is_none(), "{exit:?}");
    }

    /// Run `script` (which prints a helper pid first and then exits by itself), close stdin and
    /// finish. Only the leader's own exit can end the wait, so the engine never sends SIGTERM.
    #[cfg(unix)]
    async fn finish_script(script: &str) -> (Exit, i32) {
        let (mut process, stdin, _stdout, helper) = spawn_script(script).await;
        process.set_exit_grace(NEVER);
        process.set_kill_grace(NEVER);
        process.set_drain_wait(NEVER);
        assert!(is_alive(helper));
        drop(stdin);
        (process.finish().await, helper)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn helpers_die_when_the_leader_exits_by_itself_with_success() {
        let script = "sleep 86400 & echo $!; read line; exit 0";
        let (exit, helper) = finish_script(script).await;
        assert!(exit.abnormal.is_none(), "{exit:?}");
        wait_gone(helper).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn helpers_die_when_the_leader_exits_by_itself_with_failure() {
        let script = "sleep 86400 & echo $!; read line; echo marker >&2; exit 3";
        let (exit, helper) = finish_script(script).await;
        assert!(exit.abnormal.is_some(), "{exit:?}");
        assert!(exit.stderr_tail.contains("marker"), "{exit:?}");
        wait_gone(helper).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_helper_that_ignores_sigterm_dies_when_the_leader_exits_on_sigterm() {
        // The helper inherits the ignored SIGTERM at the fork, and the pid is printed after the
        // leader has its own trap: both are in place before the stop can start.
        let script = "trap '' TERM; sleep 86400 & trap 'echo term; exit 0' TERM; echo $!; wait";
        let (mut process, stdin, mut stdout, helper) = spawn_script(script).await;
        process.set_term_grace(NEVER);
        process.set_kill_grace(NEVER);
        assert!(is_alive(helper));
        drop(stdin);
        let exit = process.finish().await;
        assert!(exit.abnormal.is_none(), "{exit:?}");
        assert_eq!(
            rest_of(&mut stdout).await,
            "term\n",
            "SIGTERM did not end it"
        );
        wait_gone(helper).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_the_guard_kills_the_child_and_its_helper_at_once() {
        let script = "trap '' TERM; sleep 86400 & echo $!; wait";
        let (process, stdin, _stdout, helper) = spawn_script(script).await;
        assert!(is_alive(helper));
        drop(process);
        wait_gone(helper).await;
        drop(stdin);
    }

    #[test]
    fn the_stderr_tail_keeps_the_last_bytes() {
        let tail = Mutex::new(Vec::new());
        push_tail(&tail, &vec![b'a'; STDERR_TAIL_BYTES]);
        push_tail(&tail, b"end");
        let tail = tail.lock().unwrap();
        assert_eq!(tail.len(), STDERR_TAIL_BYTES);
        assert!(tail.ends_with(b"aend"));
    }
}
