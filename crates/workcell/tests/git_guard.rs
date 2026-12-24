//! The hidden `git-guard` subcommand of the built `workcell` binary: what the engine reads from it
//! when the harness has another uid (docs/adr/0037, D4).

#[cfg(unix)]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use workcell_testkit::TempDir;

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
    let temp = TempDir::new("git-guard");
    let work = temp.join("work");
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
    let temp = TempDir::new("git-guard");
    let work = temp.join("work");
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
    let temp = TempDir::new("git-guard");
    let work = temp.join("work");
    let config = repo(&work).join("config");
    std::fs::remove_file(&config).unwrap();
    std::os::unix::fs::symlink(temp.join("outside"), &config).unwrap();
    let output = workcell(&["git-guard", "--cwd", text(&work)]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(
        reply(&output),
        json!({"error": {"kind": "symbolic-link", "path": config}})
    );
}

/// What one path of a tree holds.
#[cfg(unix)]
#[derive(Debug, PartialEq)]
enum Entry {
    Dir,
    File(Vec<u8>),
    Link(PathBuf),
}

/// Everything below `dir`, without following links.
#[cfg(unix)]
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Entry> {
    let mut tree = BTreeMap::new();
    for child in std::fs::read_dir(dir).unwrap() {
        let path = child.unwrap().path();
        let kind = std::fs::symlink_metadata(&path).unwrap().file_type();
        let entry = if kind.is_symlink() {
            Entry::Link(std::fs::read_link(&path).unwrap())
        } else if kind.is_dir() {
            tree.extend(snapshot(&path));
            Entry::Dir
        } else {
            Entry::File(std::fs::read(&path).unwrap())
        };
        tree.insert(path, entry);
    }
    tree
}

#[cfg(unix)]
#[test]
fn each_refusal_names_its_kind_and_path_and_creates_nothing() {
    let temp = TempDir::new("git-guard");
    for kind in [
        "hard-link",
        "symbolic-link",
        "glob-character",
        "dot-component",
    ] {
        let case = temp.join(kind);
        let name = if kind == "glob-character" {
            "g-[glob]"
        } else {
            "repo"
        };
        let work = case.join(name);
        let git = repo(&work);
        let workspace = case.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let mut cwd = text(&work).to_owned();
        let path = match kind {
            "hard-link" => {
                std::fs::hard_link(git.join("config"), work.join("second-name")).unwrap();
                git.join("config")
            }
            "symbolic-link" => {
                let link = git.join("config.worktree");
                std::os::unix::fs::symlink(case.join("nowhere"), &link).unwrap();
                link
            }
            "glob-character" => work.clone(),
            _ => {
                cwd = format!("{cwd}/../{name}");
                PathBuf::from(&cwd)
            }
        };
        let before = snapshot(&case);
        let output = workcell(&["git-guard", "--cwd", &cwd, "--workspace", text(&workspace)]);
        assert_eq!(output.status.code(), Some(3), "{kind}: {output:?}");
        assert_eq!(
            reply(&output),
            json!({"error": {"kind": kind, "path": text(&path)}}),
            "{kind}"
        );
        assert_eq!(snapshot(&case), before, "{kind}");
    }
}

/// Run git in `dir` with no host or user configuration and a fixed identity.
#[cfg(unix)]
fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "user.name=cell", "-c", "user.email=cell@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(output.status.success(), "{args:?}: {output:?}");
}

#[cfg(unix)]
#[test]
#[ignore = "needs git on PATH; run with `just outside-tests`"]
fn a_real_submodule_stays_protected_with_a_config_planted_above_it() {
    let temp = TempDir::new("git-guard");
    let lib = temp.join("lib");
    let work = temp.join("super");
    git(temp.path(), &["init", "-q", "-b", "main", text(&lib)]);
    std::fs::write(lib.join("lib.txt"), "lib\n").unwrap();
    git(&lib, &["add", "-A"]);
    git(&lib, &["commit", "-q", "-m", "lib"]);
    git(temp.path(), &["init", "-q", "-b", "main", text(&work)]);
    let add = ["submodule", "add", "-q", text(&lib), "vendor/lib"];
    git(
        &work,
        &[&["-c", "protocol.file.allow=always"][..], &add].concat(),
    );
    git(&work, &["commit", "-q", "-m", "submodule"]);

    let dot_git = work.join(".git");
    let vendor = dot_git.join("modules/vendor");
    let module = |dir: &Path| [dir.join("config"), dir.join("hooks")];
    let args = [
        "git-guard",
        "--cwd",
        text(&work),
        "--workspace",
        text(&work),
    ];
    let denied = || {
        let output = workcell(&args);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        reply(&output)["plan"]["deny_write"].clone()
    };

    let mut expected = deny(&dot_git);
    expected.extend(module(&vendor.join("lib")));
    assert_eq!(denied(), json!(expected));

    std::fs::write(vendor.join("config"), "[core]\n").unwrap();
    let mut expected = deny(&dot_git);
    expected.extend(module(&vendor));
    expected.extend(module(&vendor.join("lib")));
    assert_eq!(denied(), json!(expected));
}

fn assert_usage_error(args: &[&str]) {
    let output = workcell(args);
    assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
    assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
}

#[test]
fn wrong_arguments_give_the_usage_exit_code_and_no_answer() {
    let temp = TempDir::new("git-guard");
    let path = text(temp.path());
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
