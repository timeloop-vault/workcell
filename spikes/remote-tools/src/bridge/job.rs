//! Jobs: one at a time, each sending the workspace to the target and running the remote steps.
//!
//! Stopping a job kills the local children only. What the target then does with the remote
//! process is left to the target.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::config::{Config, Step};

/// Upper bound on how much of the log is read back for the tail.
const TAIL_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
    LeaseExpired,
}

/// Why a job ended early.
struct Stop {
    state: State,
    exit_code: Option<i32>,
    error: Option<String>,
}

impl From<State> for Stop {
    fn from(state: State) -> Self {
        Stop {
            state,
            exit_code: None,
            error: None,
        }
    }
}

impl From<anyhow::Error> for Stop {
    fn from(error: anyhow::Error) -> Self {
        Stop {
            state: State::Failed,
            exit_code: None,
            error: Some(format!("{error:#}")),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Phase {
    pub name: String,
    pub ms: u64,
}

#[derive(Debug, Clone)]
pub struct Shot {
    pub png: Vec<u8>,
    pub sha256: String,
    pub file_name: String,
}

/// The tar stream that was sent; this ties a result to its input.
#[derive(Debug, Clone)]
pub struct Sent {
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub state: State,
    pub current: Option<(String, Instant)>,
    pub phases: Vec<Phase>,
    pub total_ms: u64,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub sent: Option<Sent>,
    pub screenshot: Option<Arc<Shot>>,
}

impl Snapshot {
    /// Finished phases plus the elapsed time of the current one.
    pub fn phases_so_far(&self) -> Vec<Phase> {
        let mut phases = self.phases.clone();
        if let Some((name, since)) = &self.current {
            phases.push(Phase {
                name: name.clone(),
                ms: millis(since.elapsed()),
            });
        }
        phases
    }
}

struct Inner {
    snapshot: Snapshot,
    last_renewed: Instant,
}

pub struct Job {
    pub id: String,
    dir: PathBuf,
    started: Instant,
    inner: Mutex<Inner>,
    stop: watch::Sender<Option<State>>,
    done: watch::Sender<bool>,
}

impl Job {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut snapshot = self.inner().snapshot.clone();
        if snapshot.state == State::Running {
            snapshot.total_ms = millis(self.started.elapsed());
        }
        snapshot
    }

    pub fn renew_lease(&self) {
        self.inner().last_renewed = Instant::now();
    }

    /// Asks the runner to stop and waits until the local children are gone.
    pub async fn cancel(&self) {
        self.stop.send_replace(Some(State::Cancelled));
        // The sender lives in `self`, so waiting cannot fail.
        let _ = self.done.subscribe().wait_for(|done| *done).await;
    }

    /// Returns once the job must stop: on cancel, at `deadline` or when the lease runs out.
    async fn stopped(&self, lease: Duration, deadline: Instant) -> State {
        let mut stop = self.stop.subscribe();
        loop {
            if let Some(state) = *stop.borrow_and_update() {
                return state;
            }
            let now = Instant::now();
            let lease_deadline = self.inner().last_renewed + lease;
            if now >= deadline {
                return State::TimedOut;
            }
            if now >= lease_deadline {
                return State::LeaseExpired;
            }
            tokio::select! {
                _ = stop.changed() => {}
                () = tokio::time::sleep_until(deadline.min(lease_deadline)) => {}
            }
        }
    }

    pub fn log_tail(&self, lines: usize) -> String {
        tail(&self.dir.join("job.log"), lines).unwrap_or_else(|e| format!("cannot read log: {e}"))
    }

    fn log_line(&self, text: &str) -> Result<()> {
        let mut log = self.open_log()?;
        writeln!(log, "[rt-bridge] {text}").context("cannot write log")
    }

    fn open_log(&self) -> Result<File> {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("job.log"))
            .context("cannot open log")
    }
}

pub struct Jobs {
    pub config: Config,
    jobs: Mutex<HashMap<String, Arc<Job>>>,
    counter: AtomicU64,
}

impl Jobs {
    pub fn new(config: Config) -> Self {
        Jobs {
            config,
            jobs: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(0),
        }
    }

    fn map(&self) -> MutexGuard<'_, HashMap<String, Arc<Job>>> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn get(&self, id: &str) -> Option<Arc<Job>> {
        self.map().get(id).cloned()
    }

    pub fn running(&self) -> Option<Arc<Job>> {
        self.map()
            .values()
            .find(|job| job.inner().snapshot.state == State::Running)
            .cloned()
    }

    pub fn start(self: &Arc<Self>) -> Result<Arc<Job>> {
        // Held until the insert, so two calls cannot both start a job.
        let mut jobs = self.map();
        if let Some(job) = jobs
            .values()
            .find(|job| job.inner().snapshot.state == State::Running)
        {
            bail!("job {} is still running; only one job at a time", job.id);
        }
        let millis_now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let id = format!(
            "job-{millis_now}-{}",
            self.counter.fetch_add(1, Ordering::Relaxed)
        );
        let dir = self.config.job_root.join(&id);
        std::fs::create_dir_all(&dir).context("cannot create the job directory")?;
        let job = Arc::new(Job {
            id: id.clone(),
            dir,
            started: Instant::now(),
            inner: Mutex::new(Inner {
                snapshot: Snapshot {
                    state: State::Running,
                    current: None,
                    phases: Vec::new(),
                    total_ms: 0,
                    exit_code: None,
                    error: None,
                    sent: None,
                    screenshot: None,
                },
                last_renewed: Instant::now(),
            }),
            stop: watch::Sender::new(None),
            done: watch::Sender::new(false),
        });
        job.log_line(&format!("job {id}"))?;
        jobs.insert(id, Arc::clone(&job));
        tokio::spawn(run(Arc::clone(self), Arc::clone(&job)));
        Ok(job)
    }
}

async fn run(jobs: Arc<Jobs>, job: Arc<Job>) {
    let outcome = pipeline(&jobs.config, &job).await;
    let stop = outcome.err().unwrap_or_else(|| State::Succeeded.into());
    if let Some(error) = &stop.error {
        let _ = job.log_line(&format!("error: {error}"));
    }
    let _ = job.log_line(&format!("job finished: {:?}", stop.state));
    {
        let mut inner = job.inner();
        let snapshot = &mut inner.snapshot;
        snapshot.state = stop.state;
        snapshot.exit_code = stop.exit_code;
        snapshot.error = stop.error;
        snapshot.total_ms = millis(job.started.elapsed());
    }
    job.done.send_replace(true);
}

/// The two directories of one job on the target.
struct Remote {
    job: String,
    ws: String,
}

impl Remote {
    fn new(config: &Config, job: &Job) -> Self {
        let root = &config.remote_root;
        let dir = format!(r"{root}\{}", job.id);
        let ws = if config.reuse_remote_dir {
            format!(r"{root}\ws")
        } else {
            format!(r"{dir}\ws")
        };
        Remote { job: dir, ws }
    }

    fn expand(&self, text: &str) -> String {
        text.replace("{ws}", &self.ws).replace("{job}", &self.job)
    }
}

async fn pipeline(config: &Config, job: &Job) -> Result<(), Stop> {
    let remote = Remote::new(config, job);

    begin_phase(job, "send")?;
    let sent = send(config, job, &remote).await;
    end_phase(job)?;
    sent?;

    for step in &config.remote_steps {
        begin_phase(job, &step.name)?;
        let ran = run_step(config, job, step, &remote).await;
        end_phase(job)?;
        ran?;
    }

    if let Some(path) = &config.screenshot_remote {
        begin_phase(job, "fetch")?;
        let fetched = fetch(config, job, &remote.expand(path)).await;
        end_phase(job)?;
        fetched?;
    }
    Ok(())
}

fn begin_phase(job: &Job, name: &str) -> Result<(), Stop> {
    if let Some(state) = *job.stop.borrow() {
        return Err(state.into());
    }
    job.log_line(&format!("phase {name} start"))?;
    job.inner().snapshot.current = Some((name.to_owned(), Instant::now()));
    Ok(())
}

fn end_phase(job: &Job) -> Result<()> {
    let Some((name, since)) = job.inner().snapshot.current.take() else {
        return Ok(());
    };
    let ms = millis(since.elapsed());
    job.log_line(&format!("phase {name} end after {ms} ms"))?;
    job.inner().snapshot.phases.push(Phase { name, ms });
    Ok(())
}

/// A child that dies with its handle and leads its own process group.
fn spawn(mut command: Command) -> Result<Child> {
    command.kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    command.spawn().with_context(|| {
        format!(
            "cannot start {}",
            command.as_std().get_program().to_string_lossy()
        )
    })
}

/// The configured ssh command with the one remote command line appended.
fn ssh(config: &Config, job: &Job, remote_command: &str) -> Result<Command> {
    let (program, args) = config.ssh.split_first().context("ssh is empty")?;
    let mut command = Command::new(program);
    command
        .args(args)
        .arg(remote_command)
        .stdin(Stdio::null())
        .stdout(Stdio::from(job.open_log()?))
        .stderr(Stdio::from(job.open_log()?));
    Ok(command)
}

/// Creates the remote directories and streams the workspace into the remote one as a tar.
async fn send(config: &Config, job: &Job, remote: &Remote) -> Result<(), Stop> {
    // The parentheses keep `&&` out of the body of the first `if`.
    let mkdir = format!(
        r#"(if not exist "{job}" mkdir "{job}") && (if not exist "{ws}" mkdir "{ws}")"#,
        job = remote.job,
        ws = remote.ws,
    );
    let child = spawn(ssh(config, job, &mkdir)?)?;
    let mut children = [("remote mkdir", child)];
    supervise(config, job, None, &mut children, async { Ok(()) }).await?;

    // No git here, and tar's default of storing a symlink as a link.
    let mut tar = Command::new("tar");
    tar.arg("-C").arg(&config.workspace_dir);
    for pattern in &config.exclude {
        tar.arg(format!("--exclude={pattern}"));
    }
    tar.args(["-cf", "-", "."])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(job.open_log()?));
    let mut extract = ssh(config, job, &format!(r#"tar -xf - -C "{}""#, remote.ws))?;
    extract.stdin(Stdio::piped());

    let mut tar = spawn(tar)?;
    let mut extract = spawn(extract)?;
    let from = tar.stdout.take().context("tar has no stdout")?;
    let to = extract.stdin.take().context("ssh has no stdin")?;
    // The far side first: when it fails, the local tar fails too, as a consequence.
    let mut children = [("remote tar", extract), ("local tar", tar)];
    let mut sent = None;
    supervise(config, job, None, &mut children, async {
        sent = Some(pump(from, to).await?);
        Ok(())
    })
    .await?;
    if let Some(sent) = sent {
        job.log_line(&format!(
            "sent {} bytes, sha256 {}",
            sent.bytes, sent.sha256
        ))?;
        job.inner().snapshot.sent = Some(sent);
    }
    Ok(())
}

/// Copies the whole tar stream, hashing and counting it.
async fn pump(mut from: ChildStdout, to: ChildStdin) -> Result<Sent> {
    let mut to = Some(to);
    let mut hash = Sha256::new();
    let mut bytes = 0;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = from.read(&mut buffer).await.context("cannot read tar")?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        bytes += read as u64;
        if let Some(pipe) = &mut to
            && let Err(e) = pipe.write_all(&buffer[..read]).await
        {
            // The remote tar may stop reading at the end-of-archive mark, before the padding.
            // Its exit status, checked by the caller, says whether that was all right.
            if e.kind() != ErrorKind::BrokenPipe {
                return Err(anyhow!(e).context("cannot write to ssh"));
            }
            to = None;
        }
    }
    Ok(Sent {
        sha256: hex(&hash.finalize()),
        bytes,
    })
}

async fn run_step(config: &Config, job: &Job, step: &Step, remote: &Remote) -> Result<(), Stop> {
    let child = spawn(ssh(config, job, &remote.expand(&step.command))?)?;
    let timeout = Duration::from_secs(step.timeout_seconds);
    let mut children = [("remote step", child)];
    supervise(config, job, Some(timeout), &mut children, async { Ok(()) }).await
}

/// Fetches the screenshot. As in `rt-server`, a missing one does not fail the job.
async fn fetch(config: &Config, job: &Job, path: &str) -> Result<(), Stop> {
    let file_name = path.rsplit(['\\', '/']).next().unwrap_or(path).to_owned();
    let local = job.dir.join("screenshot.png");
    let mut command = ssh(config, job, &format!(r#"type "{path}""#))?;
    command.stdout(Stdio::from(
        File::create(&local).context("cannot create the screenshot file")?,
    ));
    let mut children = [("remote type", spawn(command)?)];
    if let Err(stop) = supervise(config, job, None, &mut children, async { Ok(()) }).await {
        if stop.state != State::Failed {
            return Err(stop);
        }
        job.log_line(&format!(
            "screenshot failed: exit code {:?}",
            stop.exit_code
        ))?;
        return Ok(());
    }
    let png = std::fs::read(local).context("cannot read the screenshot")?;
    let sha256 = hex(&Sha256::digest(&png));
    job.inner().snapshot.screenshot = Some(Arc::new(Shot {
        png,
        sha256,
        file_name,
    }));
    Ok(())
}

/// Runs `feed` and waits for the children, in order; or kills them all on cancel, timeout or
/// lease expiry.
async fn supervise(
    config: &Config,
    job: &Job,
    timeout: Option<Duration>,
    children: &mut [(&str, Child)],
    feed: impl Future<Output = Result<()>>,
) -> Result<(), Stop> {
    let step_deadline = timeout.map(|t| Instant::now() + t);
    let job_deadline = job.started + Duration::from_secs(config.job_timeout_seconds);
    let deadline = step_deadline.map_or(job_deadline, |d| d.min(job_deadline));
    let lease = Duration::from_secs(config.lease_seconds);

    let reason = tokio::select! {
        biased;
        state = job.stopped(lease, deadline) => state,
        ended = finish(children, feed) => return ended,
    };
    job.log_line(&format!("killing the local children: {reason:?}"))?;
    for (_, child) in children {
        if let Some(pid) = child.id() {
            kill_tree(pid).await;
        }
        // Fallback in case the tree kill failed; an error means the child has already gone.
        let _ = child.kill().await;
    }
    Err(reason.into())
}

async fn finish(
    children: &mut [(&str, Child)],
    feed: impl Future<Output = Result<()>>,
) -> Result<(), Stop> {
    let fed = feed.await;
    for (name, child) in children {
        let status = child.wait().await.context("cannot wait for a child")?;
        if !status.success() {
            return Err(Stop {
                state: State::Failed,
                exit_code: status.code(),
                error: Some(format!("{name} failed: {status}")),
            });
        }
    }
    Ok(fed?)
}

async fn kill_tree(pid: u32) {
    let mut command = if cfg!(windows) {
        let mut c = Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T", "/F"]);
        c
    } else {
        // The child leads its own process group.
        let mut c = Command::new("kill");
        c.args(["-KILL", "--", &format!("-{pid}")]);
        c
    };
    let result = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    if !matches!(result, Ok(status) if status.success()) {
        eprintln!("rt-bridge: could not kill the process tree of {pid}: {result:?}");
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn tail(path: &Path, lines: usize) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().collect();
    Ok(all[all.len().saturating_sub(lines)..].join("\n"))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
