//! Starts many copies of one test executable at once and reads what failed.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result};

use crate::cargo::TestBinary;

/// One failed copy.
pub struct Failure {
    pub log: PathBuf,
    pub status: String,
    pub tests: Vec<String>,
}

/// Runs `procs` copies of `binary` at the same time and waits for all of them. No time limit:
/// only CI stops a hang.
pub fn round(binary: &TestBinary, log_dir: &Path, round: u32, procs: u32) -> Result<Vec<Failure>> {
    fs::create_dir_all(log_dir).with_context(|| format!("creating {}", log_dir.display()))?;
    // Every copy is started before any is waited for, and a copy that cannot start does not
    // leave the others unwaited.
    let children: Vec<(PathBuf, Result<Child>)> = (1..=procs)
        .map(|copy| {
            let log = log_dir.join(format!("r{round}-p{copy}.log"));
            let child = start(binary, &log);
            (log, child)
        })
        .collect();

    let mut failures = Vec::new();
    for (log, child) in children {
        let status = match child.and_then(|mut child| child.wait().context("waiting")) {
            Ok(status) if status.success() => continue,
            Ok(status) => status.to_string(),
            Err(error) => format!("{error:#}"),
        };
        let output = fs::read(&log).unwrap_or_default();
        failures.push(Failure {
            tests: failed_tests(&String::from_utf8_lossy(&output)),
            log,
            status,
        });
    }
    Ok(failures)
}

fn start(binary: &TestBinary, log: &Path) -> Result<Child> {
    let mut file = File::create(log).with_context(|| format!("creating {}", log.display()))?;
    writeln!(file, "# {}", binary.executable.display())?;
    let mut command = Command::new(&binary.executable);
    // `cargo run` gave this tool the variables of its own package. Drop them all, then set what
    // `cargo test` would set for the tested package.
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if text.starts_with("CARGO_PKG_") || text.starts_with("CARGO_MANIFEST_") {
            command.env_remove(&name);
        }
    }
    command
        .current_dir(binary.package_dir())
        .env("CARGO_MANIFEST_DIR", binary.package_dir())
        .env("CARGO_MANIFEST_PATH", &binary.manifest_path)
        .env("CARGO_PKG_NAME", &binary.package)
        .env("CARGO_PKG_VERSION", &binary.version)
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(file)
        .spawn()
        .with_context(|| format!("starting {}", binary.executable.display()))
}

/// The names in libtest's `test <name> ... FAILED` lines.
pub fn failed_tests(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|line| line.strip_prefix("test ")?.strip_suffix(" ... FAILED"))
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_failed_test_names() {
        let log = "running 3 tests\n\
                   test a::passes ... ok\n\
                   test a::fails ... FAILED\r\n\
                   test b::panics - should panic ... FAILED\n\
                   \n\
                   failures:\n    a::fails\n\
                   test result: FAILED. 1 passed; 2 failed\n";
        assert_eq!(failed_tests(log), ["a::fails", "b::panics - should panic"]);
    }

    /// `round` passes no arguments, so these are programs whose exit status without any is
    /// known: cargo succeeds and git exits with 1.
    #[test]
    fn counts_failed_copies_and_gives_each_a_log() {
        let dir = std::env::temp_dir().join(format!("workcell-stress-{}", std::process::id()));
        let binary = |executable: &str| TestBinary {
            name: "a.lib.a".to_owned(),
            executable: PathBuf::from(executable),
            manifest_path: Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
            package: "a".to_owned(),
            version: "0.0.0".to_owned(),
        };

        let passed = round(&binary(env!("CARGO")), &dir, 1, 3).unwrap();
        let failed = round(&binary("git"), &dir, 2, 3).unwrap();

        assert_eq!(passed.len(), 0);
        let logs: Vec<_> = failed.iter().map(|failure| failure.log.clone()).collect();
        assert_eq!(
            logs,
            [1, 2, 3].map(|copy| dir.join(format!("r2-p{copy}.log")))
        );
        for failure in &failed {
            assert!(failure.status.ends_with(": 1"), "{}", failure.status);
        }
        for log in (1..=3).map(|copy| dir.join(format!("r1-p{copy}.log"))) {
            assert!(fs::read_to_string(log).unwrap().starts_with("# "));
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
