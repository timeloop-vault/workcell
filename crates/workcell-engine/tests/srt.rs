//! A whole agent step through the ACP executor with sandbox kind `srt`, with the `fake-srt`
//! stand-in in place of srt: the launch contract (argv, settings file, environment) end to end,
//! on any platform.

mod common;

use std::path::{Path, PathBuf};

use common::fake::*;
use serde_json::{Value, json};
#[cfg(unix)]
use workcell_engine::HarnessUser;
use workcell_engine::acp::{
    AcpExecutor, AgentDefinition, AgentTable, SESSION_BASE_ENV, SessionDir, owned_env,
};
use workcell_engine::{Engine, EventKind::SessionStarted, LocalEngine, RunOutcome, parse_workflow};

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
    let mut expected = vec![
        "--settings".to_owned(),
        lossy(&session.join("srt-settings.json")),
        "--".to_owned(),
        "env".to_owned(),
        format!("TMPDIR={}", lossy(&session.join("tmp"))),
    ];
    // On Unix srt starts outside the step's directory, and a shell inside it changes there.
    if cfg!(unix) {
        expected.extend([
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "cd -P -- \"$1\" || exit 125; shift; exec \"$@\"".to_owned(),
            "sh".to_owned(),
            lossy(&rig.dir.join("work")),
        ]);
    }
    expected.extend([
        env!("CARGO_BIN_EXE_fake-acp-agent").to_owned(),
        lossy(&rig.dir.join("scenario.json")),
        lossy(&rig.dir),
    ]);
    assert_eq!(argv[1..], expected, "{argv:?}");
}

#[tokio::test]
async fn the_settings_file_has_the_contract_content() {
    let rig = Rig::new("srt-settings", json!({"close": true, "turn": [text("x")]}));
    let work = run_step(&rig).await;
    let session = session_root(&rig);
    let lossy = |p: PathBuf| p.to_string_lossy().into_owned();
    let mut allow_write = vec![
        lossy(work),
        lossy(session.join("home")),
        lossy(session.join("tmp")),
    ];
    if cfg!(unix) {
        allow_write.push(lossy(session.join("start")));
    }
    let expected = json!({
        "enableWeakerNestedSandbox": false,
        "network": {"allowedDomains": DOMAINS, "deniedDomains": []},
        "filesystem": {
            "denyRead": DENY,
            "allowWrite": allow_write,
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
    // The harness also has the re-asserted temp variable, and on Unix the two the shell that
    // changes into the step's directory sets.
    let extra: &[&str] = if cfg!(unix) {
        &["TMPDIR", "PWD", "OLDPWD"]
    } else {
        &["TMPDIR"]
    };
    assert!(
        outside_contract(&rig, &harness, extra).is_empty(),
        "harness: {:?}",
        outside_contract(&rig, &harness, extra)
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

// The `.git` protection of agent steps (docs/adr/0037, D4).

/// A repository with the working tree `worktree`: `HEAD` and `config` and nothing else. Returns
/// its `.git`.
fn git_repo(worktree: &Path) -> PathBuf {
    let git = worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(git.join("config"), "[core]\n\tbare = false\n").unwrap();
    git
}

/// The names directly in `dir`, sorted.
fn entry_names(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found
}

/// What the guard denies for a repository without submodules.
fn denied(git: &Path) -> Value {
    json!(
        ["config", "hooks", "commondir", "config.worktree"]
            .map(|name| git.join(name).to_string_lossy().into_owned())
    )
}

/// Run one step of agent `coder` in `cwd` under the fake srt, with `workspace` set on the
/// executor as `serve` sets it, when there is one.
async fn run_in(rig: &Rig, run: &str, cwd: &Path, workspace: Option<&Path>) -> RunOutcome {
    let mut executor = rig.executor(&[], None, NEVER);
    if let Some(workspace) = workspace {
        executor = executor.with_workspace(workspace.to_path_buf());
    }
    LocalEngine::new(rig.log.clone(), KeepSessions(executor))
        .run(run, &workflow_in(cwd, AGENT, "", ""), json!({}))
        .await
        .unwrap()
}

fn assert_completed(outcome: &RunOutcome) {
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "expected a completed run, got {outcome:?}"
    );
}

/// What `fake-srt` recorded for the latest launch of `agent` in `run`.
fn record_of(rig: &Rig, run: &str, agent: &str) -> Value {
    let path = rig.sessions_root().join(run).join(agent);
    let text = std::fs::read_to_string(path.join("fake-srt-record.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn deny_write(record: &Value) -> &Value {
    &record["settings"]["filesystem"]["denyWrite"]
}

/// Both paths name the same directory, however the system spells it.
fn assert_same_dir(seen: &Value, expected: &Path) {
    assert_eq!(
        std::fs::canonicalize(seen.as_str().unwrap()).unwrap(),
        std::fs::canonicalize(expected).unwrap()
    );
}

fn work_dir(rig: &Rig) -> PathBuf {
    let work = rig.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    work
}

fn srt_rig(test: &str) -> Rig {
    let rig = Rig::new(test, json!({"close": true, "turn": [text("x")]}));
    rig.use_fake_srt(DOMAINS, DENY);
    rig
}

#[tokio::test]
async fn a_repository_at_the_step_directory_is_protected() {
    let rig = srt_rig("srt-git");
    let work = work_dir(&rig);
    let git = git_repo(&work);
    assert_completed(&run_in(&rig, RUN, &work, None).await);

    let session = session_root(&rig);
    let record = record_of(&rig, RUN, AGENT);
    assert_eq!(*deny_write(&record), denied(&git));
    let mut allow_write = vec![work.clone(), session.join("home"), session.join("tmp")];
    if cfg!(unix) {
        allow_write.push(session.join("start"));
    }
    assert_eq!(
        record["settings"]["filesystem"]["allowWrite"],
        json!(allow_write)
    );
    assert!(git.join("hooks").is_dir());
    assert_eq!(std::fs::read(git.join("commondir")).unwrap(), b".\n");
    assert_eq!(std::fs::read(git.join("config.worktree")).unwrap(), b"");
    // srt starts outside the repository on Unix; the harness works in the step's directory.
    let srt_cwd = if cfg!(unix) {
        session.join("start")
    } else {
        work.clone()
    };
    assert_same_dir(&record["cwd"], &srt_cwd);
    assert_same_dir(&rig.launch_start(0)["cwd"], &work);
}

#[tokio::test]
async fn without_a_repository_nothing_is_denied_or_created() {
    let rig = srt_rig("srt-no-git");
    let work = work_dir(&rig);
    std::fs::create_dir(work.join("src")).unwrap();
    assert_completed(&run_in(&rig, RUN, &work, Some(&work)).await);
    assert_eq!(*deny_write(&record_of(&rig, RUN, AGENT)), json!([]));
    assert_eq!(entry_names(&work), ["src"]);
    assert_eq!(entry_names(&work.join("src")), Vec::<String>::new());
}

#[tokio::test]
async fn a_repository_in_a_subdirectory_of_the_workspace_is_protected() {
    let rig = srt_rig("srt-git-below");
    let work = work_dir(&rig);
    let git = git_repo(&work.join("sub"));
    assert_completed(&run_in(&rig, RUN, &work, Some(&work)).await);
    assert_eq!(*deny_write(&record_of(&rig, RUN, AGENT)), denied(&git));
}

#[tokio::test]
async fn the_workspace_brings_in_repositories_outside_the_step_directory() {
    let rig = srt_rig("srt-git-beside");
    let work = work_dir(&rig);
    let git = git_repo(&work.join("sibling"));
    let cwd = work.join("other");
    std::fs::create_dir(&cwd).unwrap();
    assert_completed(&run_in(&rig, RUN, &cwd, Some(&work)).await);
    assert_eq!(*deny_write(&record_of(&rig, RUN, AGENT)), denied(&git));
}

#[tokio::test]
async fn a_repository_above_the_step_directory_is_protected() {
    let rig = srt_rig("srt-git-above");
    let work = work_dir(&rig);
    let git = git_repo(&work);
    let cwd = work.join("a").join("b");
    std::fs::create_dir_all(&cwd).unwrap();
    assert_completed(&run_in(&rig, RUN, &cwd, Some(&work)).await);
    assert_eq!(*deny_write(&record_of(&rig, RUN, AGENT)), denied(&git));
    assert!(git.join("commondir").is_file());
}

/// The step must fail with a message naming `path`, before srt or the harness starts and before
/// anything is created in `git`.
async fn assert_step_refused(rig: &Rig, cwd: &Path, git: &Path, path: &Path) {
    let before = entry_names(git);
    let outcome = run_in(rig, RUN, cwd, None).await;
    let RunOutcome::Failed { step_path, message } = outcome else {
        panic!("expected a failed run, got {outcome:?}");
    };
    assert_eq!(step_path, STEP);
    assert!(
        message.contains(&path.display().to_string()),
        "{message} does not name {}",
        path.display()
    );
    let session = session_root(rig);
    assert!(!session.join("srt-settings.json").exists());
    assert!(!session.join("fake-srt-record.json").exists());
    assert_eq!(rig.launches(), 0);
    assert_eq!(entry_names(git), before);
}

#[tokio::test]
async fn a_glob_character_in_the_repository_path_fails_the_step_before_srt() {
    let rig = srt_rig("srt-git-glob");
    let work = rig.dir.join("work[1]");
    let git = git_repo(&work);
    assert_step_refused(&rig, &work, &git, &work).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_linked_git_config_fails_the_step_before_srt() {
    let rig = srt_rig("srt-git-symlink");
    let work = work_dir(&rig);
    let git = git_repo(&work);
    let config = git.join("config");
    std::fs::rename(&config, rig.dir.join("outside")).unwrap();
    std::os::unix::fs::symlink(rig.dir.join("outside"), &config).unwrap();
    assert_step_refused(&rig, &work, &git, &config).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_hard_linked_git_config_fails_the_step_before_srt() {
    let rig = srt_rig("srt-git-hardlink");
    let work = work_dir(&rig);
    let git = git_repo(&work);
    let config = git.join("config");
    std::fs::hard_link(&config, rig.dir.join("second")).unwrap();
    assert_step_refused(&rig, &work, &git, &config).await;
}

/// The guard would refuse this directory for its name, so a completed step also shows that it did
/// not run.
#[tokio::test]
async fn without_a_sandbox_the_step_starts_in_its_directory_and_git_is_left_alone() {
    let rig = Rig::new("srt-git-none", json!({"close": true, "turn": [text("x")]}));
    let work = rig.dir.join("work[1]");
    let git = git_repo(&work);
    assert_completed(&run_in(&rig, RUN, &work, Some(&work)).await);
    assert_eq!(entry_names(&git), ["HEAD", "config"]);
    let session = session_root(&rig);
    assert!(!session.join("start").exists());
    assert!(!session.join("srt-settings.json").exists());
    assert!(!session.join("fake-srt-record.json").exists());
    assert_same_dir(&rig.launch_start(0)["cwd"], &work);
}

#[tokio::test]
async fn later_steps_and_runs_get_the_same_protection() {
    const OTHER: &str = "reviewer";
    let rig = srt_rig("srt-git-again");
    let work = work_dir(&rig);
    let git = git_repo(&work);
    let mut agents = AgentTable::new();
    for name in [AGENT, OTHER] {
        agents.insert(name.to_owned(), AgentDefinition::new(rig.harness.clone()));
    }
    let engine = LocalEngine::new(
        rig.log.clone(),
        KeepSessions(AcpExecutor::from_agents(agents, rig.environment())),
    );
    let cwd = serde_json::to_string(&work.to_string_lossy()).unwrap();
    let step = |name: &str, agent: &str| {
        format!(
            "  - {name}:\n      call: agent-session:1.0.0@default\n      \
             with: {{ agent: {agent}, prompt: go, cwd: {cwd} }}\n"
        )
    };
    // The third step is the second of its agent: its start directory is already there.
    let workflow = parse_workflow(&format!(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: t\n  version: 0.1.0\ndo:\n{}{}{}",
        step("one", AGENT),
        step("two", OTHER),
        step("three", AGENT),
    ))
    .unwrap();
    for (run, launches) in [("first", 3), ("second", 6)] {
        assert_completed(&engine.run(run, &workflow, json!({})).await.unwrap());
        assert_eq!(rig.launches(), launches);
        for agent in [AGENT, OTHER] {
            let record = record_of(&rig, run, agent);
            assert_eq!(*deny_write(&record), denied(&git), "{run} {agent}");
        }
    }
}

/// A marker planted in a part of a submodule's name hides nothing: the next step still protects the
/// real submodule git directory.
#[tokio::test]
async fn a_config_planted_above_a_submodule_keeps_it_protected() {
    let rig = srt_rig("srt-git-planted");
    let work = work_dir(&rig);
    let git = git_repo(&work);
    let vendor = git.join("modules").join("vendor");
    let lib = vendor.join("lib");
    std::fs::create_dir_all(lib.join("hooks")).unwrap();
    std::fs::write(lib.join("config"), "[core]\n\tbare = false\n").unwrap();
    let paths = |modules: &[&PathBuf]| {
        let mut expected = names(&denied(&git));
        for module in modules {
            for name in ["config", "hooks"] {
                expected.push(module.join(name).to_string_lossy().into_owned());
            }
        }
        json!(expected)
    };

    assert_completed(&run_in(&rig, "first", &work, Some(&work)).await);
    let record = record_of(&rig, "first", AGENT);
    assert_eq!(*deny_write(&record), paths(&[&lib]));

    std::fs::write(vendor.join("config"), "").unwrap();
    assert_completed(&run_in(&rig, "second", &work, Some(&work)).await);
    let record = record_of(&rig, "second", AGENT);
    assert_eq!(*deny_write(&record), paths(&[&vendor, &lib]));
}

#[tokio::test]
async fn a_step_directory_with_a_parent_component_fails_the_step_before_srt() {
    let rig = srt_rig("srt-git-dotdot");
    let work = work_dir(&rig);
    let git = git_repo(&work);
    std::fs::create_dir(work.join("sub")).unwrap();
    let cwd = work.join("sub").join("..");
    assert_step_refused(&rig, &cwd, &git, &cwd).await;
}

/// The operator's workspace may hold `..`: the executor passes it on in normalised form.
#[tokio::test]
async fn a_workspace_with_a_parent_component_is_normalised_before_the_guard() {
    let rig = srt_rig("srt-git-ws-dotdot");
    let work = work_dir(&rig);
    let git = git_repo(&work.join("sibling"));
    let cwd = work.join("other");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir(rig.dir.join("a")).unwrap();
    let configured = rig.dir.join("a").join("..").join("work");
    assert_completed(&run_in(&rig, RUN, &cwd, Some(&configured)).await);
    assert_eq!(*deny_write(&record_of(&rig, RUN, AGENT)), denied(&git));
}

/// Run one step under a harness user, which needs the guard's helper, and return the failure.
/// Nothing may have been started. The user gets the test's own group, so that handing the session
/// directory to it needs no privilege.
#[cfg(unix)]
async fn refusal_as_harness_user(test: &str, helper: Option<PathBuf>) -> String {
    use std::os::unix::fs::MetadataExt;
    let rig = srt_rig(test);
    let work = work_dir(&rig);
    let git = git_repo(&work);
    let gid = std::fs::metadata(&rig.dir).unwrap().gid();
    let mut agents = AgentTable::new();
    agents.insert(AGENT.to_owned(), AgentDefinition::new(rig.harness.clone()));
    let mut environment = rig.environment();
    environment.harness_user = Some(HarnessUser { uid: 4242, gid });
    let mut executor = AcpExecutor::from_agents(agents, environment);
    if let Some(helper) = helper {
        executor = executor.with_git_guard_helper(helper);
    }
    let outcome = LocalEngine::new(rig.log.clone(), KeepSessions(executor))
        .run(RUN, &workflow_in(&work, AGENT, "", ""), json!({}))
        .await
        .unwrap();
    let RunOutcome::Failed { message, .. } = outcome else {
        panic!("expected a failed run, got {outcome:?}");
    };
    assert!(!session_root(&rig).join("srt-settings.json").exists());
    assert!(!session_root(&rig).join("fake-srt-record.json").exists());
    assert_eq!(rig.launches(), 0);
    assert_eq!(entry_names(&git), ["HEAD", "config"]);
    message
}

#[cfg(unix)]
#[tokio::test]
async fn a_harness_user_without_a_guard_helper_fails_the_step() {
    let message = refusal_as_harness_user("srt-git-no-helper", None).await;
    assert!(message.contains("needs a helper program"), "{message}");
}

/// As any user but root, `setpriv` cannot drop to the harness user and prints no answer; as root
/// it cannot run the missing program. Either way the helper has failed.
#[cfg(unix)]
#[tokio::test]
async fn a_guard_helper_that_gives_no_answer_fails_the_step() {
    let missing = PathBuf::from("/nonexistent/workcell");
    let message = refusal_as_harness_user("srt-git-bad-helper", Some(missing)).await;
    assert!(message.contains("the git guard helper failed"), "{message}");
}

// The guard's helper, as it is run for a harness user. `fake-setpriv` stands in for `setpriv`, so
// no privilege is needed, and `fake-git-guard` for the `workcell` binary.

/// A rig whose step finds `fake-setpriv` as `setpriv`, with a repository in its workspace and a
/// helper path that selects what `fake-git-guard` does.
#[cfg(unix)]
struct HelperRig {
    rig: Rig,
    work: PathBuf,
    git: PathBuf,
    /// Holds the two links, and `argv.log` once `setpriv` was called.
    bin: PathBuf,
    helper: PathBuf,
    user: HarnessUser,
}

#[cfg(unix)]
impl HelperRig {
    /// The helper is a link named `mode` to `fake-git-guard`.
    fn new(mode: &str) -> Self {
        let this = Self::without_helper(mode);
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_fake-git-guard"), &this.helper).unwrap();
        this
    }

    fn without_helper(mode: &str) -> Self {
        use std::os::unix::fs::MetadataExt;
        let rig = srt_rig(&format!("srt-{mode}"));
        let work = work_dir(&rig);
        let git = git_repo(&work);
        let bin = rig.dir.join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_fake-setpriv"), bin.join("setpriv"))
            .unwrap();
        rig.harness
            .fixed("PATH", &format!("{}:/usr/bin:/bin", bin.display()));
        // The test's own group, so that handing the session directory to it needs no privilege.
        let gid = std::fs::metadata(&rig.dir).unwrap().gid();
        let helper = bin.join(mode);
        Self {
            rig,
            work,
            git,
            bin,
            helper,
            user: HarnessUser { uid: 4242, gid },
        }
    }

    async fn run(&self) -> RunOutcome {
        let mut agents = AgentTable::new();
        agents.insert(
            AGENT.to_owned(),
            AgentDefinition::new(self.rig.harness.clone()),
        );
        let mut environment = self.rig.environment();
        environment.harness_user = Some(self.user);
        let executor = AcpExecutor::from_agents(agents, environment)
            .with_workspace(self.work.clone())
            .with_git_guard_helper(self.helper.clone());
        LocalEngine::new(self.rig.log.clone(), KeepSessions(executor))
            .run(RUN, &workflow_in(&self.work, AGENT, "", ""), json!({}))
            .await
            .unwrap()
    }

    fn setpriv_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.bin.join("argv.log"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The `setpriv` arguments of the helper's call, as one line.
    fn helper_call(&self) -> String {
        format!(
            "--reuid 4242 --regid {} --clear-groups --inh-caps=-all --ambient-caps=-all -- {} \
             git-guard --cwd {} --workspace {}",
            self.user.gid,
            self.helper.display(),
            self.work.display(),
            self.work.display()
        )
    }

    /// The step fails, and nothing but the helper was started: no settings file, no srt, no
    /// harness. Returns the failure's message.
    async fn refusal(&self) -> String {
        let outcome = self.run().await;
        let RunOutcome::Failed { step_path, message } = outcome else {
            panic!("expected a failed run, got {outcome:?}");
        };
        assert_eq!(step_path, STEP);
        assert_eq!(self.setpriv_calls(), [self.helper_call()], "{message}");
        let session = session_root(&self.rig);
        assert!(!session.join("srt-settings.json").exists(), "{message}");
        assert!(!session.join("fake-srt-record.json").exists(), "{message}");
        assert_eq!(self.rig.launches(), 0);
        message
    }

    /// [`Self::refusal`] for a helper that did not answer as agreed.
    async fn helper_failure(&self) -> String {
        let message = self.refusal().await;
        assert!(message.contains("the git guard helper failed"), "{message}");
        assert_eq!(entry_names(&self.git), ["HEAD", "config"]);
        message
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_step_with_a_harness_user_takes_its_deny_list_from_the_guard_helper() {
    let helper = HelperRig::new("guard-real");
    assert_completed(&helper.run().await);
    assert_eq!(helper.setpriv_calls()[0], helper.helper_call());
    assert_eq!(
        *deny_write(&record_of(&helper.rig, RUN, AGENT)),
        denied(&helper.git)
    );
    assert_eq!(helper.rig.launches(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn the_deny_list_is_the_helpers_answer_and_not_a_scan_by_the_engine() {
    let helper = HelperRig::new("guard-sentinel");
    assert_completed(&helper.run().await);
    assert_eq!(
        *deny_write(&record_of(&helper.rig, RUN, AGENT)),
        json!(["/nonexistent/from-the-helper"])
    );
    // The engine prepared nothing in the repository itself.
    assert_eq!(entry_names(&helper.git), ["HEAD", "config"]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_refusal_by_the_guard_helper_fails_the_step_and_names_the_path() {
    let helper = HelperRig::new("guard-real");
    let config = helper.git.join("config");
    std::fs::rename(&config, helper.rig.dir.join("outside")).unwrap();
    std::os::unix::fs::symlink(helper.rig.dir.join("outside"), &config).unwrap();
    let message = helper.refusal().await;
    assert!(
        message.contains("the .git protection of agent steps refused the step"),
        "{message}"
    );
    assert!(
        message.contains(&format!("{} is a symbolic link", config.display())),
        "{message}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_guard_helper_that_answers_with_no_json_fails_the_step() {
    let message = HelperRig::new("guard-not-json").helper_failure().await;
    assert!(message.contains("its answer is unreadable"), "{message}");
    assert!(message.contains("exit status: 0"), "{message}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_guard_helper_answer_that_does_not_match_its_exit_status_fails_the_step() {
    for (mode, status) in [
        ("guard-error-exit-0", "exit status: 0"),
        ("guard-plan-exit-3", "exit status: 3"),
    ] {
        let message = HelperRig::new(mode).helper_failure().await;
        assert!(
            message.contains("its answer does not match its exit status"),
            "{message}"
        );
        assert!(message.contains(status), "{message}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_failing_guard_helper_is_reported_with_its_status_and_the_start_of_its_stderr() {
    let message = HelperRig::new("guard-exit-7").helper_failure().await;
    assert!(message.contains("exit status: 7"), "{message}");
    assert!(message.contains("stderr-head"), "{message}");
    assert!(!message.contains("stderr-tail"), "{message}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_guard_helper_that_writes_more_than_is_read_fails_the_step() {
    let message = HelperRig::new("guard-flood").helper_failure().await;
    assert!(
        message.contains("stdout: more than 1048576 bytes"),
        "{message}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_guard_helper_path_that_does_not_exist_fails_the_step() {
    let helper = HelperRig::without_helper("no-such-helper");
    let message = helper.helper_failure().await;
    assert!(message.contains("exit status: 2"), "{message}");
    assert!(message.contains("cannot run"), "{message}");
}
