//! The seccomp file on the node and its directory (O8, O11, D6, D9, E5).
//!
//! The record beside the file has the name and format of the shell drivers. A kill between the
//! rename of the file and that of its record is recovered only by this program: the shell then
//! takes the file as not its own.

use std::fs::{self, DirBuilder};
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::Claim;
use crate::files::{make_dir, read_repo_file, write_new};
use crate::kube::seccomp_in_use;
use crate::paths::{Host, PathError, check_safe_dir};
use crate::runner::Runner;
use crate::teardown::{Outcome, say};
use crate::work::is_marker;

/// Added to the file's name: the hash of the file that the bed put there.
const RECORD: &str = ".wce2e";
/// The hash of the file that is being put in place.
const INTENT: &str = ".wce2e.new";
/// The new content before its rename.
const PART: &str = ".wce2e.part";

/// Why the seccomp file cannot be installed or removed.
#[derive(Debug, thiserror::Error)]
pub enum SeccompError {
    #[error(transparent)]
    Path(#[from] PathError),
    #[error("cannot use {}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{0}")]
    Foreign(String),
    #[error("{0}")]
    Unknown(String),
}

fn at<T>(path: &Path, result: io::Result<T>) -> Result<T, SeccompError> {
    result.map_err(|source| SeccompError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// `None` if the thing is not there.
fn found<T>(path: &Path, result: io::Result<T>) -> Result<Option<T>, SeccompError> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => at(path, other).map(Some),
    }
}

/// `path` with `suffix` added to its name.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The directory that holds the file.
fn dir_of(node: &Path) -> &Path {
    node.parent().unwrap_or(node)
}

/// The record that says the bed made the directory of the file. It is beside that directory.
fn dir_record(node: &Path) -> PathBuf {
    beside(dir_of(node), RECORD)
}

fn remove_if_there(file: &Path) -> Result<(), SeccompError> {
    found(file, fs::remove_file(file)).map(drop)
}

/// The content of a record of `bytes`.
fn hash_line(bytes: &[u8]) -> String {
    format!("{:x}\n", Sha256::digest(bytes))
}

/// Whether `record` is a regular file that holds the hash in `line`.
fn holds(record: &Path, line: &str) -> Result<bool, SeccompError> {
    if !at(record, is_marker(record))? {
        return Ok(false);
    }
    let text = at(record, fs::read(record))?;
    Ok(text.trim_ascii() == line.trim_end().as_bytes())
}

/// The proof that the file is the bed's own. Only this module can make one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// Only the intent proves it: a kill came before the record was written.
    by_intent: bool,
}

/// The one rule of ownership. The intent counts only once the part is gone: the rename to the file
/// uses the part up, so with the part still there the intent never took effect, and an equal file
/// that someone else put there is not ours.
fn proof(node: &Path) -> Result<Option<Installed>, SeccompError> {
    if !at(node, is_marker(node))? {
        return Ok(None);
    }
    let line = hash_line(&at(node, fs::read(node))?);
    if holds(&beside(node, RECORD), &line)? {
        return Ok(Some(Installed { by_intent: false }));
    }
    let part = beside(node, PART);
    let intended =
        holds(&beside(node, INTENT), &line)? && found(&part, part.symlink_metadata())?.is_none();
    Ok(intended.then_some(Installed { by_intent: true }))
}

fn survey(host: &Host) -> Result<Claim<Installed>, SeccompError> {
    let node = &host.seccomp_node;
    check_safe_dir(host, dir_of(node))?;
    if found(node, node.symlink_metadata())?.is_none() {
        return Ok(Claim::Absent);
    }
    Ok(match proof(node)? {
        Some(installed) => Claim::Ours(installed),
        None => Claim::Foreign(format!("{} was not installed by this bed", node.display())),
    })
}

/// Whose is the seccomp file? Changes nothing.
#[must_use]
pub fn claim(host: &Host) -> Claim<Installed> {
    survey(host).unwrap_or_else(|e| Claim::Unknown(e.to_string()))
}

/// Puts the content of `source` in place, unless an equal file is there, which is then used and
/// not owned. A file that differs is replaced only if it is the bed's.
///
/// # Errors
///
/// The directory is unsafe, the file differs and is not the bed's, or a file cannot be read or
/// written.
pub fn install(host: &Host, source: &Path, out: &mut dyn Write) -> Result<(), SeccompError> {
    let content = at(source, read_repo_file(source))?;
    let node = &host.seccomp_node;
    let dir = dir_of(node);
    let dir_exists = check_safe_dir(host, dir)?;
    let claim = claim(host);
    let (record, intent, part) = (
        beside(node, RECORD),
        beside(node, INTENT),
        beside(node, PART),
    );
    match &claim {
        Claim::Unknown(why) => return Err(SeccompError::Unknown(why.clone())),
        Claim::Ours(Installed { by_intent: true }) => at(&record, fs::rename(&intent, &record))?,
        // The intent goes first: without the part, a stale intent would be a proof.
        _ => {
            remove_if_there(&intent)?;
            remove_if_there(&part)?;
        }
    }
    if claim != Claim::Absent {
        // A link to an equal file will do, as nothing is written through it.
        if fs::read(node).is_ok_and(|there| there == content) {
            say(
                out,
                format_args!("present, equal to the repo file: {}", node.display()),
            );
            return Ok(());
        }
        if let Claim::Foreign(_) = claim {
            return Err(SeccompError::Foreign(format!(
                "{} differs from the repo file and was not installed by this bed; left alone",
                node.display()
            )));
        }
    }
    if !dir_exists {
        let parent = dir_of(dir);
        let mut parents = DirBuilder::new();
        parents.recursive(true).mode(0o755);
        at(parent, parents.create(parent))?;
        // The record before the act (E5).
        let made = dir_record(node);
        remove_if_there(&made)?;
        at(&made, write_new(&made, 0o644, b""))?;
        at(dir, make_dir(dir, 0o755))?;
    }
    at(&part, write_new(&part, 0o644, &content))?;
    let line = hash_line(&content);
    at(&intent, write_new(&intent, 0o644, line.as_bytes()))?;
    at(node, fs::rename(&part, node))?;
    at(&record, fs::rename(&intent, &record))?;
    say(out, format_args!("installed: {}", node.display()));
    Ok(())
}

/// What became of the directory of the file.
enum Dir {
    /// The bed did not make it, or it was gone already.
    Untouched,
    Removed,
    /// It holds files that are not the bed's.
    Left,
}

/// Removes the directory if the bed made it and it is empty.
fn drop_dir(node: &Path) -> Result<Dir, SeccompError> {
    let (dir, made) = (dir_of(node), dir_record(node));
    if !at(&made, is_marker(&made))? {
        return Ok(Dir::Untouched);
    }
    let dropped = match fs::remove_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => return Ok(Dir::Left),
        other => found(dir, other)?,
    };
    remove_if_there(&made)?;
    Ok(if dropped.is_some() {
        Dir::Removed
    } else {
        Dir::Untouched
    })
}

/// Removes the records and the part, the intent first as in [`install`].
fn drop_records(node: &Path) -> Result<(), SeccompError> {
    for suffix in [INTENT, PART, RECORD] {
        remove_if_there(&beside(node, suffix))?;
    }
    Ok(())
}

/// Removes the seccomp file if it is the bed's and no pod uses it, and then the directory if the
/// bed made it and it is empty.
pub fn remove(host: &Host, runner: &mut dyn Runner) -> Outcome {
    try_remove(host, runner).unwrap_or_else(|e| Outcome::Failed(e.to_string()))
}

fn try_remove(host: &Host, runner: &mut dyn Runner) -> Result<Outcome, SeccompError> {
    let node = &host.seccomp_node;
    let ours = match claim(host) {
        Claim::Absent => false,
        Claim::Ours(_) => true,
        Claim::Foreign(why) => return Ok(Outcome::LeftAlone(why)),
        Claim::Unknown(why) => return Ok(Outcome::Failed(why)),
    };
    if ours {
        let name = node.file_name().unwrap_or_default().to_string_lossy();
        match seccomp_in_use(&format!("profiles/{name}"), runner) {
            Ok(false) => {}
            Ok(true) => {
                let why = format!("a pod still uses {}; left in place", node.display());
                return Ok(Outcome::LeftAlone(why));
            }
            Err(e) => {
                return Ok(Outcome::Failed(format!(
                    "cannot ask which pods use {}; left in place: {e}",
                    node.display()
                )));
            }
        }
        // The file goes before its records, so that a kill never leaves it without them.
        at(node, fs::remove_file(node))?;
    }
    drop_records(node)?;
    let dir = dir_of(node).display();
    let (removed, tail) = match drop_dir(node)? {
        Dir::Untouched => (false, String::new()),
        Dir::Removed => (true, format!("; removed {dir}")),
        Dir::Left => (
            false,
            format!("; {dir} is left because it holds other files"),
        ),
    };
    let what = if ours {
        format!("removed {}{tail}", node.display())
    } else {
        format!("no seccomp file {}{tail}", node.display())
    };
    Ok(if ours || removed {
        Outcome::Done(what)
    } else {
        Outcome::Nothing(what)
    })
}
