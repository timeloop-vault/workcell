//! The bed's buildx builder and image, and the proof that they are ours (O3, O4, D8).
//!
//! An image is ours by its label. A builder is ours by its node name, which the work dir records
//! before the builder is made (E5). Nothing here prunes or removes a base image.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use crate::Claim;
use crate::files::{create_new, read_repo_file, remove_tree};
use crate::runner::{Cmd, RunError, Runner};
use crate::settings::{Bed, Settings};
use crate::teardown::Outcome;
use crate::work::WorkDir;

/// The label that marks what the bed made.
pub const LABEL_KEY: &str = "workcell-e2e.managed-by";

/// The record of the builder's node name, in the work dir.
const RECORD: &str = "builder";

/// What a build sends to the builder, as far as the repo has it.
const CONTEXT: [&str; 6] = [
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain",
    "rust-toolchain.toml",
    "rustfmt.toml",
    "crates",
];

/// The value of [`LABEL_KEY`], one per mode: the name of its script in `scripts/live-e2e/`.
#[must_use]
pub fn label_value(bed: Bed) -> &'static str {
    match bed {
        Bed::Pod => "run.sh",
        Bed::Container => "container.sh",
    }
}

fn builder_name(bed: Bed) -> String {
    format!("workcell-e2e-{}", bed.as_str())
}

/// The proof that an image is ours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub id: String,
}

/// The proof that a builder is ours. Only this module can make one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Builder {
    name: String,
}

/// Why the builder or the image cannot be had.
#[derive(Debug, thiserror::Error)]
pub enum DockerError {
    #[error("{0}")]
    Foreign(String),
    #[error("{0}")]
    Unknown(String),
    #[error(transparent)]
    Run(#[from] RunError),
    #[error("cannot use {}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{} is not a file, a directory or a link; it cannot be built from", .0.display())]
    Context(PathBuf),
    #[error("docker build succeeded, but {0}")]
    NotBuilt(String),
}

fn at<T>(path: &Path, result: io::Result<T>) -> Result<T, DockerError> {
    result.map_err(|source| DockerError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn docker<const N: usize>(args: [&str; N]) -> Cmd {
    Cmd::new("docker").args(args)
}

/// The stdout of a captured command that exits with 0.
fn read(runner: &mut dyn Runner, cmd: &Cmd) -> Result<String, RunError> {
    let stdout = runner.check(cmd)?;
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

/// Whose is the image tagged `image`? Changes nothing.
#[must_use]
pub fn claim_image(bed: Bed, image: &str, runner: &mut dyn Runner) -> Claim<Image> {
    let format = format!("{{{{.Id}}}} {{{{index .Config.Labels \"{LABEL_KEY}\"}}}}");
    let inspect = docker(["image", "inspect", "-f", &format, image]).capture();
    match read(runner, &inspect) {
        Ok(text) => {
            let line = text.strip_suffix('\n').unwrap_or(&text);
            let (id, label) = line.split_once(' ').unwrap_or((line, ""));
            if id.is_empty() {
                Claim::Unknown(format!("docker gave no id for image {image}"))
            } else if label == label_value(bed) {
                Claim::Ours(Image { id: id.to_owned() })
            } else {
                Claim::Foreign(format!("image {image} has no label of this bed"))
            }
        }
        // A failed inspect does not tell "not there" from "no answer"; a list does.
        Err(RunError::Failed { .. }) => {
            // The list filter matches docker's short names only: a long one would list nothing.
            let short = image.strip_prefix("docker.io/").unwrap_or(image);
            let short = short.strip_prefix("library/").unwrap_or(short);
            // Without a tag, the list would hold the other tags of the name too.
            let last = short.rsplit('/').next().unwrap_or(short);
            let reference = if last.contains(':') || short.contains('@') {
                short.to_owned()
            } else {
                format!("{short}:latest")
            };
            let listing = docker(["image", "ls", "--quiet", &reference]).capture();
            match read(runner, &listing) {
                Ok(ids) if ids.trim().is_empty() => Claim::Absent,
                Ok(_) => Claim::Unknown(format!("image {image} is there but cannot be inspected")),
                Err(e) => Claim::Unknown(format!("cannot ask docker about image {image}: {e}")),
            }
        }
        Err(e) => Claim::Unknown(format!("cannot ask docker about image {image}: {e}")),
    }
}

/// Whose is the bed's builder? Changes nothing. A builder that is there is foreign without a
/// record in a work dir that is ours. It is unknown if the work dir is, or if there is a record
/// and buildx cannot load the builder.
#[must_use]
pub fn claim_builder(bed: Bed, work: &Claim<WorkDir>, runner: &mut dyn Runner) -> Claim<Builder> {
    let work = match work {
        Claim::Ours(work) => Ok(Some(work)),
        Claim::Unknown(why) => Err(why.as_str()),
        Claim::Absent | Claim::Foreign(_) => Ok(None),
    };
    judge_builder(bed, work, runner)
}

/// [`claim_builder`], with the work dir that holds the record, none, or why that cannot be told.
fn judge_builder(
    bed: Bed,
    work: Result<Option<&WorkDir>, &str>,
    runner: &mut dyn Runner,
) -> Claim<Builder> {
    let name = builder_name(bed);
    let unknown = |e: RunError| {
        Claim::Unknown(format!(
            "cannot ask docker buildx about builder {name}: {e}"
        ))
    };
    let list = match read(runner, &docker(["buildx", "ls"]).capture()) {
        Ok(list) => list,
        Err(e) => return unknown(e),
    };
    // Indented rows are nodes. The current builder has a `*` after its name.
    let there = list
        .lines()
        .filter(|line| !line.starts_with(char::is_whitespace))
        .filter_map(|line| line.split_whitespace().next())
        .any(|word| word.strip_suffix('*').unwrap_or(word) == name);
    if !there {
        return Claim::Absent;
    }
    let info = match read(runner, &docker(["buildx", "inspect", &name]).capture()) {
        Ok(info) => info,
        Err(e) => return unknown(e),
    };
    let work = match work {
        Ok(work) => work,
        Err(why) => {
            return Claim::Unknown(format!("cannot tell who made builder {name}: {why}"));
        }
    };
    let node = match work.map(|work| fs::read_to_string(work.path().join(RECORD))) {
        Some(Ok(text)) => text.trim_end_matches('\n').to_owned(),
        Some(Err(e)) if e.kind() != io::ErrorKind::NotFound => {
            return Claim::Unknown(format!("cannot read the record of builder {name}: {e}"));
        }
        _ => String::new(),
    };
    // buildx exits with 0 for a builder that it cannot load, and then lists no nodes.
    if !node.is_empty() && !info.lines().any(|line| line.trim_end() == "Nodes:") {
        let error = info.lines().find_map(|line| line.strip_prefix("Error:"));
        let why = error.map_or_else(String::new, |error| format!(": {}", error.trim()));
        return Claim::Unknown(format!("buildx cannot load builder {name}{why}"));
    }
    // The first `Name:` is the builder's; those after `Nodes:` are its nodes'.
    let recorded = info
        .lines()
        .skip_while(|line| line.trim_end() != "Nodes:")
        .any(|line| {
            let mut words = line.split_whitespace();
            words.next() == Some("Name:") && words.next() == Some(node.as_str())
        });
    if !node.is_empty() && recorded {
        Claim::Ours(Builder { name })
    } else {
        Claim::Foreign(format!(
            "a buildx builder named {name} exists and no record shows that this bed made it \
             (another work dir? if it is yours to remove: docker buildx rm {name})"
        ))
    }
}

/// A new suffix for a builder's node name.
///
/// # Errors
///
/// The kernel's random source cannot be read.
pub fn nonce() -> io::Result<String> {
    let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    Ok(uuid.chars().take(8).collect())
}

/// Makes the builder if it is not there, and starts it: the proof that buildx can do what the bed
/// needs. The node name is recorded first, so an interrupted create is still the bed's.
///
/// # Errors
///
/// The builder is not ours or that cannot be told, the record cannot be written, or the builder
/// cannot be made or started. The record stays.
pub fn ensure_builder(
    bed: Bed,
    work: &WorkDir,
    nonce: &str,
    runner: &mut dyn Runner,
) -> Result<Builder, DockerError> {
    let builder = match judge_builder(bed, Ok(Some(work)), runner) {
        Claim::Ours(builder) => builder,
        Claim::Foreign(why) => return Err(DockerError::Foreign(why)),
        Claim::Unknown(why) => return Err(DockerError::Unknown(why)),
        Claim::Absent => {
            let name = builder_name(bed);
            let node = format!("{name}-{nonce}");
            let record = work.path().join(RECORD);
            at(&record, fs::write(&record, format!("{node}\n")))?;
            let create = docker(["buildx", "create", "--name", &name, "--node", &node]);
            runner.check(&create.args(["--driver", "docker-container"]).capture())?;
            Builder { name }
        }
    };
    runner.check(&docker(["buildx", "inspect", "--bootstrap", &builder.name]).capture())?;
    Ok(builder)
}

/// Builds the bed's image from the cargo inputs of `repo`. A tag that someone else built is not
/// overwritten. The build is shown and saved to `<work>/build.log`, which is new each time.
///
/// # Errors
///
/// The tag is not ours or that cannot be told, the context cannot be staged, the log cannot be
/// written, the build fails, or the built image cannot be proven ours.
pub fn build_image(
    builder: &Builder,
    settings: &Settings,
    repo: &Path,
    work: &WorkDir,
    runner: &mut dyn Runner,
) -> Result<Image, DockerError> {
    let (bed, image) = (settings.bed, settings.image.as_str());
    match claim_image(bed, image, runner) {
        Claim::Absent | Claim::Ours(_) => {}
        Claim::Foreign(why) => {
            let why = format!("{why}; set WORKCELL_E2E_IMAGE");
            return Err(DockerError::Foreign(why));
        }
        Claim::Unknown(why) => return Err(DockerError::Unknown(why)),
    }
    let context = work.path().join("ctx");
    stage_context(repo, &context)?;
    let source = repo.join("scripts/live-e2e/Dockerfile");
    let text = at(&source, read_repo_file(&source))?;
    let dockerfile = work.path().join("Dockerfile");
    at(&dockerfile, fs::write(&dockerfile, text))?;

    let build = docker(["buildx", "build", "--builder", &builder.name, "--load"])
        .args(["--provenance=false", "--progress=plain", "-t", image, "-f"])
        .args([dockerfile])
        .args([
            "--label".to_owned(),
            format!("{LABEL_KEY}={}", label_value(bed)),
        ])
        .args([
            "--build-arg".to_owned(),
            format!("RUST_IMAGE={}", settings.rust_image),
            "--build-arg".to_owned(),
            format!("NODE_IMAGE={}", settings.node_image),
        ])
        .args([OsString::from(context)]);
    let log = work.path().join("build.log");
    at(&log, remove_tree(&log))?;
    let file = at(&log, create_new(&log))?;
    runner.check(&build.save(file))?;

    match claim_image(bed, image, runner) {
        Claim::Ours(found) => Ok(found),
        Claim::Absent => Err(DockerError::NotBuilt(format!("image {image} is not there"))),
        Claim::Foreign(why) | Claim::Unknown(why) => Err(DockerError::NotBuilt(why)),
    }
}

/// Makes `context` anew, with what [`CONTEXT`] names in `repo`.
fn stage_context(repo: &Path, context: &Path) -> Result<(), DockerError> {
    match fs::remove_dir_all(context) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => at(context, Err(e))?,
        _ => {}
    }
    at(context, fs::create_dir(context))?;
    for name in CONTEXT {
        let from = repo.join(name);
        if at(&from, from.try_exists())? {
            copy(&from, &context.join(name))?;
        }
    }
    Ok(())
}

/// Copies `from` to `to`, following no link and leaving out every `target` below it.
fn copy(from: &Path, to: &Path) -> Result<(), DockerError> {
    let kind = at(from, from.symlink_metadata())?.file_type();
    if kind.is_dir() {
        at(to, fs::create_dir(to))?;
        for entry in at(from, fs::read_dir(from))? {
            let name = at(from, entry)?.file_name();
            if name != "target" {
                copy(&from.join(&name), &to.join(&name))?;
            }
        }
    } else if kind.is_symlink() {
        let target = at(from, fs::read_link(from))?;
        at(to, symlink(target, to))?;
    } else if kind.is_file() {
        // Takes the mode along.
        at(from, fs::copy(from, to))?;
    } else {
        return Err(DockerError::Context(from.to_path_buf()));
    }
    Ok(())
}

/// Removes the image tagged `image` if it is ours.
pub fn remove_image(bed: Bed, image: &str, runner: &mut dyn Runner) -> Outcome {
    match claim_image(bed, image, runner) {
        Claim::Absent => Outcome::Nothing(format!("no image {image}")),
        Claim::Foreign(why) => Outcome::LeftAlone(why),
        Claim::Unknown(why) => Outcome::Failed(why),
        Claim::Ours(_) => match runner.check(&docker(["rmi", image]).capture()) {
            Ok(_) => Outcome::Done(format!("removed image {image}")),
            Err(e) => Outcome::Failed(format!("could not remove image {image}: {e}")),
        },
    }
}

/// Removes the bed's builder if it is ours, and with it its base images and build cache. The
/// record is not touched: it goes with the work dir, and after a failure it is still needed.
pub fn remove_builder(bed: Bed, work: &Claim<WorkDir>, runner: &mut dyn Runner) -> Outcome {
    match claim_builder(bed, work, runner) {
        Claim::Absent => Outcome::Nothing(format!("no builder {}", builder_name(bed))),
        Claim::Foreign(why) => Outcome::LeftAlone(why),
        Claim::Unknown(why) => Outcome::Failed(why),
        Claim::Ours(Builder { name }) => {
            match runner.check(&docker(["buildx", "rm", &name]).capture()) {
                Ok(_) => Outcome::Done(format!(
                    "removed builder {name}, and with it its base images and build cache; the \
                     BuildKit image it ran from (moby/buildkit) may remain, as others may use it"
                )),
                Err(e) => Outcome::Failed(format!("could not remove builder {name}: {e}")),
            }
        }
    }
}
