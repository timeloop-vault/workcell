//! The names a session checks, its error type and the path helpers.

use std::io;
use std::path::{Path, PathBuf};

use super::session::RUN_MARKER;

/// What kind of name was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameKind {
    /// A run id.
    RunId,
    /// An agent name.
    Agent,
    /// A harness session file path.
    FilePath,
}

impl std::fmt::Display for NameKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RunId => "run id",
            Self::Agent => "agent name",
            Self::FilePath => "session file path",
        })
    }
}

/// Why a session operation failed.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// A name that would become a path or path component is not plain.
    #[error("unsafe {kind} {name:?}")]
    UnsafeName {
        /// Which name.
        kind: NameKind,
        /// The refused name (never a secret).
        name: String,
    },
    /// A file system operation failed.
    #[error("{op} {}: {source}", path.display())]
    Io {
        /// What was being done.
        op: &'static str,
        /// The path it was done to.
        path: PathBuf,
        /// The underlying error.
        source: io::Error,
    },
    /// A path that must be a real directory is a symlink or something else. It is never followed.
    #[error("not a plain directory (symlink or other file): {}", path.display())]
    NotADirectory {
        /// The path.
        path: PathBuf,
    },
    /// A run directory exists but the engine did not create it (no marker file), so it is not
    /// deleted.
    #[error("not an engine-created run directory (no {RUN_MARKER} marker): {}", path.display())]
    NotARunDirectory {
        /// The directory.
        path: PathBuf,
    },
    /// A path that must be written as a string is not valid UTF-8.
    #[error("path is not valid UTF-8: {}", path.display())]
    NonUtf8Path {
        /// The path.
        path: PathBuf,
    },
    /// Giving a session path to the harness group failed. The engine's user must be a member of
    /// that group: it cannot change the group of its own files to one it is not in.
    #[error(
        "cannot give {} to group {gid}: the engine's user must be a member of the harness group (gid {gid}): {source}",
        path.display()
    )]
    GroupChown {
        /// The path.
        path: PathBuf,
        /// The harness group id.
        gid: u32,
        /// The underlying error.
        source: io::Error,
    },
    /// A session path the engine must change the group or mode of is not what it placed there
    /// (a symlink, or the wrong kind of file). It is never followed or changed.
    #[error("{} is {found}, expected {expected}; left unchanged", path.display())]
    NotPlainEntry {
        /// The path.
        path: PathBuf,
        /// What it should be: `a directory` or `a regular file`.
        expected: &'static str,
        /// What it is.
        found: &'static str,
    },
    /// A session path the engine must change the group or mode of is owned by another uid, for
    /// example a directory the harness created in place of one the engine placed. It is left
    /// unchanged.
    #[error(
        "{} is owned by uid {found_uid}, not by the engine (uid {engine_uid}); left unchanged",
        path.display()
    )]
    ForeignOwner {
        /// The path.
        path: PathBuf,
        /// The owner found.
        found_uid: u32,
        /// The engine's own uid.
        engine_uid: u32,
    },
    /// `harness_user` is set on a platform that cannot run the harness under another uid.
    #[error("harness_user is only supported on Unix")]
    HarnessUserUnsupported,
    /// The srt settings were asked for, but the sandbox kind is `none`, which has none.
    #[error("sandbox kind \"none\" has no srt settings")]
    NoSandbox,
    /// The srt settings could not be rendered.
    #[error("cannot render the srt settings: {0}")]
    Render(#[from] serde_json::Error),
}

pub(super) fn io_err(op: &'static str, path: &Path) -> impl FnOnce(io::Error) -> SessionError {
    let path = path.to_path_buf();
    move |source| SessionError::Io { op, path, source }
}

/// A run id or agent name: non-empty, not `.` or `..`, no trailing `.`, only ASCII letters,
/// digits, `.`, `_`, `-`.
///
/// Names are compared by the file system. On a case-insensitive one (Windows, macOS: development
/// only) two names that differ only in case share a directory.
pub(super) fn check_component(kind: NameKind, name: &str) -> Result<(), SessionError> {
    let plain = !name.is_empty()
        && name != "."
        && !name.ends_with('.')
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if plain {
        Ok(())
    } else {
        Err(SessionError::UnsafeName {
            kind,
            name: name.to_owned(),
        })
    }
}

/// A session file path: relative, forward slashes, no empty, `.` or `..` component, no backslash,
/// no `:` anywhere (drive letters and stream names, on every platform).
pub(super) fn check_file_path(path: &str) -> Result<(), SessionError> {
    let plain = !path.is_empty()
        && !path.contains('\\')
        && !path.contains(':')
        && !Path::new(path).has_root()
        && !Path::new(path).is_absolute()
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
    if plain {
        Ok(())
    } else {
        Err(SessionError::UnsafeName {
            kind: NameKind::FilePath,
            name: path.to_owned(),
        })
    }
}

pub(super) fn utf8(path: &Path) -> Result<&str, SessionError> {
    path.to_str().ok_or_else(|| SessionError::NonUtf8Path {
        path: path.to_path_buf(),
    })
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_errors_read_clearly() {
        let plain = SessionError::NotPlainEntry {
            path: PathBuf::from("/s/run/coder/home"),
            expected: "a directory",
            found: "a symlink",
        }
        .to_string();
        assert!(plain.contains("/s/run/coder/home"), "{plain}");
        assert!(
            plain.contains("is a symlink, expected a directory"),
            "{plain}"
        );
        assert!(plain.contains("left unchanged"), "{plain}");
        let foreign = SessionError::ForeignOwner {
            path: PathBuf::from("/s/run/coder/home"),
            found_uid: 4242,
            engine_uid: 1000,
        }
        .to_string();
        assert!(foreign.contains("owned by uid 4242"), "{foreign}");
        assert!(foreign.contains("engine (uid 1000)"), "{foreign}");
        assert!(foreign.contains("left unchanged"), "{foreign}");
    }
}
