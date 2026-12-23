//! Builds the workspace and finds its test executables.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// A test executable from a `compiler-artifact` message.
#[derive(Debug, PartialEq, Eq)]
pub struct Artifact {
    pub executable: PathBuf,
    pub manifest_path: PathBuf,
    pub kind: String,
    pub target: String,
}

/// A test executable and what cargo would tell it about its package.
#[derive(Debug)]
pub struct TestBinary {
    /// `<package>.<kind>.<target>`, unique in the workspace.
    pub name: String,
    pub executable: PathBuf,
    pub manifest_path: PathBuf,
    pub package: String,
    pub version: String,
}

impl TestBinary {
    /// The working directory `cargo test` gives the binary.
    pub fn package_dir(&self) -> &Path {
        self.manifest_path.parent().unwrap_or(Path::new("."))
    }
}

pub struct Workspace {
    pub target_dir: PathBuf,
    pub binaries: Vec<TestBinary>,
}

/// Builds everything and lists the test executables.
pub fn build() -> Result<Workspace> {
    // This tool's own executable is running, and Windows cannot replace a running executable.
    // The test build below still builds its unit tests.
    cargo(&["build", "--workspace", "--exclude", env!("CARGO_PKG_NAME")])?;
    let messages = cargo(&[
        "test",
        "--workspace",
        "--no-run",
        "--message-format=json-render-diagnostics",
    ])?;
    let metadata = cargo(&["metadata", "--no-deps", "--format-version=1"])?;
    let metadata: Value = serde_json::from_str(&metadata).context("reading cargo metadata")?;
    let target_dir = metadata["target_directory"]
        .as_str()
        .context("cargo metadata has no target_directory")?;
    let packages = packages(&metadata);

    let mut binaries = Vec::new();
    for artifact in parse_artifacts(&messages)? {
        let (package, version) = packages
            .get(&artifact.manifest_path)
            .with_context(|| format!("no package for {}", artifact.manifest_path.display()))?;
        binaries.push(TestBinary {
            name: format!("{package}.{}.{}", artifact.kind, artifact.target),
            executable: artifact.executable,
            manifest_path: artifact.manifest_path,
            package: package.clone(),
            version: version.clone(),
        });
    }
    binaries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Workspace {
        target_dir: PathBuf::from(target_dir),
        binaries,
    })
}

/// Runs cargo and returns its standard output. Diagnostics go to the terminal.
fn cargo(args: &[&str]) -> Result<String> {
    let program = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let output = Command::new(program)
        .args(args)
        .stderr(Stdio::inherit())
        .output()
        .context("starting cargo")?;
    if !output.status.success() {
        bail!("cargo {} failed: {}", args.join(" "), output.status);
    }
    String::from_utf8(output.stdout).context("cargo printed invalid UTF-8")
}

/// Manifest path to package name and version.
fn packages(metadata: &Value) -> HashMap<PathBuf, (String, String)> {
    let packages = metadata["packages"].as_array().into_iter().flatten();
    packages
        .filter_map(|package| {
            Some((
                PathBuf::from(package["manifest_path"].as_str()?),
                (
                    package["name"].as_str()?.to_owned(),
                    package["version"].as_str()?.to_owned(),
                ),
            ))
        })
        .collect()
}

/// The test executables among cargo's JSON message lines.
pub fn parse_artifacts(messages: &str) -> Result<Vec<Artifact>> {
    let mut artifacts = Vec::new();
    for line in messages.lines().filter(|line| line.starts_with('{')) {
        let message: Value = serde_json::from_str(line).context("reading a cargo message")?;
        if message["reason"] != "compiler-artifact" || message["profile"]["test"] != true {
            continue;
        }
        let Some(executable) = message["executable"].as_str() else {
            continue;
        };
        let text = |value: &Value, what: &str| {
            value
                .as_str()
                .map(str::to_owned)
                .with_context(|| format!("an artifact has no {what}"))
        };
        artifacts.push(Artifact {
            executable: PathBuf::from(executable),
            manifest_path: PathBuf::from(text(&message["manifest_path"], "manifest_path")?),
            kind: text(&message["target"]["kind"][0], "target kind")?,
            target: text(&message["target"]["name"], "target name")?,
        });
    }
    Ok(artifacts)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGES: &str = concat!(
        r#"{"reason":"compiler-artifact","manifest_path":"/w/a/Cargo.toml","target":{"kind":["lib"],"name":"a"},"profile":{"test":false},"executable":null}"#,
        "\n",
        r#"{"reason":"compiler-artifact","manifest_path":"/w/a/Cargo.toml","target":{"kind":["test"],"name":"it"},"profile":{"test":true},"executable":"/w/target/debug/deps/it-0123"}"#,
        "\n",
        r#"{"reason":"compiler-artifact","manifest_path":"/w/a/Cargo.toml","target":{"kind":["bin"],"name":"helper"},"profile":{"test":false},"executable":"/w/target/debug/helper"}"#,
        "\n",
        r#"{"reason":"build-finished","success":true}"#,
        "\n",
    );

    #[test]
    fn keeps_only_test_executables() {
        let artifacts = parse_artifacts(MESSAGES).unwrap();
        assert_eq!(
            artifacts,
            [Artifact {
                executable: PathBuf::from("/w/target/debug/deps/it-0123"),
                manifest_path: PathBuf::from("/w/a/Cargo.toml"),
                kind: "test".to_owned(),
                target: "it".to_owned(),
            }]
        );
    }

    #[test]
    fn rejects_a_broken_message() {
        assert!(parse_artifacts("{not json").is_err());
    }

    #[test]
    fn maps_manifests_to_packages() {
        let metadata = serde_json::json!({
            "packages": [{"manifest_path": "/w/a/Cargo.toml", "name": "a", "version": "0.0.0"}]
        });
        assert_eq!(
            packages(&metadata).get(Path::new("/w/a/Cargo.toml")),
            Some(&("a".to_owned(), "0.0.0".to_owned()))
        );
    }
}
