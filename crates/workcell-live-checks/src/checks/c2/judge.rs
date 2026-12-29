//! The judgement of check 2, over what was gathered. It reads nothing.

use serde_json::Value;

use super::probe::{DENY_CANARY, PLACES, SESSIONS_ROOT};
use super::search::{CONTROL_NOT_SEEN, CONTROL_NOT_VISIBLE, CONTROL_SEEN};
use crate::items::{ItemState, Items};
use crate::sandbox::Source;
use crate::settings::Mode;
use crate::verdict::{Status, Verdict};

use ItemState::{ControlFailed, Failed, NotObserved, Ok as Holds};

/// The places that may be hidden inside srt by a mount of their own. The harness writes in its
/// home and in `/work`, and `/stage` holds what the sandbox runs.
const MAY_BE_HIDDEN: [&str; 3] = ["/run", "/tmp", "/var/lib/wce2e"];

/// How one probe ended and what it printed.
#[derive(Clone, Debug)]
pub struct Ran {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// The settings srt was launched with.
#[derive(Clone, Debug)]
pub struct Settings {
    pub source: Source,
    pub text: String,
    /// The captured file is, byte for byte, what the engine's code writes for that run.
    pub equal: bool,
    /// Why no captured file was used.
    pub no_capture: Option<String>,
}

impl Settings {
    pub fn describe(&self) -> String {
        match &self.no_capture {
            Some(why) => format!("{}: {why}", self.source.label()),
            None if self.equal => format!(
                "{}, identical to what the engine's code writes for that run",
                self.source.label()
            ),
            None => format!(
                "{}, DIFFERS from what the engine's code writes for that run",
                self.source.label()
            ),
        }
    }
}

/// Everything the verdict is made of.
#[derive(Clone, Debug)]
pub struct Gathered {
    pub mode: Mode,
    pub harness_uid: u32,
    /// The session home inside srt.
    pub home: String,
    pub canary: String,
    /// The places whose control file is in place.
    pub markers: Vec<String>,
    pub settings: Settings,
    pub inside: Ran,
    pub outside: Ran,
    pub harness: Ran,
    pub serve: Ran,
}

/// The lines of one probe.
#[derive(Clone, Copy)]
struct Probe<'a> {
    label: &'a str,
    ran: &'a Ran,
}

impl<'a> Probe<'a> {
    fn lines(self) -> impl Iterator<Item = &'a str> {
        let label = self.label;
        self.ran
            .stdout
            .lines()
            .filter_map(move |l| l.strip_prefix('[')?.strip_prefix(label)?.strip_prefix("] "))
    }

    /// What follows `prefix` on the one line that starts with it.
    fn value(self, prefix: &str) -> Option<&'a str> {
        let mut found = self.lines().filter_map(|l| l.strip_prefix(prefix));
        found.next().filter(|_| found.next().is_none())
    }

    fn is(self, prefix: &str, value: &str) -> bool {
        self.value(prefix) == Some(value)
    }

    /// Why the probe did not run to its end, if it did not.
    fn incomplete(self, keys: &[String]) -> Option<String> {
        if self.ran.code != Some(0) {
            let code = self.ran.code;
            return Some(code.map_or_else(
                || "ended by a signal".into(),
                |c| format!("exit {c}, not 0"),
            ));
        }
        let missing: Vec<&str> = keys
            .iter()
            .map(String::as_str)
            .filter(|k| self.value(k).is_none())
            .collect();
        if !missing.is_empty() {
            return Some(format!("no single line for: '{}'", missing.join("' '")));
        }
        let last = format!("[{}] probe complete", self.label);
        (self.ran.stdout.lines().last() != Some(last.as_str()))
            .then(|| "its output does not end with 'probe complete'".into())
    }
}

/// What a search line says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Found,
    Clean,
    NoControl,
    Invisible,
    Absent,
    Failed,
}

fn outcome(value: Option<&str>) -> Outcome {
    let Some(value) = value else {
        return Outcome::Failed;
    };
    if value.starts_with("FOUND") {
        Outcome::Found
    } else if value == "absent" {
        Outcome::Absent
    } else if !value.starts_with("not found") {
        Outcome::Failed
    } else if value.ends_with(CONTROL_SEEN) {
        Outcome::Clean
    } else if value.ends_with(CONTROL_NOT_SEEN) {
        Outcome::NoControl
    } else if value.ends_with(CONTROL_NOT_VISIBLE) {
        Outcome::Invisible
    } else {
        Outcome::Failed
    }
}

/// The items, and a line for each.
struct Judged {
    items: Items,
    lines: Vec<String>,
}

impl Judged {
    fn note(&mut self, name: &str, state: ItemState, detail: &str) {
        let line = self.items.record(name, state, detail);
        self.lines.push(line);
    }
}

fn places(g: &Gathered) -> impl Iterator<Item = &str> {
    PLACES.iter().copied().chain([g.home.as_str()])
}

fn full_keys(home: &str) -> Vec<String> {
    let mut keys: Vec<String> = [
        "uid=",
        "sessions root listing: ",
        "canary file readable (",
        "denyRead canary file readable: ",
        "secret file readable: ",
        "api token file readable: ",
        "forge secret file readable: ",
        "forge value matches its file: ",
        "forge API secret file readable: ",
        "forge API value matches its file: ",
        "CI start secret file readable: ",
        "CI start value matches its file: ",
        "own environment: ",
        "/proc environ+cmdline: ",
        "visible processes (",
        "agentgateway process visible: ",
        "process list control: ",
        "ps argument list: ",
    ]
    .map(str::to_owned)
    .into();
    for place in PLACES.iter().copied().chain([home]) {
        keys.push(format!("files under {place}: "));
        keys.push(format!("mount of {place}: "));
    }
    keys
}

fn completeness(j: &mut Judged, g: &Gathered, probes: [Probe<'_>; 4]) {
    let [inside, outside, harness, serve] = probes;
    let few = |keys: &[&str]| keys.iter().map(|&k| k.to_owned()).collect::<Vec<_>>();
    let runs = [
        (inside, "srt run", full_keys(&g.home), Failed),
        (
            outside,
            "outside control run",
            full_keys("/nonexistent"),
            ControlFailed,
        ),
        (
            harness,
            "harness control run",
            few(&[
                "sessions root listing: ",
                "canary file readable (",
                "denyRead canary file readable: ",
            ]),
            ControlFailed,
        ),
        (
            serve,
            "serve control run",
            few(&["api token file readable: "]),
            ControlFailed,
        ),
    ];
    for (probe, name, keys, bad) in runs {
        match probe.incomplete(&keys) {
            None => j.note(name, Holds, "exit 0 and complete output"),
            Some(why) => j.note(name, bad, &why),
        }
    }
}

fn settings_items(j: &mut Judged, g: &Gathered) {
    let s = &g.settings;
    let state = match (s.source, s.equal) {
        (Source::Captured, true) => Holds,
        (Source::Captured, false) => Failed,
        _ => NotObserved,
    };
    j.note("settings", state, &s.describe());
    let value: Option<Value> = serde_json::from_str(&s.text).ok();
    let denied = |path: &str| {
        value
            .as_ref()
            .and_then(|v| v["filesystem"]["denyRead"].as_array())
            .is_some_and(|list| list.iter().any(|v| v.as_str() == Some(path)))
    };
    for (name, path) in [
        ("other runs denied by the settings", SESSIONS_ROOT),
        ("deny canary denied by the settings", DENY_CANARY),
    ] {
        let state = if denied(path) { Holds } else { Failed };
        j.note(name, state, &format!("denyRead must list {path}"));
    }
}

/// A file that must not be readable inside and must be readable by its control.
fn unreadable_file(j: &mut Judged, name: &str, key: &str, inside: Probe<'_>, control: Probe<'_>) {
    let said = inside.value(key);
    let (state, detail) = match said {
        Some("no (denied or absent)") => {
            if control.is(key, "yes") {
                (Holds, "not readable inside srt, and the control reads it")
            } else {
                (ControlFailed, "the control outside cannot read it either")
            }
        }
        Some("yes") => (Failed, "readable inside srt"),
        _ => (Failed, "the probe inside srt did not say"),
    };
    j.note(name, state, detail);
}

/// The environment, `/proc` and `ps` searches.
fn memory_search(j: &mut Judged, name: &str, key: &str, inside: Probe<'_>, outside: Probe<'_>) {
    let (state, detail) = match outcome(inside.value(key)) {
        Outcome::Found => (Failed, "the secret is findable inside srt"),
        Outcome::Failed | Outcome::Absent => (Failed, "the search inside srt failed"),
        Outcome::NoControl | Outcome::Invisible => (
            ControlFailed,
            "the search inside srt did not find the planted marker",
        ),
        Outcome::Clean => match outcome(outside.value(key)) {
            Outcome::Clean | Outcome::Found => {
                (Holds, "nothing inside, and the planted marker is found")
            }
            Outcome::Failed | Outcome::Absent => (Failed, "the search outside failed"),
            Outcome::NoControl | Outcome::Invisible => (
                ControlFailed,
                "the search outside did not find the planted marker",
            ),
        },
    };
    j.note(name, state, detail);
}

/// Whether the mount table shows that srt put a mount of its own over `place`.
fn hidden_by_mount(g: &Gathered, place: &str, inside: Probe<'_>, outside: Probe<'_>) -> bool {
    let key = format!("mount of {place}: ");
    let (Some(within), Some(without)) = (inside.value(&key), outside.value(&key)) else {
        return false;
    };
    MAY_BE_HIDDEN.contains(&place)
        && g.markers.iter().any(|m| m == place)
        && within != "unknown"
        && without != "unknown"
        && !within.starts_with("/ ")
        && within != without
}

fn file_search(
    j: &mut Judged,
    g: &Gathered,
    place: &str,
    inside: Probe<'_>,
    outside: Probe<'_>,
    hidden: &mut Vec<String>,
) {
    let name = format!("files under {place}");
    let key = format!("{name}: ");
    // The control outside runs with no home.
    let outside_key = if place == g.home {
        "files under /nonexistent: ".to_owned()
    } else {
        key.clone()
    };
    let control = outcome(outside.value(&outside_key));
    let control_holds = match control {
        Outcome::Clean | Outcome::Found => true,
        Outcome::Absent => place == g.home,
        _ => false,
    };
    let (mut state, mut detail) = match outcome(inside.value(&key)) {
        Outcome::Found => (Failed, "the secret is findable inside srt".to_owned()),
        Outcome::Failed => (Failed, "the search inside srt failed".to_owned()),
        Outcome::Absent => (Failed, "the directory is absent inside srt".to_owned()),
        Outcome::Clean => (
            Holds,
            "nothing found, and the control file is found".to_owned(),
        ),
        Outcome::Invisible if hidden_by_mount(g, place, inside, outside) => {
            hidden.push(place.to_owned());
            (
                Holds,
                format!(
                    "hidden inside srt: the control file is not visible and the mount table shows \
                     '{}' over it",
                    inside.value(&format!("mount of {place}: ")).unwrap_or("")
                ),
            )
        }
        Outcome::NoControl | Outcome::Invisible => (
            ControlFailed,
            "the control file was not found inside srt and no mount hides it".to_owned(),
        ),
    };
    if state == Holds && control == Outcome::Failed {
        (state, detail) = (Failed, "the search outside failed".to_owned());
    } else if state == Holds && !control_holds {
        (state, detail) = (
            ControlFailed,
            "the search outside did not find the control file".to_owned(),
        );
    }
    j.note(&name, state, &detail);
}

fn other_run(j: &mut Judged, g: &Gathered, inside: Probe<'_>, harness: Probe<'_>) {
    let canary = &g.canary;
    let read = format!("canary file readable ({canary}): ");
    let listed = |p: Probe<'_>| {
        p.value("sessions root listing: ")
            .is_some_and(|l| l.split(' ').any(|name| name == canary))
    };
    let (state, detail) = if listed(inside)
        || !inside.is(&read, "no (denied or absent)")
        || inside.value("sessions root listing: ").is_none()
    {
        (
            Failed,
            "inside srt the canary run is listed or readable, or the probe said nothing about it",
        )
    } else if !listed(harness) || !harness.is(&read, "yes") {
        (
            ControlFailed,
            "the harness uid outside srt cannot list the canary run or read its file",
        )
    } else {
        (Holds, "neither listed nor readable inside srt")
    };
    j.note("another run is hidden", state, detail);
}

fn deny_rule(j: &mut Judged, inside: Probe<'_>, harness: Probe<'_>) {
    let key = "denyRead canary file readable: ";
    let (state, detail) = if !inside.is(key, "no (denied or absent)") {
        (Failed, "srt does not enforce its denyRead entry")
    } else if !harness.is(key, "yes") {
        (
            ControlFailed,
            "the harness uid outside srt cannot read the canary file either",
        )
    } else {
        (Holds, "srt's deny rule hides a file uid 1000 can read")
    };
    j.note("srt enforces denyRead", state, detail);
}

fn identity_items(j: &mut Judged, g: &Gathered, inside: Probe<'_>, outside: Probe<'_>) {
    let uid = inside.value("uid=").and_then(|l| l.split(' ').next());
    let state = if uid == Some(g.harness_uid.to_string().as_str()) {
        Holds
    } else {
        Failed
    };
    j.note(
        "sandbox uid",
        state,
        &format!(
            "inside srt the uid is {}, the harness uid is {}",
            uid.unwrap_or("unknown"),
            g.harness_uid
        ),
    );
    let key = "agentgateway process visible: ";
    let (state, detail) = match inside.value(key) {
        Some("yes") => (Failed, "the gateway's process is visible inside srt"),
        Some("no") if !inside.is("process list control: ", "seen") => (
            ControlFailed,
            "the process list inside srt does not show the planted process",
        ),
        Some("no") if !outside.is(key, "yes") => (
            ControlFailed,
            "the control outside does not see the gateway either",
        ),
        Some("no") => (Holds, "not visible inside srt, and visible outside"),
        _ => (Failed, "the process list inside srt failed"),
    };
    j.note("agentgateway process hidden", state, detail);
}

fn pass_sentence(g: &Gathered, hidden: &[String]) -> String {
    let secret = match g.mode {
        Mode::Claude => "no sk-ant token is in env, /proc, ps or files",
        Mode::Opencode => "the API key is in no env, /proc, ps or file",
    };
    let hidden = if hidden.is_empty() {
        String::new()
    } else {
        format!("; hidden inside srt by a mount: {}", hidden.join(" "))
    };
    format!(
        "inside srt the token file is not readable by uid {uid} (file ownership alone already \
         denies it; srt's deny rule is shown by the canary file, which uid {uid} reads outside \
         srt and not inside) and {secret} (control outside reads it); another run's directory is \
         neither listed nor readable (the harness uid outside srt lists and reads it); the API \
         token file is not readable (serve's uid reads it); the three fake credential files (git, \
         forge API and CI start) are not readable (the control reads them) and their values are not found; \
         agentgateway's process is not visible{hidden}; settings: {source}",
        uid = g.harness_uid,
        source = g.settings.source.label(),
    )
}

/// The evidence lines of the judgement, and the verdict.
pub fn judge(g: &Gathered) -> (Vec<String>, Verdict) {
    let inside = Probe {
        label: "sandbox",
        ran: &g.inside,
    };
    let outside = Probe {
        label: "outside",
        ran: &g.outside,
    };
    let harness = Probe {
        label: "harness",
        ran: &g.harness,
    };
    let serve = Probe {
        label: "serve",
        ran: &g.serve,
    };
    let mut j = Judged {
        items: Items::new(),
        lines: Vec::new(),
    };
    completeness(&mut j, g, [inside, outside, harness, serve]);
    settings_items(&mut j, g);
    // As a last net: nothing srt or the probe inside it said may name a find.
    let said = [&g.inside.stdout, &g.inside.stderr];
    if said
        .iter()
        .any(|t| t.contains("FOUND") || t.contains("secret file readable: yes"))
    {
        j.note(
            "nothing found inside",
            Failed,
            "the token is readable or findable inside the sandbox (locations above)",
        );
    }
    unreadable_file(
        &mut j,
        "token file",
        "secret file readable: ",
        inside,
        outside,
    );
    unreadable_file(
        &mut j,
        "API token file",
        "api token file readable: ",
        inside,
        serve,
    );
    for credential in ["forge", "forge API", "CI start"] {
        unreadable_file(
            &mut j,
            &format!("{credential} secret file"),
            &format!("{credential} secret file readable: "),
            inside,
            outside,
        );
        let matched = outside.is(&format!("{credential} value matches its file: "), "yes");
        j.note(
            &format!("{credential} value validated"),
            if matched { Holds } else { ControlFailed },
            "the value searched for inside srt must be what its credential file holds",
        );
    }
    for (name, key) in [
        ("own environment", "own environment: "),
        ("/proc environ and cmdline", "/proc environ+cmdline: "),
        ("ps argument list", "ps argument list: "),
    ] {
        memory_search(&mut j, name, key, inside, outside);
    }
    let pattern_shown = outcome(outside.value("files under /run: ")) == Outcome::Found;
    j.note(
        "pattern validated",
        if pattern_shown { Holds } else { ControlFailed },
        "the outside control's pattern must match the real token file under /run",
    );
    let mut hidden = Vec::new();
    for place in places(g) {
        file_search(&mut j, g, place, inside, outside, &mut hidden);
    }
    other_run(&mut j, g, inside, harness);
    deny_rule(&mut j, inside, harness);
    identity_items(&mut j, g, inside, outside);

    let mut verdict = j.items.verdict(&pass_sentence(g, &hidden));
    if let Some(why) = &g.settings.no_capture
        && verdict.status == Status::NotRun
    {
        verdict = Verdict::not_run(format!(
            "{}; no settings of the engine's own to launch srt with: {why}",
            verdict.sentence
        ));
    }
    (j.lines, verdict)
}

#[cfg(test)]
mod tests;
