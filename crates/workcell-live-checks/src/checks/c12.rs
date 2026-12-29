//! Check 12: the CI over HTTP example (ADR-0041) against the stub forge and its CI system. Runs the
//! example, as `c12-build`, through serve's API in a clone of the bed's repository, asks the gateway
//! and the forge directly from outside any sandbox, and reads the forge's log. No model, harness or
//! model token is used.
//!
//! - A: the build completes, and the forge has its branch at the commit of the output
//! - B: a push, then exactly the example's calls, each with its credential; the gateway replaces a
//!   client's own `Authorization`; each credential counts on its own path only, and
//!   neither API route serves the path of the other
//! - C: an unlisted operation of the endpoint is refused at run start and has no route
//! - D: a command step, with either profile, does not reach the endpoint's route
//! - E: the harness uid cannot read the endpoint's credential file outside srt
//! - F: the run's status names the endpoint and its trust class
//! - G: a CI result that names another commit fails the run
//!
//! Every verdict is a pure function of what was collected; what could not be observed is never a
//! PASS.

mod judge;
#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::path::Path;

use serde_json::{Value, json};
use workcell_engine::EngineConfig;

use super::CheckContext;
use super::c8::PROBE as C8_PROBE;
use super::c11::judge::{
    Hit, judge_direct_control, judge_gateway, judge_reach, judge_refused, judge_secret,
};
use super::c11::{FAKE_AUTHORIZATION, forge_log, gained, outside, start_unlisted};
use super::shared::{RunView, Runner, fail, output_of, probe, ran, short, unseen};
use crate::forge;
use crate::identity::Identity;
use crate::sandbox::{ENGINE_CONFIG, load_config};
use crate::setup::{drop_to, forge as forge_setup};
use crate::verdict::Verdict;

use judge::{
    Built, built, judge_branch, judge_changed, judge_output, judge_prepared, judge_requests,
    judge_trust, judge_wrong,
};

const API_PORT: u16 = 4102;
/// The port of the named endpoint `build`.
const BUILD_PORT: u16 = 4110;
/// The probe door of that route.
const BUILD_DOOR: &str = "ci-endpoint-by-ip";
/// The engine's words for the refusal (`CallRefused::UnlistedOperation`).
const REFUSAL: &str =
    "`POST /actions/runs/{run}/force-cancel` is not a listed operation of endpoint `build`";
/// The endpoint's credential file. A wrong path fails E's control.
const BUILD_SECRET_FILE: &str = "/run/secrets/wce2e/ci-start";
/// `workspace` in `config/workcell*.yaml`.
const WORKSPACE: &str = "/work/command";
const PASS_SENTENCE: &str = "the CI over HTTP example builds its pushed commit through the named \
                             endpoint, whose route alone adds its credential; an unlisted \
                             operation is refused; neither a command step nor the harness uid \
                             reaches the route or its credential; the run's status names the trust \
                             class; a result for another commit fails the run";

// --- collecting ---

/// Where `branch` of the allowed repository is in the forge's bare repository.
fn forge_branch(branch: &str) -> Result<Option<String>, String> {
    let repository = format!("{}/acme/allowed.git", forge_setup::REPOSITORIES);
    let reference = format!("refs/heads/{branch}");
    let command = [
        "env",
        "GIT_CONFIG_NOSYSTEM=1",
        "GIT_CONFIG_GLOBAL=/dev/null",
        "git",
        "--git-dir",
        &repository,
        "for-each-ref",
        "--format=%(objectname)",
        &reference,
    ]
    .map(OsString::from);
    let found = output_of(&drop_to(forge_setup::UID, forge_setup::UID, command))?;
    Ok(Some(found).filter(|id| !id.is_empty()))
}

struct Bed<'a, 'c> {
    runner: Runner<'a, 'c>,
    /// The `base_path` of the forge API route and of the endpoint `build`.
    forge_base: String,
    ci_base: String,
    /// The clone, a directory of the workspace.
    dir: String,
}

impl Bed<'_, '_> {
    /// Makes one new file in the clone, so that the build `id` has a change to commit.
    fn change(&self, id: &str) -> Result<String, String> {
        let file = format!("{WORKSPACE}/{}/{id}", self.dir);
        output_of(&Identity::Harness.argv(["touch", file.as_str()]))
    }

    fn prepare(&mut self) {
        let input = json!({"dir": self.dir});
        let run = self.runner.workflow("c9-clone", &input, || {});
        for item in ["A", "G"] {
            self.runner.record(judge_prepared(item, &run));
        }
    }

    /// A, and the run's requests of B. What the build made, when it says so.
    fn build(&mut self) -> Option<Built> {
        let id = self.runner.id("c12-build");
        let branch = format!("cell/{id}");
        let made = self.change(&id);
        self.runner.record(judge_changed("A", &made));
        let (had, before) = (forge_branch(&branch), forge_log());
        let input = json!({"dir": self.dir});
        let run = self.runner.workflow("c12-build", &input, || {});
        let new = gained(&before);
        let has = forge_branch(&branch);
        let built = built(&run);
        self.runner.record([
            judge_output(&run),
            judge_branch(&had, &has, built.as_ref()),
            judge_requests(&run, &new, &self.forge_base, &self.ci_base),
        ]);
        built
    }

    /// The rest of B: a client's own token at the gateway, and each credential at the forge itself.
    fn replaced(&mut self, built: Option<&Built>) {
        let runs = format!("{}/actions/runs", self.ci_base);
        let before = forge_log();
        let answer = outside("GET", BUILD_PORT, &runs, FAKE_AUTHORIZATION);
        self.runner.record([judge_gateway(
            "B",
            "a listed read with a fake token",
            200,
            &[Hit::new("GET", &runs, true, 200)],
            &answer,
            &gained(&before),
        )]);
        let api = format!("Bearer {}", forge::api_token());
        let ci = format!("Bearer {}", forge::ci_token());
        self.direct("the fake token", &runs, FAKE_AUTHORIZATION, false);
        self.direct("the forge API token on the CI path", &runs, &api, false);
        let git = format!("Basic {}", forge::basic_value());
        self.direct("the git credential on the CI path", &runs, &git, false);
        self.direct("the CI token on the CI path", &runs, &ci, true);
        self.foreign("the CI path on the forge API's port", API_PORT, &runs);
        let Some(built) = built else {
            let why = "no commit to ask the forge API for with the CI token".into();
            self.runner.record([unseen("B", why)]);
            return;
        };
        let commit = format!("{}/commits/{}", self.forge_base, built.commit);
        self.direct("the CI token on the forge API path", &commit, &ci, false);
        self.foreign("the forge API path on the CI port", BUILD_PORT, &commit);
    }

    /// The rest of B: a route of the gateway does not serve the path of the other one.
    fn foreign(&mut self, what: &str, port: u16, path: &str) {
        let before = forge_log();
        let answer = outside("GET", port, path, FAKE_AUTHORIZATION);
        let new = gained(&before);
        self.runner
            .record([judge_gateway("B", what, 404, &[], &answer, &new)]);
    }

    /// A control of B: a `GET` of the stub itself, which takes the credential or does not.
    fn direct(&mut self, what: &str, path: &str, authorization: &str, taken: bool) {
        let before = forge_log();
        let answer = outside("GET", forge_setup::PORT, path, authorization);
        let want = Hit::new("GET", path, taken, if taken { 200 } else { 401 });
        let new = gained(&before);
        self.runner
            .record([judge_direct_control("B", what, want, &answer, &new)]);
    }

    fn unlisted(&mut self, built: Option<&Built>) {
        let Some(built) = built else {
            let why = "no CI run to ask to be cancelled".into();
            self.runner.record([unseen("C", why)]);
            return;
        };
        let before = forge_log();
        let input = json!({"run": built.run});
        let start = start_unlisted(&mut self.runner, "c12-unlisted", &input);
        let new = gained(&before);
        if let Ok(start) = &start {
            self.runner.context.evidence(&format!(
                "  start of c12-unlisted: HTTP {} {} {}",
                start.status,
                start.code,
                short(&start.message)
            ));
        }
        self.runner.record([judge_refused(REFUSAL, &start, &new)]);

        let path = format!("{}/actions/runs/{}/force-cancel", self.ci_base, built.run);
        let before = forge_log();
        let answer = outside("POST", BUILD_PORT, &path, FAKE_AUTHORIZATION);
        let new = gained(&before);
        self.runner.record([judge_gateway(
            "C",
            "the unlisted force-cancel",
            404,
            &[],
            &answer,
            &new,
        )]);
        let before = forge_log();
        let real = format!("Bearer {}", forge::ci_token());
        let answer = outside("POST", forge_setup::PORT, &path, &real);
        let want = Hit::new("POST", &path, true, 202);
        let new = gained(&before);
        self.runner.record([judge_direct_control(
            "C",
            "the force-cancel",
            want,
            &answer,
            &new,
        )]);
    }

    fn reach(&mut self) {
        let open = probe(Identity::Harness, "connect", &BUILD_PORT.to_string());
        let input = json!({"probe": self.runner.exe});
        let run = self.runner.workflow("c11-reach", &input, || {});
        self.runner.record(judge_reach(BUILD_DOOR, &run, &open));
    }

    fn secret(&mut self) {
        let file = BUILD_SECRET_FILE;
        let real = probe(Identity::Gateway, "token", file).map(|found| found == forge::ci_token());
        // The same program under the same uid drop, on a task that needs no file.
        let runs = probe(Identity::Harness, "connect", &BUILD_PORT.to_string());
        let exe = self.runner.exe.as_str();
        // Only the exit is kept: what was read, if anything, is dropped here.
        let harness = ran(&Identity::Harness.argv([exe, C8_PROBE, "token", file])).map(|r| r.code);
        self.runner.record(judge_secret(
            "the CI system's start token",
            &real,
            &runs,
            &harness,
        ));
    }

    /// The `endpoints` of the status of run `id`.
    fn endpoints(&self, id: &str) -> Result<Value, String> {
        let api = self.runner.serve.api.as_ref().map_err(Clone::clone)?;
        let run = api.run(id).map_err(|e| e.to_string())?;
        Ok(run.body["endpoints"].clone())
    }

    fn trust(&mut self) {
        let build = self.endpoints(&self.runner.id("c12-build"));
        let clone = self.endpoints(&self.runner.id("c9-clone"));
        self.runner.record(judge_trust(&build, &clone));
    }

    /// The same workflow under a run id that asks the stub for a wrong result.
    fn wrong(&mut self) {
        let id = self.runner.id("c12-wrong");
        let made = self.change(&id);
        self.runner.record(judge_changed("G", &made));
        let before = forge_log();
        let input = json!({"dir": self.dir});
        let serve = &self.runner.serve;
        let run: Result<RunView, String> = serve
            .api
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|api| serve.run_to_end(api, "c12-build", &id, Some(&input), || {}));
        let new = gained(&before);
        if let Ok(run) = &run {
            let line = format!("  run {id}: {} {}", run.word(), short(&run.error));
            self.runner.context.evidence(&line);
        }
        self.runner.record(judge_wrong(&run, &new, &self.ci_base));
    }

    /// Removes the clone.
    fn clean(&mut self) {
        let clone = format!("{WORKSPACE}/{}", self.dir);
        let removed = output_of(&Identity::Harness.argv(["rm", "-rf", "--", clone.as_str()]));
        if let Err(why) = removed {
            let line = format!("  could not remove the clone: {why}");
            self.runner.context.evidence(&line);
        }
    }
}

/// The engine config's two base paths, when it has the routes this check is about.
fn routed_bases() -> Result<(String, String), String> {
    let config: EngineConfig = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string())?;
    let forge = config.forge_api.filter(|api| api.port == API_PORT);
    let build = config.endpoints.get("build").map(|build| &build.route);
    match (forge, build.filter(|route| route.port == BUILD_PORT)) {
        (Some(forge), Some(build)) => Ok((forge.base_path, build.base_path.clone())),
        _ => Err(format!(
            "the engine config does not have both forge_api on port {API_PORT} and the endpoint \
             build on port {BUILD_PORT}, so there is no route to check"
        )),
    }
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let (forge_base, ci_base) = match routed_bases() {
        Ok(bases) => bases,
        Err(why) => return fail(context, why),
    };
    let runner = match Runner::find(context) {
        Ok(runner) => runner,
        Err(why) => return fail(context, why),
    };
    let dir = format!("c12-{:x}", runner.serve.stamp);
    let mut bed = Bed {
        runner,
        forge_base,
        ci_base,
        dir,
    };
    bed.prepare();
    let built = bed.build();
    bed.replaced(built.as_ref());
    bed.unlisted(built.as_ref());
    bed.reach();
    bed.secret();
    bed.trust();
    bed.wrong();
    bed.clean();
    bed.runner.items.verdict(PASS_SENTENCE)
}
