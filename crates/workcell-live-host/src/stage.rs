//! The live bed's stage dir, `/stage` in the unit (O2, R6, R11, E5). It stays closed until all in
//! it is there, and the gateway's config is for the gateway uid alone (ADR-0022).

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, lchown};
use std::path::{Path, PathBuf};

use crate::Claim;
use crate::archive::{Node, Tree};
use crate::docker::Image;
use crate::files::{make_dir, read_repo_file, remove_marked, remove_tree, write_new};
use crate::image_run::{BINARIES, GATEWAY_DIR, ImageRunError, read_binary};
use crate::paths::{Host, check_safe_dir};
use crate::runner::Runner;
use crate::settings::Settings;
use crate::teardown::Outcome;
use crate::work::{WorkDir, is_marker, marker};

/// The file in the work dir that names the stage dir, written before the stage dir is made.
const RECORD: &str = "staging";
/// The uid and gid of agentgateway in the unit (ADR-0022).
pub(crate) const GATEWAY_ID: u32 = 1001;

/// Why the stage dir cannot be made or written.
#[derive(Debug, thiserror::Error)]
pub enum StageError {
    #[error("{0}; it exists and is left alone, remove it by hand")]
    Foreign(String),
    #[error("{0}")]
    Unknown(String),
    #[error(transparent)]
    Image(#[from] ImageRunError),
    #[error("cannot use {}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("no workflow file in {}", .0.display())]
    NoWorkflows(PathBuf),
}

fn at<T>(path: &Path, result: io::Result<T>) -> Result<T, StageError> {
    result.map_err(|source| StageError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// How [`Stage::make`] changes an owner. A test without root passes its own.
pub type Chown<'a> = dyn FnMut(&Path, u32, u32) -> io::Result<()> + 'a;

/// The real [`Chown`]; it follows no link.
///
/// # Errors
///
/// The owner cannot be changed.
pub fn chown(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    lchown(path, Some(uid), Some(gid))
}

/// What [`Stage::make`] makes the stage dir from.
pub struct Inputs<'a> {
    pub host: &'a Host,
    pub settings: &'a Settings,
    pub work: &'a WorkDir,
    pub image: &'a Image,
    pub repo: &'a Path,
    pub tree: &'a Tree,
}

/// The proof that the stage dir is ours.
#[derive(Debug)]
pub struct Stage {
    path: PathBuf,
    mark: &'static str,
}

impl Stage {
    /// Whose is the stage dir? Changes nothing.
    #[must_use]
    pub fn claim(host: &Host, settings: &Settings, work: &Claim<WorkDir>) -> Claim<Self> {
        judge(host, settings, known(work))
    }

    /// Makes the stage dir anew, in the place of one of ours. After an error it stays closed and
    /// marked, for the next `make` or [`remove`].
    ///
    /// # Errors
    ///
    /// The stage dir is foreign or unknown, a binary cannot be read from the image, the repo has
    /// no workflow, or something cannot be written or given to the gateway uid.
    pub fn make(
        inputs: &Inputs<'_>,
        runner: &mut dyn Runner,
        chown: &mut Chown<'_>,
    ) -> Result<Self, StageError> {
        let Inputs { host, settings, .. } = *inputs;
        let old = match judge(host, settings, Ok(Some(inputs.work))) {
            Claim::Ours(old) => Some(old),
            Claim::Foreign(why) => return Err(StageError::Foreign(why)),
            Claim::Unknown(why) => return Err(StageError::Unknown(why)),
            Claim::Absent => None,
        };
        let stage = Self {
            path: settings.stage.clone(),
            mark: marker(settings.bed),
        };
        let io = |(path, source)| StageError::Io { path, source };
        write_record(inputs.work, &stage.path).map_err(io)?;
        if let Some(old) = old {
            remove_marked(&old.path, old.mark).map_err(io)?;
        }
        at(&stage.path, make_dir(&stage.path, 0o700))?;
        let mark = stage.path.join(stage.mark);
        at(&mark, write_new(&mark, 0o600, b""))?;

        let bin = stage.path.join("bin");
        at(&bin, make_dir(&bin, 0o755))?;
        for name in BINARIES {
            let bytes = read_binary(settings, inputs.image, name, runner)?;
            let file = bin.join(name);
            at(&file, write_new(&file, 0o755, &bytes))?;
        }
        let closed = write_tree(&stage.path.join("gen"), inputs.tree)?;
        stage.restage(inputs.repo)?;
        // What is in a directory goes before the directory.
        for path in closed.iter().rev() {
            at(path, chown(path, GATEWAY_ID, GATEWAY_ID))?;
        }
        let open = Permissions::from_mode(0o755);
        at(&stage.path, fs::set_permissions(&stage.path, open))?;
        Ok(stage)
    }

    /// Writes the workflows and measured versions of the repo, as they are now, into the stage
    /// dir. The `workflows` directory itself stays, as a unit that is up has it.
    ///
    /// # Errors
    ///
    /// The repo has no workflow, or a file cannot be read or written.
    pub fn restage(&self, repo: &Path) -> Result<(), StageError> {
        let e2e = repo.join("scripts/live-e2e");
        // All is read before anything is changed.
        let workflows = read_workflows(&e2e.join("workflows"))?;
        let source = e2e.join("measured-versions");
        let versions = at(&source, read_repo_file(&source))?;

        let dir = self.path.join("workflows");
        // A link here would lead out of the stage dir.
        if !dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            at(&dir, remove_tree(&dir))?;
            at(&dir, make_dir(&dir, 0o755))?;
        }
        for entry in at(&dir, fs::read_dir(&dir))? {
            let path = at(&dir, entry)?.path();
            at(&path, remove_tree(&path))?;
        }
        for (name, bytes) in workflows {
            let file = dir.join(name);
            at(&file, write_new(&file, 0o644, &bytes))?;
        }
        let file = self.path.join("measured-versions");
        at(&file, replace(&file, 0o644, &versions))
    }
}

/// Removes the stage dir if it is ours, and then the record of it.
#[must_use]
pub fn remove(host: &Host, settings: &Settings, work: &Claim<WorkDir>) -> Outcome {
    let shown = settings.stage.display();
    let stage = match Stage::claim(host, settings, work) {
        Claim::Ours(stage) => stage,
        Claim::Absent => return Outcome::Nothing(format!("no stage dir {shown}")),
        Claim::Foreign(why) => return Outcome::LeftAlone(format!("{why}; left alone")),
        Claim::Unknown(why) => return Outcome::Failed(why),
    };
    let removed = if let Claim::Ours(work) = work {
        let record = work.path().join(RECORD);
        write_record(work, &stage.path)
            .and_then(|()| remove_marked(&stage.path, stage.mark))
            .and_then(|()| remove_tree(&record).map_err(|e| (record, e)))
    } else {
        remove_marked(&stage.path, stage.mark)
    };
    match removed {
        Ok(()) => Outcome::Done(format!("removed {shown}")),
        Err((path, e)) => Outcome::Failed(format!("cannot remove {}: {e}", path.display())),
    }
}

/// The work dir that can hold the record, none, or why that cannot be told.
fn known(work: &Claim<WorkDir>) -> Result<Option<&WorkDir>, &str> {
    match work {
        Claim::Ours(work) => Ok(Some(work)),
        Claim::Unknown(why) => Err(why.as_str()),
        Claim::Absent | Claim::Foreign(_) => Ok(None),
    }
}

/// Records the stage dir. Before one of ours is removed too, as the shell made none and the record
/// may name another: a kill between the marker and the directory leaves only the record as proof.
fn write_record(work: &WorkDir, stage: &Path) -> Result<(), (PathBuf, io::Error)> {
    let record = work.path().join(RECORD);
    replace(&record, 0o600, &recorded(stage)).map_err(|e| (record, e))
}

/// The content of the record.
fn recorded(stage: &Path) -> Vec<u8> {
    [stage.as_os_str().as_bytes(), b"\n"].concat()
}

/// The parent of the stage dir must be safe to make it in. `false`: it is not there.
///
/// `var_tmp` alone may be writable by others, if it is sticky: there nobody else can rename or
/// remove what root made.
fn check_parent(host: &Host, stage: &Path) -> Result<bool, String> {
    let parent = stage.parent().unwrap_or(stage);
    let unsafe_parent = match check_safe_dir(host, parent) {
        Ok(exists) => return Ok(exists),
        Err(e) => e.to_string(),
    };
    let above = parent.parent().filter(|_| parent == host.var_tmp);
    if !above.is_some_and(|above| matches!(check_safe_dir(host, above), Ok(true))) {
        return Err(unsafe_parent);
    }
    let meta = parent
        .symlink_metadata()
        .map_err(|_| unsafe_parent.clone())?;
    let guarded = meta.mode() & 0o022 == 0 || meta.mode() & 0o1000 != 0;
    if meta.is_dir() && meta.uid() == host.root_uid && guarded {
        Ok(true)
    } else {
        Err(unsafe_parent)
    }
}

/// [`Stage::claim`], with what [`known`] says of the work dir.
fn judge(host: &Host, settings: &Settings, work: Result<Option<&WorkDir>, &str>) -> Claim<Stage> {
    let path = &settings.stage;
    let shown = path.display();
    match check_parent(host, path) {
        Ok(true) => {}
        Ok(false) => return Claim::Absent,
        Err(why) => return Claim::Unknown(why),
    }
    let unknown = |e: io::Error| Claim::Unknown(format!("cannot read stage dir {shown}: {e}"));
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Claim::Absent,
        Err(e) => return unknown(e),
    };
    let foreign = |why: &str| Claim::Foreign(format!("stage dir {shown} {why}"));
    if !meta.is_dir() {
        return foreign("is a link or not a directory");
    }
    if meta.uid() != host.root_uid {
        return foreign("is not owned by root");
    }
    if meta.mode() & 0o022 != 0 {
        return foreign("is writable by group or others");
    }
    let mark = marker(settings.bed);
    let ours = || {
        Claim::Ours(Stage {
            path: path.clone(),
            mark,
        })
    };
    match is_marker(&path.join(mark)) {
        Ok(true) => return ours(),
        Ok(false) => {}
        Err(e) => return unknown(e),
    }
    // A kill can leave the directory with no marker, but then it is empty and on record.
    let no_marker = "has no marker from this program";
    match fs::read_dir(path).map(|mut entries| entries.next().is_none()) {
        Ok(true) => {}
        Ok(false) => return foreign(no_marker),
        Err(e) => return unknown(e),
    }
    let work = match work {
        Ok(Some(work)) => work,
        Ok(None) => return foreign(no_marker),
        Err(why) => return Claim::Unknown(why.to_owned()),
    };
    match fs::read(work.path().join(RECORD)) {
        Ok(text) if text == recorded(path) => ours(),
        Ok(_) => foreign(no_marker),
        Err(e) if e.kind() == io::ErrorKind::NotFound => foreign(no_marker),
        Err(e) => unknown(e),
    }
}

/// Writes the generated tree into `dir` and returns what is the gateway's, which only the owner
/// can read from the start. A directory comes before what is in it.
fn write_tree(dir: &Path, tree: &Tree) -> Result<Vec<PathBuf>, StageError> {
    at(dir, make_dir(dir, 0o755))?;
    let mut closed = Vec::new();
    for (name, node) in tree.nodes() {
        let path = dir.join(name);
        let gateway = Path::new(name).starts_with(GATEWAY_DIR);
        match node {
            Node::Dir => at(&path, make_dir(&path, if gateway { 0o700 } else { 0o755 }))?,
            Node::File(bytes) => {
                let mode = if gateway { 0o600 } else { 0o644 };
                at(&path, write_new(&path, mode, bytes))?;
            }
        }
        if gateway {
            closed.push(path);
        }
    }
    Ok(closed)
}

/// The names and contents of the `*.yaml` files directly in `dir`. There is at least one.
fn read_workflows(dir: &Path) -> Result<Vec<(OsString, Vec<u8>)>, StageError> {
    let mut files = Vec::new();
    for entry in at(dir, fs::read_dir(dir))? {
        let entry = at(dir, entry)?;
        let path = entry.path();
        let yaml = path.extension().is_some_and(|e| e == "yaml");
        if yaml && at(&path, entry.file_type())?.is_file() {
            files.push((entry.file_name(), at(&path, read_repo_file(&path))?));
        }
    }
    if files.is_empty() {
        return Err(StageError::NoWorkflows(dir.to_path_buf()));
    }
    Ok(files)
}

/// [`write_new`] in the place of what is at `path`, following no link.
fn replace(path: &Path, mode: u32, bytes: &[u8]) -> io::Result<()> {
    remove_tree(path)?;
    write_new(path, mode, bytes)
}
