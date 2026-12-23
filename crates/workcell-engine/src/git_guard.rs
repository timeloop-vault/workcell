//! Protecting `.git` before an agent step (docs/adr/0037, D4).
//!
//! [`prepare`] finds the git repositories an agent step can reach, refuses unsafe states, creates
//! `hooks`, `commondir` and `config.worktree` where they are missing, and returns the paths the
//! sandbox must deny writes to.
//!
//! It must run as the user that owns the repository, so that what it creates matches the rest of
//! `.git`, and outside the sandbox, before the step starts. It never follows a symbolic link: not
//! when it looks for repositories, checks them or creates paths.
//!
//! Every `.git` that is a real directory is a repository, whatever it holds: an earlier step may
//! have removed `HEAD`. One without `config` fails the step.
//!
//! Not covered: the `.git` file of a worktree or a submodule checkout (no rule is written for it),
//! repositories deeper than the scans, repositories created during the step, and a directory below
//! `.git/modules` with no `config` (it gets no rule, though it is still searched).
//!
//! The guard takes no lock. With several runs on one workspace, a concurrently running agent step
//! of another run can change `.git` between these checks and the start of the sandbox, so the
//! guarantees are per workspace only when one run uses it at a time.

use std::collections::BTreeSet;
use std::fs::{self, FileType, Metadata, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize, Serializer};
use thiserror::Error;

use crate::config::normalised;

/// How many levels below the workspace root and below the working directory are scanned.
const SCAN_DEPTH: usize = 3;

/// How many levels of directories below `.git/modules` are searched. Every directory counts, also
/// those inside a submodule git directory.
const MODULES_DEPTH: usize = 16;

/// What the sandbox of an agent step must protect.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardPlan {
    /// The paths to deny writes to, grouped by repository, without duplicates. All exist.
    pub deny_write: Vec<PathBuf>,
    /// The working trees of the repositories found, sorted.
    pub repositories: Vec<PathBuf>,
}

/// Why an agent step may not start. It serialises with a `kind` tag, so that a helper process can
/// print it and the engine can read back the same error. A path that is not valid UTF-8 is written
/// with replacement characters.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum GitGuardError {
    /// The workspace or the working directory has a `.` or `..` component. The sandbox and the
    /// kernel resolve `..` after following links, so the guard could check another directory than
    /// the one that becomes writable.
    #[error("{} has a `.` or `..` component", path.display())]
    DotComponent {
        /// The path as given.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
    },
    /// The workspace or the working directory is not absolute.
    #[error("{} is not an absolute path", path.display())]
    RelativePath {
        /// The path as given.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
    },
    /// A file or directory could not be read, so a repository or a link could hide in it.
    #[error("cannot read {}: {reason}", path.display())]
    Unreadable {
        /// What could not be read.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
        /// The system's message.
        reason: String,
    },
    /// A symbolic link where a protected path, or a directory on the way to one, would be.
    #[error("{} is a symbolic link", path.display())]
    SymbolicLink {
        /// The link.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
    },
    /// A protected file, or a file in a `hooks` directory, has another hard link.
    #[error("{} has more than one hard link", path.display())]
    HardLink {
        /// The file.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
    },
    /// A protected file is something else than a regular file.
    #[error("{} is not a regular file", path.display())]
    NotRegularFile {
        /// Where the file should be.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
    },
    /// A `hooks` or `modules` directory is something else than a directory.
    #[error("{} is not a directory", path.display())]
    NotDirectory {
        /// Where the directory should be.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
    },
    /// A repository has no `config`.
    #[error("git config {} is missing", path.display())]
    MissingConfig {
        /// Where the file should be.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
    },
    /// The directories below `.git/modules` nest deeper than the search goes.
    #[error("submodule directories nest too deep at {}", path.display())]
    ModulesTooDeep {
        /// The first directory that is too deep.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
    },
    /// A repository or protected path cannot be written into the sandbox settings.
    #[error("{} is not valid UTF-8", path.display())]
    NotUtf8 {
        /// The path.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
    },
    /// A repository or protected path holds a glob character (`*`, `?`, `[`, `]`, `{` or `}`).
    /// srt on Linux (0.0.83) supports no globs in `denyWrite` and drops such an entry unless it is
    /// the literal name of an existing path, which would silently leave a repository unprotected.
    #[error("{} holds a glob character, which the sandbox cannot deny writes to", path.display())]
    GlobCharacter {
        /// The path.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
    },
    /// A missing path could not be created.
    #[error("cannot create {}: {reason}", path.display())]
    Create {
        /// What was to be created.
        #[serde(serialize_with = "lossy")]
        path: PathBuf,
        /// The system's message.
        reason: String,
    },
}

fn lossy<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}

/// The subcommand of the `workcell` binary that runs [`prepare`] for an engine whose harness has
/// another uid: `git-guard --cwd <path> [--workspace <path>]`.
pub const HELPER_SUBCOMMAND: &str = "git-guard";

/// The helper's exit status for a refusal. A plan is exit status 0.
pub const HELPER_REFUSED_EXIT: u8 = 3;

/// The one JSON object the helper prints on stdout: `{"plan": …}` or `{"error": …}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuardReply {
    /// What to deny.
    Plan(GuardPlan),
    /// Why the step may not start.
    Error(GitGuardError),
}

impl From<Result<GuardPlan, GitGuardError>> for GuardReply {
    fn from(result: Result<GuardPlan, GitGuardError>) -> Self {
        match result {
            Ok(plan) => Self::Plan(plan),
            Err(error) => Self::Error(error),
        }
    }
}

/// A path to create once every check has passed.
#[derive(Debug)]
enum Missing {
    Hooks(PathBuf),
    CommonDir(PathBuf),
    WorktreeConfig(PathBuf),
}

/// What the checks of all repositories have gathered so far.
#[derive(Debug, Default)]
struct Findings {
    plan: GuardPlan,
    missing: Vec<Missing>,
}

impl Findings {
    fn deny(&mut self, path: PathBuf) -> Result<(), GitGuardError> {
        require_writable_in_settings(&path)?;
        self.plan.deny_write.push(path);
        Ok(())
    }
}

/// Make the repositories in reach of an agent step ready, and say what to deny.
///
/// The repositories are those of `cwd` and of every directory down to three levels below it. With a
/// `cwd` in the workspace, they are also those of its ancestors up to the workspace root, and of
/// every directory down to three levels below the root. Paths are compared as text, so a path with
/// a `.` or `..` component is refused.
///
/// Nothing is created unless every check of every repository passed. No repository at all gives an
/// empty plan.
///
/// # Errors
///
/// Returns a [`GitGuardError`] naming the path, when a path has a `.` or `..` component, is
/// relative or is unreadable, when a repository is in a state the sandbox cannot protect (a link,
/// a hard link, a wrong file type, a missing config), when a path cannot be written into the
/// sandbox settings (not UTF-8, or a glob character), or when a missing path cannot be created.
pub fn prepare(workspace: Option<&Path>, cwd: &Path) -> Result<GuardPlan, GitGuardError> {
    let mut findings = Findings::default();
    for directory in candidates(workspace, cwd)? {
        if let Some(git) = repository(&directory)? {
            require_writable_in_settings(&directory)?;
            check_repository(&git, &mut findings)?;
            findings.plan.repositories.push(directory);
        }
    }
    for missing in &findings.missing {
        create(missing)?;
    }
    Ok(findings.plan)
}

/// The directories that may hold a `.git`, sorted and without duplicates.
fn candidates(workspace: Option<&Path>, cwd: &Path) -> Result<BTreeSet<PathBuf>, GitGuardError> {
    for path in workspace.into_iter().chain([cwd]) {
        refuse_dot_components(path)?;
    }
    let cwd = absolute(cwd)?;
    let workspace = workspace.map(absolute).transpose()?;
    let mut found = BTreeSet::new();
    if let Some(root) = workspace.filter(|root| cwd.starts_with(root)) {
        add_ancestors(&root, &cwd, &mut found)?;
        scan(&root, 0, &mut found)?;
    }
    scan(&cwd, 0, &mut found)?;
    Ok(found)
}

/// Refuse a `.` or `..` component. The text is split here because [`Path::components`] drops a `.`
/// that is not the first component.
fn refuse_dot_components(path: &Path) -> Result<(), GitGuardError> {
    let dotted = path
        .as_os_str()
        .as_encoded_bytes()
        .split(|byte| std::path::is_separator(char::from(*byte)))
        .any(|name| name == b"." || name == b"..");
    if dotted {
        Err(GitGuardError::DotComponent { path: path.into() })
    } else {
        Ok(())
    }
}

fn absolute(path: &Path) -> Result<PathBuf, GitGuardError> {
    if path.is_absolute() {
        Ok(normalised(path))
    } else {
        Err(GitGuardError::RelativePath { path: path.into() })
    }
}

/// Add `cwd` and its ancestors up to `root`. A link below `root` on the way is refused: the paths
/// of a repository found through it would be created wherever it points.
fn add_ancestors(
    root: &Path,
    cwd: &Path,
    found: &mut BTreeSet<PathBuf>,
) -> Result<(), GitGuardError> {
    for directory in cwd.ancestors().take_while(|path| path.starts_with(root)) {
        if directory != root && stat(directory)?.is_some_and(|meta| meta.is_symlink()) {
            return Err(symbolic_link(directory));
        }
        found.insert(directory.to_path_buf());
    }
    Ok(())
}

/// Add `directory`, at `level` below the start, and the directories under it down to
/// [`SCAN_DEPTH`]. Links are not entered, and neither is `.git`.
///
/// A directory below the start that cannot be read is skipped when another user owns it (on Unix):
/// a directory the agent's user does not own and cannot read cannot have been created or filled by
/// the agent (for example `lost+found` on a mounted volume), while one it owns could hide a
/// repository.
fn scan(
    directory: &Path,
    level: usize,
    found: &mut BTreeSet<PathBuf>,
) -> Result<(), GitGuardError> {
    if level < SCAN_DEPTH {
        match list(directory) {
            Ok(entries) => {
                for (path, file_type) in entries {
                    if file_type.is_dir() && path.file_name().is_none_or(|name| name != ".git") {
                        scan(&path, level + 1, found)?;
                    }
                }
            }
            Err(error)
                if level > 0
                    && error.kind() == io::ErrorKind::PermissionDenied
                    && owned_by_another(directory) => {}
            Err(error) => return Err(unreadable(directory, &error)),
        }
    }
    // A skipped directory may still let its `.git` be looked up (search without read).
    let skipped = level > 0
        && fs::symlink_metadata(directory.join(".git"))
            .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
        && owned_by_another(directory);
    if !skipped {
        found.insert(directory.to_path_buf());
    }
    Ok(())
}

/// Whether `directory` is known to be owned by another user than the one the guard runs as (its
/// effective uid). When `directory` cannot be read, ownership is undetermined and the answer is no.
#[cfg(unix)]
fn owned_by_another(directory: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let me = rustix::process::geteuid().as_raw();
    fs::symlink_metadata(directory).is_ok_and(|meta| meta.uid() != me)
}

#[cfg(not(unix))]
fn owned_by_another(_directory: &Path) -> bool {
    false
}

/// The `.git` directory of `directory`, when it is a repository: any real directory. A `.git` file
/// is not one.
fn repository(directory: &Path) -> Result<Option<PathBuf>, GitGuardError> {
    let git = directory.join(".git");
    let Some(meta) = stat(&git)? else {
        return Ok(None);
    };
    if meta.is_symlink() {
        return Err(symbolic_link(&git));
    }
    Ok(meta.is_dir().then_some(git))
}

fn check_repository(git: &Path, findings: &mut Findings) -> Result<(), GitGuardError> {
    let config = git.join("config");
    if !check_file(&config)? {
        return Err(GitGuardError::MissingConfig { path: config });
    }
    findings.deny(config)?;

    let hooks = git.join("hooks");
    if !check_hooks(&hooks)? {
        findings.missing.push(Missing::Hooks(hooks.clone()));
    }
    findings.deny(hooks)?;

    let common_dir = git.join("commondir");
    if !check_file(&common_dir)? {
        findings
            .missing
            .push(Missing::CommonDir(common_dir.clone()));
    }
    findings.deny(common_dir)?;

    let worktree_config = git.join("config.worktree");
    if !check_file(&worktree_config)? {
        findings
            .missing
            .push(Missing::WorktreeConfig(worktree_config.clone()));
    }
    findings.deny(worktree_config)?;

    let mut modules = BTreeSet::new();
    find_modules_in(&git.join("modules"), 0, &mut modules)?;
    for module in modules {
        check_module(&module, findings)?;
    }
    Ok(())
}

fn check_module(module: &Path, findings: &mut Findings) -> Result<(), GitGuardError> {
    let config = module.join("config");
    // Missing only when it was removed since the search.
    if !check_file(&config)? {
        return Err(GitGuardError::MissingConfig { path: config });
    }
    findings.deny(config)?;

    let hooks = module.join("hooks");
    if !check_hooks(&hooks)? {
        findings.missing.push(Missing::Hooks(hooks.clone()));
    }
    findings.deny(hooks)
}

/// Search a `modules` directory, which need not exist.
fn find_modules_in(
    modules: &Path,
    depth: usize,
    found: &mut BTreeSet<PathBuf>,
) -> Result<(), GitGuardError> {
    match stat(modules)? {
        None => Ok(()),
        Some(meta) if meta.is_symlink() => Err(symbolic_link(modules)),
        Some(meta) if !meta.is_dir() => Err(GitGuardError::NotDirectory {
            path: modules.into(),
        }),
        Some(_) => find_modules(modules, depth, found),
    }
}

/// Search the real directory `directory`, `depth` levels below `.git/modules`, and every directory
/// under it. A submodule name may hold slashes, so any of these may be, or lead to, a submodule git
/// directory.
///
/// A directory below `.git/modules` with a `config` that is not a directory is a submodule git
/// directory, to be checked and protected. That only ever adds rules: every subdirectory is searched
/// either way, except the `hooks` of such a directory, which is denied as a whole. So a `config`
/// planted in a part of a name cannot hide the submodules under it. No link is followed: any link
/// met is refused.
///
/// The cost is that the inside of a git directory (`objects`, `refs`, `logs`) is searched too. A
/// branch named `config` makes `refs/heads` look like a git directory: the branch file is then
/// denied, and a `hooks` directory is created beside it. No directory is skipped by name to avoid
/// this, since a submodule may have that name.
fn find_modules(
    directory: &Path,
    depth: usize,
    found: &mut BTreeSet<PathBuf>,
) -> Result<(), GitGuardError> {
    if depth > MODULES_DEPTH {
        return Err(GitGuardError::ModulesTooDeep {
            path: directory.into(),
        });
    }
    let is_module =
        depth > 0 && stat(&directory.join("config"))?.is_some_and(|meta| !meta.is_dir());
    for (path, file_type) in entries(directory)? {
        if file_type.is_symlink() {
            return Err(symbolic_link(&path));
        }
        let denied_hooks = is_module && path.file_name().is_some_and(|name| name == "hooks");
        if file_type.is_dir() && !denied_hooks {
            find_modules(&path, depth + 1, found)?;
        }
    }
    if is_module {
        found.insert(directory.to_path_buf());
    }
    Ok(())
}

/// Check a protected file. Returns whether it exists.
fn check_file(path: &Path) -> Result<bool, GitGuardError> {
    let Some(meta) = stat(path)? else {
        return Ok(false);
    };
    if meta.is_symlink() {
        Err(symbolic_link(path))
    } else if !meta.is_file() {
        Err(GitGuardError::NotRegularFile { path: path.into() })
    } else if is_hard_linked(&meta) {
        Err(GitGuardError::HardLink { path: path.into() })
    } else {
        Ok(true)
    }
}

/// Check a `hooks` directory and the entries directly in it. Returns whether it exists.
fn check_hooks(hooks: &Path) -> Result<bool, GitGuardError> {
    let Some(meta) = stat(hooks)? else {
        return Ok(false);
    };
    if meta.is_symlink() {
        return Err(symbolic_link(hooks));
    }
    if !meta.is_dir() {
        return Err(GitGuardError::NotDirectory { path: hooks.into() });
    }
    for (path, file_type) in entries(hooks)? {
        if file_type.is_symlink() {
            return Err(symbolic_link(&path));
        }
        if file_type.is_file() && stat(&path)?.is_some_and(|meta| is_hard_linked(&meta)) {
            return Err(GitGuardError::HardLink { path });
        }
    }
    Ok(true)
}

#[cfg(unix)]
fn is_hard_linked(meta: &Metadata) -> bool {
    std::os::unix::fs::MetadataExt::nlink(meta) > 1
}

/// The link count is not read elsewhere: srt, and so this protection, runs on Linux only.
#[cfg(not(unix))]
fn is_hard_linked(_meta: &Metadata) -> bool {
    false
}

/// The metadata of `path` itself, never of a link's target. `None` when nothing is there.
fn stat(path: &Path) -> Result<Option<Metadata>, GitGuardError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(unreadable(path, &error)),
    }
}

/// The entries of a directory, sorted, each with its own type (a link is not followed).
fn entries(directory: &Path) -> Result<Vec<(PathBuf, FileType)>, GitGuardError> {
    list(directory).map_err(|error| unreadable(directory, &error))
}

/// [`entries`] with the system's error.
fn list(directory: &Path) -> io::Result<Vec<(PathBuf, FileType)>> {
    let mut entries = fs::read_dir(directory)?
        .map(|entry| {
            let entry = entry?;
            Ok((entry.path(), entry.file_type()?))
        })
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

/// Create one missing path. Another run on the same workspace may have created it since the
/// checks: then it is accepted if it passes the checks of a path that was already there.
fn create(missing: &Missing) -> Result<(), GitGuardError> {
    let (path, result) = match missing {
        Missing::Hooks(path) => (path, fs::create_dir(path)),
        Missing::CommonDir(path) => return create_common_dir(path),
        Missing::WorktreeConfig(path) => (path, create_file(path, b"")),
    };
    let Err(error) = result else {
        return Ok(());
    };
    if error.kind() == io::ErrorKind::AlreadyExists {
        let present = match missing {
            Missing::Hooks(path) => check_hooks(path)?,
            Missing::CommonDir(path) | Missing::WorktreeConfig(path) => check_file(path)?,
        };
        if present {
            return Ok(());
        }
    }
    Err(cannot_create(path, &error))
}

/// Create `commondir` so that it is never there with only part of its content, which would break
/// git for a concurrent run: it is written under another name and renamed into place. The rename
/// replaces atomically and does not follow a link, so two creators at once both leave a complete
/// file with the same content. What is already there is checked and kept as it is.
fn create_common_dir(path: &Path) -> Result<(), GitGuardError> {
    if check_file(path)? {
        return Ok(());
    }
    let temporary = create_temporary(path, b".\n").map_err(|error| cannot_create(path, &error))?;
    if let Err(error) = fs::rename(&temporary, path) {
        // The rename error is what matters, so a failure to remove is dropped.
        let _ = fs::remove_file(&temporary);
        // Another creator may have got there first.
        return if check_file(path)? {
            Ok(())
        } else {
            Err(cannot_create(path, &error))
        };
    }
    if check_file(path)? {
        Ok(())
    } else {
        Err(cannot_create(path, &io::ErrorKind::NotFound.into()))
    }
}

/// Write `content` to a new file beside `path`, named for this process and a counter.
fn create_temporary(path: &Path, content: &[u8]) -> io::Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    loop {
        let temporary = path.with_file_name(format!(
            "commondir.workcell-{}-{}.tmp",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        match create_file(&temporary, content) {
            Ok(()) => return Ok(temporary),
            // Left behind by an earlier process with this id: take the next name.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

/// Create a new file. `create_new` is exclusive and does not follow a link at `path`. A file this
/// call created is removed again when it cannot be written.
fn create_file(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(content)
        .and_then(|()| file.flush())
        .inspect_err(|_| {
            // The write error is what is reported, so a failure to remove is dropped.
            let _ = fs::remove_file(path);
        })
}

fn cannot_create(path: &Path, error: &io::Error) -> GitGuardError {
    GitGuardError::Create {
        path: path.into(),
        reason: error.to_string(),
    }
}

/// Refuse a path that srt's settings cannot carry as it is: see [`GitGuardError::GlobCharacter`].
fn require_writable_in_settings(path: &Path) -> Result<(), GitGuardError> {
    match path.to_str() {
        Some(text) if text.contains(['*', '?', '[', ']', '{', '}']) => {
            Err(GitGuardError::GlobCharacter { path: path.into() })
        }
        Some(_) => Ok(()),
        None => Err(GitGuardError::NotUtf8 { path: path.into() }),
    }
}

fn symbolic_link(path: &Path) -> GitGuardError {
    GitGuardError::SymbolicLink { path: path.into() }
}

fn unreadable(path: &Path, error: &io::Error) -> GitGuardError {
    GitGuardError::Unreadable {
        path: path.into(),
        reason: error.to_string(),
    }
}

#[cfg(test)]
mod tests;
