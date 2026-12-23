//! The hidden `git-guard` subcommand of the built `workcell` binary: what the engine reads from it
//! when the harness has another uid (docs/adr/0037, D4).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};

/// A unique directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "workcell-git-guard-bin-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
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

/// A repository with the working tree `worktree`. Returns its `.git`.
fn repo(worktree: &Path) -> PathBuf {
    let git = worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(git.join("config"), "[core]\n").unwrap();
    git
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn workcell(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_workcell"))
        .args(args)
        .output()
        .expect("run workcell")
}

/// Stdout as one JSON object and nothing more.
fn reply(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("one JSON value on stdout")
}

fn deny(git: &Path) -> Vec<PathBuf> {
    ["config", "hooks", "commondir", "config.worktree"]
        .iter()
        .map(|name| git.join(name))
        .collect()
}

#[test]
fn a_plan_is_one_json_object_and_exit_code_0() {
    let temp = TempDir::new();
    let work = temp.0.join("work");
    let git = repo(&work);
    let output = workcell(&["git-guard", "--cwd", text(&work)]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        reply(&output),
        json!({"plan": {"deny_write": deny(&git), "repositories": [work]}})
    );
    assert!(git.join("commondir").is_file());
}

#[test]
fn with_a_workspace_the_plan_covers_the_workspace() {
    let temp = TempDir::new();
    let work = temp.0.join("work");
    let git = repo(&work.join("sibling"));
    let cwd = work.join("other");
    std::fs::create_dir(&cwd).unwrap();
    let output = workcell(&["git-guard", "--cwd", text(&cwd), "--workspace", text(&work)]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(reply(&output)["plan"]["deny_write"], json!(deny(&git)));
}

#[cfg(unix)]
#[test]
fn a_refusal_is_one_json_object_and_exit_code_3() {
    let temp = TempDir::new();
    let work = temp.0.join("work");
    let config = repo(&work).join("config");
    std::fs::remove_file(&config).unwrap();
    std::os::unix::fs::symlink(temp.0.join("outside"), &config).unwrap();
    let output = workcell(&["git-guard", "--cwd", text(&work)]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(
        reply(&output),
        json!({"error": {"kind": "symbolic-link", "path": config}})
    );
}

fn assert_usage_error(args: &[&str]) {
    let output = workcell(args);
    assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
    assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
}

#[test]
fn wrong_arguments_give_the_usage_exit_code_and_no_answer() {
    let temp = TempDir::new();
    let path = text(&temp.0);
    assert_usage_error(&["git-guard"]);
    assert_usage_error(&["git-guard", "--cwd"]);
    assert_usage_error(&["git-guard", "--workspace", path]);
    assert_usage_error(&["git-guard", "--cwd", path, "--unknown"]);
    assert_usage_error(&["git-guard", "--unknown", path]);
    assert_usage_error(&["git-guard", "--cwd", path, "--unknown", path]);
}

/// A relative path is a refusal of the guard, reported through the protocol, not wrong usage.
#[test]
fn a_relative_cwd_is_refused() {
    let output = workcell(&["git-guard", "--cwd", "relative"]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(
        reply(&output),
        json!({"error": {"kind": "relative-path", "path": "relative"}})
    );
}

#[test]
fn the_usage_text_does_not_name_the_subcommand() {
    for args in [&[][..], &["--help"], &["unknown"]] {
        let output = workcell(args);
        let all = [output.stdout, output.stderr].concat();
        let all = String::from_utf8_lossy(&all);
        assert!(!all.contains("git-guard"), "{args:?}: {all}");
    }
}
