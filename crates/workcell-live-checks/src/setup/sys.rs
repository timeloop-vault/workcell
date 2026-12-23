//! The few calls that exist on Linux only. Elsewhere each fails, so that the rest compiles.

use std::fs::File;
use std::io;
use std::path::Path;
use std::process::Command;

use crate::identity::Identity;
use crate::verdict::ChildExit;

/// The hidden subcommand that signals a process group as the uid it is run as.
pub(crate) const KILL_GROUP: &str = "kill-group";

#[cfg(unix)]
mod imp {
    use std::fs::OpenOptions;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    use std::os::unix::process::CommandExt as _;

    use super::{ChildExit, Command, File, Identity, Path, io};
    use crate::exec::Processes;

    // The signature is shared with the other platforms, which have no uid.
    #[allow(clippy::unnecessary_wraps)]
    pub(crate) fn euid() -> Option<u32> {
        Some(rustix::process::geteuid().as_raw())
    }

    /// `umask 022`.
    pub(crate) fn set_umask() {
        rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
    }

    pub(crate) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }

    pub(crate) fn chgrp(path: &Path, gid: u32) -> io::Result<()> {
        std::os::unix::fs::chown(path, None, Some(gid))
    }

    /// Opens `path` to write it from the start, readable by its owner only when it is made.
    pub(crate) fn create_private(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true).mode(0o600);
        options.open(path)
    }

    /// Replaces this process. Returns only the error.
    pub(crate) fn exec(command: &mut Command) -> io::Error {
        command.exec()
    }

    pub(crate) fn is_executable(path: &Path) -> bool {
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }

    /// Runs this program with `args` as `identity` under the hang guard.
    pub(crate) fn guarded(
        identity: Identity,
        args: &[String],
        line: &mut dyn FnMut(&[u8]),
    ) -> io::Result<ChildExit> {
        Processes::new()?.guarded(identity, args, "", line)
    }
}

#[cfg(not(unix))]
mod imp {
    use super::{ChildExit, Command, File, Identity, Path, io};

    fn unsupported() -> io::Error {
        io::ErrorKind::Unsupported.into()
    }

    pub(crate) fn euid() -> Option<u32> {
        None
    }

    pub(crate) fn set_umask() {}

    pub(crate) fn set_mode(_: &Path, _: u32) -> io::Result<()> {
        Err(unsupported())
    }

    pub(crate) fn chgrp(_: &Path, _: u32) -> io::Result<()> {
        Err(unsupported())
    }

    pub(crate) fn create_private(_: &Path) -> io::Result<File> {
        Err(unsupported())
    }

    pub(crate) fn exec(_: &mut Command) -> io::Error {
        unsupported()
    }

    pub(crate) fn is_executable(_: &Path) -> bool {
        false
    }

    pub(crate) fn guarded(
        _: Identity,
        _: &[String],
        _: &mut dyn FnMut(&[u8]),
    ) -> io::Result<ChildExit> {
        Err(unsupported())
    }
}

pub(crate) use imp::{
    chgrp, create_private, euid, exec, guarded, is_executable, set_mode, set_umask,
};
