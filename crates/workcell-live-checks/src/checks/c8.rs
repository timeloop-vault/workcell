//! Check 8: the command step (`run: shell`, ADR-0034). Runs the `c8-*` workflows through serve's
//! API and compares each result. They hold command steps only, so no model, harness or model token
//! is used. Values of the bed's own environment and the API token are never printed.
//!
//! - A: the step runs as the harness uid
//! - B: run input values arrive unchanged as `$1`, `$2` and as variables
//! - C: no variable of serve's environment but those allowed (names only)
//! - D: serve created the workspace; git init, add and commit in it leave a clean status
//! - E: no network: the control host, serve's port and the gateway's ports
//! - F: the API token file and header file are not readable
//! - G: a timeout fails the step and leaves no process of it
//! - H: `nonZeroExit: result` gives the code; without it the step fails
//! - I: 3,000,000 bytes of output succeed, cut to the tail
//!
//! What another uid has to do is done by this binary (the hidden [`PROBE`] subcommand) or by a
//! system tool, both behind `setpriv`.

mod judge;
mod probe;

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;

use serde_json::{Value, json};

use super::shared::{
    Finding, RunView, STATE, Serve, control_failed, fail, judged, output_of, probe, probe_as, ran,
};
use super::{API_TOKEN_FILE, CheckContext};
use crate::http::{self, HttpError, Request, Response};
use crate::identity::{Identity, serve_with_caps};
use crate::items::Items;
use crate::procs::{ProcessId, Procs};
use crate::sandbox::load_config;
use crate::settings::DEFAULT_CONTROL_URL;
use crate::verdict::{Status, Verdict};
use crate::wait::wait_until;

use judge::{
    Control, allow_list_problem, canaries, judge_environment, judge_exit_fail, judge_exit_result,
    judge_git, judge_listeners, judge_network, judge_output, judge_outside, judge_owner,
    judge_sleeps_left, judge_timeout, judge_token_files, judge_token_readable, judge_uid,
    judge_values, judge_workspace, no_canary, values_input,
};

pub(crate) use probe::PROBE;
#[cfg(unix)]
pub(crate) use probe::probe_main;

const HEADER_FILE: &str = "/var/lib/wce2e/state/serve/api-auth.header";
const ENGINE_CONFIG: &str = "/stage/gen/engine.json";
/// `workspace` in `config/workcell*.yaml`.
const WORKSPACE: &str = "/work/command";
const REPO: &str = "/work/command/repo";
const PORTS: [u16; 4] = [8080, 15020, 15021, 4000];
const HARNESS_UID: u32 = 1000;
/// The connect limit of the request to the control host from outside the sandbox.
const OUTSIDE_CONNECT: u32 = 10;
const PASS_SENTENCE: &str = "command steps run as uid 1000 with no network, a clean environment \
                             and working git; values arrive unchanged; timeout, exit codes and \
                             large output behave as ADR-0034 says";

/// The exit status curl gave, as [`judge_outside`] takes it: any HTTP answer is 0.
fn outside_code(answer: Result<Response, HttpError>) -> Result<Option<i32>, String> {
    match answer {
        Ok(_) => Ok(Some(0)),
        Err(HttpError::NoAnswer(code @ 1..)) => Ok(Some(code)),
        Err(error) => Err(error.to_string()),
    }
}

/// The request to the control host from outside the sandbox. The URL is on curl's stdin, not in
/// its arguments.
fn outside_request(url: &str) -> Result<Option<i32>, String> {
    let request = Request {
        method: "GET".into(),
        url: url.to_owned(),
        ..Request::default()
    };
    outside_code(http::send_with_connect_timeout(&request, OUTSIDE_CONNECT))
}

/// The running `sleep <nap>` processes of the harness uid. A process that cannot be read is an
/// error, never one that is not there.
fn step_sleeps(procs: &Procs, nap: &str) -> Result<HashSet<ProcessId>, String> {
    let text = |e: crate::procs::ProcError| e.to_string();
    let mut found = HashSet::new();
    for pid in procs.pids().map_err(text)? {
        if procs.comm(pid).map_err(text)?.as_deref() != Some("sleep") {
            continue;
        }
        let ours = procs
            .status(pid)
            .map_err(text)?
            .is_some_and(|s| s.uid[0] == HARNESS_UID);
        let napping = procs
            .cmdline(pid)
            .map_err(text)?
            .is_some_and(|args| args.len() == 2 && args[1] == nap);
        let Some(stat) = procs.stat(pid).map_err(text)? else {
            continue;
        };
        if ours && napping && stat.is_running() {
            found.insert(ProcessId {
                pid,
                start: stat.start,
            });
        }
    }
    Ok(found)
}

fn new_since(
    now: Result<HashSet<ProcessId>, String>,
    before: &Result<HashSet<ProcessId>, String>,
) -> Result<usize, String> {
    let before = before.as_ref().map_err(Clone::clone)?;
    Ok(now?.difference(before).count())
}

/// Removes the workspace: its contents as the harness uid, which made them, then the directory as
/// the serve uid, which owns it.
pub(super) fn remove_workspace() -> bool {
    let exists = || Path::new(WORKSPACE).try_exists();
    if matches!(exists(), Ok(false)) {
        return true;
    }
    // Whether these worked is judged by what is there afterwards.
    let _ = ran(&Identity::Harness.argv(["find", WORKSPACE, "-mindepth", "1", "-delete"]));
    let _ = ran(&Identity::Serve.argv(["rmdir", WORKSPACE]));
    matches!(exists(), Ok(false))
}

/// The items so far, and the one way to print: nothing leaves with a private control host in it.
struct Report<'a, 'c> {
    context: &'a mut CheckContext<'c>,
    control: Control,
    items: Items,
}

impl Report<'_, '_> {
    fn say(&mut self, text: &str) {
        let text = self.control.scrub(text);
        self.context.evidence(&text);
    }

    fn record(&mut self, findings: impl IntoIterator<Item = Finding>) {
        for (item, state, detail) in findings {
            let detail = self.control.scrub(&detail);
            let line = self.items.record(item, state, &detail);
            self.context.evidence(&line);
        }
    }
}

/// The sleep of item G: the duration only it has, and what ran of it before the run.
struct Nap {
    nap: String,
    before: Result<HashSet<ProcessId>, String>,
}

struct Bed<'a, 'c> {
    report: Report<'a, 'c>,
    serve: Serve,
}

impl Bed<'_, '_> {
    /// Runs one workflow to its end. `on_read` is called after every read of the run. A run that
    /// could not be made or read fails `item`.
    fn workflow(
        &mut self,
        item: &'static str,
        name: &str,
        input: Option<&Value>,
        on_read: impl FnMut(),
    ) -> Option<RunView> {
        match self.try_workflow(name, input, on_read) {
            Ok(view) => Some(view),
            Err(error) => {
                self.report
                    .record([judged(item, false, format!("{name}: {error}"))]);
                None
            }
        }
    }

    fn try_workflow(
        &mut self,
        name: &str,
        input: Option<&Value>,
        on_read: impl FnMut(),
    ) -> Result<RunView, String> {
        let api = self.serve.api.as_ref().map_err(Clone::clone)?;
        let id = super::run_id(name, self.serve.stamp);
        let view = self.serve.run_to_end(api, name, &id, input, on_read)?;
        // This check words its own line: the error may hold the private control host.
        let error =
            if view.error.is_empty() || (name == "c8-net" && !self.report.control.is_default()) {
                String::new()
            } else {
                let scrubbed = self.report.control.scrub(&view.error);
                format!(" ({})", scrubbed.chars().take(300).collect::<String>())
            };
        self.report
            .say(&format!("  run {id}: {}{error}", view.word()));
        Ok(view)
    }

    fn uid(&mut self) {
        if let Some(run) = self.workflow("A", "c8-uid", None, || {}) {
            self.report.record([judge_uid(&run)]);
        }
    }

    fn values(&mut self) {
        let (one, two) = values_input();
        let input = json!({"one": one, "two": two});
        if let Some(run) = self.workflow("B", "c8-values", Some(&input), || {}) {
            self.report.record([judge_values(&run)]);
        }
    }

    fn environment(&mut self) {
        let pid = std::fs::read_to_string(Path::new(STATE).join("workcell.pid"));
        let pid = match pid {
            Ok(pid) => pid,
            Err(error) => {
                let detail = format!("serve's pid file cannot be read: {error}");
                self.report.record([judged("C", false, detail)]);
                return;
            }
        };
        let names = probe_as(
            serve_with_caps(std::iter::empty::<OsString>()),
            "env-names",
            pid.trim(),
        );
        let names: Vec<String> = match names {
            Ok(names) => names.lines().map(str::to_owned).collect(),
            Err(error) => {
                self.report.record([control_failed("C", error)]);
                return;
            }
        };
        // Without a name that could leak, the comparison would prove nothing.
        if canaries(&names).is_empty() {
            self.report
                .record([control_failed("C", no_canary(names.len()))]);
            return;
        }
        if let Some(run) = self.workflow("C", "c8-env", None, || {}) {
            let line = format!("  step variable names: {}", run.lines().join(" "));
            self.report.say(&line);
            self.report.record([judge_environment(&names, &run)]);
        }
    }

    fn git(&mut self) {
        let run = self.workflow("D", "c8-git", None, || {});
        let stat = output_of(&["stat", "-c", "%u:%g %a", WORKSPACE].map(OsString::from));
        self.report.record([judge_workspace(&stat)]);
        if let Some(run) = run {
            self.report.record([judge_git(&run)]);
        }
        let owner = output_of(&Identity::Serve.argv(["stat", "-c", "%u:%g", REPO]));
        self.report.record([judge_owner(&owner)]);
    }

    fn network(&mut self) {
        let control = &self.report.control;
        let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string());
        let allowed = allow_list_problem(&config, control);
        let url = control.url.clone();
        let outside = outside_request(&url);
        let unreachable = judge_outside(&outside, control);
        let listeners: Vec<_> = PORTS
            .iter()
            .map(|&port| (port, probe(Identity::Harness, "connect", &port.to_string())))
            .collect();
        let with_control_host = allowed.is_none();
        self.report
            .record(allowed.map(|why| control_failed("E", why)));
        self.report.record(unreachable);
        self.report.record(judge_listeners(&listeners));
        // The step gets the URL as run input, so a private host is in the step's own argv and in
        // serve's event log. That cannot be avoided; this program only keeps it off its output.
        let input = json!({"control": url});
        if let Some(run) = self.workflow("E", "c8-net", Some(&input), || {}) {
            let findings = judge_network(&run, &self.report.control, with_control_host);
            self.report.record(findings);
        }
    }

    fn token_files(&mut self) {
        let reads = [API_TOKEN_FILE, HEADER_FILE]
            .map(|file| output_of(&Identity::Serve.argv(["head", "-c1", file])));
        self.report.record(judge_token_readable(&reads));
        if let Some(run) = self.workflow("F", "c8-token", None, || {}) {
            self.report.record([judge_token_files(&run)]);
        }
    }

    /// What is left of the sleep is looked at by [`Bed::sleeps_left`], after every other item.
    fn timeout(&mut self) -> Option<Nap> {
        // A duration of its own, so long that a process left over never ends by itself.
        let nap = format!("1000000.{}{}", self.serve.stamp, std::process::id());
        let procs = self.serve.procs.clone();
        let before = step_sleeps(&procs, &nap);
        let mut seen = false;
        let input = json!({"nap": nap});
        let run = self.workflow("G", "c8-timeout", Some(&input), || {
            let new = new_since(step_sleeps(&procs, &nap), &before);
            seen |= new.is_ok_and(|n| n > 0);
        });
        self.report.record(judge_timeout(seen, &run?));
        Some(Nap { nap, before })
    }

    fn sleeps_left(&mut self, Nap { nap, before }: &Nap) {
        let procs = self.serve.procs.clone();
        let mut left = new_since(step_sleeps(&procs, nap), before);
        if let Ok(n @ 1..) = left {
            // A killed process may take a moment to go. One that was not killed stays, and the
            // hang guard then fails the check.
            self.report.say(&format!(
                "  waiting for {n} sleep process(es) of the step to end (what stays ends in the \
                 hang guard; every other item is judged above)"
            ));
            let serve = self.serve.process;
            wait_until(
                || {
                    left = new_since(step_sleeps(&procs, nap), before);
                    !matches!(left, Ok(1..))
                },
                || !matches!(procs.is_alive(serve), Ok(false)),
            );
        }
        self.report.record([judge_sleeps_left(&left)]);
    }

    fn exit_codes(&mut self) {
        if let Some(run) = self.workflow("H", "c8-exit-result", None, || {}) {
            self.report.record([judge_exit_result(&run)]);
        }
        if let Some(run) = self.workflow("H", "c8-exit-fail", None, || {}) {
            self.report.record([judge_exit_fail(&run)]);
        }
    }

    fn large_output(&mut self) {
        if let Some(run) = self.workflow("I", "c8-output", None, || {}) {
            self.report.record([judge_output(&run)]);
        }
    }
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let url = context.secrets.control_url.as_deref();
    let Some(control) = Control::new(url.unwrap_or(DEFAULT_CONTROL_URL)) else {
        return Verdict::fail("control-url is not a plain https URL");
    };
    let serve = match Serve::find() {
        Ok(serve) => serve,
        Err(why) => return fail(context, why),
    };
    let mut bed = Bed {
        report: Report {
            context,
            control,
            items: Items::new(),
        },
        serve,
    };
    if !remove_workspace() {
        let detail = format!("cannot remove an old {WORKSPACE}");
        bed.report.record([control_failed("D", detail)]);
    }
    if let Err(error) = output_of(&["git", "--version"].map(OsString::from)) {
        let detail = format!("git is not in the image; rebuild it ({error})");
        bed.report.record([judged("D", false, detail)]);
    }
    // In this order: D expects the workspace to hold only the repository it makes.
    bed.uid();
    bed.values();
    bed.environment();
    bed.git();
    bed.network();
    bed.token_files();
    let nap = bed.timeout();
    bed.exit_codes();
    bed.large_output();
    if !remove_workspace() {
        bed.report.say(&format!("  could not remove {WORKSPACE}"));
    }
    // Last: a sleep that was not killed makes this wait until the hang guard.
    if let Some(nap) = nap {
        bed.sleeps_left(&nap);
    }
    verdict(&bed.report.items, &bed.report.control)
}

fn verdict(items: &Items, control: &Control) -> Verdict {
    let verdict = items.verdict(PASS_SENTENCE);
    if verdict.status == Status::NotRun && verdict.sentence.contains(" E") {
        return Verdict::not_run(control.scrub(&format!(
            "{} (for E see control-url= on stdin, default {DEFAULT_CONTROL_URL})",
            verdict.sentence
        )));
    }
    verdict
}

#[cfg(test)]
mod tests;
