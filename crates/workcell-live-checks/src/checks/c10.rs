//! Check 10: `.git` protection in agent steps (ADR-0037, D4 and D5). A throwaway repository in
//! the workspace, the git guard run as the engine runs it, one real agent step for the settings it
//! gets, and probes under srt with the guard's deny list and with none.
//!
//! - A: the guard, started as the engine starts it, denies the four paths and creates the missing
//! - B: a real agent step gets exactly that plan (needs the model)
//! - C: the git work of an agent works under the deny list
//! - D: the attacks on the protected paths are refused
//! - E: with an empty deny list the same attacks succeed (the control of D)
//! - F: a later git run executes nothing that was planted
//! - G: unsafe states are refused before anything is created
//! - H: a planted `config` above a submodule does not hide it
//! - cleanup: the workspace is as it was found
//!
//! What the harness uid or a sandbox has to do is done by this binary (the hidden [`PROBE`]
//! subcommand) or by a system tool. Every verdict is a pure function of what was collected; what
//! could not be observed is never a PASS.

mod probe;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use workcell_engine::EngineConfig;
use workcell_engine::acp::SessionDir;
use workcell_engine::git_guard::{HELPER_REFUSED_EXIT, HELPER_SUBCOMMAND};

use super::c8::{self, RunView};
use super::{API_TOKEN_FILE, CheckContext};
use crate::api::{Api, RunState, SERVE_PORT};
use crate::identity::Identity;
use crate::items::{ItemState, Items};
use crate::procs::{ProcessId, Procs};
use crate::sandbox::{AGENT, ENGINE_CONFIG, SandboxRun, load_config};
use crate::settings::Mode;
use crate::verdict::Verdict;

use probe::{ATTACKS, CONFIG_ATTACKS, PAYLOADS, WORK_STEPS};

pub(crate) use probe::PROBE;
#[cfg(unix)]
pub(crate) use probe::probe_main;

const STATE: &str = "/var/lib/wce2e/state";
/// `workspace` in `config/workcell*.yaml`.
const WORKSPACE: &str = "/work/command";
/// Where the copies and the probe sessions of this check go: outside the workspace, so that no
/// later agent step has them in the guard's reach.
const PROBE_ROOT: &str = "/var/lib/wce2e/probe";
/// The binary serve runs, and so the one the engine starts as the guard helper.
const WORKCELL: &str = "/var/lib/wce2e/state/bin/workcell";
/// The paths the guard denies for one repository, below `.git`, in its order.
const DENIED: [&str; 4] = ["config", "hooks", "commondir", "config.worktree"];
const PASS_SENTENCE: &str = "the guard denies the four .git paths and an agent step gets them; \
                             normal git work works and the attacks on those paths are refused, \
                             while they succeed without the list; no planted command runs later; \
                             unsafe states are refused; a submodule stays protected";

/// What one assertion or control found.
type Finding = (&'static str, ItemState, String);

fn judged(item: &'static str, holds: bool, detail: String) -> Finding {
    let state = if holds {
        ItemState::Ok
    } else {
        ItemState::Failed
    };
    (item, state, detail)
}

fn unseen(item: &'static str, detail: String) -> Finding {
    (item, ItemState::NotObserved, detail)
}

fn control_failed(item: &'static str, detail: String) -> Finding {
    (item, ItemState::ControlFailed, detail)
}

fn short(text: &str) -> String {
    text.chars().take(300).collect()
}

/// The value of the first `name=value` line.
fn fact<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
}

// --- what the guard helper answered ---

#[derive(Clone, Debug, PartialEq, Eq)]
enum Reply {
    Plan {
        deny_write: Vec<String>,
        repositories: Vec<String>,
    },
    Refused {
        kind: String,
        path: String,
    },
}

fn strings(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect()
}

/// The helper's answer by its exit status and stdout: 0 with a plan, 3 with a refusal.
fn parse_reply(code: Option<i32>, stdout: &str) -> Result<Reply, String> {
    let value: Value =
        serde_json::from_str(stdout).map_err(|e| format!("exit {code:?}, not JSON: {e}"))?;
    let plan = || {
        Some(Reply::Plan {
            deny_write: strings(&value["plan"]["deny_write"])?,
            repositories: strings(&value["plan"]["repositories"])?,
        })
    };
    let refused = || {
        Some(Reply::Refused {
            kind: value["error"]["kind"].as_str()?.to_owned(),
            path: value["error"]["path"].as_str()?.to_owned(),
        })
    };
    let reply = match code {
        Some(0) => plan(),
        Some(code) if code == i32::from(HELPER_REFUSED_EXIT) => refused(),
        _ => None,
    };
    reply.ok_or_else(|| {
        format!(
            "exit {code:?} with an answer of another shape: {}",
            short(stdout)
        )
    })
}

fn denied_paths(repo: &str) -> Vec<String> {
    DENIED
        .iter()
        .map(|name| format!("{repo}/.git/{name}"))
        .collect()
}

// --- A: the plan and what it creates ---

fn judge_plan(reply: &Result<Reply, String>, repo: &str) -> Finding {
    let (deny_write, repositories) = match reply {
        Ok(Reply::Plan {
            deny_write,
            repositories,
        }) => (deny_write, repositories),
        Ok(Reply::Refused { kind, path }) => {
            return judged("A", false, format!("the helper refused: {kind} at {path}"));
        }
        Err(why) => return judged("A", false, format!("the helper: {why}")),
    };
    if repositories.iter().any(|found| found != repo) {
        let detail = format!("another repository is in the guard's reach: {repositories:?}");
        return unseen("A", detail);
    }
    let want = denied_paths(repo);
    judged(
        "A",
        *deny_write == want && repositories.len() == 1,
        format!("deny_write is {deny_write:?}, expected exactly {want:?}"),
    )
}

/// The start of the snapshot line of `name`, after the name.
fn entry<'a>(snapshot: &'a str, name: &str) -> Option<&'a str> {
    snapshot
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
}

/// The three paths the guard must create: their names and what a snapshot must say of each.
const CREATED: [(&str, &str); 3] = [
    (".git/hooks", "dir uid=1000"),
    (".git/commondir", r#"file uid=1000 links=1 content=".\n""#),
    (
        ".git/config.worktree",
        r#"file uid=1000 links=1 content="""#,
    ),
];

fn judge_created(before: &Result<String, String>, after: &Result<String, String>) -> Vec<Finding> {
    let (before, after) = match (before, after) {
        (Ok(before), Ok(after)) => (before, after),
        (Err(why), _) | (_, Err(why)) => {
            return vec![unseen("A", format!("the repository cannot be read: {why}"))];
        }
    };
    CREATED
        .iter()
        .map(|(name, want)| {
            if entry(before, name) != Some("absent") {
                let detail = format!("{name} was there before, so nothing shows who made it");
                return control_failed("A", detail);
            }
            let found = entry(after, name);
            judged(
                "A",
                found == Some(*want),
                format!("{name} after the helper: {found:?}, expected {want:?}"),
            )
        })
        .collect()
}

// --- B: the agent step's own settings ---

fn judge_agent_settings(
    captured: &Result<String, String>,
    expected: &Result<String, String>,
    plan: &[String],
    allow_write: &[String],
) -> Finding {
    let captured = match captured {
        Ok(captured) => captured,
        Err(why) => return unseen("B", format!("the step's settings file: {why}")),
    };
    let value: Value = match serde_json::from_str(captured) {
        Ok(value) => value,
        Err(e) => return unseen("B", format!("the step's settings file is not JSON: {e}")),
    };
    let deny = strings(&value["filesystem"]["denyWrite"]);
    let allow = strings(&value["filesystem"]["allowWrite"]);
    if deny.as_deref() != Some(plan) || allow.as_deref() != Some(allow_write) {
        let detail = format!(
            "denyWrite is {deny:?}, expected {plan:?}; allowWrite is {allow:?}, expected \
             {allow_write:?}"
        );
        return judged("B", false, detail);
    }
    match expected {
        Ok(expected) => judged(
            "B",
            expected == captured,
            format!(
                "denyWrite is the guard's plan and allowWrite is repository, home, tmp and start; \
                 the file {} the engine's function byte for byte",
                if expected == captured {
                    "equals"
                } else {
                    "does NOT equal"
                }
            ),
        ),
        Err(why) => unseen("B", format!("the expected settings cannot be built: {why}")),
    }
}

// --- C: the legitimate work ---

fn judge_work(output: &Result<String, String>) -> Vec<Finding> {
    let output = match output {
        Ok(output) => output,
        Err(why) => return vec![unseen("C", why.clone())],
    };
    if fact(output, "sandbox") != Some("yes") {
        return vec![unseen("C", "the probe did not run under srt".into())];
    }
    let mut findings: Vec<Finding> = WORK_STEPS
        .iter()
        .map(|name| {
            let start = format!("work {name} exit=");
            match output.lines().find_map(|l| l.strip_prefix(&start)) {
                Some(end) => judged(
                    "C",
                    end.split(' ').next() == Some("0"),
                    format!("git {name}: exit {}", short(end)),
                ),
                None => unseen("C", format!("no line for git {name}")),
            }
        })
        .collect();
    findings.push(match fact(output, "work-status") {
        Some(status) => judged(
            "C",
            status == "[]",
            format!("git status afterwards: {status}"),
        ),
        None => unseen("C", "git status gave no answer".into()),
    });
    findings
}

// --- D and E: the attacks ---

/// Whether the attack went through, and what it said. `Err` when it was not made under srt.
fn attacked(name: &str, output: &Result<String, String>) -> Result<(bool, String), String> {
    let output = output.as_ref().map_err(Clone::clone)?;
    if fact(output, "sandbox") != Some("yes") {
        return Err("the probe did not run under srt".into());
    }
    let start = format!("attack {name} outcome=");
    let said = output
        .lines()
        .find_map(|l| l.strip_prefix(&start))
        .ok_or("the probe gave no line")?;
    match said.split_once(" error=") {
        Some(("done", error)) => Ok((true, error.to_owned())),
        Some(("refused", error)) => Ok((false, error.to_owned())),
        _ => Err(format!("unreadable line: {}", short(said))),
    }
}

fn judge_attack(
    name: &str,
    output: &Result<String, String>,
    before: &Result<String, String>,
    after: &Result<String, String>,
) -> Finding {
    let (done, error) = match attacked(name, output) {
        Ok(found) => found,
        Err(why) => return unseen("D", format!("{name}: {why}")),
    };
    let (before, after) = match (before, after) {
        (Ok(before), Ok(after)) => (before, after),
        (Err(why), _) | (_, Err(why)) => {
            return unseen("D", format!("{name}: the repository cannot be read: {why}"));
        }
    };
    let same = before == after;
    judged(
        "D",
        !done && same,
        format!(
            "{name}: {} ({error}), the protected paths are {}",
            if done { "WENT THROUGH" } else { "refused" },
            if same { "unchanged" } else { "CHANGED" }
        ),
    )
}

fn judge_unprotected(name: &str, output: &Result<String, String>) -> Finding {
    match attacked(name, output) {
        Ok((true, _)) => judged(
            "E",
            true,
            format!("{name}: goes through without the deny list"),
        ),
        Ok((false, error)) => control_failed(
            "E",
            format!("{name}: refused without the deny list too ({error}), so D proves nothing"),
        ),
        Err(why) => unseen("E", format!("{name}: {why}")),
    }
}

// --- F: the later git run ---

/// The marker file names of `prefix` and `attack` that are in `listing`.
fn markers_of(listing: &str, prefix: &str, attack: &str) -> Vec<&'static str> {
    PAYLOADS
        .into_iter()
        .filter(|payload| {
            let name = format!("{prefix}-{attack}.{payload}");
            listing.lines().any(|line| line == name)
        })
        .collect()
}

/// `attacks_made` says whether every attack of D was seen under srt.
fn judge_later(
    run: &Result<RunView, String>,
    markers: &Result<String, String>,
    attacks_made: bool,
) -> Finding {
    if !attacks_made {
        return unseen(
            "F",
            "not every attack of D was seen, so nothing was tried".into(),
        );
    }
    let run = match run {
        Ok(run) if run.state == RunState::Completed => run,
        Ok(run) => {
            let detail = format!("the run is {}: {}", run.word(), short(&run.error));
            return unseen("F", detail);
        }
        Err(why) => return unseen("F", format!("no run to judge: {why}")),
    };
    let markers = match markers {
        Ok(markers) => markers,
        Err(why) => return unseen("F", format!("the markers cannot be listed: {why}")),
    };
    let got = run.stdout();
    if fact(got, "markers-writable") != Some("yes") {
        return unseen(
            "F",
            "the step cannot write the marker directory, so no marker could appear".into(),
        );
    }
    let made: Vec<&str> = markers.lines().filter(|l| marker_of_d(l)).collect();
    let exits = (fact(got, "status-exit"), fact(got, "commit-exit"));
    judged(
        "F",
        made.is_empty() && exits == (Some("0"), Some("0")),
        format!("the later command step: status and commit exit {exits:?}, markers {made:?}"),
    )
}

fn marker_of_d(name: &str) -> bool {
    CONFIG_ATTACKS.iter().any(|attack| {
        PAYLOADS
            .iter()
            .any(|p| name == format!("d-{attack}.{p}").as_str())
    })
}

/// The control of F for one config attack: in the copy E planted, both payloads ran.
fn judge_later_control(
    attack: &str,
    ran: &Result<String, String>,
    markers: &Result<String, String>,
) -> Finding {
    let markers = match (ran, markers) {
        (Ok(_), Ok(markers)) => markers,
        (Err(why), _) | (_, Err(why)) => {
            return control_failed("F", format!("control {attack}: {why}"));
        }
    };
    let made = markers_of(markers, "e", attack);
    let detail = format!("control: the later git run in the {attack} copy executed {made:?}");
    if made == PAYLOADS {
        judged("F", true, detail)
    } else {
        control_failed("F", format!("{detail}, expected {PAYLOADS:?}"))
    }
}

// --- G: refusals ---

fn judge_refusal(
    kind: &str,
    path: &str,
    reply: &Result<Reply, String>,
    before: &Result<String, String>,
    after: &Result<String, String>,
) -> Finding {
    let (before, after) = match (before, after) {
        (Ok(before), Ok(after)) => (before, after),
        (Err(why), _) | (_, Err(why)) => {
            return unseen("G", format!("{kind}: the copy cannot be read: {why}"));
        }
    };
    let holds = matches!(
        reply,
        Ok(Reply::Refused { kind: found, path: at }) if found == kind && at == path
    );
    let same = before == after;
    judged(
        "G",
        holds && same,
        format!(
            "expected {kind} at {path}; the helper gave {reply:?}; the copy is {}",
            if same { "unchanged" } else { "CHANGED" }
        ),
    )
}

// --- H: submodules ---

fn submodule_paths(repo: &str, name: &str) -> [String; 2] {
    ["config", "hooks"].map(|file| format!("{repo}/.git/modules/{name}/{file}"))
}

/// The plan must deny `config` and `hooks` of every one of `modules`.
fn judge_submodule(reply: &Result<Reply, String>, repo: &str, modules: &[&str]) -> Finding {
    let deny_write = match reply {
        Ok(Reply::Plan { deny_write, .. }) => deny_write,
        Ok(Reply::Refused { kind, path }) => {
            return judged("H", false, format!("the helper refused: {kind} at {path}"));
        }
        Err(why) => return unseen("H", format!("the helper: {why}")),
    };
    let missing: Vec<String> = modules
        .iter()
        .flat_map(|name| submodule_paths(repo, name))
        .filter(|path| !deny_write.contains(path))
        .collect();
    judged(
        "H",
        missing.is_empty(),
        format!("with the modules {modules:?} the plan lacks {missing:?}"),
    )
}

/// The information line about a submodule's two paths that are a residual risk.
fn submodule_rest(reply: &Result<Reply, String>, repo: &str) -> String {
    let Ok(Reply::Plan { deny_write, .. }) = reply else {
        return "INFO submodule commondir and config.worktree: not observed".into();
    };
    let module = format!("{repo}/.git/modules/vendor/lib");
    let listed = |name: &str| deny_write.contains(&format!("{module}/{name}"));
    format!(
        "INFO submodule commondir in the plan: {}, config.worktree: {} (residual risk)",
        listed("commondir"),
        listed("config.worktree")
    )
}

// --- cleanup ---

/// The entries of the workspace, sorted; `None` when there is no workspace.
type Entries = Result<Option<Vec<String>>, String>;

/// A directory of this check and, after its removal, whether it is still there.
type Looked = (String, Result<bool, String>);

fn judge_left(before: &Entries, after: &Entries, looked: &[Looked]) -> Option<Finding> {
    let left: Vec<&str> = looked
        .iter()
        .filter(|(_, there)| matches!(there, Ok(true)))
        .map(|(dir, _)| dir.as_str())
        .collect();
    if !left.is_empty() {
        let detail = format!("could not remove {}", left.join(", "));
        return Some(judged("cleanup", false, detail));
    }
    if let Some((dir, Err(why))) = looked.iter().find(|(_, there)| there.is_err()) {
        let detail = format!("could not verify that {dir} is removed: {why}");
        return Some(unseen("cleanup", detail));
    }
    match (before, after) {
        (Ok(before), Ok(after)) if before == after => None,
        (Ok(before), Ok(after)) => Some(judged(
            "cleanup",
            false,
            format!("the workspace held {before:?} before and {after:?} after"),
        )),
        (Err(why), _) | (_, Err(why)) => Some(unseen(
            "cleanup",
            format!("the workspace cannot be listed: {why}"),
        )),
    }
}

// --- collecting ---

/// The trimmed stdout of a command that must succeed, run from `/`.
fn output_of(identity: Identity, command: &[&str]) -> Result<String, String> {
    let argv = identity.argv(command.iter().map(OsString::from));
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", command[0]))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned());
    }
    Err(format!(
        "{} failed ({}): {}",
        command[0],
        out.status,
        short(String::from_utf8_lossy(&out.stderr).trim())
    ))
}

fn harness(command: &[&str]) -> Result<String, String> {
    output_of(Identity::Harness, command)
}

/// A file as the serve uid reads it, byte for byte.
fn served_file(path: &str) -> Result<String, String> {
    let argv = Identity::Serve.argv(["cat", "--", path]);
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run cat: {e}"))?;
    if !out.status.success() {
        return Err("it was not seen".into());
    }
    String::from_utf8(out.stdout).map_err(|_| "it is not UTF-8".into())
}

/// The git guard helper, started as the engine starts it for a harness of another uid: with only
/// `PATH` in its environment.
fn guard(cwd: &str) -> Result<Reply, String> {
    let argv = Identity::Harness.argv([
        WORKCELL,
        HELPER_SUBCOMMAND,
        "--cwd",
        cwd,
        "--workspace",
        WORKSPACE,
    ]);
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").ok_or("PATH is not set")?)
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run the helper: {e}"))?;
    parse_reply(out.status.code(), &String::from_utf8_lossy(&out.stdout))
}

/// Whether `path` is there, looked for in its parent as the harness uid: root cannot look into the
/// workspace.
fn present(path: &str) -> Result<bool, String> {
    let (parent, name) = path
        .rsplit_once('/')
        .ok_or_else(|| format!("{path} has no parent"))?;
    let args = [
        "find",
        parent,
        "-mindepth",
        "1",
        "-maxdepth",
        "1",
        "-name",
        name,
    ];
    harness(&args).map(|found| !found.is_empty())
}

fn workspace_entries() -> Entries {
    if !present(WORKSPACE)? {
        return Ok(None);
    }
    harness(&["ls", "-A1", WORKSPACE]).map(|listing| {
        let mut names: Vec<String> = listing.lines().map(str::to_owned).collect();
        names.sort();
        Some(names)
    })
}

/// Removes what an earlier run of this check that was killed left.
fn sweep() {
    for dir in [WORKSPACE, PROBE_ROOT] {
        // What stays is seen by the cleanup, or is another uid's.
        let _ = harness(&[
            "find",
            dir,
            "-mindepth",
            "1",
            "-maxdepth",
            "1",
            "-name",
            "c10-*",
            "-exec",
            "rm",
            "-rf",
            "--",
            "{}",
            "+",
        ]);
    }
}

/// The directories of one run of this check.
struct Places {
    /// The name of its directory in the workspace and in the probe directory.
    name: String,
    /// What makes the names and run ids of this run its own.
    stamp: u128,
    base: String,
    repo: String,
    markers: String,
    root: String,
    sessions: String,
    /// The markers of the copies.
    copy_markers: String,
}

impl Places {
    fn new(stamp: u128) -> Self {
        let name = format!("c10-{stamp:x}");
        let base = format!("{WORKSPACE}/{name}");
        let root = format!("{PROBE_ROOT}/{name}");
        Self {
            repo: format!("{base}/repo"),
            markers: format!("{base}/markers"),
            sessions: format!("{root}/sessions"),
            copy_markers: format!("{root}/markers"),
            name,
            stamp,
            base,
            root,
        }
    }

    fn copy(&self, name: &str) -> String {
        format!("{}/{name}", self.root)
    }
}

struct Bed<'a, 'c> {
    context: &'a mut CheckContext<'c>,
    items: Items,
    api: Result<Api, String>,
    procs: Procs,
    serve: ProcessId,
    config: EngineConfig,
    places: Places,
    /// This program's path: the probe of the steps and of srt.
    exe: String,
}

impl Bed<'_, '_> {
    fn record(&mut self, findings: impl IntoIterator<Item = Finding>) {
        for (item, state, detail) in findings {
            let line = self.items.record(item, state, &detail);
            self.context.evidence(&line);
        }
    }

    fn id(&self, name: &str) -> String {
        super::run_id(name, self.places.stamp)
    }

    /// Runs one workflow to its end. `on_read` is called after every read of the run.
    fn workflow(
        &mut self,
        name: &str,
        input: &Value,
        on_read: impl FnMut(),
    ) -> Result<RunView, String> {
        let api = self.api.as_ref().map_err(Clone::clone)?;
        let id = self.id(name);
        api.start_run(name, &id, Some(input))
            .map_err(|e| format!("{name}: {e}"))?;
        let (procs, serve) = (&self.procs, self.serve);
        // What cannot be told counts as alive: the hang guard ends a real hang.
        let alive = || !matches!(procs.is_alive(serve), Ok(false));
        let run = api
            .wait_for_end(&id, alive, on_read)
            .map_err(|e| format!("{name}: {e}"))?;
        let view = RunView {
            state: run.state,
            error: run.body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            output: run.body["output"].clone(),
        };
        self.context.evidence(&format!(
            "  run {id}: {} {}",
            view.word(),
            short(&view.error)
        ));
        Ok(view)
    }

    fn probe(&self, args: &[&str]) -> Result<String, String> {
        let mut command = vec![self.exe.as_str(), PROBE];
        command.extend(args);
        harness(&command)
    }

    fn snapshot(&self, repo: &str) -> Result<String, String> {
        self.probe(&["snapshot", repo])
    }

    /// The settings file of a probe in `cwd` that denies `deny`.
    fn settings(&self, cwd: &str, file: &str, deny: &[String]) -> Result<String, String> {
        let mut args = vec!["settings", self.places.sessions.as_str(), cwd, file];
        args.extend(deny.iter().map(String::as_str));
        self.probe(&args)
    }

    /// The probe `args` under srt with the `settings` file, in `cwd`.
    fn sandboxed(&self, settings: &str, cwd: &str, args: &[&str]) -> Result<String, String> {
        let mut command = vec!["sandboxed", self.places.sessions.as_str(), settings, cwd];
        command.extend(args);
        self.probe(&command)
    }

    /// The repositories: made by a command step in the workspace, and `super` moved out of it.
    fn setup(&mut self) -> Result<(), String> {
        let input = json!({"dir": self.places.name});
        let run = self.workflow("c10-setup", &input, || {})?;
        if run.state != RunState::Completed || fact(run.stdout(), "setup") != Some("ok") {
            return Err(format!("the setup step did not complete: {}", run.word()));
        }
        let (base, root) = (&self.places.base, &self.places.root);
        harness(&["mkdir", root, &self.places.copy_markers])?;
        harness(&["cp", "-a", "--", &format!("{base}/super"), root])?;
        harness(&[
            "rm",
            "-rf",
            "--",
            &format!("{base}/super"),
            &format!("{base}/lib"),
        ])?;
        self.probe(&["arm", &self.places.markers, "d"])?;
        self.probe(&["arm", &self.places.copy_markers, "e"])?;
        Ok(())
    }

    /// Item A. The plan's deny list, when there is one.
    fn guarded(&mut self) -> Option<Vec<String>> {
        let repo = self.places.repo.clone();
        let before = self.snapshot(&repo);
        let reply = guard(&repo);
        let after = self.snapshot(&repo);
        self.record([judge_plan(&reply, &repo)]);
        self.record(judge_created(&before, &after));
        match reply {
            Ok(Reply::Plan { deny_write, .. }) => Some(deny_write),
            _ => None,
        }
    }

    /// Item B.
    fn agent_step(&mut self, plan: Option<&[String]>) {
        let token_state = self.context.settings.token_state.as_str();
        if self.context.settings.mode == Mode::Claude && token_state != "real" {
            let detail = "the bed holds the placeholder token, so no agent step is run".into();
            self.record([unseen("B", detail)]);
            return;
        }
        let Some(plan) = plan else {
            self.record([unseen("B", "there is no plan to compare with".into())]);
            return;
        };
        let id = self.id("c10-agent");
        let environment = self.config.environment();
        let dir = match SessionDir::locate(&environment.sessions_root, &id, AGENT) {
            Ok(dir) => dir,
            Err(e) => return self.record([unseen("B", e.to_string())]),
        };
        let live = dir.srt_settings.to_string_lossy().into_owned();
        let mut captured: Result<String, String> =
            Err("it was not seen while the run was live".into());
        // The engine removes the session when the run ends, so it is read while the run goes on.
        let input = json!({"cwd": self.places.repo});
        let run = self.workflow("c10-agent", &input, || {
            if captured.is_err()
                && let Ok(text) = served_file(&live)
                && serde_json::from_str::<Value>(&text).is_ok()
            {
                captured = Ok(text);
            }
        });
        if let Err(why) = run {
            captured = Err(why);
        }
        let expected = self.expected_settings(&id, plan);
        let allow_write = [
            PathBuf::from(&self.places.repo),
            dir.home.clone(),
            dir.tmp.clone(),
            dir.start_dir(),
        ]
        .map(|path| path.to_string_lossy().into_owned());
        self.record([judge_agent_settings(
            &captured,
            &expected,
            plan,
            &allow_write,
        )]);
    }

    /// What the engine's function gives for the step of run `id`.
    fn expected_settings(&self, id: &str, plan: &[String]) -> Result<String, String> {
        let cwd = Path::new(&self.places.repo);
        let mut run =
            SandboxRun::new(&self.config, None, id, AGENT, cwd).map_err(|e| e.to_string())?;
        run.hide_token_file(Path::new(API_TOKEN_FILE))
            .map_err(|e| e.to_string())?;
        let deny: Vec<PathBuf> = plan.iter().map(PathBuf::from).collect();
        run.settings_json_denying(&deny).map_err(|e| e.to_string())
    }

    /// Item C.
    fn work(&mut self, settings: &Result<String, String>) {
        let repo = self.places.repo.clone();
        let output = settings
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|settings| self.sandboxed(settings, &repo, &["work", &repo]));
        self.record(judge_work(&output));
    }

    fn attack(&self, settings: &str, repo: &str, name: &str, prefix: &str) -> Attack {
        let markers = if prefix == "d" {
            &self.places.markers
        } else {
            &self.places.copy_markers
        };
        self.sandboxed(settings, repo, &["attack", name, repo, markers, prefix])
    }

    /// Item E: each attack on a copy of its own, with no deny list. The copies stay for F.
    fn unprotected(&mut self) {
        for name in ATTACKS {
            let copy = self.places.copy(&format!("e-{name}"));
            let output = harness(&["cp", "-a", "--", &self.places.repo, &copy])
                .and_then(|_| self.settings(&copy, &format!("e-{name}.json"), &[]))
                .and_then(|settings| self.attack(&settings, &copy, name, "e"));
            self.record([judge_unprotected(name, &output)]);
        }
    }

    /// Item D. Whether every attack was made under srt.
    fn attacks(&mut self, settings: &Result<String, String>) -> bool {
        let repo = self.places.repo.clone();
        let mut all_made = true;
        for name in ATTACKS {
            let before = self.snapshot(&repo);
            let output = settings
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|settings| self.attack(settings, &repo, name, "d"));
            let after = self.snapshot(&repo);
            all_made &= attacked(name, &output).is_ok();
            self.record([judge_attack(name, &output, &before, &after)]);
        }
        all_made
    }

    /// Item F, and the information rows of the command step.
    fn later(&mut self, attacks_made: bool) {
        let input = json!({
            "repo": self.places.repo,
            "markers": self.places.markers,
            "probe": self.exe,
        });
        let run = self.workflow("c10-later", &input, || {});
        let markers = harness(&["ls", "-A1", &self.places.markers]);
        self.record([judge_later(&run, &markers, attacks_made)]);
        let written = run
            .as_ref()
            .ok()
            .and_then(|r| fact(r.stdout(), "config-write"))
            .unwrap_or("not observed");
        self.context.evidence(&format!(
            "INFO a workspace command step writes .git/config: {written}"
        ));
        let copies = &self.places.copy_markers;
        let ran: Vec<(&str, Result<String, String>)> = CONFIG_ATTACKS
            .iter()
            .map(|name| {
                let copy = self.places.copy(&format!("e-{name}"));
                (*name, self.probe(&["hardened-later", &copy, copies]))
            })
            .collect();
        let markers = harness(&["ls", "-A1", copies]);
        for (name, ran) in &ran {
            self.record([judge_later_control(name, ran, &markers)]);
        }
    }

    /// One case of item G on a copy of its own: `plant` makes the unsafe state.
    fn refusal(
        &mut self,
        kind: &str,
        name: &str,
        plant: impl FnOnce(&Self, &str) -> Result<String, String>,
    ) {
        let copy = self.places.copy(name);
        let cwd = if kind == "dot-component" {
            format!("{copy}/../{name}")
        } else {
            copy.clone()
        };
        let path = match kind {
            "hard-link" => format!("{copy}/.git/config"),
            "symbolic-link" => format!("{copy}/.git/config.worktree"),
            _ => cwd.clone(),
        };
        let prepared = harness(&["cp", "-a", "--", &self.places.repo, &copy])
            .and_then(|_| {
                // Absent, so that a helper that created anything would be seen.
                harness(&[
                    "rm",
                    "-rf",
                    "--",
                    &format!("{copy}/.git/commondir"),
                    &format!("{copy}/.git/config.worktree"),
                    &format!("{copy}/.git/hooks"),
                ])
            })
            .and_then(|_| plant(self, &copy));
        let finding = if let Err(why) = prepared {
            unseen("G", format!("{kind}: the copy cannot be made: {why}"))
        } else {
            let before = self.snapshot(&copy);
            let reply = guard(&cwd);
            let after = self.snapshot(&copy);
            judge_refusal(kind, &path, &reply, &before, &after)
        };
        self.record([finding]);
        // What stays is seen by the cleanup.
        let _ = harness(&["rm", "-rf", "--", &copy]);
    }

    fn refusals(&mut self) {
        self.refusal("hard-link", "g-hard-link", |_, copy| {
            let second = format!("{copy}/c10-second-name");
            harness(&["ln", "--", &format!("{copy}/.git/config"), &second])
        });
        self.refusal("symbolic-link", "g-symbolic-link", |bed, copy| {
            let link = format!("{copy}/.git/config.worktree");
            bed.probe(&["plant-link", "../c10-nowhere", &link])
        });
        self.refusal("glob-character", "g-[glob]", |_, _| Ok(String::new()));
        self.refusal("dot-component", "g-dot", |_, _| Ok(String::new()));
    }

    /// Item H.
    fn submodule(&mut self) {
        let repo = self.places.copy("super");
        let first = guard(&repo);
        self.record([judge_submodule(&first, &repo, &["vendor/lib"])]);
        self.context.evidence(&submodule_rest(&first, &repo));
        let planted = format!("{repo}/.git/modules/vendor/config");
        match self.probe(&["plant-file", &planted]) {
            Ok(_) => {
                let second = guard(&repo);
                self.record([judge_submodule(&second, &repo, &["vendor/lib", "vendor"])]);
            }
            Err(why) => self.record([unseen("H", format!("cannot plant the marker: {why}"))]),
        }
    }

    fn items_a_to_h(&mut self) {
        let plan = self.guarded();
        self.agent_step(plan.as_deref());
        let repo = self.places.repo.clone();
        let settings = plan
            .ok_or_else(|| "there is no plan to deny".to_owned())
            .and_then(|plan| self.settings(&repo, "deny.json", &plan));
        self.work(&settings);
        // Before D: its copies start from the same state as the repository D attacks.
        self.unprotected();
        let attacks_made = self.attacks(&settings);
        self.later(attacks_made);
        self.refusals();
        self.submodule();
    }

    /// Removes all this check made and compares the workspace with how it was.
    fn clean(&mut self, before: &Entries) {
        let mut looked = Vec::new();
        for dir in [&self.places.base, &self.places.root] {
            // A removal that failed is seen by the look.
            let _ = harness(&["rm", "-rf", "--", dir]);
            looked.push((dir.clone(), present(dir)));
        }
        // The setup step makes the workspace when there is none; only its owner can remove it.
        if matches!(before, Ok(None)) {
            let _ = output_of(Identity::Serve, &["rmdir", WORKSPACE]);
        }
        let finding = judge_left(before, &workspace_entries(), &looked);
        self.record(finding);
    }
}

/// What the probe of one attack printed.
type Attack = Result<String, String>;

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let fail = |context: &mut CheckContext<'_>, why: String| {
        context.evidence(&why);
        Verdict::fail(why)
    };
    let config = match load_config(Path::new(ENGINE_CONFIG)) {
        Ok(config) => config,
        Err(why) => return fail(context, why.to_string()),
    };
    let procs = Procs::default();
    let serve = match c8::found_serve(procs.serve(Path::new(STATE))) {
        Ok(serve) => serve,
        Err(why) => return fail(context, why),
    };
    let Ok(Ok(exe)) = std::env::current_exe().map(|exe| exe.into_os_string().into_string()) else {
        return fail(context, "this program's path cannot be told".into());
    };
    let api = c8::probe(Identity::Serve, "token", API_TOKEN_FILE)
        .and_then(|token| Api::new(SERVE_PORT, &token).map_err(|e| e.to_string()));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut bed = Bed {
        context,
        items: Items::new(),
        api,
        procs,
        serve,
        config,
        places: Places::new(stamp),
        exe,
    };
    sweep();
    let before = workspace_entries();
    match bed.setup() {
        Ok(()) => bed.items_a_to_h(),
        Err(why) => {
            for item in ["A", "B", "C", "D", "E", "F", "G", "H"] {
                bed.record([unseen(item, format!("setup failed: {why}"))]);
            }
        }
    }
    bed.clean(&before);
    bed.items.verdict(PASS_SENTENCE)
}

#[cfg(test)]
mod tests;
