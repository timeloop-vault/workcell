//! Throwaway containers of the bed's image: the bubblewrap gate (R12), `workcell generate` and
//! reading the binaries out. Each runs as uid 1000 with no capability, no network and a read-only
//! root, and what it prints is hostile.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use crate::archive::{ArchiveError, Tree};
use crate::docker::{Image, LABEL_KEY, label_value};
use crate::files::{make_dir, read_repo_file, remove_tree, write_new};
use crate::runner::{Cmd, RunError, Runner};
use crate::secrets::{Owners, SecretError, Step};
use crate::settings::{Mode, Settings};
use crate::work::WorkDir;

/// Where the image keeps the bed's binaries.
const IMAGE_BIN: &str = "/opt/workcell/bin";

/// The binaries that [`read_binary`] is for.
pub const BINARIES: [&str; 3] = ["workcell", "agentgateway", "workcell-live-checks"];

/// The most that [`read_binary`] takes. The largest binary, agentgateway, is about 101 MB today:
/// far over [`crate::runner::CAPTURE_LIMIT`], with room to grow.
const BINARY_LIMIT: usize = 512 << 20;

/// The directory of the generated tree that holds agentgateway's config.
pub const GATEWAY_DIR: &str = "agentgateway";

/// Generates from `/cfg` and prints the result as an archive. `$1` is the harness.
const GENERATE: &str = "set -e; /opt/workcell/bin/workcell generate --harness \"$1\" /cfg \
                        /tmp/gen >&2; tar --format=ustar -cf - -C /tmp/gen .";

/// Why a throwaway container gave no result. No variant holds the upstream or any output.
#[derive(Debug, thiserror::Error)]
pub enum ImageRunError {
    #[error(transparent)]
    Run(#[from] RunError),
    #[error(transparent)]
    Secret(#[from] SecretError),
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error("cannot use {}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("the bubblewrap gate refused image {tag} (ADR-0035): {source}")]
    Gate { tag: String, source: RunError },
    #[error("{} is not valid UTF-8", .0.display())]
    NotUtf8(PathBuf),
    #[error("workcell generate gave no file {GATEWAY_DIR}/config.yaml")]
    NoGatewayConfig,
    #[error("the image gave an empty {0}")]
    EmptyBinary(String),
}

fn at<T>(path: &Path, result: io::Result<T>) -> Result<T, ImageRunError> {
    result.map_err(|source| ImageRunError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// `docker run` with the flags of every throwaway container; more options, the image and its
/// arguments follow.
///
/// `--init`: process 1 of a container ignores SIGTERM without a handler, so without an init the
/// container outlives an ended `docker run`. `--log-driver none`: docker would otherwise keep a
/// copy of endless output on disk.
fn docker_run(settings: &Settings) -> Cmd {
    let label = format!("{LABEL_KEY}={}", label_value(settings.bed));
    Cmd::new("docker")
        .args([
            "run",
            "--rm",
            "--init",
            "--log-driver",
            "none",
            "--user",
            "1000:1000",
            "--cap-drop",
            "ALL",
        ])
        .args(["--security-opt", "no-new-privileges", "--network", "none"])
        .args(["--read-only", "--label"])
        .args([label])
}

/// A read-only mount of `from` at `to`.
fn mount(from: &Path, to: &str) -> [OsString; 2] {
    let mut volume = OsString::from(from);
    volume.push(format!(":{to}:ro"));
    ["-v".into(), volume]
}

/// Refuses an image whose bubblewrap version is not in `measured-versions` of the repo.
///
/// # Errors
///
/// The list cannot be copied into the work dir, the gate refuses the image, or it cannot be run.
pub fn bwrap_gate(
    settings: &Settings,
    image: &Image,
    repo: &Path,
    work: &WorkDir,
    runner: &mut dyn Runner,
) -> Result<(), ImageRunError> {
    let source = repo.join("scripts/live-e2e/measured-versions");
    let list = at(&source, read_repo_file(&source))?;
    let copy = work.path().join("measured-versions");
    at(&copy, remove_tree(&copy))?;
    at(&copy, write_new(&copy, 0o644, &list))?;
    let gate = docker_run(settings)
        .args(mount(&copy, "/measured-versions"))
        .args([
            "--entrypoint".to_owned(),
            format!("{IMAGE_BIN}/workcell-live-checks"),
        ])
        .args([&image.id])
        .args(["bwrap-gate", "--measured-versions", "/measured-versions"])
        .args(["--image", &settings.image]);
    match runner.check(&gate) {
        Ok(_) => Ok(()),
        Err(source @ RunError::Failed { .. }) => Err(ImageRunError::Gate {
            tag: settings.image.clone(),
            source,
        }),
        Err(e) => Err(e.into()),
    }
}

/// Runs `workcell generate` on the bed's config, which is made anew in `<work>/config`, and
/// returns what it wrote.
///
/// # Errors
///
/// The config cannot be rendered or written, a container fails, or its archive is refused or
/// lacks the gateway's config.
pub fn generate(
    settings: &Settings,
    owners: &Owners,
    image: &Image,
    repo: &Path,
    work: &WorkDir,
    runner: &mut dyn Runner,
) -> Result<Tree, ImageRunError> {
    let (name, harness) = match settings.mode {
        Mode::Claude => ("workcell.yaml", "claude-code"),
        Mode::Opencode => ("workcell-opencode.yaml", "opencode"),
    };
    let source = repo.join("scripts/live-e2e/config").join(name);
    let mut config = at(&source, read_repo_file(&source))?;
    if settings.mode == Mode::Opencode {
        config = render_config(settings, owners, image, &source, config, runner)?;
    }
    let dir = work.path().join("config");
    at(&dir, remove_tree(&dir))?;
    at(&dir, make_dir(&dir, 0o755))?;
    let file = dir.join("workcell.yaml");
    at(&file, write_new(&file, 0o644, &config))?;

    let generate = docker_run(settings)
        .args(["--tmpfs", "/tmp:rw,nosuid,nodev,uid=1000,gid=1000"])
        .args(mount(&dir, "/cfg"))
        .args(["--entrypoint", "bash", &image.id])
        .args(["-c", GENERATE, "sh", harness])
        .capture();
    let tree = Tree::parse(&runner.check(&generate)?)?;
    if tree.file(&format!("{GATEWAY_DIR}/config.yaml")).is_none() {
        return Err(ImageRunError::NoGatewayConfig);
    }
    Ok(tree)
}

/// The opencode config: `template` with the upstream and the model, which the image's program
/// checks and fills in. The upstream goes on stdin only.
fn render_config(
    settings: &Settings,
    owners: &Owners,
    image: &Image,
    source: &Path,
    template: Vec<u8>,
    runner: &mut dyn Runner,
) -> Result<Vec<u8>, ImageRunError> {
    let template =
        String::from_utf8(template).map_err(|_| ImageRunError::NotUtf8(source.to_path_buf()))?;
    let step = Step::RenderConfig {
        template: &template,
    };
    let stdin = step.stdin(settings, owners)?;
    // `stdin` has refused opencode mode without a model.
    let model = settings.model.as_deref().unwrap_or_default();
    let render = docker_run(settings)
        .args(["-i", "--entrypoint"])
        .args([format!("{IMAGE_BIN}/workcell-live-checks")])
        .args([&image.id])
        .args(["render-config", "--model", model])
        .stdin(stdin)
        .capture();
    Ok(runner.check(&render)?)
}

/// The content of the binary `name` of the image.
///
/// # Errors
///
/// The container fails or prints nothing.
pub fn read_binary(
    settings: &Settings,
    image: &Image,
    name: &str,
    runner: &mut dyn Runner,
) -> Result<Vec<u8>, ImageRunError> {
    let cat = docker_run(settings)
        .args(["--entrypoint", "cat", &image.id])
        .args([format!("{IMAGE_BIN}/{name}")])
        .capture_up_to(BINARY_LIMIT);
    let bytes = runner.check(&cat)?;
    if bytes.is_empty() {
        return Err(ImageRunError::EmptyBinary(name.to_owned()));
    }
    Ok(bytes)
}
