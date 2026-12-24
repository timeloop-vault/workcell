//! The signals that stop the program, so that cleanup can run (ADR-0039 point 7).

use std::fmt;
use std::fs;
use std::future;
use std::io;
use std::sync::mpsc;
use std::thread;

use tokio::runtime::{Builder, Runtime};
use tokio::signal::unix::{Signal, SignalKind, signal};

/// A signal that asks the program to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Hangup,
    Interrupt,
    Terminate,
}

impl Stop {
    /// The exit code of a program that the signal stopped: 128 plus the signal number.
    #[must_use]
    pub fn code(self) -> u8 {
        match self {
            Self::Hangup => 129,
            Self::Interrupt => 130,
            Self::Terminate => 143,
        }
    }
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Hangup => "SIGHUP",
            Self::Interrupt => "SIGINT",
            Self::Terminate => "SIGTERM",
        })
    }
}

struct Handlers {
    /// `None`: it was ignored when the program started, as `nohup` does, and stays so.
    hangup: Option<Signal>,
    interrupt: Signal,
    terminate: Signal,
}

impl Handlers {
    fn install() -> io::Result<Self> {
        // An ignored SIGCHLD can be inherited. The kernel then reaps each child by itself, and the
        // runner would signal a group id that is no longer the child's. A handler ends that.
        let _ = signal(SignalKind::child())?;
        Ok(Self {
            hangup: if hangup_is_ignored() {
                None
            } else {
                Some(signal(SignalKind::hangup())?)
            },
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    async fn next(&mut self) -> Option<Stop> {
        let hangup = async {
            match &mut self.hangup {
                Some(signal) => signal.recv().await,
                None => future::pending().await,
            }
        };
        tokio::select! {
            got = hangup => got.map(|()| Stop::Hangup),
            got = self.interrupt.recv() => got.map(|()| Stop::Interrupt),
            got = self.terminate.recv() => got.map(|()| Stop::Terminate),
        }
    }
}

/// Whether this process ignores SIGHUP. If `/proc` cannot say, it does not.
fn hangup_is_ignored() -> bool {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mask = status.lines().find_map(|l| l.strip_prefix("SigIgn:"));
    // Bit 0 is signal 1, SIGHUP.
    mask.and_then(|m| u64::from_str_radix(m.trim(), 16).ok())
        .is_some_and(|m| m & 1 == 1)
}

fn start() -> io::Result<(Runtime, Handlers)> {
    let runtime = Builder::new_current_thread().enable_io().build()?;
    let handlers = {
        let _inside = runtime.enter();
        Handlers::install()?
    };
    Ok((runtime, handlers))
}

/// Installs the handlers and calls `forward` for each signal, on a thread of its own, until
/// `forward` returns false. The handlers are in place when this returns `Ok`: from then on none of
/// the three signals has its default action. A SIGHUP that was ignored before stays ignored.
pub(crate) fn watch(mut forward: impl FnMut(Stop) -> bool + Send + 'static) -> io::Result<()> {
    let (ready, installed) = mpsc::channel();
    thread::Builder::new()
        .name("signals".to_owned())
        .spawn(move || {
            let (runtime, mut handlers) = match start() {
                Ok(started) => started,
                Err(e) => {
                    let _ = ready.send(Err(e));
                    return;
                }
            };
            let _ = ready.send(Ok(()));
            runtime.block_on(async {
                while let Some(stop) = handlers.next().await {
                    if !forward(stop) {
                        break;
                    }
                }
            });
        })?;
    installed.recv().map_err(io::Error::other)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_stop_has_its_exit_code_and_name() {
        let got = [Stop::Hangup, Stop::Interrupt, Stop::Terminate]
            .map(|stop| (stop.code(), stop.to_string()));
        let want = [(129, "SIGHUP"), (130, "SIGINT"), (143, "SIGTERM")];
        assert_eq!(got, want.map(|(code, name)| (code, name.to_owned())));
    }
}
