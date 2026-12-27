//! The files the program reads from the repo and writes on the host. It runs as root, so a new
//! file follows no link and is never open to others before it has its mode.

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The content of a file of the repo without any `\r`: the one place where line ends are
/// normalised.
pub(crate) fn read_repo_file(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = fs::read(path)?;
    bytes.retain(|&byte| byte != b'\r');
    Ok(bytes)
}

/// Makes the directory `path`, which must not exist, with exactly `mode` whatever the umask.
pub(crate) fn make_dir(path: &Path, mode: u32) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)?;
    fs::set_permissions(path, Permissions::from_mode(mode))
}

/// Writes the file `path`, which must not exist, with exactly `mode`. Only the owner can read it
/// until all is written.
pub(crate) fn write_new(path: &Path, mode: u32, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.set_permissions(Permissions::from_mode(mode))
}

/// Makes the file `path`, which must not exist, with mode 0600, open to write and read. A link
/// is not followed.
pub(crate) fn create_new(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(file)
}

/// Removes a file, a link or a directory and all in it, following no link. Nothing there is fine.
pub(crate) fn remove_tree(path: &Path) -> io::Result<()> {
    let removed = path.symlink_metadata().and_then(|meta| {
        if meta.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        }
    });
    match removed {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Removes the directory `dir` and all in it, following no link. The file `mark` goes last but
/// for the directory, so that what a kill leaves behind is still ours. On an error, says at what.
pub(crate) fn remove_marked(dir: &Path, mark: &str) -> Result<(), (PathBuf, io::Error)> {
    let fail = |path: &Path, e| (path.to_path_buf(), e);
    for entry in fs::read_dir(dir).map_err(|e| fail(dir, e))? {
        let entry = entry.map_err(|e| fail(dir, e))?;
        if entry.file_name() != mark {
            let path = entry.path();
            remove_tree(&path).map_err(|e| fail(&path, e))?;
        }
    }
    let file = dir.join(mark);
    remove_tree(&file).map_err(|e| fail(&file, e))?;
    fs::remove_dir(dir).map_err(|e| fail(dir, e))
}
