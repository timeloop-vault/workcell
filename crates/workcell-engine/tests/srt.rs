//! A whole agent step through the ACP executor with sandbox kind `srt`, with the `fake-srt`
//! stand-in in place of srt: the launch contract (argv, settings file, environment) end to end,
//! on any platform.

mod common;

use std::path::{Path, PathBuf};

use common::fake::*;
use serde_json::{Value, json};
use workcell_engine::acp::{SESSION_BASE_ENV, SessionDir, owned_env};
use workcell_engine::{Engine, EventKind::SessionStarted, RunOutcome};

const RUN: &str = "r1";
const DOMAINS: &[&str] = &["example.com", "models.example.org"];
const DENY: &[&str] = &["/run/secrets/example"];
/// A variable Cargo sets for every test run. Setting one here would need `unsafe`, so the engine
/// process's own `CARGO_MANIFEST_DIR` is the canary: it must reach neither the wrapper nor the
/// harness.
const CANARY_NAME: &str = "CARGO_MANIFEST_DIR";
const FIXED_NAME: &str = "WORKCELL_TEST_FIXED";

fn session_root(rig: &Rig) -> PathBuf {
    rig.sessions_root().join(RUN).join(AGENT)
}

/// Run one step with the fake srt and return the work directory.
async fn run_step(rig: &Rig) -> PathBuf {
    rig.use_fake_srt(DOMAINS, DENY);
    rig.harness.fixed(FIXED_NAME, "1");
    let work = rig.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let outcome = rig
        .engine_keeping_sessions()
        .run(RUN, &workflow_in(&work, AGENT, "", ""), json!({}))
        .await
        .unwrap();
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "expected a completed run, got {outcome:?}"
    );
    work
}

fn record(rig: &Rig) -> Value {
    let text = std::fs::read_to_string(session_root(rig).join("fake-srt-record.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn names(value: &Value) -> Vec<String> {
    serde_json::from_value(value.clone()).unwrap()
}

/// Names outside the contract: not a base name, an engine-owned name, a fixed name or a name
/// in `extra`.
fn outside_contract(rig: &Rig, seen: &[String], extra: &[&str]) -> Vec<String> {
    let dir = SessionDir::locate(&rig.sessions_root(), RUN, AGENT).unwrap();
    let owned = owned_env(&dir, &*rig.harness).unwrap();
    let allowed: Vec<String> = SESSION_BASE_ENV
        .iter()
        .map(|s| (*s).to_owned())
        .chain(owned.into_keys())
        .chain([FIXED_NAME.to_owned()])
        .chain(extra.iter().map(|s| (*s).to_owned()))
        .collect();
    let same = |a: &str, b: &str| {
        if cfg!(windows) {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    seen.iter()
        .filter(|name| !allowed.iter().any(|a| same(a, name)))
        .cloned()
        .collect()
}

fn all_files(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all_files(&path, out);
        } else {
            let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
            out.push((path, text));
        }
    }
}

#[tokio::test]
async fn a_step_completes_through_the_fake_srt_and_records_the_sandbox_kind() {
    let rig = Rig::new("srt-step", json!({"close": true, "turn": [text("x")]}));
    run_step(&rig).await;
    assert_eq!(
        rig.of_kind(RUN, SessionStarted)[0].payload["sandbox"],
        "srt"
    );
    assert_eq!(rig.launches(), 1);
    rig.assert_all_exited(1).await;
}

#[tokio::test]
async fn srt_is_called_with_the_settings_file_and_the_wrapped_harness_command() {
    let rig = Rig::new("srt-argv", json!({"close": true, "turn": [text("x")]}));
    run_step(&rig).await;
    let session = session_root(&rig);
    let argv = names(&record(&rig)["argv"]);
    let lossy = |p: &Path| p.to_string_lossy().into_owned();
    let expected = [
        "--settings".to_owned(),
        lossy(&session.join("srt-settings.json")),
        "--".to_owned(),
        "env".to_owned(),
        format!("TMPDIR={}", lossy(&session.join("tmp"))),
        env!("CARGO_BIN_EXE_fake-acp-agent").to_owned(),
        lossy(&rig.dir.join("scenario.json")),
        lossy(&rig.dir),
    ];
    assert_eq!(argv[1..], expected, "{argv:?}");
}

#[tokio::test]
async fn the_settings_file_has_the_contract_content() {
    let rig = Rig::new("srt-settings", json!({"close": true, "turn": [text("x")]}));
    let work = run_step(&rig).await;
    let session = session_root(&rig);
    let lossy = |p: PathBuf| p.to_string_lossy().into_owned();
    let expected = json!({
        "enableWeakerNestedSandbox": false,
        "network": {"allowedDomains": DOMAINS, "deniedDomains": []},
        "filesystem": {
            "denyRead": DENY,
            "allowWrite": [lossy(work), lossy(session.join("home")), lossy(session.join("tmp"))],
            "denyWrite": []
        }
    });
    assert_eq!(record(&rig)["settings"], expected);
    // The record holds what the wrapper read from the file, which is the file the engine wrote.
    let on_disk: Value =
        serde_json::from_str(&std::fs::read_to_string(session.join("srt-settings.json")).unwrap())
            .unwrap();
    assert_eq!(on_disk, expected);
}

#[tokio::test]
async fn neither_the_wrapper_nor_the_harness_gets_a_variable_outside_the_contract() {
    let rig = Rig::new("srt-env", json!({"close": true, "turn": [text("x")]}));
    run_step(&rig).await;
    assert!(
        std::env::var_os(CANARY_NAME).is_some(),
        "the canary must be set in the test process"
    );
    let wrapper = names(&record(&rig)["env_names"]);
    let harness = rig.launch_env(0);
    assert!(
        outside_contract(&rig, &wrapper, &[]).is_empty(),
        "wrapper: {:?}",
        outside_contract(&rig, &wrapper, &[])
    );
    // The harness also has the re-asserted temp variable.
    assert!(
        outside_contract(&rig, &harness, &["TMPDIR"]).is_empty(),
        "harness: {:?}",
        outside_contract(&rig, &harness, &["TMPDIR"])
    );
    for seen in [&wrapper, &harness] {
        assert!(!seen.iter().any(|n| n == CANARY_NAME), "{seen:?}");
        assert!(seen.iter().any(|n| n == FIXED_NAME), "{seen:?}");
    }
    // The canary's value is in no environment value of the wrapper.
    let canary = std::env::var(CANARY_NAME).unwrap();
    let values = record(&rig)["env"].as_object().unwrap().clone();
    assert!(!values.is_empty());
    for (name, value) in &values {
        let value = value.as_str().unwrap();
        assert!(!value.contains(&canary), "wrapper variable {name}");
    }
    // The harness always has the TMPDIR the wrapped `env` sets. The wrapper gets the engine-owned
    // TMPDIR itself on Unix; on Windows the engine owns TEMP and TMP instead, which are not
    // asserted here.
    assert!(harness.iter().any(|n| n == "TMPDIR"), "{harness:?}");
    if cfg!(unix) {
        assert_eq!(
            Path::new(values["TMPDIR"].as_str().unwrap()),
            session_root(&rig).join("tmp")
        );
    }
}

#[tokio::test]
async fn the_harness_sees_the_temp_variable_re_asserted_to_the_session_tmp() {
    let rig = Rig::new("srt-tmpdir", json!({"close": true, "turn": [text("x")]}));
    run_step(&rig).await;
    let start = rig.launch_start(0);
    assert_eq!(
        Path::new(start["temp"].as_str().unwrap()),
        session_root(&rig).join("tmp")
    );
}

#[tokio::test]
async fn a_claude_style_harness_finds_its_settings_in_its_home_through_the_wrapper() {
    let rig = Rig::new("srt-claude", json!({"close": true, "turn": [text("x")]}));
    rig.harness.use_claude_session();
    run_step(&rig).await;
    let home = session_root(&rig).join("home");
    let on_disk = std::fs::read_to_string(home.join(".claude").join("settings.json")).unwrap();
    assert!(on_disk.contains("\"ask\""), "{on_disk}");
    let start = rig.launch_start(0);
    assert_eq!(start["settings"], on_disk.as_str());
    assert_eq!(
        Path::new(start["claude_config_dir"].as_str().unwrap()),
        home.join(".claude")
    );
}

#[tokio::test]
async fn no_file_in_the_session_directory_holds_the_canary_value() {
    let rig = Rig::new("srt-canary", json!({"close": true, "turn": [text("x")]}));
    rig.harness.use_claude_session();
    run_step(&rig).await;
    let canary = std::env::var(CANARY_NAME).unwrap();
    let mut files = Vec::new();
    all_files(&session_root(&rig), &mut files);
    // The record holds the wrapper's environment values, so the scan covers them too.
    let record_text = files
        .iter()
        .find(|(p, _)| p.ends_with("fake-srt-record.json"))
        .map(|(_, t)| t.as_str())
        .unwrap();
    assert!(record_text.contains("\"env\""), "{record_text}");
    for (path, text) in files {
        assert!(!text.contains(&canary), "{}", path.display());
    }
}
