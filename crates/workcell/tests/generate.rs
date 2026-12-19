//! Runs the built `workcell` binary against small configs in unique temp directories.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const VALID: &str = "version: 1
agents:
  coder:
    harness: claude-code
  reviewer:
    harness: opencode
";

const INVALID: &str = "version: 1
agents:
  coder:
    harness: claude-code
    not_a_field: true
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
    Command::new(env!("CARGO_BIN_EXE_workcell"))
        .arg("generate")
        .arg(config_dir)
        .arg(out_dir)
        .output()
        .expect("run workcell")
}

#[test]
fn generate_writes_the_output_tree_and_lists_it() {
    let tmp = TempDir::new("ok");
    let config = tmp.0.join("config");
    let out = tmp.0.join("out");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("workcell.yaml"), VALID).unwrap();

    let output = generate(&config, &out);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    for path in [
        "engine.json",
        "claude-code/.claude/settings.json",
        "opencode/opencode.json",
    ] {
        assert!(out.join(path).is_file(), "missing {path}");
        assert!(
            stdout.lines().any(|l| l == path),
            "stdout lacks {path}: {stdout}"
        );
    }
}

#[test]
fn generate_never_echoes_an_inline_secret_and_writes_nothing() {
    let tmp = TempDir::new("secret");
    let config = tmp.0.join("config");
    let out = tmp.0.join("out");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("workcell.yaml"),
        "version: 1\nagents: {}\nsecrets:\n  s: sk-test-not-a-real-key\n",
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
    assert!(output.stdout.is_empty());
    let written = std::fs::read_dir(&out).map(|d| d.count()).unwrap_or(0);
    assert_eq!(written, 0);
}
