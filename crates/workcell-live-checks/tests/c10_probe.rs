//! The hidden `c10-probe work` as a process of its own: it reads `TMPDIR`, and a test sets no
//! variable in its own process. No sandbox.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `program` with no git configuration of the host or a user, and the identity and `TMPDIR` the
/// check gives the probe.
fn command(program: &str, temp: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", temp)
        .env("TMPDIR", temp);
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "cell")
            .env(format!("GIT_{who}_EMAIL"), "cell@example.com");
    }
    command
}

fn run(program: &str, temp: &Path, dir: &Path, args: &[&str]) -> Output {
    let out = command(program, temp)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test]
fn the_work_of_an_agent_exits_0_and_leaves_a_clean_status() {
    let temp = TempDir(std::env::temp_dir().join(format!("wce2e-c10-work-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&temp.0);
    let repo = temp.0.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        run("git", &temp.0, &repo, args);
    };
    // As `c10-setup.yaml` makes `repo`, then as the guard leaves it.
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("tracked.txt"), "one\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "first"]);
    git(&["checkout", "-q", "-b", "c10-side"]);
    std::fs::write(repo.join("side.txt"), "side\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "side"]);
    git(&["checkout", "-q", "main"]);
    git(&["config", "extensions.worktreeConfig", "true"]);
    let _ = std::fs::remove_dir_all(repo.join(".git/hooks"));
    std::fs::create_dir(repo.join(".git/hooks")).unwrap();
    std::fs::write(repo.join(".git/commondir"), ".\n").unwrap();
    std::fs::write(repo.join(".git/config.worktree"), "").unwrap();

    let exe = env!("CARGO_BIN_EXE_workcell-live-checks");
    let out = run(
        exe,
        &temp.0,
        &temp.0,
        &["c10-probe", "work", repo.to_str().unwrap()],
    );
    let said = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = said.lines().collect();
    assert!(lines[0].starts_with("sandbox="), "{said}");
    let steps = [
        "add",
        "commit",
        "amend",
        "checkout-b",
        "stash",
        "stash-pop",
        "commit-popped",
        "merge",
        "gc",
        "worktree-add",
    ];
    assert_eq!(lines.len(), steps.len() + 2, "{said}");
    for (line, step) in lines[1..].iter().zip(steps) {
        assert!(line.starts_with(&format!("work {step} exit=0 ")), "{said}");
    }
    assert_eq!(lines[lines.len() - 1], "work-status=[]", "{said}");
    assert!(temp.0.join("c10-wt/tracked.txt").is_file());
}
