//! Jobs: one at a time, each a git checkout followed by the configured steps.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::config::{Config, Cwd, Step};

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

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub state: State,
    pub current: Option<(String, Instant)>,
    pub phases: Vec<Phase>,
    pub total_ms: u64,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub commit_built: Option<String>,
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
    pub commit: String,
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

    /// Asks the runner to stop and waits until the process tree is gone.
    pub async fn cancel(&self) {
        self.stop.send_replace(Some(State::Cancelled));
        // The sender lives in `self`, so waiting cannot fail.
        let _ = self.done.subscribe().wait_for(|done| *done).await;
    }

    pub fn log_tail(&self, lines: usize) -> String {
        tail(&self.dir.join("job.log"), lines).unwrap_or_else(|e| format!("cannot read log: {e}"))
    }

    fn log_line(&self, text: &str) -> Result<()> {
        let mut log = self.open_log()?;
        writeln!(log, "[rt-server] {text}").context("cannot write log")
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

    pub fn start(self: &Arc<Self>, commit: &str) -> Result<Arc<Job>> {
        if !(7..=40).contains(&commit.len()) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("commit must be 7 to 40 hex characters");
        }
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
        let dir = self.config.work_dir.join("jobs").join(&id);
        std::fs::create_dir_all(&dir).context("cannot create the job directory")?;
        let job = Arc::new(Job {
            id: id.clone(),
            commit: commit.to_ascii_lowercase(),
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
                    commit_built: None,
                    screenshot: None,
                },
                last_renewed: Instant::now(),
            }),
            stop: watch::Sender::new(None),
            done: watch::Sender::new(false),
        });
        job.log_line(&format!("job {id} commit {}", job.commit))?;
        jobs.insert(id, Arc::clone(&job));
        tokio::spawn(run(Arc::clone(self), Arc::clone(&job)));
        Ok(job)
    }
}

async fn run(jobs: Arc<Jobs>, job: Arc<Job>) {
    let config = &jobs.config;
    // Files older than this (by the file system's own clock) are not this job's screenshot.
    let since = std::fs::metadata(job.dir.join("job.log"))
        .and_then(|m| m.modified())
        .unwrap_or(UNIX_EPOCH);
    let outcome = pipeline(config, &job).await;

    let screenshot = match find_screenshot(config, &job, since) {
        Ok(shot) => shot.map(Arc::new),
        Err(e) => {
            let _ = job.log_line(&format!("screenshot failed: {e:#}"));
            None
        }
    };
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
        snapshot.screenshot = screenshot;
        snapshot.total_ms = millis(job.started.elapsed());
    }
    job.done.send_replace(true);
}

async fn pipeline(config: &Config, job: &Job) -> Result<(), Stop> {
    let checkout = config.work_dir.join("checkout");

    begin_phase(job, "fetch")?;
    let fetched = fetch(config, job, &checkout).await;
    end_phase(job)?;
    fetched?;

    for step in &config.steps {
        begin_phase(job, &step.name)?;
        let ran = run_step(config, job, step, &checkout).await;
        end_phase(job)?;
        ran?;
    }
    Ok(())
}

fn begin_phase(job: &Job, name: &str) -> Result<()> {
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

fn git(config: &Config, dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(&config.git_env);
    command
}

async fn fetch(config: &Config, job: &Job, checkout: &Path) -> Result<(), Stop> {
    let work_dir = &config.work_dir;
    if !checkout.join(".git").exists() {
        // Clone beside the target and rename, so a killed clone is never taken for a checkout.
        let partial = work_dir.join("checkout.partial");
        if partial.exists() {
            std::fs::remove_dir_all(&partial).context("cannot remove a partial clone")?;
        }
        let mut clone = git(
            config,
            work_dir,
            &["clone", "--no-checkout", "--", &config.repo_url],
        );
        clone.arg(&partial);
        supervise(config, job, clone, None).await?;
        std::fs::rename(&partial, checkout).context("cannot move the clone into place")?;
    }
    // A server only serves a fetch by object id when the id is complete.
    let mut args = vec!["fetch", "origin"];
    if job.commit.len() == 40 {
        args.push(&job.commit);
    }
    supervise(config, job, git(config, checkout, &args), None).await?;
    let checkout_args = ["checkout", "--force", "--detach", &job.commit];
    supervise(config, job, git(config, checkout, &checkout_args), None).await?;

    let head = git(config, checkout, &["rev-parse", "HEAD"])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .output()
        .await
        .context("cannot run git rev-parse")?;
    let head = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    job.log_line(&format!("checked out {head}"))?;
    job.inner().snapshot.commit_built = Some(head.clone());
    if !head.starts_with(&job.commit) {
        return Err(anyhow::anyhow!("HEAD {head} is not the requested commit").into());
    }
    Ok(())
}

fn expand(text: &str, checkout: &Path, job: &Job) -> String {
    text.replace("{checkout}", &checkout.display().to_string())
        .replace("{job_dir}", &job.dir.display().to_string())
}

async fn run_step(config: &Config, job: &Job, step: &Step, checkout: &Path) -> Result<(), Stop> {
    let argv: Vec<String> = step.argv.iter().map(|a| expand(a, checkout, job)).collect();
    let Some((program, args)) = argv.split_first() else {
        return Err(anyhow::anyhow!("step has no argv").into());
    };
    let mut command = Command::new(program);
    command.args(args).current_dir(match step.cwd {
        Cwd::Checkout => checkout,
        Cwd::WorkDir => &config.work_dir,
    });
    for (key, value) in &step.env {
        command.env(key, expand(value, checkout, job));
    }
    let timeout = Duration::from_secs(step.timeout_seconds);
    supervise(config, job, command, Some(timeout)).await
}

/// Runs one child to its end, or kills its tree on cancel, timeout or lease expiry.
async fn supervise(
    config: &Config,
    job: &Job,
    mut command: Command,
    timeout: Option<Duration>,
) -> Result<(), Stop> {
    let step_deadline = timeout.map(|t| Instant::now() + t);
    let job_deadline = job.started + Duration::from_secs(config.job_timeout_seconds);
    let deadline = step_deadline.map_or(job_deadline, |d| d.min(job_deadline));
    let lease = Duration::from_secs(config.lease_seconds);
    let mut stop = job.stop.subscribe();

    // Returns why the job must stop now, or when to look again.
    let check = || -> Result<Instant, State> {
        if let Some(state) = *job.stop.borrow() {
            return Err(state);
        }
        let now = Instant::now();
        let lease_deadline = job.inner().last_renewed + lease;
        if now >= deadline {
            Err(State::TimedOut)
        } else if now >= lease_deadline {
            Err(State::LeaseExpired)
        } else {
            Ok(deadline.min(lease_deadline))
        }
    };
    check()?;

    let log = job.open_log()?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            log.try_clone().context("cannot share the log")?,
        ))
        .stderr(Stdio::from(log))
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().with_context(|| {
        format!(
            "cannot start {}",
            command.as_std().get_program().to_string_lossy()
        )
    })?;

    let reason = loop {
        let wake = match check() {
            Ok(wake) => wake,
            Err(state) => break state,
        };
        tokio::select! {
            status = child.wait() => {
                let status = status.context("cannot wait for the child")?;
                if status.success() {
                    return Ok(());
                }
                return Err(Stop {
                    state: State::Failed,
                    exit_code: status.code(),
                    error: None,
                });
            }
            _ = stop.changed() => {}
            () = tokio::time::sleep_until(wake) => {}
        }
    };
    job.log_line(&format!("killing the process tree: {reason:?}"))?;
    if let Some(pid) = child.id() {
        kill_tree(pid).await;
    }
    // Fallback in case the tree kill failed; an error means the child has already gone.
    let _ = child.kill().await;
    Err(reason.into())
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
        eprintln!("rt-server: could not kill the process tree of {pid}: {result:?}");
    }
}

fn find_screenshot(config: &Config, job: &Job, since: SystemTime) -> Result<Option<Shot>> {
    let Some(wanted) = &config.screenshot else {
        return Ok(None);
    };
    let checkout = config.work_dir.join("checkout");
    let dir = PathBuf::from(expand(&wanted.dir, &checkout, job));
    let pattern = glob::Pattern::new(&wanted.glob).context("invalid screenshot glob")?;
    if !dir.is_dir() {
        return Ok(None);
    }
    let mut newest: Option<(SystemTime, PathBuf, String)> = None;
    for entry in std::fs::read_dir(&dir).context("cannot read the screenshot directory")? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = entry.metadata()?;
        let modified = meta.modified()?;
        if meta.is_file()
            && modified >= since
            && pattern.matches(&name)
            && newest.as_ref().is_none_or(|(t, ..)| modified > *t)
        {
            newest = Some((modified, entry.path(), name));
        }
    }
    let Some((_, path, file_name)) = newest else {
        return Ok(None);
    };
    let png = std::fs::read(path).context("cannot read the screenshot")?;
    let sha256 = Sha256::digest(&png)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(Some(Shot {
        png,
        sha256,
        file_name,
    }))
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
