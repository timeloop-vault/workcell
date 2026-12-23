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
use workcell_engine::model::NonZeroExit;
use workcell_engine::{
    Engine, EventLog, HarnessEnvironment, HarnessUser, LocalEngine, RunOutcome, SandboxConfig,
    StepError, StepErrorKind, parse_workflow,
};

const RUN: &str = "r1";
/// A variable Cargo sets for every test run. Setting one here would need `unsafe`, so the test
/// process's own `CARGO_MANIFEST_DIR` stands for a secret in the engine's environment.
const CANARY_NAME: &str = "CARGO_MANIFEST_DIR";
/// The same for a secret-looking name: an obviously fake value, set on a child of this binary.
const SECRET_NAME: &str = "EXAMPLE_API_TOKEN";
const SECRET_VALUE: &str = "not-a-real-secret";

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
            Duration::from_secs(60),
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

async fn gone_soon(pid: &str) -> bool {
    for _ in 0..100 {
        if !is_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// The pid a script wrote to `file`.
async fn read_pid(file: &Path) -> String {
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(file)
            && text.ends_with('\n')
        {
            return text.trim().to_owned();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no pid in {}", file.display());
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
    let started = Instant::now();
    let result = rig.run(&rig.request("sleep 60 & echo $!")).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(gone_soon(text(&result, "stdout").trim()).await);
}

#[tokio::test]
async fn the_time_limit_ends_the_whole_group() {
    let rig = Rig::new("timeout");
    // The shell and its grandchild both ignore TERM, so only the KILL ends them.
    let mut request =
        rig.request("trap '' TERM; sh -c 'sleep 60 & echo $! > pid; wait' & wait; sleep 60");
    request.timeout = Some(Duration::from_secs(1));
    request.non_zero_exit = NonZeroExit::Result;
    let started = Instant::now();
    let err = rig.run(&request).await.unwrap_err();
    let elapsed = started.elapsed();
    assert_eq!(err.kind, StepErrorKind::TimedOut);
    assert_eq!(err.message, "the command ran longer than 1s");
    // The limit and the TERM grace of two seconds.
    assert!(elapsed >= Duration::from_secs(3), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
    let pid = read_pid(&rig.workspace().join("pid")).await;
    assert!(gone_soon(&pid).await, "the grandchild survived");
}

#[tokio::test]
async fn the_time_limit_sends_term_first() {
    let rig = Rig::new("term");
    let mut request = rig.request("trap 'echo got > term; exit 0' TERM; sleep 60 & wait");
    request.timeout = Some(Duration::from_secs(1));
    let err = rig.run(&request).await.unwrap_err();
    assert_eq!(err.kind, StepErrorKind::TimedOut);
    assert!(rig.workspace().join("term").exists());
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
    let err = runner.run(&rig.request("sleep 60")).await.unwrap_err();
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
    let request = rig.request("sleep 60 & echo $! > pid; wait");
    let pid_file = rig.workspace().join("pid");
    let pid = {
        let run = runner.run(&request);
        tokio::select! {
            result = run => panic!("the command ended: {result:?}"),
            pid = read_pid(&pid_file) => pid,
        }
    };
    assert!(gone_soon(&pid).await, "the helper survived");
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
            &rig.workspace().display().to_string(),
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
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new("shell-path");
    let fake = rig.workspace().join("sh");
    std::fs::write(&fake, "#!/bin/sh\necho wrong\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut request = rig.request("echo right");
    request.environment = pairs(&[("PATH", &rig.workspace().display().to_string())]);
    let result = rig.run(&request).await.unwrap();
    assert_eq!(text(&result, "stdout"), "right\n");
}

/// Set for the child of this binary that has the stub `setpriv` on its PATH.
const STUB_DIR_ENV: &str = "WC_COMMAND_STUB_DIR";

#[test]
fn a_command_with_a_harness_user_is_started_through_setpriv() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new("setpriv");
    // Records its arguments, then runs what follows `--` as the test's own uid.
    let stub = rig.dir.join("setpriv");
    std::fs::write(
        &stub,
        "#!/bin/sh\necho \"$*\" >> \"$(dirname \"$0\")/argv.log\"\n\
         while [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        rig.dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "inner_setpriv", "--nocapture"])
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
        Duration::from_secs(60),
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
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new("setpriv-start");
    // Records its arguments, then runs what follows `--` as the test's own uid.
    let stub = rig.dir.join("setpriv");
    std::fs::write(
        &stub,
        "#!/bin/sh\necho \"$*\" >> \"$(dirname \"$0\")/argv.log\"\n\
         while [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        rig.dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "inner_start_directory", "--nocapture"])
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
    let runner = CommandRunner::new(environment.clone(), Duration::from_secs(60));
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
    // The shell waits until the helper has its own session, out of reach of the group signals.
    let script = "setsid sh -c 'echo $$ > pid; exec sleep 30' & \
                  while [ ! -s pid ]; do sleep 0.05; done; echo done";
    let started = Instant::now();
    let result = rig.run(&rig.request(script)).await;
    let elapsed = started.elapsed();
    let pid = read_pid(&rig.workspace().join("pid")).await;
    let survived = is_alive(&pid);
    // Ours to end: the runner cannot.
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &pid])
        .status();
    assert_eq!(text(&result.unwrap(), "stdout"), "done\n");
    assert!(survived, "the helper did not leave the group");
    // The drain wait of two seconds.
    assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
}

/// A stand-in for srt that is a shell script: `body` runs with srt's arguments. A child process
/// writes it, so that no test running at the same time can inherit a write handle to it ("text file
/// busy").
fn stub_srt(rig: &Rig, body: &str) -> SandboxConfig {
    let stub = rig.dir.join("stub-srt");
    let status = std::process::Command::new("sh")
        .args([
            "-c",
            "printf '#!/bin/sh\\n%s\\n' \"$2\" > \"$1\" && chmod 755 \"$1\"",
            "sh",
        ])
        .arg(&stub)
        .arg(body)
        .status()
        .unwrap();
    assert!(status.success());
    SandboxConfig::Srt {
        command: stub.display().to_string(),
        weaker_nested: false,
        allowed_domains: Vec::new(),
        deny_read: Vec::new(),
    }
}

/// Runs a command behind the launcher `body` under both exit code settings and returns the two
/// errors, which must be of kind `Failed`. The command must not have run.
async fn errors_behind(rig: &Rig, body: &str) -> Vec<String> {
    let runner = rig.runner(stub_srt(rig, body));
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
    let expected = format!(
        "the command did not start in the workspace {} (exit status: 1); stderr ends: \
         launcher: no namespaces\n",
        rig.workspace().display()
    );
    for message in errors_behind(&rig, "echo 'launcher: no namespaces' >&2; exit 1").await {
        assert_eq!(message, expected);
    }
}

#[tokio::test]
async fn a_launcher_that_exits_zero_without_running_anything_did_not_start_the_command() {
    let rig = Rig::new("launcher-nothing");
    let expected = format!(
        "the command did not start in the workspace {} (exit status: 0)",
        rig.workspace().display()
    );
    for message in errors_behind(&rig, "exit 0").await {
        assert_eq!(message, expected);
    }
}

#[tokio::test]
async fn a_launcher_warning_stays_in_stderr_and_the_marker_does_not() {
    let rig = Rig::new("launcher-warns");
    // `--settings <file> --` is dropped and the rest runs as it is.
    let sandbox = stub_srt(&rig, "echo 'launcher: warning' >&2; shift 3; exec \"$@\"");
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
    let sandbox = stub_srt(&rig, "echo 'launcher: waiting' >&2; exec sleep 60");
    let mut request = rig.request("touch ran");
    request.timeout = Some(Duration::from_secs(1));
    let err = rig.runner(sandbox).run(&request).await.unwrap_err();
    assert_eq!(err.kind, StepErrorKind::TimedOut);
    assert_eq!(err.message, "the command ran longer than 1s");
    assert!(!rig.workspace().join("ran").exists());
}
