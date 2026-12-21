//! Runs the built `workcell` binary against small configs in unique temp directories.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const VALID: &str = "version: 1
harness: claude-code
harnesses:
  claude-code:
    command: example-claude-acp
  opencode:
    command: example-opencode
    args: [acp]
agents:
  coder:
    permissions:
      read: allow
      edit: ask
  reviewer:
    permissions:
      read: allow
";

const INVALID: &str = "version: 1
harness: claude-code
harnesses:
  claude-code:
    command: example-claude-acp
agents:
  coder:
    permissions:
      read: allow
    not_a_field: true
";

const AGENT_NAMES_A_HARNESS: &str = "version: 1
harness: claude-code
harnesses:
  claude-code:
    command: example-claude-acp
agents:
  coder:
    harness: opencode
    permissions:
      read: allow
";

/// A unique directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("workcell-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn generate(config_dir: &Path, out_dir: &Path) -> Output {
    generate_with(&[], config_dir, out_dir)
}

fn generate_with(flags: &[&str], config_dir: &Path, out_dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_workcell"))
        .arg("generate")
        .args(flags)
        .arg(config_dir)
        .arg(out_dir)
        .output()
        .expect("run workcell")
}

/// Writes `yaml` as `workcell.yaml` in a fresh `config` dir and returns `(config, out)` paths.
fn setup(tmp: &TempDir, yaml: &str) -> (PathBuf, PathBuf) {
    let config = tmp.0.join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("workcell.yaml"), yaml).unwrap();
    (config, tmp.0.join("out"))
}

fn first_line(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .to_string()
}

fn nothing_written(out: &Path) -> bool {
    std::fs::read_dir(out).map_or(0, Iterator::count) == 0
}

#[test]
fn generate_without_a_flag_uses_the_configs_harness() {
    let tmp = TempDir::new("ok");
    let (config, out) = setup(&tmp, VALID);

    let output = generate(&config, &out);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(first_line(&output), "harness: claude-code");
    let stdout = String::from_utf8_lossy(&output.stdout);
    for path in ["engine.json", "claude-code/.claude/settings.json"] {
        assert!(out.join(path).is_file(), "missing {path}");
        assert!(
            stdout.lines().any(|l| l == path),
            "stdout lacks {path}: {stdout}"
        );
    }
    assert!(!out.join("opencode/opencode.json").exists());
}

#[test]
fn harness_flag_overrides_the_configs_harness() {
    let tmp = TempDir::new("override");
    let (config, out) = setup(&tmp, VALID);

    let output = generate_with(&["--harness", "opencode"], &config, &out);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(first_line(&output), "harness: opencode");
    assert!(out.join("engine.json").is_file());
    assert!(out.join("opencode/opencode.json").is_file());
    assert!(!out.join("claude-code/.claude/settings.json").exists());
    let engine = std::fs::read_to_string(out.join("engine.json")).unwrap();
    assert_eq!(engine.matches("\"harness\": \"opencode\"").count(), 2);
    assert!(!engine.contains("claude-code"), "{engine}");
}

#[test]
fn harness_flag_with_equals_works() {
    let tmp = TempDir::new("equals");
    let (config, out) = setup(&tmp, VALID);

    let output = generate_with(&["--harness=opencode"], &config, &out);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(first_line(&output), "harness: opencode");
    assert!(out.join("opencode/opencode.json").is_file());
}

#[test]
fn unknown_harness_is_a_usage_error_and_writes_nothing() {
    let tmp = TempDir::new("nope");
    let (config, out) = setup(&tmp, VALID);

    let output = generate_with(&["--harness", "nope"], &config, &out);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, Vec::<u8>::new());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("claude-code") && stderr.contains("opencode"));
    assert!(nothing_written(&out));
}

#[test]
fn an_agent_that_names_a_harness_is_rejected() {
    let tmp = TempDir::new("agent-harness");
    let (config, out) = setup(&tmp, AGENT_NAMES_A_HARNESS);

    let output = generate(&config, &out);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).starts_with("error: "));
    assert_eq!(output.stdout, Vec::<u8>::new());
    assert!(nothing_written(&out));
}

#[test]
fn generate_never_echoes_an_inline_secret_and_writes_nothing() {
    let tmp = TempDir::new("secret");
    let config = tmp.0.join("config");
    let out = tmp.0.join("out");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("workcell.yaml"),
        "version: 1\nharness: claude-code\nharnesses:\n  claude-code:\n    command: example-claude-acp\nagents: {}\nsecrets:\n  s: sk-test-not-a-real-key\n",
    )
    .unwrap();

    let output = generate(&config, &out);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert!(!stderr.contains("sk-test-not-a-real-key"), "{stderr}");
    assert!(!stdout.contains("sk-test-not-a-real-key"), "{stdout}");
    assert!(!out.exists() || std::fs::read_dir(&out).unwrap().count() == 0);
}

#[test]
fn generate_rejects_an_invalid_config_and_writes_nothing() {
    let tmp = TempDir::new("bad");
    let config = tmp.0.join("config");
    let out = tmp.0.join("out");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("workcell.yaml"), INVALID).unwrap();

    let output = generate(&config, &out);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert_eq!(output.stdout, Vec::<u8>::new());
    let written = std::fs::read_dir(&out).map_or(0, Iterator::count);
    assert_eq!(written, 0);
}

const WITH_ENVIRONMENT: &str = "version: 1
harness: claude-code
agents:
  coder:
    permissions:
      read: allow
sessions_root: /srv/sessions
sandbox:
  kind: srt
  allowed_domains: [registry.example.com]
  deny_read: [/run/secrets]
model_proxy:
  url: http://model-proxy.example.com:8080
";

#[test]
fn generate_emits_the_sandbox_sessions_root_and_proxy() {
    let tmp = TempDir::new("environment");
    let (config, out) = setup(&tmp, WITH_ENVIRONMENT);

    let output = generate(&config, &out);
    assert!(output.status.success(), "{output:?}");
    let engine = std::fs::read_to_string(out.join("engine.json")).unwrap();
    for needle in [
        "\"sessions_root\": \"/srv/sessions\"",
        "\"model-proxy.example.com\"",
        "\"ANTHROPIC_BASE_URL\": \"http://model-proxy.example.com:8080\"",
        "\"CLAUDE_CODE_OAUTH_TOKEN\": \"workcell-placeholder-not-a-secret\"",
    ] {
        assert!(engine.contains(needle), "{needle} missing: {engine}");
    }
}

#[test]
fn generate_refuses_a_bad_model_proxy_url_and_writes_nothing() {
    let tmp = TempDir::new("bad-url");
    let yaml = WITH_ENVIRONMENT.replace("http://model-proxy", "ftp://model-proxy");
    let (config, out) = setup(&tmp, &yaml);

    let output = generate(&config, &out);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).starts_with("error: "));
    assert!(nothing_written(&out));
}

#[test]
fn generate_writes_the_agentgateway_config_for_a_gateway() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../workcell-config/tests/fixtures/gateway");
    let tmp = TempDir::new("gateway");
    let config = tmp.0.join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::copy(fixture.join("workcell.yaml"), config.join("workcell.yaml")).unwrap();
    let out = tmp.0.join("out");

    let output = generate(&config, &out);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.lines().any(|l| l == "agentgateway/config.yaml"),
        "{stdout}"
    );
    for path in ["agentgateway/config.yaml", "engine.json"] {
        assert_eq!(
            std::fs::read(out.join(path)).unwrap(),
            std::fs::read(fixture.join("expected").join(path)).unwrap(),
            "{path}"
        );
    }
}
