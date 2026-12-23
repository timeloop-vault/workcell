//! Checks the file size rule for the Rust files under `crates/`: at most 1,000 lines, and a file
//! on the allowlist may only shrink. Run it with `just file-size`, from the repository root.

mod check;

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};

const ALLOWLIST: &str = "crates/workcell-file-size/allowlist.txt";

fn main() -> Result<ExitCode> {
    let allowlist = std::fs::read_to_string(ALLOWLIST)
        .with_context(|| format!("cannot read {ALLOWLIST}; run from the repository root"))?;
    let counts = line_counts()?;
    let problems = check::problems(&counts, &allowlist);
    if problems.is_empty() {
        println!("file-size: {} Rust files checked", counts.len());
        return Ok(ExitCode::SUCCESS);
    }
    for problem in &problems {
        eprintln!("file-size: {problem}");
    }
    Ok(ExitCode::FAILURE)
}

/// The line count of every tracked Rust file under `crates/`, as it is in the working tree.
fn line_counts() -> Result<BTreeMap<String, usize>> {
    let output = Command::new("git")
        .args(["ls-files", "-z", "--", "crates/*.rs"])
        .output()
        .context("cannot run git")?;
    if !output.status.success() {
        bail!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let listing = String::from_utf8(output.stdout).context("a tracked path is not UTF-8")?;
    let mut counts = BTreeMap::new();
    for path in listing.split_terminator('\0') {
        match std::fs::read(path) {
            Ok(content) => {
                counts.insert(path.to_owned(), check::line_count(&content));
            }
            // In the index but deleted in the working tree: the file is gone.
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("cannot read {path}")),
        }
    }
    Ok(counts)
}
