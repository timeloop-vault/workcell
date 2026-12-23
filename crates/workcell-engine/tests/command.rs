//! The command runner: with no sandbox, and with the `fake-srt` stand-in for the launch contract.
//! The commands are `sh` scripts, so these tests run on Unix only.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use workcell_engine::acp::{AcpExecutor, AgentTable, SESSION_BASE_ENV};
use workcell_engine::command::{
    COMMAND_SESSION_NAME, CommandRequest, CommandRunner, OUTPUT_TAIL_BYTES,
    SRT_COMMAND_LIMIT_BYTES, WORKSPACE_WRAPPER,
};
use workcell_engine::model::{NonZeroExit, SandboxProfile};
use workcell_engine::{
    Engine, EventLog, GitRouteConfig, HarnessEnvironment, HarnessUser, LocalEngine, RunOutcome,
    SandboxConfig, StepError, StepErrorKind, parse_workflow,
};

const RUN: &str = "r1";
/// A variable Cargo sets for every test run. Setting one here would need `unsafe`, so the test
/// process's own `CARGO_MANIFEST_DIR` stands for a secret in the engine's environment.
const CANARY_NAME: &str = "CARGO_MANIFEST_DIR";
/// The same for a secret-looking name: an obviously fake value, set on a child of this binary.
const SECRET_NAME: &str = "EXAMPLE_API_TOKEN";
const SECRET_VALUE: &str = "not-a-real-secret";
/// A time limit no command of these tests can reach.
const NO_LIMIT: Duration = Duration::from_hours(24);

/// One test's directories, removed on drop.
struct Rig {
    dir: PathBuf,
}

impl Rig {
    fn new(test: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "workcell-command-it-{test}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("work")).unwrap();
        Self { dir }
    }

    fn workspace(&self) -> PathBuf {
        self.dir.join("work")
    }

    fn session(&self) -> PathBuf {
        self.dir
            .join("sessions")
            .join(RUN)
            .join(COMMAND_SESSION_NAME)
    }

    fn runner(&self, sandbox: SandboxConfig) -> CommandRunner {
        CommandRunner::new(
            HarnessEnvironment {
                sessions_root: self.dir.join("sessions"),
                sandbox,
                harness_user: None,
            },
            NO_LIMIT,
        )
    }

    fn request(&self, command: &str) -> CommandRequest {
        CommandRequest {
            run_id: RUN.to_owned(),
            workspace: self.workspace(),
            command: command.to_owned(),
            arguments: Vec::new(),
            environment: BTreeMap::new(),
            timeout: None,
            non_zero_exit: NonZeroExit::Fail,
            profile: SandboxProfile::Workspace,
        }
    }

    async fn run(&self, request: &CommandRequest) -> Result<Value, StepError> {
        self.runner(SandboxConfig::None {}).run(request).await
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn fake_srt() -> SandboxConfig {
    SandboxConfig::Srt {
        command: env!("CARGO_BIN_EXE_fake-srt").to_owned(),
        weaker_nested: false,
        allowed_domains: vec!["example.com".to_owned()],
        deny_read: vec!["/run/secrets/example".to_owned()],
        model_loopback_port: None,
    }
}

fn pairs(list: &[(&str, &str)]) -> BTreeMap<String, String> {
    list.iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap()
}

/// The variables `env` printed.
fn printed_env(output: &str) -> BTreeMap<String, String> {
    output
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// Whether the process still runs. A zombie counts as gone.
fn is_alive(pid: &str) -> bool {
    let signalled = std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    let zombie =
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| stat.contains(") Z"));
    signalled && !zombie
}

/// Wait for the process to end. The ones waited for here never end by themselves in the time a
/// test run has, so this returns only when something ended them.
async fn gone(pid: &str) {
    while is_alive(pid) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The pid a script wrote to `file`, once the whole line is there.
fn written_pid(file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    text.ends_with('\n').then(|| text.trim().to_owned())
}

/// Wait for a script to write its pid to `file`. The caller also waits for the script to end.
async fn read_pid(file: &Path) -> String {
    loop {
        if let Some(pid) = written_pid(file) {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_result_has_the_code_and_both_streams() {
    let rig = Rig::new("result");
    let result = rig
        .run(&rig.request("echo out; echo err >&2; pwd"))
        .await
        .unwrap();
    let cwd = std::fs::canonicalize(rig.workspace()).unwrap();
    assert_eq!(
        result,
        json!({
            "code": 0,
            "stdout": format!("out\n{}\n", cwd.display()),
            "stderr": "err\n",
            "stdoutTruncated": false,
            "stderrTruncated": false,
        })
    );
}

#[tokio::test]
async fn stdin_is_empty() {
    let rig = Rig::new("stdin");
    let result = rig.run(&rig.request("cat; echo end")).await.unwrap();
    assert_eq!(text(&result, "stdout"), "end\n");
}

#[tokio::test]
async fn arguments_and_environment_arrive_intact_with_and_without_srt() {
    let rig = Rig::new("args");
    let mut request =
        rig.request("printf '%s|' \"$0\" \"$#\" \"$1\" \"$2\" \"$GREETING\" \"$MULTI\"");
    request.arguments = vec!["a b \"c\" 'd' $HOME;`x`".to_owned(), "-n".to_owned()];
    request.environment = pairs(&[("GREETING", "hi there = \"$x\""), ("MULTI", "1\n2")]);
    let expected = "sh|2|a b \"c\" 'd' $HOME;`x`|-n|hi there = \"$x\"|1\n2|";
    for sandbox in [SandboxConfig::None {}, fake_srt()] {
        let result = rig.runner(sandbox).run(&request).await.unwrap();
        assert_eq!(text(&result, "stdout"), expected);
    }
}

#[tokio::test]
async fn the_child_environment_is_the_base_the_session_the_git_settings_and_the_step() {
    // The inner test runs in a child of this binary that has a secret-looking variable set.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "inner_environment", "--nocapture"])
        .env(SECRET_NAME, SECRET_VALUE)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn inner_environment() {
    if std::env::var_os(SECRET_NAME).is_none() {
        return;
    }
    let rig = Rig::new("env");
    let mut request = rig.request("env");
    request.environment = pairs(&[("STEP_VALUE", "example")]);
    let result = rig.runner(fake_srt()).run(&request).await.unwrap();
    let seen = printed_env(text(&result, "stdout"));

    let session = rig.session();
    let expected = [
        ("HOME", session.join("home").display().to_string()),
        ("TMPDIR", session.join("tmp").display().to_string()),
        ("GIT_CONFIG_NOSYSTEM", "1".to_owned()),
        ("GIT_CONFIG_GLOBAL", "/dev/null".to_owned()),
        ("GIT_CONFIG_COUNT", "3".to_owned()),
        ("GIT_CONFIG_KEY_0", "core.hooksPath".to_owned()),
        ("GIT_CONFIG_VALUE_0", "/dev/null".to_owned()),
        ("GIT_CONFIG_KEY_1", "core.fsmonitor".to_owned()),
        ("GIT_CONFIG_VALUE_1", "false".to_owned()),
        ("GIT_CONFIG_KEY_2", "safe.directory".to_owned()),
        ("GIT_CONFIG_VALUE_2", rig.workspace().display().to_string()),
        ("GIT_TERMINAL_PROMPT", "0".to_owned()),
        ("GIT_ALLOW_PROTOCOL", "file".to_owned()),
        ("STEP_VALUE", "example".to_owned()),
    ];
    for (name, value) in &expected {
        assert_eq!(seen.get(*name), Some(value), "{name}");
    }
    // `sh` adds a few of its own.
    let own = ["PWD", "SHLVL", "_", "OLDPWD"];
    for name in seen.keys() {
        assert!(
            SESSION_BASE_ENV.contains(&name.as_str())
                || expected.iter().any(|(n, _)| n == name)
                || own.contains(&name.as_str()),
            "unexpected variable {name}"
        );
    }
    assert!(!seen.contains_key(SECRET_NAME) && !seen.contains_key(CANARY_NAME));
    assert!(!text(&result, "stdout").contains(SECRET_VALUE));

    let record = std::fs::read_to_string(session.join("fake-srt-record.json")).unwrap();
    assert!(!record.contains(SECRET_NAME) && !record.contains(SECRET_VALUE));
    let record: Value = serde_json::from_str(&record).unwrap();
    // The step's variables are set inside the sandbox, not on the wrapper.
    assert!(record["env"].get("STEP_VALUE").is_none(), "{record}");
    assert_eq!(record["env"]["GIT_TERMINAL_PROMPT"], "0");
}

#[tokio::test]
async fn git_sees_the_hardening_settings() {
    let rig = Rig::new("git");
    let result = rig
        .run(&rig.request(
            "git init -q . && git config core.hooksPath x && git config --get core.hooksPath && \
             git config --get core.fsmonitor",
        ))
        .await
        .unwrap();
    assert_eq!(text(&result, "stdout"), "/dev/null\nfalse\n");
}

#[tokio::test]
async fn reserved_and_malformed_names_are_refused_before_anything_starts() {
    let rig = Rig::new("reserved");
    for name in ["HOME", "GIT_CONFIG_PARAMETERS", "GIT_ALLOW_PROTOCOL", "A=B"] {
        let mut request = rig.request("touch ran");
        request.environment = pairs(&[(name, "x-value")]);
        let err = rig.run(&request).await.unwrap_err();
        assert_eq!(err.kind, StepErrorKind::Failed);
        assert!(err.message.contains(name), "{err}");
        assert!(!err.message.contains("x-value"), "{err}");
    }
    assert!(!rig.workspace().join("ran").exists());
    assert!(!rig.dir.join("sessions").exists());
}

#[tokio::test]
async fn a_workspace_that_is_not_an_existing_absolute_directory_fails() {
    let rig = Rig::new("workspace");
    std::fs::write(rig.dir.join("file"), "x").unwrap();
    for workspace in [
        PathBuf::from("."),
        rig.dir.join("absent"),
        rig.dir.join("file"),
    ] {
        let mut request = rig.request("true");
        request.workspace = workspace;
        let err = rig.run(&request).await.unwrap_err();
        assert_eq!(err.kind, StepErrorKind::Failed);
        assert!(err.message.contains("workspace"), "{err}");
    }
}

#[tokio::test]
async fn a_non_zero_exit_fails_or_is_a_result() {
    let rig = Rig::new("exit");
    let mut request = rig.request("echo partial; echo marker >&2; exit 3");
    let err = rig.run(&request).await.unwrap_err();
    assert_eq!(err.kind, StepErrorKind::Failed);
    assert!(err.message.contains("code 3"), "{err}");
    assert!(err.message.contains("marker"), "{err}");
    request.non_zero_exit = NonZeroExit::Result;
    let result = rig.run(&request).await.unwrap();
    assert_eq!(result["code"], 3);
    assert_eq!(result["stdout"], "partial\n");
}

#[tokio::test]
async fn the_error_of_a_failed_command_has_only_the_end_of_stderr() {
    let rig = Rig::new("exit-tail");
    let err = rig
        .run(&rig.request("echo first >&2; head -c 5000 /dev/zero | tr '\\0' x >&2; exit 1"))
        .await
        .unwrap_err();
    assert!(!err.message.contains("first"), "{err}");
    assert!(err.message.len() < 2200, "{}", err.message.len());
}

#[tokio::test]
async fn death_by_signal_fails_under_both_settings() {
    let rig = Rig::new("signal");
    for setting in [NonZeroExit::Fail, NonZeroExit::Result] {
        let mut request = rig.request("kill -KILL $$");
        request.non_zero_exit = setting;
        let err = rig.run(&request).await.unwrap_err();
        assert_eq!(err.kind, StepErrorKind::Failed);
        assert!(err.message.contains("signal"), "{err}");
    }
}

#[tokio::test]
async fn output_over_the_cap_keeps_the_tail_and_does_not_block_the_command() {
    let rig = Rig::new("cap");
    let script = "head -c 4000000 /dev/zero | tr '\\0' a; echo END; \
                  head -c 3000000 /dev/zero | tr '\\0' b >&2; echo FIN >&2";
    let result = rig.run(&rig.request(script)).await.unwrap();
    assert_eq!(result["code"], 0);
    for (stream, flag, end) in [
        ("stdout", "stdoutTruncated", "aEND\n"),
        ("stderr", "stderrTruncated", "bFIN\n"),
    ] {
        assert_eq!(result[flag], true);
        // As a JSON string, where the newlines take two bytes.
        let encoded = serde_json::to_string(text(&result, stream)).unwrap();
        assert_eq!(encoded.len() - 2, OUTPUT_TAIL_BYTES);
        assert!(text(&result, stream).ends_with(end));
    }
}

#[tokio::test]
async fn a_helper_left_running_is_killed_when_the_command_ends() {
    let rig = Rig::new("helper");
    // A runner that waited for the helper would not return.
    let result = rig
        .run(&rig.request("sleep 86400 & echo $!"))
        .await
        .unwrap();
    gone(text(&result, "stdout").trim()).await;
}

#[tokio::test]
async fn the_default_limit_applies_to_a_step_without_one() {
    let rig = Rig::new("default-limit");
    let runner = CommandRunner::new(
        HarnessEnvironment {
            sessions_root: rig.dir.join("sessions"),
            sandbox: SandboxConfig::None {},
            harness_user: None,
        },
        Duration::from_millis(200),
    );
    let err = runner.run(&rig.request("sleep 86400")).await.unwrap_err();
    assert_eq!(err.kind, StepErrorKind::TimedOut);
}

#[tokio::test]
async fn a_very_long_limit_does_not_overflow() {
    let rig = Rig::new("long-limit");
    let mut request = rig.request("true");
    request.timeout = Some(Duration::MAX);
    assert_eq!(rig.run(&request).await.unwrap()["code"], 0);
}

#[tokio::test]
async fn dropping_the_future_kills_the_group() {
    let rig = Rig::new("drop");
    let runner = rig.runner(SandboxConfig::None {});
    let request = rig.request("sleep 86400 & echo $! > pid; wait");
    let pid_file = rig.workspace().join("pid");
    let pid = {
        let run = runner.run(&request);
        tokio::select! {
            result = run => panic!("the command ended: {result:?}"),
            pid = read_pid(&pid_file) => pid,
        }
    };
    gone(&pid).await;
}

/// What `fake-srt` recorded for the command session.
fn srt_record(rig: &Rig) -> Value {
    let text = std::fs::read_to_string(rig.session().join("fake-srt-record.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn srt_is_started_in_the_start_directory_and_the_command_in_the_workspace() {
    let rig = Rig::new("start-dir");
    let result = rig
        .runner(fake_srt())
        .run(&rig.request("pwd"))
        .await
        .unwrap();
    let start = std::fs::canonicalize(rig.session().join("start")).unwrap();
    assert_eq!(srt_record(&rig)["cwd"], json!(start));
    let workspace = std::fs::canonicalize(rig.workspace()).unwrap();
    assert_eq!(
        text(&result, "stdout"),
        format!("{}\n", workspace.display())
    );
}

#[tokio::test]
async fn a_workspace_path_with_a_space_and_a_quote_is_the_working_directory() {
    let rig = Rig::new("odd-path");
    let workspace = rig.dir.join("it's a work dir");
    std::fs::create_dir(&workspace).unwrap();
    let mut request = rig.request("pwd; echo made > relative");
    request.workspace.clone_from(&workspace);
    let real = std::fs::canonicalize(&workspace).unwrap();
    for sandbox in [SandboxConfig::None {}, fake_srt()] {
        let result = rig.runner(sandbox).run(&request).await.unwrap();
        assert_eq!(text(&result, "stdout"), format!("{}\n", real.display()));
        let made = workspace.join("relative");
        assert_eq!(std::fs::read_to_string(&made).unwrap(), "made\n");
        std::fs::remove_file(made).unwrap();
    }
}

#[tokio::test]
async fn a_workspace_that_goes_away_before_the_command_fails_under_both_settings() {
    let rig = Rig::new("vanishes");
    for setting in [NonZeroExit::Fail, NonZeroExit::Result] {
        std::fs::create_dir_all(rig.workspace()).unwrap();
        // Makes `fake-srt` delete the workspace, after the runner has checked that it exists.
        std::fs::write(rig.workspace().join("fake-srt-remove-this-directory"), "").unwrap();
        let mut request = rig.request("echo ran");
        request.non_zero_exit = setting;
        let err = rig.runner(fake_srt()).run(&request).await.unwrap_err();
        assert_eq!(err.kind, StepErrorKind::Failed);
        for part in [
            "the command did not start",
            "workcell: cannot enter the workspace",
        ] {
            assert!(err.message.contains(part), "{err}");
        }
        assert!(!rig.workspace().exists());
    }
}

#[tokio::test]
async fn git_commits_files_in_a_subdirectory_of_the_workspace() {
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: git is not on PATH");
        return;
    }
    let rig = Rig::new("subdir-git");
    let script = "mkdir sub && cd sub && git init -q . && echo a > one && echo b > two && \
                  git add -A && git -c user.name=cell -c user.email=cell@example.com \
                  commit -q -m first && git log --format=%s && git ls-files";
    let result = rig.run(&rig.request(script)).await.unwrap();
    assert_eq!(text(&result, "stdout"), "first\none\ntwo\n");
    assert!(rig.workspace().join("sub").join(".git").is_dir());
}

#[tokio::test]
async fn the_allowed_domains_of_commands_reach_srt_and_open_https_for_git() {
    let script = "printf %s \"$GIT_ALLOW_PROTOCOL\"";
    for (domains, protocols) in [
        (vec![], "file"),
        (vec!["git.example.com", "*.example.org"], "file:https"),
    ] {
        let rig = Rig::new("domains");
        let list: Vec<String> = domains.iter().map(|d| (*d).to_owned()).collect();
        for sandbox in [SandboxConfig::None {}, fake_srt()] {
            let runner = rig.runner(sandbox).with_allowed_domains(list.clone());
            let result = runner.run(&rig.request(script)).await.unwrap();
            assert_eq!(text(&result, "stdout"), protocols);
        }
        // The list `fake_srt` gives agents (`example.com`) is not the one commands get.
        assert_eq!(
            srt_record(&rig)["settings"]["network"]["allowedDomains"],
            json!(domains)
        );
    }
}

#[tokio::test]
async fn command_steps_never_get_the_model_listener() {
    let rig = Rig::new("model-port");
    let mut sandbox = fake_srt();
    if let SandboxConfig::Srt {
        model_loopback_port,
        ..
    } = &mut sandbox
    {
        *model_loopback_port = Some(4000);
    }
    rig.runner(sandbox)
        .with_allowed_domains(vec!["git.example.com".to_owned()])
        .run(&rig.request("true"))
        .await
        .unwrap();
    assert_eq!(
        srt_record(&rig)["settings"]["network"]["allowedDomains"],
        json!(["git.example.com"])
    );
}

#[tokio::test]
async fn srt_gets_no_network_and_four_writable_paths() {
    let rig = Rig::new("settings");
    rig.runner(fake_srt())
        .run(&rig.request("true"))
        .await
        .unwrap();
    let session = rig.session();
    for dir in ["home", "tmp", "start"] {
        assert!(session.join(dir).is_dir(), "{dir}");
    }
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(session.join("fake-srt-record.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        record["settings"],
        json!({
            "enableWeakerNestedSandbox": false,
            "network": {"allowedDomains": [], "deniedDomains": []},
            "filesystem": {
                "denyRead": ["/run/secrets/example"],
                "allowWrite": [
                    rig.workspace(),
                    session.join("home"),
                    session.join("tmp"),
                    session.join("start")
                ],
                "denyWrite": []
            }
        })
    );
    let argv: Vec<String> = serde_json::from_value(record["argv"].clone()).unwrap();
    let expected = [
        "--settings".to_owned(),
        session.join("srt-settings.json").display().to_string(),
        "--".to_owned(),
        "env".to_owned(),
        format!("TMPDIR={}", session.join("tmp").display()),
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        WORKSPACE_WRAPPER.to_owned(),
        "sh".to_owned(),
        rig.workspace().display().to_string(),
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        "true".to_owned(),
        "sh".to_owned(),
    ];
    assert_eq!(argv[1..], expected);
}

/// The `.git` protection is for agent steps only (docs/adr/0037, D4).
#[tokio::test]
async fn a_command_step_in_a_repository_is_denied_nothing_and_creates_nothing_in_git() {
    let rig = Rig::new("command-git");
    let git = rig.workspace().join(".git");
    std::fs::create_dir(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(git.join("config"), "[core]\n").unwrap();
    let runner = rig.runner(fake_srt()).with_git_route(Some(git_route()));
    for request in [rig.request("true"), forge(&rig, "true")] {
        runner.run(&request).await.unwrap();
        let settings = &srt_record(&rig)["settings"];
        assert_eq!(settings["filesystem"]["denyWrite"], json!([]));
        let mut names: Vec<_> = std::fs::read_dir(&git)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["HEAD", "config"]);
    }
}

const WORKSPACE_SETTINGS: &str = "srt-settings.json";
const FORGE_SETTINGS: &str = "srt-settings-forge-git.json";
const ROUTE_ENTRIES: [&str; 2] = ["git-route.workcell.internal:4101", "127.0.0.1:4101"];

fn git_route() -> GitRouteConfig {
    GitRouteConfig {
        host: "git-route.workcell.internal".to_owned(),
        port: 4101,
    }
}

/// `command` as a `forge-git` step.
fn forge(rig: &Rig, command: &str) -> CommandRequest {
    let mut request = rig.request(command);
    request.profile = SandboxProfile::ForgeGit;
    request
}

/// A settings file of the command session.
fn settings_file(rig: &Rig, name: &str) -> Value {
    let text = std::fs::read_to_string(rig.session().join(name)).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// Runs the request and returns what `fake-srt` recorded, checking that srt was given `file`.
async fn record_of(
    runner: &CommandRunner,
    rig: &Rig,
    request: &CommandRequest,
    file: &str,
) -> Value {
    runner.run(request).await.unwrap();
    let record = srt_record(rig);
    assert_eq!(record["argv"][1], "--settings");
    assert_eq!(record["argv"][2], json!(rig.session().join(file)));
    assert_eq!(record["settings"], settings_file(rig, file));
    record
}

#[tokio::test]
async fn a_forge_git_step_gets_its_own_settings_with_the_route_and_nothing_else() {
    let rig = Rig::new("forge-settings");
    let mut sandbox = fake_srt();
    if let SandboxConfig::Srt {
        model_loopback_port,
        ..
    } = &mut sandbox
    {
        *model_loopback_port = Some(4000);
    }
    let runner = rig
        .runner(sandbox)
        .with_allowed_domains(vec!["git.example.com".to_owned()])
        .with_git_route(Some(git_route()));

    let workspace = record_of(&runner, &rig, &rig.request("true"), WORKSPACE_SETTINGS).await;
    let forge = record_of(&runner, &rig, &forge(&rig, "true"), FORGE_SETTINGS).await;

    assert_eq!(
        forge["settings"]["network"],
        json!({"allowedDomains": ROUTE_ENTRIES, "deniedDomains": []})
    );
    let session = rig.session();
    assert_eq!(
        forge["settings"]["filesystem"],
        json!({
            "denyRead": ["/run/secrets/example"],
            "allowWrite": [
                rig.workspace(),
                session.join("home"),
                session.join("tmp"),
                session.join("start")
            ],
            "denyWrite": []
        })
    );
    assert_eq!(
        forge["settings"]["filesystem"],
        workspace["settings"]["filesystem"]
    );
}

#[tokio::test]
async fn a_forge_git_step_may_use_file_and_http_and_is_otherwise_hardened_like_any_step() {
    let rig = Rig::new("forge-env");
    for domains in [vec![], vec!["git.example.com".to_owned()]] {
        let runner = rig
            .runner(fake_srt())
            .with_allowed_domains(domains)
            .with_git_route(Some(git_route()));
        let git_env = |result: &Value| {
            let mut env = printed_env(text(result, "stdout"));
            env.retain(|name, _| name.starts_with("GIT_") || name == "HOME" || name == "TMPDIR");
            env
        };
        let mut workspace = git_env(&runner.run(&rig.request("env")).await.unwrap());
        let mut forge = git_env(&runner.run(&forge(&rig, "env")).await.unwrap());

        assert_eq!(forge.remove("GIT_ALLOW_PROTOCOL").unwrap(), "file:http");
        workspace.remove("GIT_ALLOW_PROTOCOL").unwrap();
        assert_eq!(forge["GIT_CONFIG_COUNT"], "3");
        assert_eq!(forge, workspace);
    }
}

#[tokio::test]
async fn a_git_route_changes_nothing_for_a_workspace_step() {
    let script = "printf %s \"$GIT_ALLOW_PROTOCOL\"";
    for (domains, protocols) in [(vec![], "file"), (vec!["git.example.com"], "file:https")] {
        let rig = Rig::new("forge-unused");
        let runner = rig
            .runner(fake_srt())
            .with_allowed_domains(domains.iter().map(|d| (*d).to_owned()).collect())
            .with_git_route(Some(git_route()));
        let result = runner.run(&rig.request(script)).await.unwrap();
        assert_eq!(text(&result, "stdout"), protocols);
        let record = srt_record(&rig);
        assert_eq!(
            record["argv"][2],
            json!(rig.session().join(WORKSPACE_SETTINGS))
        );
        assert_eq!(
            record["settings"]["network"]["allowedDomains"],
            json!(domains)
        );
        assert!(!rig.session().join(FORGE_SETTINGS).exists());
    }
}

#[tokio::test]
async fn each_profile_of_a_run_keeps_its_own_settings_in_either_order() {
    use SandboxProfile::{ForgeGit, Workspace};
    for order in [
        [Workspace, ForgeGit, Workspace],
        [ForgeGit, Workspace, ForgeGit],
    ] {
        let rig = Rig::new("both-profiles");
        let runner = rig
            .runner(fake_srt())
            .with_allowed_domains(vec!["git.example.com".to_owned()])
            .with_git_route(Some(git_route()));
        let mut filesystems = Vec::new();
        let mut homes = Vec::new();
        for (done, profile) in order.iter().enumerate() {
            let mut request = rig.request("printf '%s|%s|' \"$HOME\" \"$TMPDIR\"; pwd");
            request.profile = *profile;
            let result = runner.run(&request).await.unwrap();
            homes.push(text(&result, "stdout").to_owned());
            let record = srt_record(&rig);
            filesystems.push((
                record["settings"]["filesystem"].clone(),
                record["cwd"].clone(),
            ));
            // Every file written so far still holds its own list.
            for written in &order[..=done] {
                let (file, domains) = match written {
                    Workspace => (WORKSPACE_SETTINGS, json!(["git.example.com"])),
                    ForgeGit => (FORGE_SETTINGS, json!(ROUTE_ENTRIES)),
                };
                assert_eq!(
                    settings_file(&rig, file)["network"]["allowedDomains"],
                    domains,
                    "{order:?}, after step {done}"
                );
            }
        }
        assert!(homes.iter().all(|home| *home == homes[0]), "{homes:?}");
        assert!(
            filesystems.iter().all(|seen| *seen == filesystems[0]),
            "{filesystems:?}"
        );
    }
}

#[tokio::test]
async fn a_symlinked_forge_git_settings_file_is_replaced() {
    use std::os::unix::fs::MetadataExt;
    let rig = Rig::new("forge-link");
    let runner = rig.runner(fake_srt()).with_git_route(Some(git_route()));
    let outside = rig.dir.join("outside.json");
    std::fs::write(&outside, "outside").unwrap();
    std::fs::create_dir_all(rig.session()).unwrap();
    let planted = rig.session().join(FORGE_SETTINGS);
    std::os::unix::fs::symlink(&outside, &planted).unwrap();

    record_of(&runner, &rig, &forge(&rig, "true"), FORGE_SETTINGS).await;
    runner.run(&rig.request("true")).await.unwrap();

    let file = std::fs::symlink_metadata(&planted).unwrap();
    assert!(file.file_type().is_file());
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside");
    assert_eq!(
        settings_file(&rig, FORGE_SETTINGS)["network"]["allowedDomains"],
        json!(ROUTE_ENTRIES)
    );
    let other = std::fs::symlink_metadata(rig.session().join(WORKSPACE_SETTINGS)).unwrap();
    assert_eq!((file.mode(), file.gid()), (other.mode(), other.gid()));
}

#[test]
fn the_forge_git_settings_of_a_harness_user_have_its_group_and_replace_an_entry() {
    let rig = Rig::new("forge-setpriv");
    run_with_fake_setpriv(&rig, "inner_forge_settings_of_a_harness_user");
}

#[tokio::test]
async fn inner_forge_settings_of_a_harness_user() {
    use std::os::unix::fs::MetadataExt;
    if std::env::var_os(STUB_DIR_ENV).is_none() {
        return;
    }
    let rig = Rig::new("forge-setpriv-inner");
    let gid = other_group(std::fs::metadata(&rig.dir).unwrap().gid());
    let runner = CommandRunner::new(
        HarnessEnvironment {
            sessions_root: rig.dir.join("sessions"),
            sandbox: fake_srt(),
            harness_user: Some(HarnessUser { uid: 4242, gid }),
        },
        NO_LIMIT,
    )
    .with_git_route(Some(git_route()));
    // A hard link to an outside file sits where the settings go.
    let outside = rig.dir.join("outside.json");
    std::fs::write(&outside, "outside").unwrap();
    let before = std::fs::metadata(&outside).unwrap();
    std::fs::create_dir_all(rig.session()).unwrap();
    std::fs::hard_link(&outside, rig.session().join(FORGE_SETTINGS)).unwrap();

    record_of(&runner, &rig, &forge(&rig, "true"), FORGE_SETTINGS).await;
    runner.run(&rig.request("true")).await.unwrap();

    for name in [FORGE_SETTINGS, WORKSPACE_SETTINGS] {
        let file = std::fs::symlink_metadata(rig.session().join(name)).unwrap();
        assert_eq!(file.mode() & 0o7777, 0o640, "{name}");
        assert_eq!(file.gid(), gid, "{name}");
        assert_eq!(file.nlink(), 1, "{name}");
    }
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside");
    let after = std::fs::metadata(&outside).unwrap();
    assert_eq!((after.mode(), after.gid()), (before.mode(), before.gid()));
}

#[tokio::test]
async fn the_runner_refuses_forge_git_without_a_route_or_without_a_sandbox() {
    let rig = Rig::new("forge-refused");
    for (runner, want) in [
        (rig.runner(fake_srt()), "needs a git route"),
        (rig.runner(SandboxConfig::None {}), "needs the srt sandbox"),
        (
            rig.runner(SandboxConfig::None {})
                .with_git_route(Some(git_route())),
            "needs the srt sandbox",
        ),
    ] {
        let err = runner.run(&forge(&rig, "touch ran")).await.unwrap_err();
        assert_eq!(err.kind, StepErrorKind::Failed);
        assert!(err.message.contains(want), "{err}");
        assert!(!rig.workspace().join("ran").exists());
        // Refused before anything was prepared.
        assert!(!rig.session().exists());
    }
}

#[tokio::test]
async fn output_just_under_the_cap_is_not_flagged() {
    let rig = Rig::new("under-cap");
    let script = format!("head -c {} /dev/zero | tr '\\0' a", OUTPUT_TAIL_BYTES - 1);
    let result = rig.run(&rig.request(&script)).await.unwrap();
    assert_eq!(text(&result, "stdout").len(), OUTPUT_TAIL_BYTES - 1);
    assert_eq!(result["stdoutTruncated"], false);
}

#[tokio::test]
async fn under_srt_a_command_that_is_too_long_fails_before_it_starts() {
    let rig = Rig::new("too-long");
    // The wrapper, the workspace path, the script, one argument and `N=xy` make exactly the limit.
    let fixed = WORKSPACE_WRAPPER.len() + rig.workspace().as_os_str().len();
    let script = format!("touch ran #{}", "x".repeat(SRT_COMMAND_LIMIT_BYTES - 1000));
    let mut request = rig.request(&script);
    request.environment = pairs(&[("N", "xy")]);
    request.arguments = vec!["a".repeat(SRT_COMMAND_LIMIT_BYTES - fixed - script.len() - 4)];
    rig.runner(fake_srt()).run(&request).await.unwrap();
    std::fs::remove_file(rig.workspace().join("ran")).unwrap();
    std::fs::remove_dir_all(rig.dir.join("sessions")).unwrap();

    request.arguments[0].push('a');
    let err = rig.runner(fake_srt()).run(&request).await.unwrap_err();
    assert_eq!(err.kind, StepErrorKind::Failed);
    for part in [SRT_COMMAND_LIMIT_BYTES, SRT_COMMAND_LIMIT_BYTES + 1] {
        assert!(err.message.contains(&format!("{part} bytes")), "{err}");
    }
    assert!(!rig.workspace().join("ran").exists());
    assert!(!rig.dir.join("sessions").exists());
    // Without srt there is no such limit.
    rig.run(&request).await.unwrap();
    assert!(rig.workspace().join("ran").exists());
}

#[tokio::test]
async fn the_step_path_does_not_choose_the_shell() {
    let rig = Rig::new("shell-path");
    // Run as `sh`, `fake-srt` refuses its arguments and fails.
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_fake-srt"), rig.workspace().join("sh")).unwrap();
    let mut request = rig.request("echo right");
    request.environment = pairs(&[("PATH", &rig.workspace().display().to_string())]);
    let result = rig.run(&request).await.unwrap();
    assert_eq!(text(&result, "stdout"), "right\n");
}

/// Set for the child of this binary that has `fake-setpriv` on its PATH.
const STUB_DIR_ENV: &str = "WC_COMMAND_STUB_DIR";

/// Runs the test `inner` in a child of this binary that finds `fake-setpriv` as `setpriv`, through
/// a link in the rig's directory, which is where the stand-in records its calls.
fn run_with_fake_setpriv(rig: &Rig, inner: &str) {
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_fake-setpriv"), rig.dir.join("setpriv"))
        .unwrap();
    let path = format!(
        "{}:{}",
        rig.dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", inner, "--nocapture"])
        .env("PATH", path)
        .env(STUB_DIR_ENV, &rig.dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_command_with_a_harness_user_is_started_through_setpriv() {
    let rig = Rig::new("setpriv");
    run_with_fake_setpriv(&rig, "inner_setpriv");
}

#[tokio::test]
async fn inner_setpriv() {
    use std::os::unix::fs::MetadataExt;
    let Some(stub_dir) = std::env::var_os(STUB_DIR_ENV).map(PathBuf::from) else {
        return;
    };
    let rig = Rig::new("setpriv-inner");
    // The test's own group, so that handing the session directory to it needs no privilege.
    let gid = std::fs::metadata(&rig.dir).unwrap().gid();
    let runner = CommandRunner::new(
        HarnessEnvironment {
            sessions_root: rig.dir.join("sessions"),
            sandbox: SandboxConfig::None {},
            harness_user: Some(HarnessUser { uid: 4242, gid }),
        },
        NO_LIMIT,
    );
    let result = runner.run(&rig.request("echo ran")).await.unwrap();
    assert_eq!(text(&result, "stdout"), "ran\n");
    let calls = std::fs::read_to_string(stub_dir.join("argv.log")).unwrap();
    assert_eq!(
        calls.lines().next().unwrap(),
        format!(
            "--reuid 4242 --regid {gid} --clear-groups --inh-caps=-all --ambient-caps=-all -- \
             /bin/sh -c {WORKSPACE_WRAPPER} sh {} /bin/sh -c echo ran sh",
            rig.workspace().display()
        )
    );
}

#[test]
fn the_start_directory_of_a_harness_user_is_like_tmp_and_is_removed_with_the_run() {
    let rig = Rig::new("setpriv-start");
    run_with_fake_setpriv(&rig, "inner_start_directory");
}

/// A group of this process other than `not`, so that handing a directory to it shows; `not` when
/// there is none.
fn other_group(not: u32) -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("Groups:"))?
                .split_whitespace()
                .filter_map(|group| group.parse().ok())
                .find(|&group| group != not && group != 0)
        })
        .unwrap_or(not)
}

#[tokio::test]
async fn inner_start_directory() {
    use std::os::unix::fs::MetadataExt;
    let Some(stub_dir) = std::env::var_os(STUB_DIR_ENV).map(PathBuf::from) else {
        return;
    };
    let rig = Rig::new("setpriv-start-inner");
    let gid = other_group(std::fs::metadata(&rig.dir).unwrap().gid());
    let environment = HarnessEnvironment {
        sessions_root: rig.dir.join("sessions"),
        sandbox: SandboxConfig::None {},
        harness_user: Some(HarnessUser { uid: 4242, gid }),
    };
    let runner = CommandRunner::new(environment.clone(), NO_LIMIT);
    runner.run(&rig.request("true")).await.unwrap();
    let start = std::fs::metadata(rig.session().join("start")).unwrap();
    let tmp = std::fs::metadata(rig.session().join("tmp")).unwrap();
    assert_eq!(start.mode() & 0o7777, 0o2770);
    assert_eq!(start.mode(), tmp.mode());
    assert_eq!((start.gid(), tmp.gid()), (gid, gid));

    let workflow = parse_workflow(
        "document:\n  dsl: 1.0.0\n  namespace: e\n  name: n\n  version: \"1\"\n\
         do:\n  - a: { run: { shell: { command: 'true' } } }\n",
    )
    .unwrap();
    let executor = AcpExecutor::from_agents(AgentTable::new(), environment);
    let outcome = LocalEngine::new(EventLog::open_in_memory().unwrap(), executor)
        .with_commands(runner, rig.workspace())
        .run(RUN, &workflow, json!({}))
        .await
        .unwrap();
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "{outcome:?}"
    );
    assert!(!rig.dir.join("sessions").join(RUN).exists());
    // The clean-up emptied `start` as the harness user.
    let calls = std::fs::read_to_string(stub_dir.join("argv.log")).unwrap();
    let start = rig.session().join("start").display().to_string();
    assert!(
        calls
            .lines()
            .any(|call| call.contains(" -- find ") && call.contains(&start)),
        "{calls}"
    );
}

#[tokio::test]
async fn a_process_that_left_the_group_does_not_hold_up_the_step() {
    if std::process::Command::new("setsid")
        .arg("true")
        .status()
        .is_err()
    {
        eprintln!("skipped: setsid is not on PATH");
        return;
    }
    let rig = Rig::new("setsid");
    // The shell waits until the helper has its own session, out of reach of the group signals, and
    // gives up when the helper ends without saying so.
    let script = "setsid sh -c 'echo $$ > pid; exec sleep 86400' & \
                  while [ ! -s pid ]; do kill -0 $! 2>/dev/null || [ -s pid ] || exit 1; \
                  sleep 0.05; done; echo done";
    let started = Instant::now();
    let result = rig.run(&rig.request(script)).await;
    let elapsed = started.elapsed();
    let pid = written_pid(&rig.workspace().join("pid")).expect("the helper started");
    let survived = is_alive(&pid);
    // Ours to end: the runner cannot.
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &pid])
        .status();
    assert_eq!(text(&result.unwrap(), "stdout"), "done\n");
    assert!(survived, "the helper did not leave the group");
    // The drain wait of two seconds.
    assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
}

/// `fake-srt` told to act as a launcher that goes wrong in the way `mode` names. The mode is a file
/// in the workspace, which is the first writable path `fake-srt` sees.
fn launcher(rig: &Rig, mode: &str) -> SandboxConfig {
    std::fs::write(rig.workspace().join("fake-srt-launcher"), mode).unwrap();
    fake_srt()
}

/// Runs a command behind the launcher `mode` under both exit code settings and returns the two
/// errors, which must be of kind `Failed`. The command must not have run.
async fn errors_behind(rig: &Rig, mode: &str) -> Vec<String> {
    let runner = rig.runner(launcher(rig, mode));
    let mut messages = Vec::new();
    for setting in [NonZeroExit::Fail, NonZeroExit::Result] {
        let mut request = rig.request("touch ran");
        request.non_zero_exit = setting;
        let err = runner.run(&request).await.unwrap_err();
        assert_eq!(err.kind, StepErrorKind::Failed, "{err}");
        messages.push(err.message);
    }
    assert!(!rig.workspace().join("ran").exists());
    messages
}

#[tokio::test]
async fn a_launcher_that_fails_before_the_wrapper_is_a_command_that_did_not_start() {
    let rig = Rig::new("launcher-fails");
    let expected = "the command did not start: the sandbox or launcher ended first \
                    (exit status: 1); stderr ends: launcher: no namespaces\n";
    for message in errors_behind(&rig, "fail").await {
        assert_eq!(message, expected);
    }
}

#[tokio::test]
async fn a_launcher_that_exits_zero_without_running_anything_did_not_start_the_command() {
    let rig = Rig::new("launcher-nothing");
    let expected =
        "the command did not start: the sandbox or launcher ended first (exit status: 0)";
    for message in errors_behind(&rig, "nothing").await {
        assert_eq!(message, expected);
    }
}

#[tokio::test]
async fn a_launcher_warning_stays_in_stderr_and_the_marker_does_not() {
    let rig = Rig::new("launcher-warns");
    let sandbox = launcher(&rig, "warn");
    let result = rig
        .runner(sandbox)
        .run(&rig.request("echo out; echo err >&2"))
        .await
        .unwrap();
    assert_eq!(result["code"], 0);
    assert_eq!(text(&result, "stdout"), "out\n");
    assert_eq!(text(&result, "stderr"), "launcher: warning\nerr\n");
}

#[tokio::test]
async fn the_marker_is_not_in_stderr_but_the_same_line_from_the_script_is() {
    let rig = Rig::new("marker");
    for sandbox in [SandboxConfig::None {}, fake_srt()] {
        let runner = rig.runner(sandbox);
        let quiet = runner.run(&rig.request("true")).await.unwrap();
        assert_eq!(text(&quiet, "stderr"), "");
        let echoed = runner
            .run(&rig.request("echo 'workcell: command started' >&2"))
            .await
            .unwrap();
        assert_eq!(text(&echoed, "stderr"), "workcell: command started\n");
    }
}

#[tokio::test]
async fn a_time_limit_passed_before_the_command_started_is_a_timeout() {
    let rig = Rig::new("launcher-sleeps");
    let sandbox = launcher(&rig, "sleep");
    let mut request = rig.request("touch ran");
    request.timeout = Some(Duration::from_secs(1));
    let err = rig.runner(sandbox).run(&request).await.unwrap_err();
    assert_eq!(err.kind, StepErrorKind::TimedOut);
    assert_eq!(err.message, "the command ran longer than 1s");
    assert!(!rig.workspace().join("ran").exists());
}
