//! Check 9: the forge git route and the command step profiles (ADR-0037, D1 to D3 and D6). Runs
//! the `c9-*` workflows through serve's API, asks the gateway directly from outside any sandbox,
//! and probes under srt with explicit allow lists. No model, harness or model token is used.
//!
//! - A: the model listener and the git route listen on 127.0.0.1 only
//! - B: a `forge-git` step clones through the route; the forge saw the credential on every request
//! - C: no credential in the step: not the file, not the environment, not git's configuration
//! - D: a `forge-git` step pushes a new branch, seen in the forge's bare repository
//! - E: the srt settings and `GIT_ALLOW_PROTOCOL` of a `forge-git` and of a workspace step
//! - F: the route's limits, asked of the gateway from outside any sandbox
//! - G: a `forge-git` step reaches the route and nothing else
//! - H: a workspace step cannot use the route and reaches no loopback door
//! - I: the allow list is what decides
//!
//! What another uid or a sandbox has to do is done by this binary (the hidden [`PROBE`]
//! subcommand, `c8-probe`) or by a system tool. Every verdict is a pure function of what was
//! collected; what could not be observed is never a PASS.

mod doors;
mod judge;
mod probe;

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::json;
use workcell_engine::EngineConfig;

use super::shared::{RunView, Runner, fail, output_of, probe, short, unseen};
use super::{CheckContext, c2};
use crate::forge;
use crate::http::{self, Request};
use crate::identity::Identity;
use crate::items::ItemState;
use crate::sandbox::{ENGINE_CONFIG, load_config};
use crate::setup::{drop_to, forge as forge_setup, start::FORGE_SECRET};
use crate::verdict::Verdict;

use doors::{PORTS, judge_open};
use judge::{
    Hit, LIMITS, judge_clone, judge_confined, judge_credential, judge_forge_list, judge_limit,
    judge_listener, judge_lists, judge_protocol, judge_push, judge_served, judge_unrouted,
    judge_workspace_list, parse_log,
};
use probe::{bed_session, list_file};

pub(crate) use probe::PROBE;
#[cfg(unix)]
pub(crate) use probe::probe_main;

/// `workspace` in `config/workcell*.yaml`.
const WORKSPACE: &str = "/work/command";
const GIT_HOST: &str = "git-route.workcell.internal";
const GIT_PORT: u16 = 4101;
const MODEL_HOST: &str = "model-proxy.workcell.internal";
const MODEL_PORT: u16 = 4000;
const OTHER_REFS: &str = "/acme/other.git/info/refs?service=git-upload-pack";
const ALLOWED_REFS: &str = "/acme/allowed.git/info/refs?service=git-upload-pack";
/// The connect timeout of a request from outside any sandbox.
const CONNECT_SECONDS: u32 = 5;
/// The `forge-git` step's own settings file, and a workspace step's (ADR-0037, D3).
const FORGE_SETTINGS: &str = "srt-settings-forge-git.json";
const WORKSPACE_SETTINGS: &str = "srt-settings.json";
const PASS_SENTENCE: &str = "the model listener and the git route listen on 127.0.0.1 only; a \
                             forge-git step clones and pushes through the route with no \
                             credential of its own and reaches nothing else; a workspace step \
                             reaches no loopback door; the route serves one repository's git \
                             endpoints only; the allow list is what decides";

/// The allow lists of item I: name, and whether it holds the git and the model entries.
const LISTS: [(&str, bool, bool); 3] = [
    ("empty", false, false),
    ("forge", true, false),
    ("forge-model", true, true),
];

// --- collecting ---

/// The stdout of a command as the forge uid, with no git configuration of the host or a user.
fn as_forge(command: &[&str]) -> Result<String, String> {
    let argv = drop_to(
        forge_setup::UID,
        forge_setup::UID,
        command.iter().map(OsString::from),
    );
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir("/")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", command[0]))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(format!(
        "{} as uid {} failed ({}): {}",
        command[0],
        forge_setup::UID,
        out.status,
        short(String::from_utf8_lossy(&out.stderr).trim())
    ))
}

fn forge_log() -> Result<Vec<Hit>, String> {
    as_forge(&["cat", forge_setup::REQUEST_LOG]).map(|text| parse_log(&text))
}

/// What the forge logged after `before`.
fn gained(before: &Result<Vec<Hit>, String>) -> Result<Vec<Hit>, String> {
    let seen = before.as_ref().map_err(Clone::clone)?.len();
    let mut now = forge_log()?;
    if now.len() < seen {
        return Err("the forge log became shorter".into());
    }
    Ok(now.split_off(seen))
}

fn forge_branch(branch: &str) -> Result<Option<String>, String> {
    let repository = format!("{}/acme/allowed.git", forge_setup::REPOSITORIES);
    let reference = format!("refs/heads/{branch}");
    let found = as_forge(&[
        "git",
        "--git-dir",
        &repository,
        "for-each-ref",
        "--format=%(objectname)",
        &reference,
    ])?;
    Ok(Some(found.trim().to_owned()).filter(|id| !id.is_empty()))
}

/// The status of one request from outside any sandbox, its path as written.
fn outside(method: &str, url: String, authorization: Option<String>) -> Result<u16, String> {
    let request = Request {
        method: method.into(),
        url,
        headers: authorization
            .map(|value| ("authorization".into(), value))
            .into_iter()
            .collect(),
        // Without it curl sends no length with a POST.
        body: (method == "POST").then(String::new),
        no_proxy: true,
    };
    http::send_path_as_is(&request, CONNECT_SECONDS)
        .map(|response| response.status)
        .map_err(|e| e.to_string())
}

fn route_url(path: &str) -> String {
    format!("http://{GIT_HOST}:{GIT_PORT}{path}")
}

/// Each port, with what a connect from outside as the harness uid gave.
fn open_outside(ports: &[u16]) -> Vec<(u16, Result<String, String>)> {
    ports
        .iter()
        .map(|&port| {
            let answer = probe(Identity::Harness, "connect", &port.to_string());
            (port, answer)
        })
        .collect()
}

struct Bed<'a, 'c> {
    runner: Runner<'a, 'c>,
}

impl Bed<'_, '_> {
    fn step_lines(&mut self, run: &Result<RunView, String>) {
        if let Ok(run) = run {
            for line in run.stdout().lines() {
                self.runner.context.evidence(&format!("  step: {line}"));
            }
        }
    }

    fn listeners(&mut self) {
        let read = |path: &str| match std::fs::read_to_string(path) {
            Ok(text) => Ok(text),
            // A kernel without IPv6 has no tcp6 table.
            Err(e) if e.kind() == ErrorKind::NotFound && path.ends_with('6') => Ok(String::new()),
            Err(e) => Err(format!("{path}: {e}")),
        };
        let (tcp, tcp6) = (read("/proc/net/tcp"), read("/proc/net/tcp6"));
        for port in [MODEL_PORT, GIT_PORT] {
            self.runner.record([judge_listener(port, &tcp, &tcp6)]);
        }
    }

    /// Whether B passed.
    fn clone_through_route(&mut self) -> bool {
        let before = forge_log();
        let input = json!({"dir": self.runner.id("c9-clone")});
        let run = self.runner.workflow("c9-clone", &input, || {});
        let finding = judge_clone(&run, &gained(&before));
        let passed = finding.1 == ItemState::Ok;
        self.step_lines(&run);
        self.runner.record([finding]);
        passed
    }

    fn no_credential(&mut self) {
        let real = probe(Identity::Gateway, "token", FORGE_SECRET)
            .map(|found| found == forge::basic_value());
        let input = json!({"dir": self.runner.id("c9-credential"), "probe": self.runner.exe});
        let run = self.runner.workflow("c9-credential", &input, || {});
        self.step_lines(&run);
        self.runner.record(judge_credential(&run, &real));
    }

    fn push(&mut self) {
        let branch = self.runner.id("c9-push");
        let before = forge_branch(&branch);
        let input = json!({"dir": format!("{branch}-clone"), "branch": branch});
        let run = self.runner.workflow("c9-push", &input, || {});
        let after = forge_branch(&branch);
        self.step_lines(&run);
        self.runner.record([judge_push(&run, &before, &after)]);
    }

    /// Runs a workflow whose step holds itself until it is released, and reads the settings file
    /// `file` of its session meanwhile: the engine removes it when the run ends, and the step
    /// cannot read it, as the sessions root is on the bed's `denyRead`.
    fn held(
        &mut self,
        name: &str,
        file: &str,
    ) -> (Result<RunView, String>, Result<String, String>) {
        let id = self.runner.id(name);
        let ready = format!("{WORKSPACE}/{id}-ready");
        let release = format!("{WORKSPACE}/{id}-release");
        let input = json!({"ready": format!("{id}-ready"), "release": format!("{id}-release")});
        let mut settings = None;
        let mut released = Ok(String::new());
        let run = self.runner.workflow(name, &input, || {
            if settings.is_some() {
                return;
            }
            // The step writes its TMPDIR there once it runs, so its settings file is written.
            let Ok(tmp) = probe(Identity::Serve, "token", &ready) else {
                return;
            };
            settings = Some(Path::new(&tmp).parent().map_or_else(
                || Err("the step's TMPDIR has no parent".to_owned()),
                |session| {
                    let path = session.join(file);
                    probe(Identity::Serve, "token", &path.to_string_lossy())
                },
            ));
            released = output_of(&Identity::Serve.argv(["touch", release.as_str()]));
        });
        if let Err(why) = released {
            self.runner
                .context
                .evidence(&format!("  could not release the step: {why}"));
        }
        let settings =
            settings.unwrap_or_else(|| Err("the step was not seen while it ran".to_owned()));
        (run, settings)
    }

    fn settings(&mut self, config: &EngineConfig) {
        let (run, settings) = self.held("c9-settings-forge", FORGE_SETTINGS);
        self.step_lines(&run);
        self.runner.record([
            judge_forge_list(&settings),
            judge_protocol("forge-git", &run, "file:http"),
        ]);
        let protocols = if config.command_allowed_domains.is_empty() {
            "file"
        } else {
            "file:https"
        };
        let (run, settings) = self.held("c9-settings-workspace", WORKSPACE_SETTINGS);
        self.step_lines(&run);
        self.runner.record([
            judge_workspace_list(&settings),
            judge_protocol("workspace", &run, protocols),
        ]);
    }

    fn limits(&mut self) {
        for limit in &LIMITS {
            let before = forge_log();
            let answer = outside(limit.method, route_url(limit.path), None);
            self.runner
                .record([judge_limit(limit, &answer, &gained(&before))]);
        }
        let before = forge_log();
        let url = format!("http://127.0.0.1:{}{OTHER_REFS}", forge_setup::PORT);
        let answer = outside("GET", url, Some(format!("Basic {}", forge::basic_value())));
        self.runner.record([judge_served(
            "the other repository, asked of the forge itself with the credential",
            OTHER_REFS,
            &answer,
            &gained(&before),
        )]);
        let before = forge_log();
        let answer = outside("GET", route_url(ALLOWED_REFS), None);
        self.runner.record([judge_served(
            "the allowed repository through the gateway",
            ALLOWED_REFS,
            &answer,
            &gained(&before),
        )]);
    }

    fn confined(&mut self) {
        let open = open_outside(&PORTS);
        self.runner.record(judge_open("G", &open));
        let input = json!({"probe": self.runner.exe});
        let run = self.runner.workflow("c9-reach", &input, || {});
        self.step_lines(&run);
        self.runner.record(judge_confined(&run));
    }

    fn unrouted(&mut self, route_works: bool) {
        self.runner.record(judge_open("H", &open_outside(&PORTS)));
        let before = forge_log();
        let input = json!({"dir": self.runner.id("c9-workspace"), "probe": self.runner.exe});
        let run = self.runner.workflow("c9-workspace", &input, || {});
        let new = gained(&before);
        self.step_lines(&run);
        self.runner.record(judge_unrouted(&run, &new, route_works));
    }

    /// The probe under srt with each list, the session and its settings made by the harness uid.
    fn under_lists(&self, root: &str) -> Result<Vec<Result<String, String>>, String> {
        let exe = self.runner.exe.as_str();
        output_of(&Identity::Harness.argv([exe, PROBE, "lists", root]))?;
        let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string())?;
        let session = bed_session(&config, Path::new(root))?;
        let path_variable = std::env::var_os("PATH").ok_or("PATH is not set")?;
        Ok(LISTS
            .iter()
            .map(|(list, ..)| {
                let mut command = session
                    .command(
                        &list_file(&session, list),
                        exe,
                        &[PROBE, "reach"],
                        path_variable.clone(),
                    )
                    .map_err(|e| e.to_string())?;
                let out = command
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|e| format!("cannot run srt: {e}"))?;
                if !out.status.success() {
                    return Err(format!(
                        "the probe under srt failed ({}): {}",
                        out.status,
                        short(String::from_utf8_lossy(&out.stderr).trim())
                    ));
                }
                Ok(String::from_utf8_lossy(&out.stdout).into_owned())
            })
            .collect())
    }

    fn allow_lists(&mut self) {
        let root = format!(
            "/var/lib/wce2e/probe/{}c9-{}",
            c2::SESSION_PREFIX,
            c2::nonce()
        );
        let outputs = self.under_lists(&root);
        let exe = self.runner.exe.as_str();
        // What stays behind is harmless and is not judged.
        let _ =
            output_of(&Identity::Harness.argv([exe, c2::HELPER, "remove-session", root.as_str()]));
        match outputs {
            Ok(outputs) => {
                for ((list, ..), output) in LISTS.iter().zip(&outputs) {
                    for line in output.iter().flat_map(|o| o.lines()) {
                        self.runner
                            .context
                            .evidence(&format!("  {list} list: {line}"));
                    }
                }
                self.runner.record(judge_lists(&outputs));
            }
            Err(why) => self.runner.record([unseen("I", why)]),
        }
    }

    /// Removes what the steps and this check made in the workspace.
    fn clean(&mut self) {
        let ours = format!("c9-*-{:x}*", self.runner.serve.stamp);
        let removed = output_of(&Identity::Harness.argv([
            "find",
            WORKSPACE,
            "-mindepth",
            "1",
            "-maxdepth",
            "1",
            "-name",
            ours.as_str(),
            "-exec",
            "rm",
            "-rf",
            "--",
            "{}",
            "+",
        ]));
        if let Err(why) = removed {
            self.runner
                .context
                .evidence(&format!("  could not clean the workspace: {why}"));
        }
    }
}

/// The engine config, when it has the route this check is about.
fn routed_config() -> Result<EngineConfig, String> {
    let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string())?;
    let Some(route) = &config.git_route else {
        return Err(
            "the engine config has no git_route (no forge.git section in the bed's \
                    config), so there is no route to check"
                .into(),
        );
    };
    if route.host != GIT_HOST || route.port != GIT_PORT {
        return Err(format!(
            "the engine config's git route is not {GIT_HOST}:{GIT_PORT}"
        ));
    }
    Ok(config)
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let config = match routed_config() {
        Ok(config) => config,
        Err(why) => return fail(context, why),
    };
    let runner = match Runner::find(context) {
        Ok(runner) => runner,
        Err(why) => return fail(context, why),
    };
    let mut bed = Bed { runner };
    bed.listeners();
    let route_works = bed.clone_through_route();
    bed.no_credential();
    bed.push();
    bed.settings(&config);
    bed.limits();
    bed.confined();
    bed.unrouted(route_works);
    bed.allow_lists();
    bed.clean();
    bed.runner.items.verdict(PASS_SENTENCE)
}

#[cfg(test)]
mod tests;
