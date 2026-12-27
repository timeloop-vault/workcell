//! The bed's image in this host's k3s (O7, D6, D7, E5).
//!
//! An image there is ours by its name and digest, which the work dir records. `imported` has a
//! line for every import. `importing` is written before an import, so that what an interrupted one
//! left is adopted, and only with the digest that the archive gave the name. Both files have the
//! names and the format that the former shell driver used.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::Claim;
use crate::archive::find_file;
use crate::runner::{Cmd, RunError, Runner};
use crate::teardown::{Outcome, say};
use crate::work::WorkDir;

const IMPORTED: &str = "imported";
const IMPORTING: &str = "importing";
const TAR: &str = "image.tar";

/// Far above what the `index.json` of one image needs.
const INDEX_MAX: u64 = 1 << 20;

/// The proof that an image in k3s is ours. Only this module can make one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InK3s {
    name: String,
    digest: String,
}

/// Why the image cannot be imported or looked after.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("{0}")]
    Foreign(String),
    #[error("{0}")]
    Unknown(String),
    #[error(transparent)]
    Run(#[from] RunError),
    #[error("cannot use {}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("the import did not make {0}")]
    NotImported(String),
    #[error("image {0} is {1} in k3s, but its archive names {2}; not taken as this bed's")]
    OtherDigest(String, String, String),
}

fn at<T>(path: &Path, result: io::Result<T>) -> Result<T, ImportError> {
    result.map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// The name containerd gives a Docker image.
#[must_use]
pub fn node_name(image: &str) -> String {
    let mut name = image.to_owned();
    let last = image.rsplit('/').next().unwrap_or(image);
    if !last.contains([':', '@']) {
        name.push_str(":latest");
    }
    match name.split_once('/') {
        Some((first, _)) if first.contains(['.', ':']) || first == "localhost" => name,
        Some(_) => format!("docker.io/{name}"),
        None => format!("docker.io/library/{name}"),
    }
}

fn ctr<const N: usize>(args: [&OsStr; N]) -> Cmd {
    Cmd::new("k3s")
        .args(["ctr", "-n", "k8s.io", "images"])
        .args(args)
}

/// The name and digest of every image in k3s. An error is no answer, never "not there".
fn list(runner: &mut dyn Runner) -> Result<Vec<(String, String)>, ImportError> {
    let stdout = runner.check(&ctr([OsStr::new("ls")]).capture())?;
    let text = String::from_utf8_lossy(&stdout);
    let odd = || ImportError::Unknown("k3s gave no readable list of images".to_owned());
    // `ctr` prints the header even when there is no image.
    let mut lines = text.lines();
    let header = lines.next().unwrap_or_default().split_whitespace();
    if !header.take(3).eq(["REF", "TYPE", "DIGEST"]) {
        return Err(odd());
    }
    lines
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut words = line.split_whitespace();
            match (words.next(), words.next(), words.next()) {
                (Some(name), Some(_), Some(digest)) => Ok((name.to_owned(), digest.to_owned())),
                _ => Err(odd()),
            }
        })
        .collect()
}

fn digest_of<'a>(images: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let found = images.iter().find(|(there, _)| there == name);
    found.map(|(_, digest)| digest.as_str())
}

fn remove(name: &str, runner: &mut dyn Runner) -> Result<(), RunError> {
    let rm = ctr([OsStr::new("rm"), OsStr::new("--sync"), OsStr::new(name)]);
    runner.check(&rm.capture()).map(drop)
}

/// The text of a record, `None` if there is none.
fn read_record(work: &WorkDir, record: &str) -> Result<Option<String>, ImportError> {
    let path = work.path().join(record);
    match fs::read_to_string(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        read => at(&path, read).map(Some),
    }
}

/// Writes a record so that it is there whole or not at all.
fn write_record(work: &WorkDir, record: &str, text: &str) -> Result<(), ImportError> {
    let path = work.path().join(record);
    let part = work.path().join(format!("{record}.new"));
    at(&part, fs::write(&part, text))?;
    at(&path, fs::rename(&part, &path))
}

fn remove_if_there(path: &Path) -> Result<(), ImportError> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => at(path, Err(e)),
        _ => Ok(()),
    }
}

/// The name and digest of a record line. Any other line proves nothing.
fn pair(line: &str) -> Option<(&str, &str)> {
    let mut words = line.split_whitespace();
    let found = (words.next()?, words.next()?);
    words.next().is_none().then_some(found)
}

fn has(record: &str, name: &str, digest: &str) -> bool {
    record
        .lines()
        .any(|line| pair(line) == Some((name, digest)))
}

/// Adds a line to `imported`, once.
fn note(work: &WorkDir, name: &str, digest: &str) -> Result<(), ImportError> {
    let mut text = read_record(work, IMPORTED)?.unwrap_or_default();
    if has(&text, name, digest) {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.extend([name, " ", digest, "\n"]);
    write_record(work, IMPORTED, &text)
}

/// Whose is the image in k3s under the name of `image`? Changes nothing.
#[must_use]
pub fn claim(image: &str, work: &WorkDir, runner: &mut dyn Runner) -> Claim<InK3s> {
    let name = node_name(image);
    let images = match list(runner) {
        Ok(images) => images,
        Err(e) => return Claim::Unknown(format!("cannot ask k3s about image {name}: {e}")),
    };
    let Some(digest) = digest_of(&images, &name) else {
        return Claim::Absent;
    };
    let proven = |record| {
        let text = read_record(work, record)?;
        Ok::<_, ImportError>(text.is_some_and(|text| has(&text, &name, digest)))
    };
    // An `importing` with an empty digest is one word, so it matches nothing.
    match proven(IMPORTED).and_then(|found| Ok(found || proven(IMPORTING)?)) {
        Ok(true) => Claim::Ours(InK3s {
            digest: digest.to_owned(),
            name,
        }),
        Ok(false) => Claim::Foreign(format!(
            "image {name} is in k3s and was not imported by this bed"
        )),
        Err(e) => Claim::Unknown(format!("cannot tell who imported image {name}: {e}")),
    }
}

/// Settles what an interrupted import left, and returns a warning if something there is not taken
/// as ours. On an error `importing` stays, for the next run.
fn adopt(work: &WorkDir, runner: &mut dyn Runner) -> Result<Option<String>, ImportError> {
    let Some(text) = read_record(work, IMPORTING)? else {
        return Ok(None);
    };
    let mut words = text.split_whitespace();
    let mut warning = None;
    // One word is a name whose digest the archive did not give; more than two prove nothing.
    if let (Some(name), want, None) = (words.next(), words.next(), words.next()) {
        let images = list(runner)
            .map_err(|e| ImportError::Unknown(format!("cannot ask k3s about image {name}: {e}")))?;
        if let Some(digest) = digest_of(&images, name) {
            if want == Some(digest) {
                note(work, name, digest)?;
            } else if !has(
                &read_record(work, IMPORTED)?.unwrap_or_default(),
                name,
                digest,
            ) {
                warning = Some(format!(
                    "{name} in k3s is not what the interrupted import was bringing; not taken \
                     as this bed's"
                ));
            }
        }
    }
    remove_if_there(&work.path().join(IMPORTING))?;
    Ok(warning)
}

/// The digest of the one manifest that a saved image's `index.json` names. `None` for anything
/// else: then an interrupted import is not adopted.
fn archive_digest(tar: &Path) -> Option<String> {
    let mut file = File::open(tar).ok()?;
    let index = find_file(&mut file, "index.json", INDEX_MAX).ok()??;
    let index: Value = serde_json::from_slice(&index).ok()?;
    let [manifest] = index.get("manifests")?.as_array()?.as_slice() else {
        return None;
    };
    let digest = manifest.get("digest")?.as_str()?;
    let hex = digest.strip_prefix("sha256:")?;
    let lower = |b| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    (hex.len() == 64 && hex.bytes().all(lower)).then(|| digest.to_owned())
}

/// Saves `image` to `tar`, records what is about to be imported and imports it. Gives the digest
/// that the archive names, if it names one.
fn load(
    image: &str,
    name: &str,
    tar: &Path,
    work: &WorkDir,
    runner: &mut dyn Runner,
) -> Result<Option<String>, ImportError> {
    runner.check(
        &Cmd::new("docker")
            .args(["save", "-o"])
            .args([tar])
            .args([image]),
    )?;
    let digest = archive_digest(tar);
    let given = digest.as_deref().unwrap_or_default();
    write_record(work, IMPORTING, &format!("{name} {given}\n"))?;
    runner.check(&ctr([OsStr::new("import"), tar.as_os_str()]))?;
    Ok(digest)
}

/// Imports the Docker image `image` into k3s. A name that someone else imported is not
/// overwritten.
///
/// # Errors
///
/// The name is not ours or that cannot be told, a record or the archive cannot be written, or the
/// image cannot be saved or imported, or k3s then lists another digest than the archive names.
/// After a failed import `importing` stays.
pub fn import_image(
    image: &str,
    work: &WorkDir,
    runner: &mut dyn Runner,
    out: &mut dyn Write,
) -> Result<(), ImportError> {
    if let Some(warning) = adopt(work, runner)? {
        say(out, format_args!("WARNING: {warning}"));
    }
    match claim(image, work, runner) {
        Claim::Absent | Claim::Ours(_) => {}
        Claim::Foreign(why) => return Err(ImportError::Foreign(why)),
        Claim::Unknown(why) => return Err(ImportError::Unknown(why)),
    }
    let name = node_name(image);
    let tar = work.path().join(TAR);
    let loaded = load(image, &name, &tar, work, runner);
    let removed = remove_if_there(&tar);
    let in_tar = loaded?;
    let images = list(runner)?;
    let Some(digest) = digest_of(&images, &name) else {
        return Err(ImportError::NotImported(name));
    };
    if let Some(in_tar) = in_tar.filter(|in_tar| in_tar != digest) {
        return Err(ImportError::OtherDigest(name, digest.to_owned(), in_tar));
    }
    note(work, &name, digest)?;
    remove_if_there(&work.path().join(IMPORTING))?;
    say(out, format_args!("imported {name}"));
    // Only now: a tar that stays must not lose track of what was imported.
    removed
}

/// What `remove_imported` did, for its one outcome.
#[derive(Default)]
struct Removal {
    done: Vec<String>,
    left: Vec<String>,
    failed: Vec<String>,
}

impl Removal {
    /// Removes `name`. `false` if it is still there.
    ///
    /// # Errors
    ///
    /// The command did not run to an end of its own, so no further one is tried.
    fn remove(&mut self, name: &str, runner: &mut dyn Runner) -> Result<bool, RunError> {
        match remove(name, runner) {
            Ok(()) => self.done.push(format!("removed {name} from k3s")),
            Err(e @ RunError::Failed { .. }) => {
                self.failed.push(format!("could not remove {name}: {e}"));
                return Ok(false);
            }
            Err(e) => return Err(e),
        }
        Ok(true)
    }

    /// Removes what one line of `imported` proves: the name, then the entries by image id.
    fn line(
        &mut self,
        (name, digest): (&str, &str),
        record: &str,
        runner: &mut dyn Runner,
    ) -> Result<(), ImportError> {
        let images = list(runner)?;
        match digest_of(&images, name) {
            Some(now) if now == digest => {
                if !self.remove(name, runner)? {
                    return Ok(());
                }
            }
            Some(now) if !has(record, name, now) => self.left.push(format!(
                "image {name} in k3s is not the one this bed imported; left alone"
            )),
            _ => {}
        }
        // k3s also lists an image by its id (sha256:...). That goes too, unless a name has it.
        let images = list(runner)?;
        let holders: Vec<&str> = images
            .iter()
            .filter(|(_, held)| held == digest)
            .map(|(holder, _)| holder.as_str())
            .collect();
        if holders.iter().all(|holder| holder.starts_with("sha256:")) {
            for id in holders {
                self.remove(id, runner)?;
            }
        } else {
            self.left.push(format!(
                "another name in k3s holds the content of {name}; left in place"
            ));
        }
        Ok(())
    }

    fn outcome(self) -> Outcome {
        let kind = if !self.failed.is_empty() {
            Outcome::Failed
        } else if !self.done.is_empty() {
            Outcome::Done
        } else if !self.left.is_empty() {
            Outcome::LeftAlone
        } else {
            return Outcome::Nothing("no image of this bed is in k3s".to_owned());
        };
        kind([self.failed, self.done, self.left].concat().join("; "))
    }
}

/// Removes from k3s what the records prove the bed imported, for `purge`. The records are not
/// touched: they go with the work dir, and after a failure they are still needed.
pub fn remove_imported(work: &WorkDir, runner: &mut dyn Runner) -> Outcome {
    let mut removal = Removal::default();
    match adopt(work, runner) {
        Ok(warning) => removal.left.extend(warning),
        Err(e) => return Outcome::Failed(e.to_string()),
    }
    let record = match read_record(work, IMPORTED) {
        Ok(record) => record.unwrap_or_default(),
        Err(e) => return Outcome::Failed(e.to_string()),
    };
    for found in record.lines().filter_map(pair) {
        if let Err(e) = removal.line(found, &record, runner) {
            let why = format!("stopped removing images from k3s: {e}");
            removal.failed.push(why);
            break;
        }
    }
    removal.outcome()
}
