//! Starting and supervising the harness child process.
//!
//! The engine spawns the child itself instead of letting the protocol crate do it, because the
//! crate's launcher can add environment variables but cannot clear the inherited ones. Anything
//! in the engine's own environment would reach the harness (docs/adr/0003-no-secrets-in-the-
//! sandbox.md). Here the child starts with a cleared environment and gets only what is listed.
//!
//! Lifetime: the child must not outlive the step on any path. [`HarnessProcess`] kills it when
//! dropped, so a dropped `execute` future takes the child down. On a normal finish the caller
//! closes stdin and calls [`HarnessProcess::finish`], which waits a short grace period and then
//! kills whatever is left.
//!
//! - Unix: the child leads its own process group and the kill goes to the whole group, so a
//!   harness that started helpers takes them down too. The signal is sent through `rustix`, a
//!   safe wrapper, because `unsafe` is forbidden. The group is signalled only while the leader
//!   has not been reaped: once `finish` has waited on it, its id could belong to an unrelated
//!   process, so a child that exited by itself leaves its helpers alone.
//! - Windows: only the child itself is killed. Killing a whole tree needs a job object, which
//!   needs `unsafe` or a new dependency; a grandchild that the harness started can outlive it.

use std::collections::BTreeMap;
use std::io;
use std::process::Command as StdCommand;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use futures_lite::AsyncReadExt;
use tokio::task::JoinHandle;

use super::harness::LaunchSpec;

/// Variables a process needs in order to start, copied by name from the engine's environment
/// when set. A harness adds anything else through [`LaunchSpec::pass_through`]; nothing else is
/// inherited.
///
/// - `PATH`: the child and its helpers find programs (node, git, shells) through it.
/// - Unix `HOME`: tools keep their login and cache under it. `TMPDIR`: scratch space.
///   `LANG`: the character set of text the child reads and writes.
/// - Windows `SystemRoot`, `SystemDrive`, `windir`: the system libraries and sockets will not
///   load without them. `ComSpec`, `PATHEXT`: running `.cmd` shims, which is how node tools are
///   installed. `TEMP`, `TMP`: scratch space. `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`: where
///   tools keep their login and cache. `ProgramFiles`, `ProgramData`: where installed tools look
///   for shared files.
///
/// None of these holds a secret value. The list never grows by itself: a new name needs a code
/// change.
pub const BASE_ENV: &[&str] = &[
    "PATH",
    #[cfg(unix)]
    "HOME",
    #[cfg(unix)]
    "TMPDIR",
    #[cfg(unix)]
    "LANG",
    #[cfg(windows)]
    "SystemRoot",
    #[cfg(windows)]
    "SystemDrive",
    #[cfg(windows)]
    "windir",
    #[cfg(windows)]
    "ComSpec",
    #[cfg(windows)]
    "PATHEXT",
    #[cfg(windows)]
    "TEMP",
    #[cfg(windows)]
    "TMP",
    #[cfg(windows)]
    "USERPROFILE",
    #[cfg(windows)]
    "APPDATA",
    #[cfg(windows)]
    "LOCALAPPDATA",
    #[cfg(windows)]
    "ProgramFiles",
    #[cfg(windows)]
    "ProgramData",
];

/// How long a child gets to exit by itself once its stdin is closed.
pub const EXIT_GRACE: Duration = Duration::from_secs(1);

/// How much of the child's stderr is kept: the last bytes.
pub const STDERR_TAIL_BYTES: usize = 64 * 1024;

/// How long to wait for the stderr reader after the child is gone.
const DRAIN_WAIT: Duration = Duration::from_millis(500);

/// The environment a child starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildEnv {
    /// Everything the child gets. Values are never logged.
    pub vars: BTreeMap<String, String>,
    /// The base names that were found and passed, apart from those the spec sets itself.
    pub base: Vec<String>,
}

/// Whether two environment variable names are the same variable: case-insensitive on Windows,
/// exact on Unix.
fn same_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// The environment for `spec`: the base names that `lookup` finds, then the spec's pass-through
/// names that it finds, then the spec's fixed pairs. A later group wins on a clash.
pub fn child_env(spec: &LaunchSpec, lookup: impl Fn(&str) -> Option<String>) -> ChildEnv {
    let from_spec = spec.resolve_env(&lookup);
    let mut vars = BTreeMap::new();
    let mut base = Vec::new();
    for &name in BASE_ENV {
        if from_spec.keys().any(|key| same_name(key, name)) || vars.contains_key(name) {
            continue;
        }
        if let Some(value) = lookup(name) {
            vars.insert(name.to_owned(), value);
            base.push(name.to_owned());
        }
    }
    vars.extend(from_spec);
    ChildEnv { vars, base }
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

/// Start the harness with a cleared environment: `env` and nothing else.
///
/// Must run inside a tokio runtime, because it starts the task that drains stderr. The runtime
/// must also have the time driver enabled: [`HarnessProcess::finish`] uses `tokio::time::timeout`,
/// which panics without it.
pub fn spawn(spec: &LaunchSpec, env: &ChildEnv) -> io::Result<Spawned> {
    let mut std_command = StdCommand::new(&spec.command);
    std_command.args(&spec.args).env_clear().envs(&env.vars);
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

    fn kill(&mut self) {
        self.signal();
        if let Some(drain) = &self.drain {
            drain.abort();
        }
    }

    /// Finish after the protocol connection is closed (and so the child's stdin): give the child
    /// [`EXIT_GRACE`] to exit by itself, then kill it and its group.
    pub async fn finish(mut self) -> Exit {
        let waited = tokio::time::timeout(EXIT_GRACE, self.child.status()).await;
        let abnormal = match waited {
            Ok(Ok(status)) => {
                self.reaped = true;
                if status.success() {
                    None
                } else {
                    Some(status.to_string())
                }
            }
            Ok(Err(error)) => Some(format!("the exit status is unknown: {error}")),
            // Still running after the grace period: the engine ends it, which is not abnormal.
            Err(_) => None,
        };
        // Helpers the child started must not outlive it either. After a successful wait the
        // group is not signalled (see `signal`); the grace period is all they get.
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

    fn lookup_in<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn nothing_is_inherited_by_default() {
        let spec = LaunchSpec::new("x");
        // The engine's environment holds a lot; none of it is asked for.
        let env = child_env(
            &spec,
            lookup_in(&[("SOME_SECRET_NAME", "not-a-secret"), ("OTHER", "x")]),
        );
        assert!(env.vars.is_empty());
        assert!(env.base.is_empty());
    }

    #[test]
    fn base_names_are_passed_when_set() {
        let spec = LaunchSpec::new("x");
        let env = child_env(
            &spec,
            lookup_in(&[("PATH", "/bin"), ("UNLISTED", "not-a-secret")]),
        );
        assert_eq!(env.base, ["PATH"]);
        assert_eq!(env.vars.get("PATH").map(String::as_str), Some("/bin"));
        assert!(!env.vars.contains_key("UNLISTED"));
        for name in &env.base {
            assert!(BASE_ENV.contains(&name.as_str()));
        }
    }

    #[test]
    fn every_platform_base_name_is_looked_up() {
        // A lookup that finds everything: exactly the base list comes through.
        let spec = LaunchSpec::new("x");
        let env = child_env(&spec, |_| Some("v".to_owned()));
        let mut expected: Vec<&str> = BASE_ENV.to_vec();
        expected.sort_unstable();
        expected.dedup();
        let mut got: Vec<&str> = env.vars.keys().map(String::as_str).collect();
        got.sort_unstable();
        assert_eq!(got, expected);
        assert!(BASE_ENV.contains(&"PATH"));
    }

    #[test]
    fn pass_through_only_when_set_and_fixed_pairs_always() {
        let spec = LaunchSpec::new("x")
            .pass_through("SET_HERE")
            .pass_through("NOT_SET")
            .fixed("FIXED", "literal");
        let env = child_env(&spec, lookup_in(&[("SET_HERE", "one")]));
        let expected: BTreeMap<String, String> = [("SET_HERE", "one"), ("FIXED", "literal")]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        assert_eq!(env.vars, expected);
        assert!(env.base.is_empty());
    }

    #[test]
    fn a_spec_name_that_is_also_a_base_name_is_not_listed_twice() {
        let spec = LaunchSpec::new("x")
            .pass_through("PATH")
            .fixed("PATH", "/fixed");
        let env = child_env(&spec, lookup_in(&[("PATH", "/engine")]));
        assert_eq!(env.vars.get("PATH").map(String::as_str), Some("/fixed"));
        assert_eq!(env.vars.len(), 1);
        assert!(env.base.is_empty());

        let spec = LaunchSpec::new("x").pass_through("PATH");
        let env = child_env(&spec, lookup_in(&[("PATH", "/engine")]));
        assert_eq!(env.vars.get("PATH").map(String::as_str), Some("/engine"));
        assert!(env.base.is_empty());
    }

    #[test]
    fn the_base_list_has_no_duplicates() {
        let mut names: Vec<&str> = BASE_ENV.to_vec();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before);
    }

    #[cfg(windows)]
    #[test]
    fn names_clash_without_regard_to_case_on_windows() {
        let spec = LaunchSpec::new("x").fixed("Path", "C:/fixed");
        let env = child_env(&spec, lookup_in(&[("PATH", "C:/engine")]));
        assert_eq!(env.vars.len(), 1);
        assert_eq!(env.vars.get("Path").map(String::as_str), Some("C:/fixed"));
        assert!(env.base.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn names_clash_only_when_exact_on_unix() {
        let spec = LaunchSpec::new("x").fixed("Path", "/fixed");
        let env = child_env(&spec, lookup_in(&[("PATH", "/engine")]));
        assert_eq!(env.vars.len(), 2);
        assert_eq!(env.vars.get("Path").map(String::as_str), Some("/fixed"));
        assert_eq!(env.vars.get("PATH").map(String::as_str), Some("/engine"));
        assert_eq!(env.base, ["PATH"]);
    }

    #[tokio::test]
    async fn the_stderr_tail_of_an_abnormal_exit_is_kept() {
        #[cfg(windows)]
        let spec = LaunchSpec::new("cmd").args(["/C", "echo marker 1>&2 & exit 3"]);
        #[cfg(unix)]
        let spec = LaunchSpec::new("sh").args(["-c", "echo marker >&2; exit 3"]);
        let env = child_env(&spec, |name| std::env::var(name).ok());
        let spawned = spawn(&spec, &env).expect("the shell starts");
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
