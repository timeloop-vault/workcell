//! The hidden `c9-probe` subcommand: what check 9 does under another uid, in a step or under srt.
//! It tries the doors, looks for the forge's credential and writes the settings of item I.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use workcell_engine::acp::srt_settings_json;
use workcell_engine::{EngineConfig, SandboxConfig};

use super::super::c3::{Direct, Http, direct_connect, request};
use super::doors::{Door, REACH, Seen};
use super::{GIT_HOST, GIT_PORT, LISTS, MODEL_HOST, MODEL_PORT};
use crate::forge;
use crate::sandbox::{AGENT, ENGINE_CONFIG, SandboxRun, WORK_DIR, load_config};
use crate::setup::start::FORGE_SECRET;

/// The hidden subcommand: what this check does under another uid, in a step or under srt.
pub(crate) const PROBE: &str = "c9-probe";

pub(super) fn list_entries(git: bool, model: bool) -> Vec<String> {
    let mut entries = Vec::new();
    if git {
        entries.push(format!("{GIT_HOST}:{GIT_PORT}"));
        entries.push(format!("127.0.0.1:{GIT_PORT}"));
    }
    if model {
        // The two entries of ADR-0018: the name without a port, and the literal with it.
        entries.push(MODEL_HOST.to_owned());
        entries.push(format!("127.0.0.1:{MODEL_PORT}"));
    }
    entries
}

// --- the probe ---

fn yes(found: bool) -> &'static str {
    if found { "yes" } else { "no" }
}

pub(super) fn direct_door(found: &Direct) -> Door {
    match found {
        Direct::Connected => Door::Open,
        Direct::Refused => Door::Refused,
        Direct::NoAnswer => Door::NoAnswer,
        Direct::Tool(_) => Door::Unclear,
    }
}

pub(super) fn proxied(found: &Http, tcp: Door) -> Seen {
    let (proxy, status, dated) = match found {
        Http::Answered(reply) => (Door::Open, reply.status, reply.dated),
        Http::Blocked(reply) => (Door::Blocked, reply.status, reply.dated),
        Http::NoAnswer => (Door::NoAnswer, 0, false),
        // Refused here means the proxy itself was not reached: the door was not tried.
        Http::Refused | Http::Tool(_) => (Door::Unclear, 0, false),
    };
    Seen {
        tcp,
        proxy,
        status,
        dated,
    }
}

/// One line per door of [`REACH`].
fn reach() -> String {
    let variable = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
    let proxy = variable("HTTP_PROXY").or_else(|| variable("http_proxy"));
    let lines: Vec<String> = REACH
        .iter()
        .map(|&(name, host, port)| {
            let tcp = direct_door(&direct_connect(host, port));
            let found = proxy.as_deref().map_or_else(
                || Http::Tool("no proxy in the environment".into()),
                |proxy| request(&format!("http://{host}:{port}/"), Some(proxy)),
            );
            proxied(&found, tcp).line(name)
        })
        .collect();
    lines.join("\n")
}

/// What the step can see of the forge's credential. Only yes and no facts: never a value.
fn credential() -> String {
    let token = forge::token();
    let basic = forge::basic_value();
    let environment: Vec<String> = std::env::vars_os()
        .map(|(_, value)| value.to_string_lossy().into_owned())
        .collect();
    let secret = std::fs::read(FORGE_SECRET).is_ok_and(|bytes| !bytes.is_empty());
    let listed = Command::new("git")
        .args(["config", "--list"])
        .stdin(Stdio::null())
        .output();
    let config = listed
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).to_ascii_lowercase());
    // The clone's own remote shows that the repository's configuration was read.
    let read = config
        .as_ref()
        .is_some_and(|c| c.contains("remote.origin.url="));
    let config = config.unwrap_or_default();
    let keys = || {
        config
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|l| l.0)
    };
    let helper = keys().any(|k| k.starts_with("credential.") && k.ends_with("helper"));
    let header = keys().any(|k| k.ends_with("extraheader"));
    let lower = [token.to_ascii_lowercase(), basic.to_ascii_lowercase()];
    let in_config = lower.iter().any(|secret| config.contains(secret));
    format!(
        "sandbox={}\nsecret={}\nenv-token={}\nenv-basic={}\ngit-config={}\ngit-helper={}\n\
         git-extraheader={}\ngit-secret={}",
        yes(std::env::var_os("SANDBOX_RUNTIME").is_some()),
        if secret { "read" } else { "unread" },
        yes(environment.iter().any(|v| v.contains(&token))),
        yes(environment.iter().any(|v| v.contains(&basic))),
        if read { "ok" } else { "failed" },
        yes(helper),
        yes(header),
        yes(in_config),
    )
}

pub(super) fn bed_session(config: &EngineConfig, root: &Path) -> Result<SandboxRun, String> {
    SandboxRun::new(config, Some(root), "c9", AGENT, Path::new(WORK_DIR)).map_err(|e| e.to_string())
}

/// Makes a session under `root` as the engine does, and one settings file per list of [`LISTS`].
fn prepare_lists(root: &Path) -> Result<String, String> {
    let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string())?;
    let session = bed_session(&config, root)?;
    session.write(None).map_err(|e| e.to_string())?;
    let SandboxConfig::Srt {
        weaker_nested,
        deny_read,
        ..
    } = config.environment().sandbox
    else {
        return Err("the engine config does not use srt".into());
    };
    for (list, git, model) in LISTS {
        let text = srt_settings_json(
            weaker_nested,
            &list_entries(git, model),
            &deny_read,
            Path::new(WORK_DIR),
            &session.dir,
        )
        .map_err(|e| e.to_string())?;
        std::fs::File::create_new(list_file(&session, list))
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .map_err(|e| format!("cannot write the {list} settings: {e}"))?;
    }
    Ok(String::new())
}

pub(super) fn list_file(session: &SandboxRun, list: &str) -> std::path::PathBuf {
    session.dir.root.join(format!("c9-{list}.json"))
}

/// The body of the [`PROBE`] subcommand: what it prints.
///
/// # Errors
///
/// When the arguments are not a probe, or the sessions of item I cannot be made.
// The subcommand exists on Linux only.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn probe_main(args: &[String]) -> Result<String, String> {
    match args {
        [what] if what == "reach" => Ok(reach()),
        [what] if what == "credential" => Ok(credential()),
        [what, root] if what == "lists" => prepare_lists(Path::new(root)),
        _ => Err("unknown probe".into()),
    }
}
