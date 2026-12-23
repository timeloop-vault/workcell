//! Starting, watching and stopping agentgateway, the in-container model proxy, for `serve`.
//!
//! The child handle is a plain `std::process::Child` behind an `Arc<Mutex<..>>`, not a tokio
//! child. `serve` shuts its async runtime down (which kills the harnesses) before the gateway may
//! be stopped, so the gateway has to outlive the runtime and be stoppable from synchronous code
//! after it. A small tokio task polls the child while the runtime lives, to notice a crash; the
//! stop at the end is blocking and needs no runtime.
//!
//! The gateway must not outlive `serve`. The normal paths stop it explicitly; a panic is covered
//! by a best-effort `Drop` that kills a child that is still unreaped.
//!
//! `serve` does not use a parent-death signal. Setting one needs `unsafe` `pre_exec`, which the
//! workspace forbids, and through `setpriv --pdeathsig` it was measured to be lost whenever the
//! uid changes (see `drop_to`). The accepted residual: a SIGKILL of `serve` leaves the gateway
//! running, and the next `serve` start refuses because the readiness address still answers. In a
//! deployment `serve` is the container's main process, so its death ends the container.

use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream as StdTcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use workcell_engine::{EngineConfigError, GatewayConfig, HarnessUser};

/// How long the gateway gets to report ready.
pub const READY_LIMIT: Duration = Duration::from_secs(30);
/// How often readiness is probed.
const READY_POLL: Duration = Duration::from_millis(200);
/// How often a running gateway is checked for having exited.
const WATCH_POLL: Duration = Duration::from_millis(100);
/// How long the gateway gets after TERM before KILL, and again after KILL before giving up.
const STOP_GRACE: Duration = Duration::from_secs(5);
const STOP_POLL: Duration = Duration::from_millis(50);
/// How long the check for a listener already on the readiness address may take.
const IN_USE_LIMIT: Duration = Duration::from_secs(1);
/// How long resolving a name that must be loopback may take.
const RESOLVE_LIMIT: Duration = Duration::from_secs(10);
/// The longest forwarded gateway output line, in bytes; the rest of a longer line is dropped.
const LINE_LIMIT: usize = 64 * 1024;

/// A host name that `serve` requires to resolve to 127.0.0.1 only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopbackName {
    ModelProxy,
    GitRoute,
}

impl LoopbackName {
    /// What to do about a name that does not resolve.
    fn unresolved_hint(self) -> &'static str {
        match self {
            Self::ModelProxy => "",
            Self::GitRoute => "; add a hosts entry that maps the name to 127.0.0.1",
        }
    }

    /// What to say after "every address must be 127.0.0.1".
    fn loopback_reason(self) -> &'static str {
        match self {
            Self::ModelProxy => ", so a harness cannot reach the model proxy anywhere else",
            Self::GitRoute => "; add a hosts entry that maps the name to 127.0.0.1",
        }
    }
}

impl std::fmt::Display for LoopbackName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ModelProxy => "model proxy",
            Self::GitRoute => "git route",
        })
    }
}

/// Why the gateway could not be started, or why it stopped, or why a name it or the git route uses
/// was refused.
#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    #[error(
        "cannot resolve the {what} host {host}:{port}: {source}{}",
        .what.unresolved_hint()
    )]
    Resolve {
        what: LoopbackName,
        host: String,
        port: u16,
        source: io::Error,
    },
    #[error(
        "the {what} host {host} resolved to no address; it must resolve to 127.0.0.1{}",
        .what.unresolved_hint()
    )]
    NoAddress { what: LoopbackName, host: String },
    #[error(
        "the {what} host {host} resolved to {addrs:?}; every address must be 127.0.0.1{}",
        .what.loopback_reason()
    )]
    NotLoopback {
        what: LoopbackName,
        host: String,
        addrs: Vec<SocketAddr>,
    },
    #[error("the gateway readiness address is not usable: {0}")]
    Readiness(#[from] EngineConfigError),
    #[error("cannot get random bytes for the gateway session key: {0}")]
    Random(getrandom::Error),
    #[error("cannot start the gateway {command}: {source}")]
    Spawn { command: String, source: io::Error },
    #[error(
        "something already listens on the gateway readiness address {0}; refusing to start, \
         because its answer could be mistaken for the new gateway's"
    )]
    ReadinessInUse(SocketAddr),
    #[error("the gateway exited before it was ready ({0})")]
    ExitedDuringStart(String),
    #[error("the gateway was not ready within {} seconds", .0.as_secs())]
    NotReady(Duration),
    #[error("the gateway exited while serving ({0})")]
    Exited(String),
}

/// Refuses a host name that `resolve` does not resolve only to 127.0.0.1.
pub async fn check_loopback_host(
    what: LoopbackName,
    host: &str,
    port: u16,
    resolve: &impl AsyncFn(&str, u16) -> io::Result<Vec<SocketAddr>>,
) -> Result<(), GatewayError> {
    let resolved = resolve_within(what, host, port, RESOLVE_LIMIT, resolve(host, port)).await?;
    check_addresses(what, host, resolved)
}

/// The addresses of `host`, by the system's resolver.
pub async fn lookup(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    Ok(tokio::net::lookup_host((host, port)).await?.collect())
}

/// Runs a lookup for a host, mapping its failure and a timeout to `Resolve`.
async fn resolve_within<F>(
    what: LoopbackName,
    host: &str,
    port: u16,
    limit: Duration,
    lookup: F,
) -> Result<Vec<SocketAddr>, GatewayError>
where
    F: std::future::Future<Output = io::Result<Vec<SocketAddr>>>,
{
    let fail = |source: io::Error| GatewayError::Resolve {
        what,
        host: host.to_owned(),
        port,
        source,
    };
    match tokio::time::timeout(limit, lookup).await {
        Ok(result) => result.map_err(fail),
        Err(_) => Err(fail(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("timed out after {} seconds", limit.as_secs()),
        ))),
    }
}

fn check_addresses(
    what: LoopbackName,
    host: &str,
    addrs: Vec<SocketAddr>,
) -> Result<(), GatewayError> {
    if addrs.is_empty() {
        return Err(GatewayError::NoAddress {
            what,
            host: host.to_owned(),
        });
    }
    if addrs.iter().all(|a| a.ip() == Ipv4Addr::LOCALHOST) {
        return Ok(());
    }
    Err(GatewayError::NotLoopback {
        what,
        host: host.to_owned(),
        addrs,
    })
}

/// The program and arguments that start the gateway: `<command> -f <config>`, behind a
/// `setpriv` drop to the gateway user when there is one. The `setpriv` flags match the harness
/// launch in `workcell-engine`.
fn launch_command(config: &GatewayConfig) -> (String, Vec<String>) {
    let args = vec!["-f".to_owned(), config.config.clone()];
    match config.user {
        None => (config.command.clone(), args),
        Some(user) => drop_to(user, &config.command, &args),
    }
}

/// `setpriv` to `user` around `program`.
///
/// `serve` does not ask for a parent-death signal (`--pdeathsig`). Measured in the pod (kernel
/// 6.8.0-117, util-linux setpriv 2.38.1, `AppArmor`), 3 of 3 times: the gateway survives a SIGKILL
/// of `serve` with `--pdeathsig=TERM` on the same `setpriv` and with a second `setpriv` after the
/// uid change. The signal is lost whenever a uid change is anywhere in the exec chain. The
/// mechanism was not confirmed. The accepted residual: a SIGKILL of `serve` leaves the gateway
/// running, and the next `serve` start refuses because the readiness address still answers. In a
/// deployment `serve` is the container's main process, so its death ends the container.
fn drop_to(user: HarnessUser, program: &str, args: &[String]) -> (String, Vec<String>) {
    let mut out = vec![
        "--reuid".to_owned(),
        user.uid.to_string(),
        "--regid".to_owned(),
        user.gid.to_string(),
        "--clear-groups".to_owned(),
        "--inh-caps=-all".to_owned(),
        "--ambient-caps=-all".to_owned(),
        "--".to_owned(),
        program.to_owned(),
    ];
    out.extend(args.iter().cloned());
    ("setpriv".to_owned(), out)
}

/// A fresh session key: 32 random bytes as 64 lowercase hex characters.
fn session_key() -> Result<String, GatewayError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(GatewayError::Random)?;
    Ok(bytes.iter().fold(String::with_capacity(64), |mut key, b| {
        // Writing to a `String` cannot fail.
        let _ = write!(key, "{b:02x}");
        key
    }))
}

/// Copies the child's lines to serve's stderr with a prefix. Ends when the pipe closes.
fn forward<R: Read + Send + 'static>(pipe: R) {
    std::thread::spawn(move || copy_lines(BufReader::new(pipe), &mut io::stderr(), LINE_LIMIT));
}

/// Writes each line of `reader` to `out` as `agentgateway: <line>`. A line longer than `limit`
/// bytes is cut there and marked `[truncated]`; the rest of it is read and dropped, so memory use
/// stays bounded. Ends at end of input or a read error.
fn copy_lines<R: BufRead, W: Write>(mut reader: R, out: &mut W, limit: usize) {
    let mut line: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        let (used, ended) = match reader.fill_buf() {
            Ok([]) | Err(_) => break,
            Ok(chunk) => {
                let (part, used, ended) = match chunk.iter().position(|b| *b == b'\n') {
                    Some(at) => (&chunk[..at], at + 1, true),
                    None => (chunk, chunk.len(), false),
                };
                let room = limit.saturating_sub(line.len());
                if part.len() > room {
                    truncated = true;
                }
                line.extend_from_slice(&part[..part.len().min(room)]);
                (used, ended)
            }
        };
        reader.consume(used);
        if ended {
            emit_line(out, &line, truncated);
            line.clear();
            truncated = false;
        }
    }
    if !line.is_empty() || truncated {
        emit_line(out, &line, truncated);
    }
}

fn emit_line<W: Write>(out: &mut W, line: &[u8], truncated: bool) {
    let marker = if truncated { " [truncated]" } else { "" };
    let _ = writeln!(
        out,
        "agentgateway: {}{marker}",
        String::from_utf8_lossy(line).trim_end()
    );
}

/// The status code of an HTTP response head, if it has a status line yet.
fn status_code(head: &[u8]) -> Option<u16> {
    let line_end = head.windows(2).position(|w| w == b"\r\n")?;
    let line = std::str::from_utf8(&head[..line_end]).ok()?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// One readiness probe: `GET /healthz/ready` answered 200 within two seconds.
async fn probe(addr: SocketAddr) -> bool {
    let attempt = async {
        let mut stream = TcpStream::connect(addr).await.ok()?;
        let request =
            format!("GET /healthz/ready HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut head = Vec::new();
        let mut chunk = [0u8; 256];
        while head.len() < 1024 && !head.windows(2).any(|w| w == b"\r\n") {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => head.extend_from_slice(&chunk[..n]),
            }
        }
        status_code(&head)
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(2), attempt).await,
        Ok(Some(200))
    )
}

struct Shared {
    child: Mutex<Child>,
    /// The leader's process id, which is also its group id.
    pid: u32,
    /// Where the gateway answers its readiness probe.
    ready_addr: SocketAddr,
    /// Only read when signalling on Unix.
    #[cfg_attr(not(unix), allow(dead_code))]
    user: Option<HarnessUser>,
    /// The exit status text, set by the watcher when the gateway ends on its own.
    exited: Mutex<Option<String>>,
    wake: Notify,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// The exit status text if the child has ended (it is reaped by this call).
    fn finished(&self) -> Option<String> {
        match locked(&self.child).try_wait() {
            Ok(None) => None,
            Ok(Some(status)) => Some(status.to_string()),
            Err(error) => Some(format!("status unknown: {error}")),
        }
    }

    /// Sends TERM (`term`) or KILL to the gateway's process group. Only called while the child is
    /// not yet reaped, so the group id cannot belong to anything else. Without a gateway user
    /// the signal goes straight to the group. With one, the engine's uid cannot signal it, so
    /// the signal is sent from a `setpriv` drop to that uid, as for the harnesses.
    #[cfg(unix)]
    fn signal(&self, term: bool) {
        use rustix::process::{Pid, Signal, kill_process_group};
        match self.user {
            None => {
                let pgid = i32::try_from(self.pid).ok().and_then(Pid::from_raw);
                if let Some(pgid) = pgid {
                    let signal = if term { Signal::TERM } else { Signal::KILL };
                    let _ = kill_process_group(pgid, signal);
                }
            }
            Some(user) => {
                let name = if term { "-TERM" } else { "-KILL" };
                let args = [name.to_owned(), "--".to_owned(), format!("-{}", self.pid)];
                let (program, args) = drop_to(user, "kill", &args);
                let _ = Command::new(program)
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }

    #[cfg(not(unix))]
    fn signal(&self, _term: bool) {
        let _ = locked(&self.child).kill();
    }
}

impl Drop for Shared {
    /// Best effort for a path that never reaches [`Gateway::stop`], such as a panic: a child that
    /// is still unreaped is killed. After a normal stop the child is reaped and nothing is sent.
    fn drop(&mut self) {
        if self.finished().is_none() {
            self.signal(false);
            // A bounded poll, not `wait()`: after a failed KILL the child may be stuck (for
            // example in uninterruptible sleep) and an unbounded wait would hang the drop.
            wait_finished(self, STOP_GRACE);
        }
    }
}

/// A running agentgateway, started and owned by `serve`. Clones share the one process, so the
/// server's shutdown future can hold a handle that is `'static`.
#[derive(Clone)]
pub struct Gateway {
    shared: Arc<Shared>,
}

impl Gateway {
    /// Launches the gateway without waiting for it. Refuses when something already listens on the
    /// readiness address: the probe would take that listener's answer for the new gateway's.
    pub fn spawn(config: &GatewayConfig) -> Result<Self, GatewayError> {
        Self::spawn_checking_within(config, IN_USE_LIMIT)
    }

    /// [`Gateway::spawn`] with the time limit of the listener check as a parameter, so that a test
    /// that needs the listener to be found does not depend on the machine's speed.
    fn spawn_checking_within(
        config: &GatewayConfig,
        in_use_limit: Duration,
    ) -> Result<Self, GatewayError> {
        let ready_addr = config.readiness_addr()?;
        if StdTcpStream::connect_timeout(&ready_addr, in_use_limit).is_ok() {
            return Err(GatewayError::ReadinessInUse(ready_addr));
        }
        let (program, args) = launch_command(config);
        let mut command = Command::new(&program);
        command
            .args(&args)
            // The gateway gets the session key and nothing else from this process.
            .env_clear()
            .env("SESSION_KEY", session_key()?)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.current_dir("/").process_group(0);
        }
        #[cfg(windows)]
        {
            if let Some(root) = std::env::var_os("SystemRoot") {
                // Winsock does not work without it.
                command.env("SystemRoot", root);
            }
        }
        let mut child = command.spawn().map_err(|source| GatewayError::Spawn {
            command: program,
            source,
        })?;
        if let Some(pipe) = child.stdout.take() {
            forward(pipe);
        }
        if let Some(pipe) = child.stderr.take() {
            forward(pipe);
        }
        let gateway = Self {
            shared: Arc::new(Shared {
                pid: child.id(),
                ready_addr,
                child: Mutex::new(child),
                user: config.user,
                exited: Mutex::new(None),
                wake: Notify::new(),
            }),
        };
        Ok(gateway)
    }

    /// Waits until the gateway answers 200 on its readiness endpoint. Errors when it exits first
    /// or is not ready within `limit`; the caller then stops it.
    pub async fn wait_ready(&self, limit: Duration) -> Result<(), GatewayError> {
        let started = Instant::now();
        loop {
            if let Some(status) = self.shared.finished() {
                return Err(GatewayError::ExitedDuringStart(status));
            }
            if probe(self.shared.ready_addr).await {
                return Ok(());
            }
            if started.elapsed() >= limit {
                return Err(GatewayError::NotReady(limit));
            }
            tokio::time::sleep(READY_POLL).await;
        }
    }

    /// Starts a task that notices when the gateway ends by itself: it logs the exit status and
    /// wakes [`Gateway::wait_exit`]. Call it inside the runtime.
    pub fn watch(&self) {
        let shared = Arc::clone(&self.shared);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(WATCH_POLL).await;
                if let Some(status) = shared.finished() {
                    let _ = writeln!(io::stderr(), "workcell: the gateway exited ({status})");
                    *locked(&shared.exited) = Some(status);
                    shared.wake.notify_one();
                    return;
                }
            }
        });
    }

    /// Resolves when the watcher has seen the gateway exit.
    pub async fn wait_exit(&self) {
        loop {
            if locked(&self.shared.exited).is_some() {
                return;
            }
            self.shared.wake.notified().await;
        }
    }

    /// The error to report when the gateway ended while serving, if it did.
    pub fn died(&self) -> Option<GatewayError> {
        locked(&self.shared.exited)
            .clone()
            .map(GatewayError::Exited)
    }

    /// Stops the gateway and reaps it: TERM to its group, up to five seconds, then KILL. Blocks;
    /// meant to run after the runtime is gone. Reports on stderr when it cannot end the process.
    pub fn stop(self) {
        self.stop_within(STOP_GRACE);
    }

    /// [`Gateway::stop`] with the grace as a parameter, so that a test can see that it waits for
    /// the exit without depending on the machine's speed.
    fn stop_within(self, grace: Duration) {
        let shared = &self.shared;
        if shared.finished().is_some() {
            return;
        }
        shared.signal(true);
        if wait_finished(shared, grace) {
            return;
        }
        let _ = writeln!(
            io::stderr(),
            "workcell: the gateway ignored TERM, killing it"
        );
        shared.signal(false);
        if !wait_finished(shared, grace) {
            let _ = writeln!(
                io::stderr(),
                "workcell: the gateway (pid {}) did not exit after KILL",
                shared.pid
            );
        }
    }
}

/// Polls for the exit of the gateway for up to `grace`.
fn wait_finished(shared: &Shared, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    loop {
        if shared.finished().is_some() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(STOP_POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SPAWN_OR_LISTEN;

    fn config(user: Option<HarnessUser>) -> GatewayConfig {
        GatewayConfig {
            command: "/usr/local/bin/agentgateway".to_owned(),
            config: "/etc/gw.yaml".to_owned(),
            user,
            proxy_host: "localhost".to_owned(),
            proxy_port: 4000,
            readiness: "127.0.0.1:15021".to_owned(),
        }
    }

    #[test]
    fn launch_wraps_in_setpriv_only_with_a_user() {
        let (program, args) = launch_command(&config(None));
        assert_eq!(program, "/usr/local/bin/agentgateway");
        assert_eq!(args, ["-f", "/etc/gw.yaml"]);
        let (program, args) = launch_command(&config(Some(HarnessUser {
            uid: 1001,
            gid: 1001,
        })));
        assert_eq!(program, "setpriv");
        assert_eq!(args[..2], ["--reuid", "1001"]);
        assert_eq!(
            args[args.len() - 3..],
            ["/usr/local/bin/agentgateway", "-f", "/etc/gw.yaml"]
        );
    }

    #[test]
    fn only_127_0_0_1_is_accepted() {
        let addr = |text: &str| text.parse::<SocketAddr>().unwrap();
        let what = LoopbackName::ModelProxy;
        assert!(check_addresses(what, "h", vec![addr("127.0.0.1:4000")]).is_ok());
        assert!(matches!(
            check_addresses(what, "h", vec![]),
            Err(GatewayError::NoAddress { .. })
        ));
        for bad in [
            vec![addr("127.0.0.1:4000"), addr("10.0.0.1:4000")],
            vec![addr("[::1]:4000")],
            vec![addr("127.0.0.2:4000")],
        ] {
            assert!(matches!(
                check_addresses(what, "h", bad),
                Err(GatewayError::NotLoopback { .. })
            ));
        }
    }

    #[test]
    fn the_session_key_is_64_lowercase_hex_and_fresh() {
        let (a, b) = (session_key().unwrap(), session_key().unwrap());
        assert_eq!(a.len(), 64);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        );
        assert_ne!(a, b);
    }

    /// The fake gateway binary, found in the target directory above the test executable. Cargo
    /// builds it with `cargo build --workspace` and `cargo test --workspace`.
    fn fake_gateway() -> std::path::PathBuf {
        let name = format!("fake-agentgateway{}", std::env::consts::EXE_SUFFIX);
        let exe = std::env::current_exe().unwrap();
        exe.ancestors()
            .skip(1)
            .map(|dir| dir.join(&name))
            .find(|path| path.is_file())
            .unwrap_or_else(|| {
                panic!(
                    "the fake gateway is missing above {}: run `cargo build --workspace`",
                    exe.display()
                )
            })
    }

    /// Listens on `addr` and stops again. Works only when no process has the address.
    fn listen_briefly(addr: SocketAddr) -> io::Result<()> {
        let _no_spawn = locked(&SPAWN_OR_LISTEN);
        std::net::TcpListener::bind(addr).map(drop)
    }

    /// A readiness address that belongs to one test until this is dropped.
    struct ReadyAddr {
        addr: SocketAddr,
        /// Listens on the port below `addr`. Whoever holds it owns the pair.
        _claim: std::net::TcpListener,
    }

    /// Claims a readiness address. The test itself cannot listen on it, because the fake must, so
    /// the claim is held on the neighbouring port instead. The pairs lie below the ephemeral
    /// ranges and below the range in `tests/serve.rs`. A port from `127.0.0.1:0` that is dropped
    /// for the fake to bind is not reserved: the system soon hands it to another test as well.
    fn claim_ready_addr() -> ReadyAddr {
        let at = |port: u16| SocketAddr::from(([127, 0, 0, 1], port));
        (10_000..15_000)
            .step_by(2)
            .find_map(|port| {
                let claim = std::net::TcpListener::bind(at(port)).ok()?;
                // Skip a pair whose second port some other program uses. Windows lets a test
                // listen beside a program on 0.0.0.0, so look for an answer too. The connect has no
                // time limit of its own: on Windows a refused loopback connect takes about 2 s,
                // which is slow, not wrong.
                let addr = at(port + 1);
                listen_briefly(addr).ok()?;
                let answers = StdTcpStream::connect(addr);
                answers.is_err().then_some(ReadyAddr {
                    addr,
                    _claim: claim,
                })
            })
            .expect("a free pair of ports")
    }

    /// A gateway config for the fake with the given behaviour, in a fresh temp directory.
    /// Returns the config, the readiness address and the directory to remove.
    fn fake_config(behaviour: serde_json::Value) -> (GatewayConfig, ReadyAddr, std::path::PathBuf) {
        let ready = claim_ready_addr();
        let dir = std::env::temp_dir().join(format!(
            "workcell-gateway-ut-{}-{}",
            std::process::id(),
            ready.addr.port()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut behaviour = behaviour;
        behaviour["readiness"] = ready.addr.to_string().into();
        // Only against leaks: the tests end their fakes themselves, and `Gateway` kills its child
        // on drop. This ends a fake whose test process was killed.
        behaviour["max_lifetime_ms"] = (4 * 60 * 60 * 1000).into();
        let file = dir.join("behaviour.json");
        std::fs::write(&file, behaviour.to_string()).unwrap();
        let mut config = config(None);
        config.command = fake_gateway().to_string_lossy().into_owned();
        config.config = file.to_string_lossy().into_owned();
        config.readiness = ready.addr.to_string();
        (config, ready, dir)
    }

    /// A limit that cannot fire, for the starts and stops that must not depend on the machine's
    /// speed.
    const NO_LIMIT: Duration = Duration::from_hours(24);

    /// Returns once no process has `addr`: the fake holds it for as long as it lives. A fake that
    /// is never ended hangs the test.
    fn wait_until_gone(addr: SocketAddr) {
        while listen_briefly(addr).is_err() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Starts the gateway and returns once it answers 200 on its readiness endpoint. A gateway
    /// that exits first, or is not ready within `limit`, is stopped and reported.
    fn start(config: &GatewayConfig, limit: Duration) -> Result<Gateway, GatewayError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let gateway = {
            let _no_listener = locked(&SPAWN_OR_LISTEN);
            Gateway::spawn(config)?
        };
        match runtime.block_on(gateway.wait_ready(limit)) {
            Ok(()) => Ok(gateway),
            Err(error) => {
                gateway.stop();
                Err(error)
            }
        }
    }

    #[test]
    fn a_gateway_that_is_never_ready_is_stopped_after_the_limit() {
        let (config, ready, dir) = fake_config(serde_json::json!({"ready_after_ms": 600_000}));
        let began = Instant::now();
        let error = start(&config, Duration::from_secs(2)).err().unwrap();
        assert!(matches!(error, GatewayError::NotReady(_)), "{error}");
        assert!(began.elapsed() >= Duration::from_secs(2));
        assert!(error.to_string().contains("not ready within 2 seconds"));
        // The fake held the readiness port; it can be bound again only once the child is gone.
        wait_until_gone(ready.addr);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_gateway_that_exits_before_it_is_ready_is_reported() {
        let (config, ready, dir) =
            fake_config(serde_json::json!({"ready_after_ms": 600_000, "exit_after_ms": 200}));
        let error = start(&config, NO_LIMIT).err().unwrap();
        // Status 3 is the scripted exit. A fake that could not bind its port exits with another.
        assert!(
            matches!(&error, GatewayError::ExitedDuringStart(status) if status.ends_with(": 3")),
            "{error}"
        );
        wait_until_gone(ready.addr);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_gateway_launch_drops_to_its_uid_with_one_setpriv() {
        let user = HarnessUser {
            uid: 1001,
            gid: 1001,
        };
        let cfg = config(Some(user));
        let (program, args) = launch_command(&cfg);
        assert_eq!(program, "setpriv");
        let expected: Vec<String> = [
            "--reuid",
            "1001",
            "--regid",
            "1001",
            "--clear-groups",
            "--inh-caps=-all",
            "--ambient-caps=-all",
            "--",
            cfg.command.as_str(),
            "-f",
            cfg.config.as_str(),
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        assert_eq!(args, expected);
        assert!(!args.iter().any(|a| a.contains("pdeathsig")));
        let (_, args) = launch_command(&config(None));
        assert!(!args.iter().any(|a| a.contains("pdeathsig")));
        let (_, args) = drop_to(user, "kill", &[]);
        assert!(!args.iter().any(|a| a.contains("pdeathsig")));
    }

    fn copied(input: &[u8], limit: usize) -> String {
        let mut out = Vec::new();
        copy_lines(io::BufReader::with_capacity(8, input), &mut out, limit);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn forwarded_lines_are_capped_with_a_marker_and_reading_goes_on() {
        assert_eq!(
            copied(b"one\ntwo\r\nlast", 100),
            "agentgateway: one\nagentgateway: two\nagentgateway: last\n"
        );
        // 40 bytes through an 8 byte buffer, cut at 10; the next line is whole.
        let long = format!("{}\nshort\n", "x".repeat(40));
        assert_eq!(
            copied(long.as_bytes(), 10),
            "agentgateway: xxxxxxxxxx [truncated]\nagentgateway: short\n"
        );
        // Exactly at the limit is not truncated.
        assert_eq!(copied(b"abcde\n", 5), "agentgateway: abcde\n");
        // An overlong last line with no newline is reported too.
        assert_eq!(copied(b"abcdefgh", 3), "agentgateway: abc [truncated]\n");
    }

    #[test]
    fn a_lookup_that_never_answers_times_out_as_a_resolve_error() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let error = runtime
            .block_on(resolve_within(
                LoopbackName::ModelProxy,
                "localhost",
                4000,
                Duration::from_millis(100),
                std::future::pending(),
            ))
            .unwrap_err();
        assert!(matches!(error, GatewayError::Resolve { .. }), "{error}");
        assert!(error.to_string().contains("timed out"), "{error}");
    }

    #[test]
    fn something_already_on_the_readiness_address_refuses_the_start() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config = config(None);
        config.readiness = listener.local_addr().unwrap().to_string();
        // The command does not exist: the refusal must come before any launch.
        config.command = "/nonexistent/agentgateway".to_owned();
        // A check that gives up early would miss the listener and go on to the launch.
        let error = Gateway::spawn_checking_within(&config, NO_LIMIT)
            .err()
            .unwrap();
        assert!(matches!(error, GatewayError::ReadinessInUse(_)), "{error}");
        assert!(error.to_string().contains("already listens"), "{error}");
    }

    #[test]
    fn dropping_a_running_gateway_kills_it_and_a_stopped_one_is_left_alone() {
        let (config, ready, dir) = fake_config(serde_json::json!({"ready_after_ms": 0}));
        let gateway = start(&config, NO_LIMIT).unwrap();
        drop(gateway);
        wait_until_gone(ready.addr);
        // After a normal stop the child is reaped: dropping afterwards signals nothing.
        let gateway = start(&config, NO_LIMIT).unwrap();
        let shared = Arc::clone(&gateway.shared);
        // With a grace that cannot fire, `stop` returns only once the child has ended.
        gateway.stop_within(NO_LIMIT);
        assert!(shared.finished().is_some(), "stop returned before the exit");
        drop(shared);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn status_line_parsing() {
        assert_eq!(status_code(b"HTTP/1.1 200 OK\r\nx: y"), Some(200));
        assert_eq!(status_code(b"HTTP/1.1 503 Unavailable\r\n"), Some(503));
        assert_eq!(status_code(b"HTTP/1.1 200"), None);
    }
}
