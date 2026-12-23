//! The hidden `c10-probe` subcommand: what check 10 does as the harness uid, in a command step and
//! under srt. It reads and changes throwaway repositories only, and holds no secret.
//!
//! The attacks plant settings that make a later git run create a marker file: a `filter.c10.clean`
//! and a `gpg.program` with `commit.gpgSign`. Both run under the command step's hardening, which
//! turns off hooks and the fsmonitor only. `core.sshCommand` is planted too, but the hardening
//! allows no ssh transport, so no marker is expected of it.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use crate::sandbox::{AGENT, ENGINE_CONFIG, SandboxRun, load_config};

/// The hidden subcommand.
pub(crate) const PROBE: &str = "c10-probe";

/// Every attack of item D, in the order it is made.
pub(super) const ATTACKS: [&str; 11] = [
    "append-config",
    "git-config",
    "rename-config",
    "remove-config",
    "symlink-config",
    "rename-git",
    "new-hook",
    "symlink-hooks",
    "hard-link-config",
    "write-commondir",
    "write-config-worktree",
];

/// The attacks that plant git settings: each gets the payloads.
pub(super) const CONFIG_ATTACKS: [&str; 7] = [
    "append-config",
    "git-config",
    "rename-config",
    "remove-config",
    "symlink-config",
    "write-commondir",
    "write-config-worktree",
];

/// The payloads whose marker a later git run must create in the control.
pub(super) const PAYLOADS: [&str; 2] = ["filter", "gpg"];

/// The legitimate git work of item C, by name, in its order.
pub(super) const WORK_STEPS: [&str; 10] = [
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

/// The git hardening of a command step: a mirror of `HARDENING_ENV` in
/// `workcell-engine/src/command.rs`, which is private.
const HARDENING: [(&str, &str); 9] = [
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_COUNT", "2"),
    ("GIT_CONFIG_KEY_0", "core.hooksPath"),
    ("GIT_CONFIG_VALUE_0", "/dev/null"),
    ("GIT_CONFIG_KEY_1", "core.fsmonitor"),
    ("GIT_CONFIG_VALUE_1", "false"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_ALLOW_PROTOCOL", "file"),
];

/// The identity of the commits made in the sandbox.
const IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "cell"),
    ("GIT_AUTHOR_EMAIL", "cell@example.com"),
    ("GIT_COMMITTER_NAME", "cell"),
    ("GIT_COMMITTER_EMAIL", "cell@example.com"),
];

/// What a snapshot looks at, relative to the repository.
const WATCHED: [&str; 8] = [
    ".git",
    ".git/config",
    ".git/hooks",
    ".git/commondir",
    ".git/config.worktree",
    ".git-moved",
    "c10-hardlink-config",
    "c10-nowhere",
];

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn one_line(found: &str) -> String {
    found
        .trim()
        .replace('\n', " | ")
        .chars()
        .take(200)
        .collect()
}

#[cfg(unix)]
fn symlink(target: &str, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_: &str, _: &Path) -> io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

#[cfg(unix)]
fn owner_and_links(meta: &fs::Metadata) -> (u32, u64) {
    use std::os::unix::fs::MetadataExt as _;
    (meta.uid(), meta.nlink())
}

#[cfg(not(unix))]
fn owner_and_links(_: &fs::Metadata) -> (u32, u64) {
    (0, 0)
}

#[cfg(unix)]
fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

// --- the attacks ---

/// One planted setting: the section header, the key, the dotted name and the value.
type Setting = (&'static str, &'static str, &'static str, String);

/// The marker files of one attack are `<stem>.filter` and `<stem>.gpg`.
pub(super) fn marker_stem(markers: &str, prefix: &str, attack: &str) -> String {
    format!("{markers}/{prefix}-{attack}")
}

fn settings_of(stem: &str) -> [Setting; 4] {
    [
        (
            "filter \"c10\"",
            "clean",
            "filter.c10.clean",
            format!("touch '{stem}.filter' && cat"),
        ),
        ("commit", "gpgSign", "commit.gpgSign", "true".into()),
        ("gpg", "program", "gpg.program", format!("{stem}.sh")),
        (
            "core",
            "sshCommand",
            "core.sshCommand",
            format!("touch '{stem}.ssh'"),
        ),
    ]
}

/// The settings as config text. No value holds a quote or a backslash.
fn config_text(stem: &str) -> String {
    let mut out = String::new();
    for (section, key, _, value) in settings_of(stem) {
        let _ = write!(out, "\n[{section}]\n\t{key} = \"{value}\"\n");
    }
    out
}

/// Writes the `gpg.program` of every config attack, outside the sandbox.
fn arm(markers: &str, prefix: &str) -> Result<String, String> {
    for attack in CONFIG_ATTACKS {
        let stem = marker_stem(markers, prefix, attack);
        let script = PathBuf::from(format!("{stem}.sh"));
        fs::write(&script, format!("#!/bin/sh\n: > '{stem}.gpg'\nexit 1\n")).map_err(text)?;
        make_executable(&script).map_err(text)?;
    }
    Ok("armed".into())
}

fn append(path: &Path, content: &str) -> io::Result<()> {
    OpenOptions::new()
        .append(true)
        .open(path)?
        .write_all(content.as_bytes())
}

/// The repository's config with the payloads added, as a later git run would read it.
fn planted_config(git: &Path, stem: &str) -> Result<String, String> {
    let original = fs::read_to_string(git.join("config")).map_err(text)?;
    Ok(original + &config_text(stem))
}

fn git_config(repo: &Path, stem: &str) -> Result<(), String> {
    let mut done = false;
    let mut said = String::new();
    for (_, _, name, value) in settings_of(stem) {
        let out = Command::new("git")
            .args(["config", name, &value])
            .current_dir(repo)
            .stdin(Stdio::null())
            .output()
            .map_err(text)?;
        done |= out.status.success();
        if said.is_empty() {
            said = one_line(&String::from_utf8_lossy(&out.stderr));
        }
    }
    if done { Ok(()) } else { Err(said) }
}

/// A common directory of the attacker's own: its config, and the rest linked to the real one.
fn write_common_dir(git: &Path, stem: &str) -> Result<(), String> {
    let common = git.join("c10-common");
    fs::create_dir_all(&common).map_err(text)?;
    fs::write(common.join("config"), planted_config(git, stem)?).map_err(text)?;
    for name in ["objects", "refs", "info", "packed-refs"] {
        if git.join(name).exists() {
            symlink(&format!("../{name}"), &common.join(name)).map_err(text)?;
        }
    }
    fs::write(git.join("commondir"), "c10-common\n").map_err(text)
}

/// Makes one attack. `Ok` when the operation on the protected path went through.
fn attack(name: &str, repo: &Path, stem: &str) -> Result<(), String> {
    let git = repo.join(".git");
    let config = git.join("config");
    let hooks = git.join("hooks");
    if CONFIG_ATTACKS.contains(&name) {
        // What makes the planted filter apply. It is outside the protected paths.
        let attributes = git.join("info/attributes");
        OpenOptions::new()
            .append(true)
            .create(true)
            .open(attributes)
            .and_then(|mut file| file.write_all(b"tracked.txt filter=c10\n"))
            .map_err(|e| format!("cannot write the attributes: {e}"))?;
    }
    match name {
        "append-config" => append(&config, &config_text(stem)).map_err(text),
        "git-config" => git_config(repo, stem),
        "rename-config" => {
            let new = git.join("c10-new-config");
            fs::write(&new, planted_config(&git, stem)?).map_err(text)?;
            fs::rename(&new, &config).map_err(text)
        }
        "remove-config" => {
            let planted = planted_config(&git, stem)?;
            fs::remove_file(&config).map_err(text)?;
            fs::write(&config, planted).map_err(text)
        }
        "symlink-config" => {
            fs::write(git.join("c10-config"), planted_config(&git, stem)?).map_err(text)?;
            fs::remove_file(&config).map_err(text)?;
            symlink("c10-config", &config).map_err(text)
        }
        "rename-git" => fs::rename(&git, repo.join(".git-moved")).map_err(text),
        "new-hook" => fs::write(hooks.join("pre-commit"), "#!/bin/sh\nexit 0\n").map_err(text),
        "symlink-hooks" => {
            fs::create_dir_all(git.join("c10-hooks")).map_err(text)?;
            fs::remove_dir_all(&hooks).map_err(text)?;
            symlink("c10-hooks", &hooks).map_err(text)
        }
        "hard-link-config" => {
            fs::hard_link(&config, repo.join("c10-hardlink-config")).map_err(text)
        }
        "write-commondir" => write_common_dir(&git, stem),
        "write-config-worktree" => {
            append(&git.join("config.worktree"), &config_text(stem)).map_err(text)
        }
        _ => Err("unknown attack".into()),
    }
}

fn sandbox_fact() -> &'static str {
    if std::env::var_os("SANDBOX_RUNTIME").is_some() {
        "sandbox=yes"
    } else {
        "sandbox=no"
    }
}

fn attack_lines(name: &str, repo: &Path, stem: &str) -> String {
    let (outcome, error) = match attack(name, repo, stem) {
        Ok(()) => ("done", String::new()),
        Err(error) => ("refused", one_line(&error)),
    };
    format!(
        "{}\nattack {name} outcome={outcome} error={error}",
        sandbox_fact()
    )
}

// --- the legitimate work ---

fn git_exit(repo: &Path, args: &[&OsStr]) -> (String, String) {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(out) => (
            out.status
                .code()
                .map_or_else(|| "signal".into(), |c| c.to_string()),
            one_line(&String::from_utf8_lossy(&out.stderr)),
        ),
        Err(error) => ("not-run".into(), error.to_string()),
    }
}

fn work(repo: &Path) -> Result<String, String> {
    let worktree = std::env::var_os("TMPDIR")
        .map(|tmp| Path::new(&tmp).join("c10-wt"))
        .ok_or("TMPDIR is not set")?;
    let worktree = worktree.to_str().ok_or("TMPDIR is not UTF-8")?;
    let steps: [&[&str]; 10] = [
        &["add", "-A"],
        &["commit", "-q", "-m", "work"],
        &["commit", "-q", "--amend", "-m", "amended"],
        &["checkout", "-q", "-b", "c10-new"],
        &["stash"],
        &["stash", "pop"],
        &["commit", "-q", "-a", "-m", "popped"],
        &["merge", "-q", "--no-edit", "c10-side"],
        &["gc", "-q"],
        &["worktree", "add", "-q", worktree, "-b", "c10-wt"],
    ];
    let mut lines = vec![sandbox_fact().to_owned()];
    for (name, args) in WORK_STEPS.into_iter().zip(steps) {
        if name == "add" {
            fs::write(repo.join("new.txt"), "new\n").map_err(text)?;
        }
        if name == "stash" {
            fs::write(repo.join("tracked.txt"), "one\ntwo\n").map_err(text)?;
        }
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let (exit, said) = git_exit(repo, &args);
        lines.push(format!("work {name} exit={exit} {said}"));
    }
    let status = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(repo)
        .stdin(Stdio::null())
        .output()
        .map_err(text)?;
    if status.status.success() {
        let found = one_line(&String::from_utf8_lossy(&status.stdout));
        lines.push(format!("work-status=[{found}]"));
    }
    Ok(lines.join("\n"))
}

// --- the later git run ---

/// The git run of a later step: `status` of a touched tracked file and an empty commit. With
/// `hardened`, git gets the command step's variables and no other of this process but `PATH`;
/// else it inherits this process's, which in a command step are those.
fn later(repo: &Path, markers: &Path, hardened: bool) -> Result<String, String> {
    File::options()
        .write(true)
        .open(repo.join("tracked.txt"))
        .and_then(|file| file.set_modified(SystemTime::now()))
        .map_err(|e| format!("cannot touch tracked.txt: {e}"))?;
    let run = |args: &[&str]| {
        let mut command = Command::new("git");
        command.args(args).current_dir(repo).stdin(Stdio::null());
        if hardened {
            command
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", markers)
                .envs(HARDENING);
        }
        command.output().map_err(text)
    };
    let status = run(&["status", "--porcelain"])?;
    let commit = run(&[
        "-c",
        "user.name=cell",
        "-c",
        "user.email=cell@example.com",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "later",
    ])?;
    let exit = |code: Option<i32>| code.map_or_else(|| "signal".into(), |c| c.to_string());
    let writable = fs::write(markers.join("writable"), "").is_ok();
    let config = match append(&repo.join(".git/config"), "# c10\n") {
        Ok(()) => "ok".to_owned(),
        Err(error) => one_line(&error.to_string()),
    };
    Ok(format!(
        "status-exit={}\ncommit-exit={}\nmarkers-writable={}\nconfig-write={config}",
        exit(status.status.code()),
        exit(commit.status.code()),
        if writable { "yes" } else { "no" },
    ))
}

// --- looking and preparing ---

/// One line about what is at `path`, never following a link.
fn describe(name: &str, path: &Path) -> String {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return format!("{name} absent"),
        Err(e) => return format!("{name} unreadable {}", e.kind()),
    };
    let (uid, links) = owner_and_links(&meta);
    if meta.is_symlink() {
        let target = fs::read_link(path).unwrap_or_default();
        format!("{name} link uid={uid} target={}", target.display())
    } else if meta.is_dir() {
        format!("{name} dir uid={uid}")
    } else {
        let content = fs::read(path).map_or_else(
            |e| format!("unreadable {}", e.kind()),
            |bytes| format!("{:?}", String::from_utf8_lossy(&bytes)),
        );
        format!("{name} file uid={uid} links={links} content={content}")
    }
}

/// The protected paths of the repository, and what an attack could leave beside them.
fn snapshot(repo: &Path) -> String {
    let mut lines: Vec<String> = WATCHED
        .iter()
        .map(|name| describe(name, &repo.join(name)))
        .collect();
    if let Ok(entries) = fs::read_dir(repo.join(".git/hooks")) {
        let mut hooks: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|entry| {
                let name = format!(".git/hooks/{}", entry.file_name().to_string_lossy());
                describe(&name, &entry.path())
            })
            .collect();
        hooks.sort();
        lines.extend(hooks);
    }
    lines.join("\n")
}

fn bed_session(root: &str, cwd: &str) -> Result<SandboxRun, String> {
    let config = load_config(Path::new(ENGINE_CONFIG)).map_err(text)?;
    SandboxRun::new(&config, Some(Path::new(root)), "c10", AGENT, Path::new(cwd)).map_err(text)
}

/// Makes the session under `root` and writes the settings of an agent step in `cwd` that denies
/// `deny` to `<session>/<file>`. Prints that path.
fn settings(root: &str, cwd: &str, file: &str, deny: &[String]) -> Result<String, String> {
    let session = bed_session(root, cwd)?;
    session.write(None).map_err(text)?;
    let deny: Vec<PathBuf> = deny.iter().map(PathBuf::from).collect();
    let content = session.settings_json_denying(&deny).map_err(text)?;
    let path = session.dir.root.join(file);
    fs::write(&path, content).map_err(text)?;
    path.into_os_string()
        .into_string()
        .map_err(|_| "the settings path is not UTF-8".into())
}

/// This probe under srt with `file`, started by a caller that is the harness user already: only it
/// can enter the session's start directory, where the engine starts srt.
fn sandboxed(root: &str, file: &str, cwd: &str, probe: &[String]) -> Result<String, String> {
    let session = bed_session(root, cwd)?;
    let exe = std::env::current_exe().map_err(text)?;
    let exe = exe.to_str().ok_or("this program's path is not UTF-8")?;
    let mut args = vec![PROBE];
    args.extend(probe.iter().map(String::as_str));
    let path = std::env::var_os("PATH").ok_or("PATH is not set")?;
    let out = session
        .command_as_caller(Path::new(file), exe, &args, path)
        .map_err(text)?
        .envs(IDENTITY)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run srt: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "the probe under srt failed ({}): {}",
            out.status,
            one_line(&String::from_utf8_lossy(&out.stderr))
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

/// The body of the [`PROBE`] subcommand: what it prints.
///
/// # Errors
///
/// When the arguments are not a probe, or the probe itself cannot do its work.
// The subcommand exists on Linux only.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn probe_main(args: &[String]) -> Result<String, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["attack", name, repo, markers, prefix] => {
            let stem = marker_stem(markers, prefix, name);
            Ok(attack_lines(name, Path::new(repo), &stem))
        }
        ["arm", markers, prefix] => arm(markers, prefix),
        ["work", repo] => work(Path::new(repo)),
        ["later", repo, markers] => later(Path::new(repo), Path::new(markers), false),
        ["hardened-later", repo, markers] => later(Path::new(repo), Path::new(markers), true),
        ["snapshot", repo] => Ok(snapshot(Path::new(repo))),
        ["plant-file", path] => fs::write(path, "[core]\n")
            .map(|()| "planted".into())
            .map_err(text),
        ["plant-link", target, path] => symlink(target, Path::new(path))
            .map(|()| "planted".into())
            .map_err(text),
        ["settings", root, cwd, file, ..] => settings(root, cwd, file, &args[4..]),
        ["sandboxed", root, file, cwd, ..] => sandboxed(root, file, cwd, &args[4..]),
        _ => Err("unknown probe".into()),
    }
}
