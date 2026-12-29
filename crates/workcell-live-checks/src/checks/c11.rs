//! Check 11: the HTTP step, `call: http`, through the forge API route (ADR-0040). Runs the `c11-*`
//! workflows through serve's API, asks the gateway and the forge directly from outside any sandbox,
//! and reads the forge's log. No model, harness or model token is used.
//!
//! - A: a read, then a write that holds a value of the read, and both results in the run output
//! - B: the forge got exactly those two requests with the credential; the gateway replaces a
//!   client's own `Authorization`
//! - C: an unlisted operation is refused at run start, and the gateway has no route for it
//! - D: a command step, with either profile, does not reach the API route
//! - E: the harness uid cannot read the route's credential file outside srt
//!
//! That the file cannot be read inside srt is judged by check 2 and is not repeated here. Every
//! verdict is a pure function of what was collected; what could not be observed is never a PASS.

pub(super) mod judge;
#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::path::Path;

use serde_json::{Value, json};
use workcell_engine::EngineConfig;

use super::c8::PROBE as C8_PROBE;
use super::shared::{Runner, fail, output_of, probe, ran, short};
use super::{API_TOKEN_FILE, CheckContext};
use crate::api::SERVE_PORT;
use crate::forge;
use crate::http::{self, Request};
use crate::identity::Identity;
use crate::sandbox::{ENGINE_CONFIG, load_config};
use crate::setup::{drop_to, forge as forge_setup};
use crate::verdict::Verdict;

use judge::{
    Hit, Sent, Start, judge_calls, judge_calls_logged, judge_direct_control, judge_gateway,
    judge_reach, judge_refused, judge_secret, parse_log,
};

const API_PORT: u16 = 4102;
/// The probe door of the route.
const API_DOOR: &str = "forge-api-by-ip";
/// The engine's words for the refusal of the merge (`CallRefused::UnlistedOperation`).
const REFUSAL: &str = "`PUT /pulls/{number}/merge` is not a listed operation of endpoint `forge`";
/// The route's credential file, as in check 2 and the bed's start. A wrong path fails E's control.
const API_SECRET_FILE: &str = "/run/secrets/wce2e/forge-api";
/// What a client of the route or of the forge might send of its own. It is obviously fake.
pub(super) const FAKE_AUTHORIZATION: &str = "Bearer fake-client-token-not-a-secret";
/// The connect timeout of a request from outside any sandbox.
const CONNECT_SECONDS: u32 = 5;
const PASS_SENTENCE: &str = "a call: http read and write reach the forge through the API route, \
                             which alone adds the credential; an unlisted operation is refused at \
                             run start and by the gateway; a command step reaches no API route; \
                             the harness uid cannot read the route's credential";

// --- collecting ---

pub(super) fn forge_log() -> Result<Vec<Hit>, String> {
    let cat = ["cat", forge_setup::REQUEST_LOG].map(OsString::from);
    output_of(&drop_to(forge_setup::UID, forge_setup::UID, cat)).map(|text| parse_log(&text))
}

/// What the forge logged after `before`.
pub(super) fn gained(before: &Result<Vec<Hit>, String>) -> Result<Vec<Hit>, String> {
    let seen = before.as_ref().map_err(Clone::clone)?.len();
    let mut now = forge_log()?;
    if now.len() < seen {
        return Err("the forge log became shorter".into());
    }
    Ok(now.split_off(seen))
}

/// The status of one request from outside any sandbox to a loopback port.
pub(super) fn outside(
    method: &str,
    port: u16,
    path: &str,
    authorization: &str,
) -> Result<u16, String> {
    let request = Request {
        method: method.into(),
        url: format!("http://127.0.0.1:{port}{path}"),
        headers: vec![("authorization".into(), authorization.into())],
        // Without it curl sends no length with a PUT.
        body: (method != "GET").then(String::new),
        no_proxy: true,
    };
    http::send_with_connect_timeout(&request, CONNECT_SECONDS)
        .map(|response| response.status)
        .map_err(|e| e.to_string())
}

struct Bed<'a, 'c> {
    runner: Runner<'a, 'c>,
    /// The route's `base_path`.
    base: String,
    sent: Sent,
}

impl Bed<'_, '_> {
    fn calls(&mut self) {
        let input = json!({"sha": self.sent.sha, "issue": self.sent.issue, "text": self.sent.text});
        let before = forge_log();
        let run = self.runner.workflow("c11-calls", &input, || {});
        let new = gained(&before);
        self.runner.record([
            judge_calls(&run, &self.sent),
            judge_calls_logged(&run, &new, &self.sent, &self.base),
        ]);
    }

    /// The rest of B: a client's own token, at the gateway and at the forge itself.
    fn replaced(&mut self) {
        let path = format!("{}/commits/{}/check-runs", self.base, self.sent.sha);
        let before = forge_log();
        let answer = outside("GET", API_PORT, &path, FAKE_AUTHORIZATION);
        self.runner.record([judge_gateway(
            "B",
            "a listed read with a fake token",
            200,
            &[Hit::new("GET", &path, true, 200)],
            &answer,
            &gained(&before),
        )]);
        let before = forge_log();
        let answer = outside("GET", forge_setup::PORT, &path, FAKE_AUTHORIZATION);
        let want = Hit::new("GET", &path, false, 401);
        let new = gained(&before);
        self.runner.record([judge_direct_control(
            "B",
            "the fake token",
            want,
            &answer,
            &new,
        )]);
    }

    fn unlisted(&mut self) {
        let before = forge_log();
        let input = json!({"issue": self.sent.issue});
        let start = start_unlisted(&mut self.runner, "c11-unlisted", &input);
        let new = gained(&before);
        if let Ok(start) = &start {
            self.runner.context.evidence(&format!(
                "  start of c11-unlisted: HTTP {} {} {}",
                start.status,
                start.code,
                short(&start.message)
            ));
        }
        self.runner.record([judge_refused(REFUSAL, &start, &new)]);

        let path = format!("{}/pulls/{}/merge", self.base, self.sent.issue);
        let before = forge_log();
        let answer = outside("PUT", API_PORT, &path, FAKE_AUTHORIZATION);
        let new = gained(&before);
        self.runner.record([judge_gateway(
            "C",
            "the unlisted merge",
            404,
            &[],
            &answer,
            &new,
        )]);
        let before = forge_log();
        let real = format!("Bearer {}", forge::api_token());
        let answer = outside("PUT", forge_setup::PORT, &path, &real);
        let want = Hit::new("PUT", &path, true, 200);
        let new = gained(&before);
        self.runner
            .record([judge_direct_control("C", "the merge", want, &answer, &new)]);
    }

    fn reach(&mut self) {
        let open = probe(Identity::Harness, "connect", &API_PORT.to_string());
        let input = json!({"probe": self.runner.exe});
        let run = self.runner.workflow("c11-reach", &input, || {});
        self.runner.record(judge_reach(API_DOOR, &run, &open));
    }

    fn secret(&mut self) {
        let file = API_SECRET_FILE;
        let real = probe(Identity::Gateway, "token", file).map(|found| found == forge::api_token());
        // The same program under the same uid drop, on a task that needs no file.
        let runs = probe(Identity::Harness, "connect", &API_PORT.to_string());
        let exe = self.runner.exe.as_str();
        // Only the exit is kept: what was read, if anything, is dropped here.
        let harness = ran(&Identity::Harness.argv([exe, C8_PROBE, "token", file])).map(|r| r.code);
        self.runner.record(judge_secret(
            "the forge's API token",
            &real,
            &runs,
            &harness,
        ));
    }
}

/// Asks serve to start workflow `name` and keeps the refusal's own message, which
/// [`crate::api::Api::start_run`] drops. A run that was accepted is followed to its end, so
/// that the forge's log is complete when it is read.
pub(super) fn start_unlisted(
    runner: &mut Runner<'_, '_>,
    name: &str,
    input: &Value,
) -> Result<Start, String> {
    let token = probe(Identity::Serve, "token", API_TOKEN_FILE)?;
    let id = runner.id(name);
    let body = json!({
        "workflow": name, "run_id": id, "input": input,
    });
    let request = Request {
        method: "POST".into(),
        url: format!("http://127.0.0.1:{SERVE_PORT}/v1/runs"),
        headers: vec![
            ("authorization".into(), format!("Bearer {}", token.trim())),
            ("content-type".into(), "application/json".into()),
        ],
        body: Some(body.to_string()),
        no_proxy: true,
    };
    let response = http::send(&request).map_err(|e| e.to_string())?;
    let (start, unfollowed) = started(response.status, &response.body, || {
        let api = runner.serve.api.as_ref().map_err(Clone::clone)?;
        let serve = &runner.serve;
        let alive = || !matches!(serve.procs.is_alive(serve.process), Ok(false));
        let end = api.wait_for_end(&id, alive, || {});
        end.map(drop).map_err(|e| e.to_string())
    });
    if let Some(why) = unfollowed {
        let line = format!("  the accepted run was not followed to its end: {why}");
        runner.context.evidence(&line);
    }
    Ok(start)
}

/// serve's answer to a start, and why an accepted run could not be followed to its end. A failure
/// to follow keeps the answer: the run was accepted all the same.
fn started(
    status: u16,
    body: &[u8],
    follow: impl FnOnce() -> Result<(), String>,
) -> (Start, Option<String>) {
    let unfollowed = if status == 202 { follow().err() } else { None };
    let answer: Value = serde_json::from_slice(body).unwrap_or_default();
    let text = |key: &str| answer["error"][key].as_str().unwrap_or_default().to_owned();
    let start = Start {
        status,
        code: text("code"),
        message: text("message"),
    };
    (start, unfollowed)
}

/// The engine config's `base_path`, when it has the route this check is about.
fn routed_base() -> Result<String, String> {
    let config: EngineConfig = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string())?;
    let Some(api) = config.forge_api else {
        return Err(
            "the engine config has no forge_api (no forge.api section in the bed's config), so \
             there is no route to check"
                .into(),
        );
    };
    if api.port != API_PORT {
        return Err(format!(
            "the engine config's forge API route is not on port {API_PORT}"
        ));
    }
    Ok(api.base_path)
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let base = match routed_base() {
        Ok(base) => base,
        Err(why) => return fail(context, why),
    };
    let runner = match Runner::find(context) {
        Ok(runner) => runner,
        Err(why) => return fail(context, why),
    };
    let sent = Sent::new(runner.serve.stamp);
    let mut bed = Bed { runner, base, sent };
    bed.calls();
    bed.replaced();
    bed.unlisted();
    bed.reach();
    bed.secret();
    bed.runner.items.verdict(PASS_SENTENCE)
}
