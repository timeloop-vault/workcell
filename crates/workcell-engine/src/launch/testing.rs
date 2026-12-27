//! Test helpers shared by the test modules of the launch files.

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::config::{HarnessUser, SandboxConfig};
#[cfg(unix)]
use crate::launch::spec::SessionFile;

#[cfg(unix)]
pub(super) fn user_with(gid: u32) -> HarnessUser {
    HarnessUser { uid: 4242, gid }
}

#[cfg(unix)]
pub(super) fn nested_file() -> Vec<SessionFile> {
    vec![SessionFile {
        path: ".config/app/settings.json".to_owned(),
        contents: "inside".to_owned(),
    }]
}

#[cfg(unix)]
pub(super) fn outside(tmp: &TempRoot) -> PathBuf {
    let outside = tmp.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("settings.json"), "outside").unwrap();
    outside
}

pub(super) const USER: HarnessUser = HarnessUser {
    uid: 4242,
    gid: 4343,
};

pub(super) fn drop_flags() -> Vec<String> {
    [
        "--reuid",
        "4242",
        "--regid",
        "4343",
        "--clear-groups",
        "--inh-caps=-all",
        "--ambient-caps=-all",
        "--",
    ]
    .map(str::to_owned)
    .to_vec()
}

pub(super) fn srt(domains: &[&str], deny: &[&str]) -> SandboxConfig {
    SandboxConfig::Srt {
        command: "srt".to_owned(),
        weaker_nested: false,
        allowed_domains: domains.iter().map(|s| (*s).to_owned()).collect(),
        deny_read: deny.iter().map(|s| (*s).to_owned()).collect(),
        model_loopback_port: None,
    }
}

/// A unique temp directory, removed on drop, also when a test panics.
pub(super) struct TempRoot(pub(super) PathBuf);

impl TempRoot {
    pub(super) fn new(name: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "workcell-session-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) const CANARY: &str = "canary-secret-value-do-not-leak";

pub(super) fn lookup(name: &str) -> Option<String> {
    match name {
        "PATH" => Some("/bin".to_owned()),
        "LANG" => Some("C".to_owned()),
        "SystemRoot" => Some("C:\\Windows".to_owned()),
        "HOME" | "TMPDIR" | "TEMP" | "TMP" | "USERPROFILE" => Some("from-engine".to_owned()),
        "PASSED" | "CLASH" => Some("passed".to_owned()),
        "UNLISTED_SECRET" => Some(CANARY.to_owned()),
        _ => None,
    }
}

#[cfg(unix)]
pub(super) fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// The test process's own primary gid, read from a file it creates.
#[cfg(unix)]
pub(super) fn own_gid(tmp: &TempRoot) -> u32 {
    let probe = tmp.0.join("gid-probe");
    fs::write(&probe, "x").unwrap();
    fs::metadata(&probe).unwrap().gid()
}

/// A directory `target` (mode 0755) and a symlink `link` to it.
#[cfg(unix)]
pub(super) fn linked_dir(tmp: &TempRoot) -> (PathBuf, PathBuf) {
    let target = tmp.0.join("target");
    fs::create_dir(&target).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
    let link = tmp.0.join("link");
    symlink(&target, &link).unwrap();
    (target, link)
}

/// Make a FIFO at `path`; `None` (with a note) when `mkfifo` is not available.
#[cfg(unix)]
pub(super) fn mkfifo(path: &Path) -> Option<()> {
    let made = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .is_ok_and(|s| s.success());
    if !made {
        eprintln!("skipped: the mkfifo command is not available");
    }
    made.then_some(())
}

/// `original` (mode 0644, content "outside") and a second hard link `alias` to it.
#[cfg(unix)]
pub(super) fn hard_linked_file(tmp: &TempRoot) -> (PathBuf, PathBuf) {
    let original = tmp.0.join("original.txt");
    fs::write(&original, "outside").unwrap();
    fs::set_permissions(&original, fs::Permissions::from_mode(0o644)).unwrap();
    let alias = tmp.0.join("alias.txt");
    fs::hard_link(&original, &alias).unwrap();
    (original, alias)
}
