//! The TOML configuration of `rt-server`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    pub token_file: PathBuf,
    pub work_dir: PathBuf,
    pub repo_url: String,
    #[serde(default)]
    pub git_env: BTreeMap<String, String>,
    pub lease_seconds: u64,
    pub job_timeout_seconds: u64,
    pub log_tail_lines: usize,
    pub steps: Vec<Step>,
    pub screenshot: Option<Screenshot>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub name: String,
    pub argv: Vec<String>,
    pub timeout_seconds: u64,
    pub cwd: Cwd,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cwd {
    Checkout,
    WorkDir,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screenshot {
    pub dir: String,
    pub glob: String,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read config {}", path.display()))?;
        let mut config: Config = toml::from_str(&text).context("invalid config")?;
        ensure!(config.lease_seconds > 0, "lease_seconds must be positive");
        for step in &config.steps {
            ensure!(!step.argv.is_empty(), "step {:?} has no argv", step.name);
        }
        if let Some(shot) = &config.screenshot {
            glob::Pattern::new(&shot.glob).context("invalid screenshot glob")?;
        }
        // Not canonicalize: on Windows that yields `\\?\` paths, which `cmd` rejects.
        config.work_dir = std::path::absolute(&config.work_dir).context("invalid work_dir")?;
        Ok(config)
    }
}
