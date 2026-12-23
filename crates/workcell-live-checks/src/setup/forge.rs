//! The bed's throwaway git forge (`forge.rs`): what `start` brings up before `serve`, and what
//! `stop` takes down. The forge and the `socat` that puts TLS in front of it run as a uid of their
//! own, on loopback. Its repositories, key and logs are in a directory only that uid can enter.
//!
//! `start --restart` and check 7's stop of `serve` leave the forge running.

use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use super::start::{SERVE_LOG, pid_of};
use super::{drop_to, sys};
use crate::forge::{self, HOST};
use crate::procs::{ProcError, Procs};
use crate::wait::wait_until;

/// The hidden subcommand that takes the forge down.
pub(crate) const STOP_INNER: &str = "forge-stop-inner";

/// The uid and gid of the forge and its `socat`.
pub(crate) const UID: u32 = 1003;
/// Owned by [`UID`], mode 0700: made by the image (`scripts/live-e2e/Dockerfile`).
const DIR: &str = "/var/lib/wce2e-forge";
pub(crate) const REPOSITORIES: &str = "/var/lib/wce2e-forge/repos";
const TLS: &str = "/var/lib/wce2e-forge/tls";
/// One line per request.
pub(crate) const REQUEST_LOG: &str = "/var/lib/wce2e-forge/requests.log";
const FORGE_OUTPUT: &str = "/var/lib/wce2e-forge/forge.log";
const SOCAT_OUTPUT: &str = "/var/lib/wce2e-forge/socat.log";
const PID_FILE: &str = "/var/lib/wce2e/state/forge.pid";
const SOCAT_PID_FILE: &str = "/var/lib/wce2e/state/forge-tls.pid";
pub(crate) const PORT: u16 = 8442;
/// The port of `forge.git.upstream` in `scripts/live-e2e/config/`.
pub(crate) const TLS_PORT: u16 = 8443;
/// Where `update-ca-certificates` takes local CA certificates from.
const TRUSTED: &str = "/usr/local/share/ca-certificates/workcell-live-checks-forge.crt";

/// `command` as the forge uid, run to its end; its output when it succeeded.
fn as_forge<I>(command: I) -> Result<Vec<u8>, String>
where
    I: IntoIterator,
    I::Item: Into<OsString>,
{
    run(&drop_to(UID, UID, command))
}

fn run(argv: &[OsString]) -> Result<Vec<u8>, String> {
    let name = argv
        .iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {name}: {e}"))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    Err(format!(
        "{name} failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

fn update_trust() -> Result<(), String> {
    run(&["update-ca-certificates".into()]).map(|_| ())
}

/// Starts `command` as the forge uid in a session of its own, its output in `log`. This program,
/// `exe`, opens the log as that uid and becomes the command, so the pid is the command's.
fn launch(exe: &Path, log: &str, pid_file: &str, command: Vec<OsString>) -> Result<Child, String> {
    let mut inner: Vec<OsString> = vec![exe.into(), SERVE_LOG.into(), log.into()];
    inner.extend(command);
    let mut argv: Vec<OsString> = vec!["setsid".into(), "nohup".into()];
    argv.extend(drop_to(UID, UID, inner));
    let child = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir("/")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start the forge: {e}"))?;
    std::fs::write(pid_file, format!("{}\n", child.id()))
        .map_err(|e| format!("cannot write {pid_file}: {e}"))?;
    Ok(child)
}

fn listens(port: u16) -> bool {
    TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).is_ok()
}

/// Makes the repositories and the certificates, trusts the CA, and starts the forge and `socat`.
/// Returns when both ports accept. `serve` must be started after this: agentgateway reads the
/// system's trust store when it starts.
pub(crate) fn start(exe: &Path) -> Result<(), String> {
    // What an earlier start that did not finish left behind.
    stop(exe)?;
    let exe_word = exe.as_os_str().to_owned();
    as_forge([
        exe_word.clone(),
        forge::INIT.into(),
        "--root".into(),
        REPOSITORIES.into(),
        "--tls".into(),
        TLS.into(),
    ])?;
    let authority = as_forge(["cat".to_owned(), format!("{TLS}/ca.crt")])?;
    std::fs::write(TRUSTED, authority).map_err(|e| format!("cannot write {TRUSTED}: {e}"))?;
    sys::set_mode(Path::new(TRUSTED), 0o644).map_err(|e| format!("cannot chmod {TRUSTED}: {e}"))?;
    update_trust()?;

    let listen = format!("127.0.0.1:{PORT}");
    let mut server = vec![exe_word];
    server.extend(forge::serve_args(&listen, REPOSITORIES, REQUEST_LOG));
    let mut server = launch(exe, FORGE_OUTPUT, PID_FILE, server)?;
    let socat: Vec<OsString> = vec![
        "socat".into(),
        format!(
            "OPENSSL-LISTEN:{TLS_PORT},bind=127.0.0.1,cert={TLS}/leaf.crt,key={TLS}/leaf.key,\
             verify=0,reuseaddr,fork"
        )
        .into(),
        format!("TCP:{listen}").into(),
    ];
    let mut socat = launch(exe, SOCAT_OUTPUT, SOCAT_PID_FILE, socat)?;
    let running = |child: &mut Child| matches!(child.try_wait(), Ok(None));
    let ready = wait_until(
        || listens(PORT) && listens(TLS_PORT),
        || running(&mut server) && running(&mut socat),
    );
    // A port can accept for a process that is not the one started here.
    if ready && running(&mut server) && running(&mut socat) {
        println!(
            "forge (uid {UID}) pid {} on 127.0.0.1:{PORT}, TLS for {HOST} by socat pid {} on \
             127.0.0.1:{TLS_PORT}",
            server.id(),
            socat.id()
        );
        return Ok(());
    }
    let mut why = "the forge or its socat exited".to_owned();
    for log in [FORGE_OUTPUT, SOCAT_OUTPUT] {
        if let Ok(tail) = as_forge(["tail", "-n", "10", log]) {
            why = format!("{why}\n--- {log}\n{}", String::from_utf8_lossy(&tail));
        }
    }
    Err(why)
}

/// Whether a process of the forge uid still runs in the process group `group`.
fn group_runs(procs: &Procs, group: u32) -> Result<bool, ProcError> {
    for pid in procs.pids()? {
        let member = procs.stat(pid)?.is_some_and(|stat| {
            stat.is_running() && u32::try_from(stat.pgrp).is_ok_and(|g| g == group)
        });
        if member && procs.status(pid)?.is_some_and(|s| s.uid[1] == UID) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Kills the group a pid file names, as the forge uid, which can signal nothing but its own, and
/// waits until no process of that uid is left in it.
fn stop_group(exe: &Path, pid_file: &str) -> Result<(), String> {
    let text = match std::fs::read_to_string(pid_file) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("cannot read {pid_file}: {e}")),
    };
    if let Some(group) = pid_of(&text) {
        // It fails when nothing is left to signal; what is still there is judged below.
        let _ = as_forge([
            exe.as_os_str().to_owned(),
            sys::KILL_GROUP.into(),
            group.to_string().into(),
        ]);
        let procs = Procs::default();
        let mut failed = None;
        wait_until(
            || match group_runs(&procs, group) {
                Ok(runs) => !runs,
                Err(error) => {
                    failed = Some(error.to_string());
                    true
                }
            },
            || true,
        );
        if let Some(why) = failed {
            return Err(why);
        }
        println!("forge: process group {group} gone");
    }
    std::fs::remove_file(pid_file).map_err(|e| format!("cannot remove {pid_file}: {e}"))
}

/// Stops the forge and `socat`, empties the forge's directory and takes the CA out of the trust
/// store. What is not there is fine.
fn stop(exe: &Path) -> Result<(), String> {
    stop_group(exe, SOCAT_PID_FILE)?;
    stop_group(exe, PID_FILE)?;
    if Path::new(DIR).is_dir() {
        as_forge([exe.as_os_str().to_owned(), forge::CLEAN.into(), DIR.into()])?;
    }
    match std::fs::remove_file(TRUSTED) {
        Ok(()) => update_trust(),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot remove {TRUSTED}: {e}")),
    }
}

/// [`STOP_INNER`].
pub(crate) fn stop_inner() -> u8 {
    let exe: io::Result<_> = std::env::current_exe();
    let stopped = exe
        .map_err(|e| format!("this program's path cannot be told: {e}"))
        .and_then(|exe| stop(&exe));
    match stopped {
        Ok(()) => 0,
        Err(why) => {
            println!("forge: {why}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    struct FakeProc(PathBuf);

    impl FakeProc {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("wce2e-setup-forge-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn add(&self, pid: u32, state: char, group: u32, euid: u32) {
            let dir = self.0.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            let stat =
                format!("{pid} (x) {state} 1 {group} 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 5 0\n");
            std::fs::write(dir.join("stat"), stat).unwrap();
            let status = format!(
                "Name:\tx\nPPid:\t1\nUid:\t0\t{euid}\t0\t0\nGid:\t0\t0\t0\t0\nGroups:\t\n\
                 CapInh:\t0\nCapPrm:\t0\nCapEff:\t0\nCapBnd:\t0\nCapAmb:\t0\nNoNewPrivs:\t0\n"
            );
            std::fs::write(dir.join("status"), status).unwrap();
        }
    }

    impl Drop for FakeProc {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_group_runs_only_while_the_forge_uid_has_a_live_process_in_it() {
        let fake = FakeProc::new("group");
        let procs = Procs::new(&fake.0);
        fake.add(10, 'Z', 7, UID);
        fake.add(11, 'S', 7, UID + 1);
        fake.add(12, 'S', 8, UID);
        assert!(!group_runs(&procs, 7).unwrap());
        fake.add(13, 'S', 7, UID);
        assert!(group_runs(&procs, 7).unwrap());
    }
}
