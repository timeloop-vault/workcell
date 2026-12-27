//! `stop`: ends `workcell serve`, the process of the pid file and no other, signalled as the uid
//! that owns it because root has no `CAP_KILL`. serve stops its gateway on the way out; the stop
//! ends when both are gone. There is no deadline: what stays ends in the hang guard. Then the git
//! forge goes, with its files (`forge.rs`). [`INNER`] alone, which check 7 runs, stops only serve.

use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::{Command, Stdio};

use super::start::pid_of;
use super::{drop_to, forge, sys};
use crate::identity::Identity;
use crate::procs::{ProcessId, Procs};
use crate::redact::Redactor;
use crate::run::Output;
use crate::verdict::ChildExit;
use crate::wait::wait_until;

/// The hidden subcommand that does the stop.
pub(crate) const INNER: &str = "stop-inner";

const SERVE: u32 = 1002;
const STATE: &str = "/var/lib/wce2e/state";

/// What to do, from the pid file and the owner of the process it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    NoPidFile,
    /// The pid file holds no pid.
    Junk,
    NotRunning(u32),
    /// The process is not serve's uid's: it is left alone.
    Foreign {
        pid: u32,
        owner: u32,
    },
    Stop(u32),
}

/// `owner` is the effective uid of a running process, or `None` when none runs with that pid.
///
/// # Errors
///
/// When `owner` cannot tell.
pub fn plan<E>(
    pid_file: Option<&str>,
    owner: impl FnOnce(u32) -> Result<Option<u32>, E>,
) -> Result<Plan, E> {
    let Some(text) = pid_file else {
        return Ok(Plan::NoPidFile);
    };
    let Some(pid) = pid_of(text) else {
        return Ok(Plan::Junk);
    };
    Ok(match owner(pid)? {
        None => Plan::NotRunning(pid),
        Some(SERVE) => Plan::Stop(pid),
        Some(owner) => Plan::Foreign { pid, owner },
    })
}

fn running_owner(procs: &Procs, pid: u32) -> Result<Option<u32>, String> {
    let owner = || {
        let Some(process) = procs.identify(pid)? else {
            return Ok(None);
        };
        if !procs.is_alive(process)? {
            return Ok(None);
        }
        Ok(procs.status(pid)?.map(|status| status.uid[1]))
    };
    owner().map_err(|e: crate::procs::ProcError| e.to_string())
}

fn remove_pid_file(file: &Path) -> Result<(), String> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(format!("cannot remove {}: {e}", file.display()))
        }
        _ => Ok(()),
    }
}

/// Waits until `process` is gone; a zombie runs no longer. A `/proc` that cannot be read is an
/// error.
fn gone(procs: &Procs, process: ProcessId) -> Result<(), String> {
    let mut failed = None;
    wait_until(
        || match procs.is_alive(process) {
            Ok(alive) => !alive,
            Err(error) => {
                failed = Some(error.to_string());
                true
            }
        },
        || true,
    );
    failed.map_or(Ok(()), Err)
}

/// `true` when all was as it should be.
fn stop_serve(procs: &Procs, pid: u32) -> Result<bool, String> {
    let Some(serve) = procs.identify(pid).map_err(|e| e.to_string())? else {
        println!("workcell: pid {pid} not running");
        return Ok(true);
    };
    let found = procs.gateway(Path::new(STATE));
    let mut clean = true;
    let gateway = match found {
        Ok(gateway) => gateway,
        Err(error) => {
            println!("workcell: the gateway cannot be looked for: {error}");
            None
        }
    };
    println!(
        "workcell: serve pid {pid}, agentgateway child pid {}",
        gateway.map_or_else(|| "none found".into(), |g| g.pid.to_string())
    );
    if gateway.is_none() {
        println!(
            "workcell: serve (pid {pid}) is running but has no agentgateway child: abnormal; \
             stopping serve anyway"
        );
        clean = false;
    }
    let argv = drop_to(SERVE, SERVE, ["kill".to_owned(), pid.to_string()]);
    let signalled = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !signalled && procs.is_alive(serve).map_err(|e| e.to_string())? {
        return Err(format!("pid {pid} could not be signalled and still runs"));
    }
    println!("workcell: waiting for pid {pid} to end");
    gone(procs, serve)?;
    println!("workcell: stopped pid {pid}");
    if let Some(gateway) = gateway {
        println!("agentgateway: waiting for pid {} to end", gateway.pid);
        gone(procs, gateway)?;
        println!("agentgateway: pid {} gone", gateway.pid);
    }
    Ok(clean)
}

fn stop() -> Result<bool, String> {
    let file = Path::new(STATE).join("workcell.pid");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot read {}: {e}", file.display())),
    };
    let procs = Procs::default();
    let clean = match plan(text.as_deref(), |pid| running_owner(&procs, pid))? {
        Plan::NoPidFile => {
            println!("workcell: no pid file");
            return Ok(true);
        }
        Plan::Junk => {
            println!("workcell: pid file holds no pid; removing it");
            true
        }
        Plan::NotRunning(pid) => {
            println!("workcell: pid {pid} not running");
            true
        }
        Plan::Foreign { pid, owner } => {
            return Err(format!(
                "pid {pid} belongs to uid {owner}, not {SERVE}; not touching it"
            ));
        }
        Plan::Stop(pid) => stop_serve(&procs, pid)?,
    };
    remove_pid_file(&file)?;
    Ok(clean)
}

/// [`INNER`].
pub(crate) fn inner() -> u8 {
    match stop() {
        Ok(clean) => u8::from(!clean),
        Err(why) => {
            println!("workcell: {why}");
            1
        }
    }
}

/// `stop`: [`INNER`] and then the forge's, each under the hang guard, every line redacted. A
/// failure of the first does not leave the forge running.
pub(crate) fn run(out: &mut dyn io::Write) -> u8 {
    let redactor = Redactor::default();
    let mut output = Output::new(&redactor, out);
    let serve = guarded(&[INNER.to_owned()], &mut output);
    let forge = guarded(&[forge::STOP_INNER.to_owned()], &mut output);
    if serve == 0 { forge } else { serve }
}

pub(super) fn guarded(args: &[String], output: &mut Output<'_>) -> u8 {
    let exit = sys::guarded(Identity::Root, args, &mut |line| {
        output.emit(line);
    });
    match exit {
        Ok(ChildExit::Code(code)) => u8::try_from(code).unwrap_or(1),
        Ok(ChildExit::HangGuard) => {
            output.text("stop: stopped by the hang guard; a process is still running");
            1
        }
        Ok(other) => {
            output.text(&format!("stop: did not end by itself ({other:?})"));
            1
        }
        Err(error) => {
            output.text(&format!("stop: could not be run: {error}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_to_do() {
        let owned = |uid: Option<u32>| move |_| Ok::<_, String>(uid);
        assert_eq!(plan(None, owned(None)), Ok(Plan::NoPidFile));
        for junk in ["", "x\n", "1/../2"] {
            assert_eq!(plan(Some(junk), owned(Some(1002))), Ok(Plan::Junk));
        }
        assert_eq!(plan(Some("9\n"), owned(None)), Ok(Plan::NotRunning(9)));
        assert_eq!(plan(Some("9\n"), owned(Some(1002))), Ok(Plan::Stop(9)));
        for owner in [0, 1000, 1001] {
            assert_eq!(
                plan(Some("9"), owned(Some(owner))),
                Ok(Plan::Foreign { pid: 9, owner })
            );
        }
        // What cannot be told is not "not running".
        assert_eq!(plan(Some("9"), |_| Err("unreadable")), Err("unreadable"));
    }
}
