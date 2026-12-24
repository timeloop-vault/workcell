//! The runner that starts real processes, each in a process group of its own.

use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, Scope, ScopedJoinHandle};
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};

use crate::runner::{Cmd, Done, RunError, Runner, Stdout};
use crate::signal::{self, Stop};

/// How long a child has to end after SIGTERM before it gets SIGKILL.
const GRACE: Duration = Duration::from_secs(10);

enum Event {
    Stop(Stop),
    /// The child has ended and is not reaped yet, or cannot be waited for.
    Exited(io::Result<()>),
}

/// The real [`Runner`]. A SIGKILL of this program leaves a running child behind.
pub struct System {
    events: Receiver<Event>,
    sender: Sender<Event>,
    grace: Duration,
}

/// What became of a child.
struct Outcome {
    stop: Option<Stop>,
    status: io::Result<ExitStatus>,
    fed: io::Result<()>,
    stdout: io::Result<Vec<u8>>,
}

impl System {
    /// Installs the signal handlers, for the rest of the process.
    ///
    /// # Errors
    ///
    /// A handler cannot be installed.
    pub fn new() -> io::Result<Self> {
        let (sender, events) = mpsc::channel();
        let forward = sender.clone();
        signal::watch(move |stop| forward.send(Event::Stop(stop)).is_ok())?;
        Ok(Self {
            events,
            sender,
            grace: GRACE,
        })
    }

    /// No signal handlers: a test sends the signals.
    #[cfg(test)]
    fn with_grace(grace: Duration) -> (Self, Sender<Event>) {
        let (sender, events) = mpsc::channel();
        let system = Self {
            events,
            sender: sender.clone(),
            grace,
        };
        (system, sender)
    }

    /// Serves the child's pipes and waits for its end. Kills its group and reaps it on every
    /// path, and does so before the pipe threads are joined, so that none of them can block.
    fn follow(&self, child: &mut Child, input: &[u8]) -> Outcome {
        let pid = Pid::from_child(child);
        let (to, from) = (child.stdin.take(), child.stdout.take());
        thread::scope(|scope| {
            let writer = spawn(scope, move || {
                to.map_or(Ok(()), |mut to| to.write_all(input))
            });
            let reader = spawn(scope, move || {
                let mut bytes = Vec::new();
                if let Some(mut from) = from {
                    from.read_to_end(&mut bytes)?;
                }
                Ok(bytes)
            });
            let sender = self.sender.clone();
            let watcher = spawn(scope, move || {
                // The send cannot fail: the receiver outlives this scope.
                let _ = sender.send(Event::Exited(wait_unreaped(pid)));
                Ok(())
            });
            let (stop, waited) = match watcher {
                Ok(_) => self.until_exit(pid),
                Err(e) => (None, Err(e)),
            };
            // The leader is not reaped yet, so the group id is still its own.
            let _ = kill_process_group(pid, Signal::KILL);
            let status = child.wait();
            Outcome {
                stop,
                status: waited.and(status),
                fed: writer.and_then(join),
                stdout: reader.and_then(join),
            }
        })
    }

    /// Waits for the `Exited` event, ending the group if a stop signal comes first.
    fn until_exit(&self, group: Pid) -> (Option<Stop>, io::Result<()>) {
        let mut first = None;
        let mut kill_at: Option<Instant> = None;
        loop {
            let event = match kill_at {
                Some(at) => self
                    .events
                    .recv_timeout(at.saturating_duration_since(Instant::now())),
                None => self.events.recv().map_err(RecvTimeoutError::from),
            };
            match event {
                Ok(Event::Exited(waited)) => return (first, waited),
                Ok(Event::Stop(stop)) if first.is_none() => {
                    first = Some(stop);
                    // SIGTERM first: `docker run` forwards it to the container, while a killed
                    // CLI leaves the container running.
                    let _ = kill_process_group(group, Signal::TERM);
                    kill_at = Some(Instant::now() + self.grace);
                }
                // A second signal, or the grace has ended.
                Ok(Event::Stop(_)) | Err(RecvTimeoutError::Timeout) => {
                    let _ = kill_process_group(group, Signal::KILL);
                    kill_at = None;
                }
                // Cannot happen: `self` holds a sender.
                Err(e @ RecvTimeoutError::Disconnected) => {
                    return (first, Err(io::Error::other(e)));
                }
            }
        }
    }
}

impl Runner for System {
    fn run(&mut self, cmd: &Cmd) -> Result<Done, RunError> {
        if let Some(stop) = self.take_stop() {
            return Err(RunError::Interrupted(stop));
        }
        let input = cmd.get_stdin();
        let mut child = Command::new(cmd.get_program())
            .args(cmd.get_args())
            .process_group(0)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(match cmd.get_stdout() {
                Stdout::Show => Stdio::inherit(),
                Stdout::Capture => Stdio::piped(),
            })
            .spawn()
            .map_err(|source| RunError::Start {
                command: cmd.to_string(),
                source,
            })?;
        let outcome = self.follow(&mut child, input.map_or(&[], |i| i.expose()));
        if let Some(stop) = outcome.stop {
            return Err(RunError::Interrupted(stop));
        }
        let watch = |source| RunError::Watch {
            command: cmd.to_string(),
            source,
        };
        let code = outcome.status.map_err(watch)?.code();
        let stdout = outcome.stdout.map_err(watch)?;
        // As with `pipefail`: a failed write matters only if the child claims success.
        if code == Some(0) && outcome.fed.is_err() {
            return Err(RunError::StdinNotTaken {
                command: cmd.to_string(),
            });
        }
        Ok(Done { code, stdout })
    }

    fn take_stop(&mut self) -> Option<Stop> {
        // Between runs there are only stop events: each run takes its own `Exited`.
        let mut stops = self.events.try_iter().filter_map(|event| match event {
            Event::Stop(stop) => Some(stop),
            Event::Exited(_) => None,
        });
        let first = stops.next();
        stops.for_each(drop);
        first
    }
}

type Worker<'scope, T> = io::Result<ScopedJoinHandle<'scope, io::Result<T>>>;

/// As `Scope::spawn`, but a thread that cannot be made is an error and not a panic.
fn spawn<'scope, T: Send + 'scope>(
    scope: &'scope Scope<'scope, '_>,
    work: impl FnOnce() -> io::Result<T> + Send + 'scope,
) -> Worker<'scope, T> {
    thread::Builder::new().spawn_scoped(scope, work)
}

fn join<T>(worker: ScopedJoinHandle<'_, io::Result<T>>) -> io::Result<T> {
    worker
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("a helper thread panicked")))
}

/// Blocks until `pid` has ended, and leaves it unreaped.
fn wait_unreaped(pid: Pid) -> io::Result<()> {
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    loop {
        match waitid(WaitId::Pid(pid), options) {
            Err(Errno::INTR) => {}
            waited => return waited.map(drop).map_err(io::Error::from),
        }
    }
}

#[cfg(test)]
mod tests {
    use workcell_testkit::TempDir;

    use super::*;
    use crate::runner::Stdin;

    /// Hours: it cannot fire.
    const NEVER: Duration = Duration::from_secs(36_000);
    /// An obviously fake secret.
    const SECRET: &str = "sk-test-not-a-real-key";
    /// Far more than a pipe holds.
    const LARGE: usize = 8 << 20;
    /// Ignores SIGTERM, its `sleep` too, so only SIGKILL ends it before the hours are over.
    const IGNORES_TERM: &str = r#"trap '' TERM; : >"$1/ready"; sleep 36000; : >"$1/survived""#;

    /// `sh -c script`; arguments added later are `$1` and on.
    fn sh(script: &str) -> Cmd {
        Cmd::new("sh").args(["-c", script, "sh"])
    }

    fn send(signals: &Sender<Event>, stop: Stop) {
        signals.send(Event::Stop(stop)).ok().unwrap();
    }

    /// Runs `script` with `dir` as `$1` and sends `stops` once it has made `$1/ready`.
    fn stop_when_ready(
        dir: &TempDir,
        grace: Duration,
        script: &str,
        stops: &[Stop],
    ) -> Result<Done, RunError> {
        let (mut system, signals) = System::with_grace(grace);
        let cmd = sh(script).args([dir.path()]);
        thread::scope(|scope| {
            let run = scope.spawn(|| system.run(&cmd));
            while !dir.join("ready").exists() && !run.is_finished() {
                thread::sleep(Duration::from_millis(5));
            }
            for &stop in stops {
                send(&signals, stop);
            }
            run.join().unwrap()
        })
    }

    fn assert_interrupted(got: &Result<Done, RunError>, by: Stop) {
        assert!(
            matches!(got, Err(RunError::Interrupted(stop)) if *stop == by),
            "{got:?}"
        );
    }

    #[test]
    fn stdin_goes_in_and_stdout_comes_back() {
        let (mut system, _signals) = System::with_grace(NEVER);
        let cmd = Cmd::new("cat").stdin(Stdin::new("abc")).capture();
        assert_eq!(system.check(&cmd).unwrap(), b"abc");
    }

    #[test]
    fn a_pending_stop_interrupts_one_run_only() {
        let (mut system, signals) = System::with_grace(NEVER);
        send(&signals, Stop::Interrupt);
        assert_interrupted(&system.run(&Cmd::new("true")), Stop::Interrupt);
        assert_eq!(system.run(&Cmd::new("true")).unwrap().code, Some(0));
    }

    #[test]
    fn a_non_zero_exit_is_done_for_run_and_failed_for_check() {
        let (mut system, _signals) = System::with_grace(NEVER);
        assert_eq!(system.run(&sh("exit 3")).unwrap().code, Some(3));
        let got = system.check(&sh("exit 3"));
        assert!(matches!(got, Err(RunError::Failed { code: Some(3), .. })));
    }

    #[test]
    fn a_child_ended_by_a_foreign_signal_has_no_code() {
        let (mut system, _signals) = System::with_grace(NEVER);
        assert_eq!(system.run(&sh("kill -KILL $$")).unwrap().code, None);
        let got = system.check(&sh("kill -KILL $$"));
        assert!(matches!(got, Err(RunError::Failed { code: None, .. })));
    }

    #[test]
    fn a_program_that_does_not_exist_is_a_start_error() {
        let (mut system, _signals) = System::with_grace(NEVER);
        let dir = TempDir::new("start");
        let got = system.run(&Cmd::new(dir.join("absent")));
        assert!(matches!(got, Err(RunError::Start { .. })), "{got:?}");
    }

    #[test]
    fn large_stdin_and_large_stdout_do_not_deadlock() {
        let (mut system, _signals) = System::with_grace(NEVER);
        let input: Vec<u8> = (0..=u8::MAX).cycle().take(LARGE).collect();
        let cmd = Cmd::new("cat").stdin(Stdin::new(input.clone())).capture();
        assert!(system.check(&cmd).unwrap() == input);
    }

    #[test]
    fn success_without_taking_stdin_is_an_error() {
        let (mut system, _signals) = System::with_grace(NEVER);
        let got = system.run(&sh("exit 0").stdin(Stdin::new(vec![0; LARGE])));
        assert!(
            matches!(got, Err(RunError::StdinNotTaken { .. })),
            "{got:?}"
        );
    }

    #[test]
    fn a_failure_without_taking_stdin_keeps_its_code() {
        let (mut system, _signals) = System::with_grace(NEVER);
        let cmd = sh("exit 3").stdin(Stdin::new(vec![0; LARGE]));
        assert_eq!(system.run(&cmd).unwrap().code, Some(3));
    }

    #[test]
    fn a_stop_sends_sigterm_and_wins_over_the_child_s_own_exit() {
        let dir = TempDir::new("term");
        // `wait`, unlike a foreground command, lets the trap run for a signal at any point.
        let script = r#"trap ': >"$1/termed"; exit 0' TERM; : >"$1/ready"
            sleep 36000 & wait; : >"$1/survived""#;
        let got = stop_when_ready(&dir, NEVER, script, &[Stop::Terminate]);
        assert_interrupted(&got, Stop::Terminate);
        assert!(dir.join("termed").exists());
        assert!(!dir.join("survived").exists());
    }

    #[test]
    fn a_child_that_ignores_sigterm_is_killed_when_the_grace_ends() {
        let dir = TempDir::new("grace");
        let got = stop_when_ready(&dir, Duration::ZERO, IGNORES_TERM, &[Stop::Hangup]);
        assert_interrupted(&got, Stop::Hangup);
        assert!(!dir.join("survived").exists());
    }

    #[test]
    fn a_second_stop_kills_a_child_that_ignores_sigterm() {
        let dir = TempDir::new("second");
        // No need to wait in between: the channel keeps the order, and only SIGKILL ends the
        // child, whenever each stop is received.
        let stops = [Stop::Interrupt, Stop::Terminate];
        let got = stop_when_ready(&dir, NEVER, IGNORES_TERM, &stops);
        assert_interrupted(&got, Stop::Interrupt);
        assert!(!dir.join("survived").exists());
    }

    #[test]
    fn what_the_child_leaves_in_its_group_is_ended() {
        let (mut system, _signals) = System::with_grace(NEVER);
        let dir = TempDir::new("group");
        // The `sleep` holds the captured stdout: without its end, the run does not return.
        let script = r#"sleep 36000 & echo $! >"$1/left"; echo done"#;
        let cmd = sh(script).args([dir.path()]).capture();
        assert_eq!(system.check(&cmd).unwrap(), b"done\n");
    }

    #[test]
    fn stops_between_runs_are_taken_once_as_the_first() {
        let (mut system, signals) = System::with_grace(NEVER);
        system.check(&Cmd::new("true")).unwrap();
        send(&signals, Stop::Hangup);
        send(&signals, Stop::Terminate);
        assert_eq!(system.take_stop(), Some(Stop::Hangup));
        assert_eq!(system.take_stop(), None);
        system.check(&Cmd::new("true")).unwrap();
    }

    #[test]
    fn a_secret_on_stdin_is_in_no_command_text_or_error() {
        let (mut system, signals) = System::with_grace(NEVER);
        let dir = TempDir::new("secret");
        let large = || Stdin::new(SECRET.repeat(LARGE / SECRET.len()));
        let check = |system: &mut System, cmd: Cmd| {
            let error = system.check(&cmd).unwrap_err();
            for text in [cmd.to_string(), error.to_string(), format!("{error:?}")] {
                assert!(!text.contains(SECRET), "{text}");
            }
            error
        };
        let start = Cmd::new(dir.join("absent")).stdin(large());
        let got = check(&mut system, start);
        assert!(matches!(got, RunError::Start { .. }));
        let got = check(&mut system, sh("exit 3").stdin(large()));
        assert!(matches!(got, RunError::Failed { .. }));
        let got = check(&mut system, sh("exit 0").stdin(large()));
        assert!(matches!(got, RunError::StdinNotTaken { .. }));
        send(&signals, Stop::Interrupt);
        let got = check(&mut system, sh("exit 0").stdin(large()));
        assert!(matches!(got, RunError::Interrupted(_)));
    }
}
