//! Starting and supervising the harness child process.
//!
//! The engine spawns the child itself instead of letting the protocol crate do it, because the
//! crate's launcher can add environment variables but cannot clear the inherited ones. Anything
//! in the engine's own environment would reach the harness
//! (docs/adr/0003-no-secrets-in-the-sandbox.md). Here the child starts with a cleared environment
//! and gets only what the caller passes: [`crate::launch::env`] builds that environment (base
//! names, the harness's own names, and the engine-owned session variables),
//! [`crate::launch::command`] builds the final command line, and [`spawn`] only runs them, in the
//! step's working directory.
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

use crate::config::HarnessUser;
#[cfg(unix)]
use crate::launch::command::harness_user_command;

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

/// The environment a child starts with. [`crate::launch::env::session_env`] builds it.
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
mod tests;
