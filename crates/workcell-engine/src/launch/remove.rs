//! Removes a run's directory.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::HarnessUser;
use crate::launch::command::harness_user_command;
use crate::launch::error::{NameKind, SessionError, check_component, io_err};
use crate::launch::session::{RUN_MARKER, START_DIR};

/// Delete `<sessions_root>/<run_id>/` and everything in it, but only when it holds the
/// [`RUN_MARKER`] that [`SessionDir::prepare`] creates. A directory that is not there is success.
/// A symlink, a plain file or a directory without the marker is refused with
/// [`SessionError::NotARunDirectory`] and nothing is deleted.
///
/// # Errors
///
/// As [`remove_run_as`] with no user.
///
/// [`SessionDir::prepare`]: crate::launch::session::SessionDir::prepare
pub fn remove_run(sessions_root: &Path, run_id: &str) -> Result<(), SessionError> {
    remove_run_as(sessions_root, run_id, None)
}

/// The program and arguments that delete the contents of `dirs` as `user`:
/// `setpriv <drop flags> -- find <dirs...> -mindepth 1 -delete`. A path that is not absolute is
/// left out, so an argument can never be read as an option. `None` when no path is left.
pub(crate) fn clean_dirs_command(
    user: HarnessUser,
    dirs: &[PathBuf],
) -> Option<(String, Vec<String>)> {
    let mut args: Vec<String> = dirs
        .iter()
        .filter(|d| d.is_absolute())
        .map(|d| d.to_string_lossy().into_owned())
        .collect();
    if args.is_empty() {
        return None;
    }
    args.extend(["-mindepth", "1", "-delete"].map(str::to_owned));
    Some(harness_user_command(user, "find", &args))
}

/// The `home`, `tmp` and `start` directories of one run that are real directories (never symlinks),
/// for each agent directory in `run_dir`.
fn harness_owned_dirs(run_dir: &Path) -> Vec<Vec<PathBuf>> {
    let is_real_dir =
        |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
    let Ok(entries) = fs::read_dir(run_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|agent| is_real_dir(agent))
        .map(|agent| {
            ["home", "tmp", START_DIR]
                .iter()
                .map(|name| agent.join(name))
                .filter(|d| is_real_dir(d))
                .collect::<Vec<_>>()
        })
        .filter(|dirs| !dirs.is_empty())
        .collect()
}

/// [`remove_run`], and with `user` set first empties each agent's `home`, `tmp` and `start`
/// through a drop to that uid, because the harness creates owner-only directories there that the engine
/// (another uid) cannot remove. One helper per agent; its exit status is ignored, the final
/// removal reports what is left (Unix only: a set user fails earlier on other platforms).
pub fn remove_run_as(
    sessions_root: &Path,
    run_id: &str,
    user: Option<HarnessUser>,
) -> Result<(), SessionError> {
    check_component(NameKind::RunId, run_id)?;
    let dir = sessions_root.join(run_id);
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(SessionError::NotARunDirectory { path: dir }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(io_err("inspect", &dir)(source)),
    }
    match fs::symlink_metadata(dir.join(RUN_MARKER)) {
        Ok(meta) if meta.is_file() => {}
        _ => return Err(SessionError::NotARunDirectory { path: dir }),
    }
    if let Some(user) = user {
        for dirs in harness_owned_dirs(&dir) {
            if let Some((program, args)) = clean_dirs_command(user, &dirs) {
                let _ = std::process::Command::new(program)
                    .args(args)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }
    match fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_err("remove", &dir)(source)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{ClaudeCode, Harness};
    use crate::launch::session::SessionDir;
    use crate::launch::testing::{TempRoot, USER, drop_flags};

    #[test]
    fn remove_run_removes_one_run_only() {
        let tmp = TempRoot::new("remove");
        let one = SessionDir::locate(&tmp.0, "one", "coder").unwrap();
        let two = SessionDir::locate(&tmp.0, "two", "coder").unwrap();
        one.prepare(&ClaudeCode::new().session_files()).unwrap();
        two.prepare(&ClaudeCode::new().session_files()).unwrap();
        remove_run(&tmp.0, "one").unwrap();
        assert!(!tmp.0.join("one").exists());
        assert!(two.home.is_dir());
        remove_run(&tmp.0, "one").unwrap();
        remove_run(&tmp.0, "never-existed").unwrap();
        assert!(matches!(
            remove_run(&tmp.0, ".."),
            Err(SessionError::UnsafeName {
                kind: NameKind::RunId,
                ..
            })
        ));
    }

    #[test]
    fn remove_run_needs_the_marker() {
        let tmp = TempRoot::new("nomarker");
        let foreign = tmp.0.join("foreign");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join("keep.txt"), "x").unwrap();
        assert!(matches!(
            remove_run(&tmp.0, "foreign"),
            Err(SessionError::NotARunDirectory { .. })
        ));
        assert!(foreign.join("keep.txt").is_file());
        remove_run(&tmp.0, "absent").unwrap();
        let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
        dir.prepare(&[]).unwrap();
        remove_run(&tmp.0, "run").unwrap();
        assert!(!tmp.0.join("run").exists());
    }

    #[test]
    fn clean_dirs_command_keeps_absolute_paths_and_drops_the_rest() {
        let a = std::env::temp_dir().join("a");
        let b = std::env::temp_dir().join("b");
        let (program, argv) = clean_dirs_command(
            USER,
            &[a.clone(), PathBuf::from("rel/dir"), b.clone(), "-rf".into()],
        )
        .unwrap();
        assert_eq!(program, "setpriv");
        let mut want = drop_flags();
        want.push("find".to_owned());
        want.push(a.to_string_lossy().into_owned());
        want.push(b.to_string_lossy().into_owned());
        want.extend(["-mindepth", "1", "-delete"].map(str::to_owned));
        assert_eq!(argv, want);
        assert_eq!(
            clean_dirs_command(USER, &[PathBuf::from("rel"), "-x".into()]),
            None
        );
        assert_eq!(clean_dirs_command(USER, &[]), None);
    }

    #[cfg(unix)]
    mod harness_user {
        use super::*;
        use crate::launch::testing::{nested_file, own_gid, user_with};

        #[test]
        fn remove_run_as_removes_the_run_even_when_the_helper_cannot_work() {
            let tmp = TempRoot::new("hu-remove");
            let gid = own_gid(&tmp);
            let user = user_with(gid);
            let sessions = tmp.0.join("s");
            let dir = SessionDir::locate(&sessions, "run", "coder").unwrap();
            dir.prepare_as(&nested_file(), Some(user)).unwrap();
            fs::write(dir.tmp.join("scratch"), "x").unwrap();
            // The test process has no CAP_SETUID, so setpriv fails or is missing; its status is
            // ignored and the engine removes the tree itself.
            remove_run_as(&sessions, "run", Some(user)).unwrap();
            assert!(!sessions.join("run").exists());
            remove_run_as(&sessions, "run", Some(user)).unwrap();
        }

        #[test]
        fn remove_run_as_still_checks_the_marker_and_the_run_id() {
            let tmp = TempRoot::new("hu-marker");
            let user = user_with(own_gid(&tmp));
            let sessions = tmp.0.join("s");
            let foreign = sessions.join("foreign");
            fs::create_dir_all(foreign.join("coder/home")).unwrap();
            fs::write(foreign.join("coder/home/keep.txt"), "x").unwrap();
            assert!(matches!(
                remove_run_as(&sessions, "foreign", Some(user)),
                Err(SessionError::NotARunDirectory { .. })
            ));
            assert!(foreign.join("coder/home/keep.txt").is_file());
            assert!(matches!(
                remove_run_as(&sessions, "..", Some(user)),
                Err(SessionError::UnsafeName {
                    kind: NameKind::RunId,
                    ..
                })
            ));
        }
    }

    #[cfg(unix)]
    mod symlinks {
        use super::*;
        use crate::launch::testing::outside;
        use std::os::unix::fs::symlink;

        #[test]
        fn a_symlinked_run_directory_is_not_removed() {
            let tmp = TempRoot::new("linkrun");
            let outside = outside(&tmp);
            let sessions = tmp.0.join("s");
            fs::create_dir_all(&sessions).unwrap();
            symlink(&outside, sessions.join("run")).unwrap();
            assert!(matches!(
                remove_run(&sessions, "run"),
                Err(SessionError::NotARunDirectory { .. })
            ));
            assert!(outside.join("settings.json").is_file());
        }
    }
}
