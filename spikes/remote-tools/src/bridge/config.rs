//! The TOML configuration of `rt-bridge`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    pub token_file: Option<PathBuf>,
    pub job_root: PathBuf,
    pub lease_seconds: u64,
    pub job_timeout_seconds: u64,
    pub log_tail_lines: usize,
    pub workspace_dir: PathBuf,
    #[serde(default = "default_exclude")]
    pub exclude: Vec<String>,
    /// The ssh command up to and including the destination.
    pub ssh: Vec<String>,
    pub remote_root: String,
    pub reuse_remote_dir: bool,
    pub remote_steps: Vec<Step>,
    pub screenshot_remote: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub name: String,
    pub command: String,
    pub timeout_seconds: u64,
}

fn default_exclude() -> Vec<String> {
    vec!["./.git".to_owned(), "./.godot".to_owned()]
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read config {}", path.display()))?;
        let mut config: Config = toml::from_str(&text).context("invalid config")?;
        ensure!(config.listen.ip().is_loopback(), "listen must be loopback");
        ensure!(config.lease_seconds > 0, "lease_seconds must be positive");
        ensure!(!config.ssh.is_empty(), "ssh is empty");
        let root = config.remote_root.trim_end_matches('\\').len();
        ensure!(root > 0, "remote_root is empty");
        config.remote_root.truncate(root);
        config.job_root = std::path::absolute(&config.job_root).context("invalid job_root")?;
        Ok(config)
    }
}
