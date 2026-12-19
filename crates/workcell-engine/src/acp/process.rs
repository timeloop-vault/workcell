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
use std::process::Command as StdCommand;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use futures_lite::AsyncReadExt;
use tokio::task::JoinHandle;

/// How long a child gets to exit by itself once its stdin is closed.
pub const EXIT_GRACE: Duration = Duration::from_secs(1);

/// How long the leader gets to exit after SIGTERM before the group is killed (Unix).
#[cfg(unix)]
pub const TERM_GRACE: Duration = Duration::from_secs(2);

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
pub fn spawn(command: &str, args: &[String], env: &ChildEnv, cwd: &Path) -> io::Result<Spawned> {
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
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    // The guard owns the child from here on, so an early return below kills it.
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let tail = Arc::new(Mutex::new(Vec::new()));
    let drain = stderr.map(|mut stderr| {
        let tail = Arc::clone(&tail);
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
    #[cfg(unix)]
    let group = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    let process = HarnessProcess {
        child,
        #[cfg(unix)]
        group,
        tail,
        drain,
        reaped: false,
        done: false,
    };
    match (stdin, stdout) {
        (Some(stdin), Some(stdout)) => Ok(Spawned {
            process,
            stdin,
            stdout,
        }),
        _ => Err(io::Error::other("the child's pipes are missing")),
    }
}

/// Keep the last [`STDERR_TAIL_BYTES`] bytes.
fn push_tail(tail: &Mutex<Vec<u8>>, bytes: &[u8]) {
    // A poisoned lock means the other side panicked; the bytes are still usable.
    let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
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
    tail: Arc<Mutex<Vec<u8>>>,
    drain: Option<JoinHandle<()>>,
    /// Set once the leader has been waited on and reaped. Its id can then be reused by an
    /// unrelated process, so the group is not signalled any more.
    reaped: bool,
    /// Set once the child is dealt with, so a later drop does not signal again.
    done: bool,
}

impl HarnessProcess {
    /// Send the kill to the group (Unix, only while the leader is not reaped) and the child.
    fn signal(&mut self) {
        #[cfg(unix)]
        if let (Some(group), false) = (self.group, self.reaped) {
            // While the leader is not reaped its id stays reserved, even if it has exited, so
            // the id cannot belong to an unrelated group. After the reap it could.
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        // An error means the child already exited.
        let _ = self.child.kill();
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
        let deadline = tokio::time::Instant::now() + grace;
        loop {
            if self.exited_unreaped() {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Send SIGTERM to the group and give the leader [`TERM_GRACE`] to exit, without reaping
    /// it. The kill that follows in `stop` catches whatever ignored the signal.
    #[cfg(unix)]
    async fn terminate(&mut self) {
        let Some(group) = self.group else { return };
        // The leader is not reaped here, so its id is still reserved.
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::TERM);
        self.exited_within(TERM_GRACE).await;
    }

    /// Unix: wait for the leader, end the group, reap the leader. Returns the abnormal status.
    #[cfg(unix)]
    async fn stop(&mut self) -> Option<String> {
        let by_itself = self.exited_within(EXIT_GRACE).await;
        if !by_itself {
            self.terminate().await;
        }
        // The leader is exited but not reaped, or still running: the group id is reserved, so
        // the kill reaches helpers and nothing else.
        self.signal();
        let status = self.child.status().await;
        match status {
            Ok(status) => {
                self.reaped = true;
                // An exit after the engine's own signal is not abnormal.
                (by_itself && !status.success()).then(|| status.to_string())
            }
            Err(error) => Some(format!("the exit status is unknown: {error}")),
        }
    }

    /// Windows: wait for the child to exit by itself; end it if it does not.
    #[cfg(not(unix))]
    async fn stop(&mut self) -> Option<String> {
        match tokio::time::timeout(EXIT_GRACE, self.child.status()).await {
            Ok(Ok(status)) => {
                self.reaped = true;
                (!status.success()).then(|| status.to_string())
            }
            Ok(Err(error)) => Some(format!("the exit status is unknown: {error}")),
            // Still running after the grace period: the engine ends it, which is not abnormal.
            Err(_) => None,
        }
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
        let abnormal = self.stop().await;
        // Windows: ends the child. Unix: the group was killed in `stop`; once the leader is
        // reaped this does not signal the group again.
        self.signal();
        let mut stderr_tail = String::new();
        if abnormal.is_some() {
            if let Some(mut drain) = self.drain.take() {
                // The pipe closes when the child and its helpers are gone. The handle stays
                // here, so the task is aborted below even when the wait times out.
                let _ = tokio::time::timeout(DRAIN_WAIT, &mut drain).await;
                drain.abort();
            }
            let tail = self.tail.lock().unwrap_or_else(|e| e.into_inner());
            stderr_tail = String::from_utf8_lossy(&tail).into_owned();
        }
        self.kill();
        self.done = true;
        Exit {
            abnormal,
            stderr_tail,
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
        let spawned = spawn(command, &args, &env, &cwd).expect("the shell starts");
        let Spawned {
            process,
            stdin,
            stdout,
        } = spawned;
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
        let args = ["-c".to_owned(), script.to_owned()];
        let cwd = std::env::temp_dir();
        let Spawned {
            process,
            stdin,
            mut stdout,
        } = spawn("sh", &args, &unix_env(), &cwd).expect("the shell starts");
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        let read = async {
            while stdout.read(&mut byte).await.expect("stdout reads") == 1 && byte[0] != b'\n' {
                line.push(byte[0]);
            }
        };
        tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .expect("the script prints its helper pid");
        let pid = String::from_utf8_lossy(&line)
            .trim()
            .parse()
            .expect("a pid");
        (process, stdin, stdout, pid)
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

    /// Poll briefly until the process is gone.
    #[cfg(unix)]
    async fn gone_soon(pid: i32) -> bool {
        for _ in 0..40 {
            if !is_alive(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_that_exits_on_sigterm_is_ended_by_the_terminate_step() {
        let script = "trap 'exit 0' TERM; sleep 60 & echo $!; wait";
        let (process, stdin, _stdout, helper) = spawn_script(script).await;
        drop(stdin);
        let started = std::time::Instant::now();
        let exit = process.finish().await;
        assert!(exit.abnormal.is_none(), "{exit:?}");
        assert!(started.elapsed() < EXIT_GRACE + TERM_GRACE, "{exit:?}");
        assert!(gone_soon(helper).await, "the helper survived");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_that_ignores_sigterm_is_killed_after_the_term_grace() {
        let script = "trap '' TERM; sleep 60 & echo $!; wait";
        let (process, stdin, _stdout, helper) = spawn_script(script).await;
        drop(stdin);
        let started = std::time::Instant::now();
        let exit = process.finish().await;
        assert!(exit.abnormal.is_none(), "{exit:?}");
        assert!(started.elapsed() >= EXIT_GRACE + TERM_GRACE, "{exit:?}");
        assert!(gone_soon(helper).await, "the helper survived");
    }

    /// Run `script` (which prints a helper pid first), close stdin and finish.
    #[cfg(unix)]
    async fn finish_script(script: &str) -> (Exit, i32) {
        let (process, stdin, _stdout, helper) = spawn_script(script).await;
        assert!(is_alive(helper));
        drop(stdin);
        (process.finish().await, helper)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn helpers_die_when_the_leader_exits_by_itself_with_success() {
        let script = "sleep 60 & echo $!; read line; exit 0";
        let (exit, helper) = finish_script(script).await;
        assert!(exit.abnormal.is_none(), "{exit:?}");
        assert!(gone_soon(helper).await, "the helper survived");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn helpers_die_when_the_leader_exits_by_itself_with_failure() {
        let script = "sleep 60 & echo $!; read line; echo marker >&2; exit 3";
        let (exit, helper) = finish_script(script).await;
        assert!(exit.abnormal.is_some(), "{exit:?}");
        assert!(exit.stderr_tail.contains("marker"), "{exit:?}");
        assert!(gone_soon(helper).await, "the helper survived");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_helper_that_ignores_sigterm_dies_when_the_leader_exits_on_sigterm() {
        let script = "(trap '' TERM; exec sleep 60) & echo $!; trap 'exit 0' TERM; wait";
        let (exit, helper) = finish_script(script).await;
        assert!(exit.abnormal.is_none(), "{exit:?}");
        assert!(gone_soon(helper).await, "the helper survived");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_the_guard_kills_the_child_and_its_helper_at_once() {
        let script = "trap '' TERM; sleep 60 & echo $!; wait";
        let (process, stdin, _stdout, helper) = spawn_script(script).await;
        assert!(is_alive(helper));
        drop(process);
        assert!(gone_soon(helper).await, "the helper survived");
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
