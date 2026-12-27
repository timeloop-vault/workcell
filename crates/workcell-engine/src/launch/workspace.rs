//! Provisioning of the workspace directory.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::HarnessUser;
use crate::launch::access::{Existing, GroupAccess, ensure_dir};
use crate::launch::error::{SessionError, io_err};

/// Make sure the workspace directory exists. A missing one is created, with its missing parents,
/// like a session `home`: mode 2770 and the harness group with a harness user, 0700 without. One
/// that exists must be a real directory and is left as it is: contents, owner and mode.
///
/// # Errors
///
/// [`SessionError::NotADirectory`] when something else, a symlink included, is at the path;
/// [`SessionError::HarnessUserUnsupported`] for a user on a non-Unix platform;
/// [`SessionError::Io`] or [`SessionError::GroupChown`] when it cannot be created or given to the
/// harness group.
pub(crate) fn provision_workspace(
    workspace: &Path,
    user: Option<HarnessUser>,
) -> Result<(), SessionError> {
    #[cfg(not(unix))]
    if user.is_some() {
        return Err(SessionError::HarnessUserUnsupported);
    }
    // `symlink_metadata` follows a link named with a trailing separator; the components have none.
    let workspace: PathBuf = workspace.components().collect();
    let workspace = workspace.as_path();
    match fs::symlink_metadata(workspace) {
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(SessionError::NotADirectory {
                path: workspace.to_path_buf(),
            });
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(source) => return Err(io_err("inspect", workspace)(source)),
    }
    if let Some(parent) = workspace.parent() {
        fs::create_dir_all(parent).map_err(io_err("create", parent))?;
    }
    ensure_dir(
        workspace,
        Existing::Refuse,
        user.map(|u| GroupAccess::new(u.gid, 0o2770)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::testing::TempRoot;

    #[test]
    fn a_missing_workspace_is_created_with_its_parents() {
        let tmp = TempRoot::new("ws-create");
        let workspace = tmp.0.join("a").join("work");
        provision_workspace(&workspace, None).unwrap();
        assert!(workspace.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&workspace).unwrap().permissions().mode();
            assert_eq!(mode & 0o7777, 0o700);
        }
    }

    #[test]
    fn an_existing_workspace_is_left_as_it_is() {
        let tmp = TempRoot::new("ws-keep");
        let workspace = tmp.0.join("work");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("kept"), "x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&workspace, fs::Permissions::from_mode(0o755)).unwrap();
        }
        provision_workspace(&workspace, None).unwrap();
        assert_eq!(fs::read_to_string(workspace.join("kept")).unwrap(), "x");
        assert_eq!(fs::read_dir(&workspace).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&workspace).unwrap().permissions().mode();
            assert_eq!(mode & 0o7777, 0o755);
        }
    }

    #[test]
    fn a_file_in_place_of_the_workspace_is_refused() {
        let tmp = TempRoot::new("ws-file");
        fs::create_dir_all(&tmp.0).unwrap();
        let workspace = tmp.0.join("work");
        fs::write(&workspace, "x").unwrap();
        assert!(matches!(
            provision_workspace(&workspace, None),
            Err(SessionError::NotADirectory { .. })
        ));
        assert_eq!(fs::read_to_string(&workspace).unwrap(), "x");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_in_place_of_the_workspace_is_refused() {
        let tmp = TempRoot::new("ws-link");
        fs::create_dir_all(tmp.0.join("target")).unwrap();
        for (name, target) in [("work", "target"), ("dangling", "absent")] {
            let link = tmp.0.join(name);
            std::os::unix::fs::symlink(tmp.0.join(target), &link).unwrap();
            assert!(matches!(
                provision_workspace(&link, None),
                Err(SessionError::NotADirectory { .. })
            ));
        }
        assert!(!tmp.0.join("absent").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_named_with_a_trailing_separator_is_refused() {
        let tmp = TempRoot::new("ws-link-slash");
        fs::create_dir_all(tmp.0.join("target")).unwrap();
        for (name, target) in [("work", "target"), ("dangling", "absent")] {
            let link = tmp.0.join(name);
            std::os::unix::fs::symlink(tmp.0.join(target), &link).unwrap();
            let slashed = PathBuf::from(format!("{}/", link.display()));
            assert!(
                matches!(
                    provision_workspace(&slashed, None),
                    Err(SessionError::NotADirectory { .. })
                ),
                "{name}"
            );
        }
        assert!(!tmp.0.join("absent").exists());
    }
}
