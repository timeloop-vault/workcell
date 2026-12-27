//! Guards of the paths that the program, as root, writes into.

use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

/// The facts about the host that tests must move.
#[derive(Debug, Clone)]
pub struct Host {
    /// The uid that must own the directories the program writes into.
    pub root_uid: u32,
    /// Where [`check_safe_dir`] starts.
    pub trust_root: PathBuf,
    /// The directory that holds the pod stage dir.
    pub var_tmp: PathBuf,
    /// The kernel's list of the loaded `AppArmor` profiles.
    pub aa_profiles: PathBuf,
    /// The kernel's directory with one subdirectory per loaded `AppArmor` profile.
    pub aa_policy: PathBuf,
    /// Where the bed records its `AppArmor` loads, one directory per profile name.
    pub aa_records: PathBuf,
    /// The bed's seccomp file. The kubelet's profiles directory holds it.
    pub seccomp_node: PathBuf,
}

impl Host {
    /// This host.
    #[must_use]
    pub fn real() -> Self {
        Self {
            root_uid: 0,
            trust_root: PathBuf::from("/"),
            var_tmp: PathBuf::from("/var/tmp"),
            aa_profiles: PathBuf::from("/sys/kernel/security/apparmor/profiles"),
            aa_policy: PathBuf::from("/sys/kernel/security/apparmor/policy/profiles"),
            aa_records: PathBuf::from("/run/workcell-e2e/apparmor"),
            seccomp_node: PathBuf::from("/var/lib/kubelet/seccomp/profiles/spike-bwrap.json"),
        }
    }
}

/// Why a path is not a plain absolute path.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PlainError(&'static str);

/// Checks that `path` is absolute and plain: only `[A-Za-z0-9._/-]`, no `..`, no `//`, no `/./`,
/// and no trailing `/` or `/.`.
///
/// # Errors
///
/// Says which of these the path breaks.
pub fn check_plain(path: &str) -> Result<(), PlainError> {
    let odd = |c: char| !(c.is_ascii_alphanumeric() || "._/-".contains(c));
    let why = if !path.starts_with('/') {
        "must be an absolute path"
    } else if path.contains(odd) || path.contains("..") {
        "has odd characters or .."
    } else if ["//", "/./"].iter().any(|s| path.contains(s))
        || ["/", "/."].iter().any(|s| path.ends_with(s))
    {
        "must be a plain path (no //, ./ or trailing /)"
    } else {
        return Ok(());
    };
    Err(PlainError(why))
}

/// Why a directory must not be written into.
#[derive(Debug, thiserror::Error)]
pub enum PathError {
    /// A component is not a directory that only root can change.
    #[error("unsafe path component {}: {reason}", .path.display())]
    Unsafe { path: PathBuf, reason: &'static str },
    /// A component cannot be looked at, so nothing is known about it.
    #[error("cannot read path component {}: {source}", .path.display())]
    Unreadable { path: PathBuf, source: io::Error },
}

/// Checks `path` and each parent of it, from the trust root down: each must be a real directory
/// (no symlink) that root owns and that group and others cannot write. A sticky directory is no
/// exception. Missing components are fine. Returns whether `path` itself exists.
///
/// # Errors
///
/// [`PathError::Unsafe`] if the path must not be used, and [`PathError::Unreadable`] if a
/// component cannot be looked at.
pub fn check_safe_dir(host: &Host, path: &Path) -> Result<bool, PathError> {
    let below = path.strip_prefix(&host.trust_root).ok();
    let plain = |p: &&Path| p.components().all(|c| matches!(c, Component::Normal(_)));
    let Some(rest) = below.filter(plain) else {
        return Err(PathError::Unsafe {
            path: path.to_path_buf(),
            reason: "is not a plain path below the trust root",
        });
    };
    let mut current = host.trust_root.clone();
    let mut names = rest.components();
    loop {
        let meta = match current.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(source) => {
                return Err(PathError::Unreadable {
                    path: current,
                    source,
                });
            }
        };
        let reason = if meta.is_symlink() {
            Some("is a symlink")
        } else if !meta.is_dir() {
            Some("is not a directory")
        } else if meta.uid() != host.root_uid {
            Some("is not owned by root")
        } else if meta.mode() & 0o022 != 0 {
            Some("is writable by group or others")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(PathError::Unsafe {
                path: current,
                reason,
            });
        }
        let Some(name) = names.next() else {
            return Ok(true);
        };
        current.push(name);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use workcell_testkit::TempDir;

    use super::*;

    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A trust root with `parent/leaf` in it, all mode 755, and a host that trusts its owner.
    fn tree() -> (TempDir, Host, PathBuf) {
        let tmp = TempDir::new("live-host-paths");
        let root = tmp.path().to_path_buf();
        let leaf = root.join("parent/leaf");
        fs::create_dir_all(&leaf).unwrap();
        for dir in [&root, &root.join("parent"), &leaf] {
            chmod(dir, 0o755);
        }
        let host = Host {
            root_uid: root.metadata().unwrap().uid(),
            trust_root: root,
            ..Host::real()
        };
        (tmp, host, leaf)
    }

    fn reason(host: &Host, path: &Path) -> &'static str {
        match check_safe_dir(host, path) {
            Err(PathError::Unsafe { reason, .. }) => reason,
            other => panic!("expected unsafe, got {other:?}"),
        }
    }

    #[test]
    fn plain_paths() {
        const ABSOLUTE: &str = "absolute";
        const ODD: &str = "odd characters";
        const PLAIN: &str = "plain path";
        assert_eq!(check_plain("/home/user/work.dir_1-a"), Ok(()));
        for (path, error) in [
            ("", ABSOLUTE),
            ("rel", ABSOLUTE),
            ("/a b", ODD),
            ("/a/../b", ODD),
            ("/a..b", ODD),
            ("/", PLAIN),
            ("/a//b", PLAIN),
            ("/a/./b", PLAIN),
            ("/a/", PLAIN),
            ("/a/.", PLAIN),
        ] {
            let message = check_plain(path).unwrap_err().to_string();
            assert!(message.contains(error), "{path}: {message}");
        }
    }

    #[test]
    fn safe_tree_and_missing_tail() {
        let (_tmp, host, leaf) = tree();
        assert!(check_safe_dir(&host, &leaf).unwrap());
        assert!(!check_safe_dir(&host, &leaf.join("no/such")).unwrap());
    }

    #[test]
    fn writable_by_group_or_others() {
        let (_tmp, host, leaf) = tree();
        let parent = leaf.parent().unwrap();
        for mode in [0o775, 0o757, 0o1777] {
            chmod(parent, mode);
            assert_eq!(reason(&host, &leaf), "is writable by group or others");
        }
    }

    #[test]
    fn symlink_file_and_other_owner() {
        let (tmp, mut host, leaf) = tree();
        let link = tmp.path().join("link");
        symlink(leaf.parent().unwrap(), &link).unwrap();
        assert_eq!(reason(&host, &link.join("leaf")), "is a symlink");
        let file = leaf.join("file");
        fs::write(&file, "").unwrap();
        assert_eq!(reason(&host, &file), "is not a directory");
        host.root_uid = host.root_uid.wrapping_add(1);
        assert_eq!(reason(&host, &leaf), "is not owned by root");
    }

    #[test]
    fn outside_and_unreadable() {
        let (_tmp, host, leaf) = tree();
        for path in [PathBuf::from("/elsewhere"), leaf.join("../..")] {
            let got = check_safe_dir(&host, &path);
            assert!(matches!(got, Err(PathError::Unsafe { .. })), "{path:?}");
        }
        let long = leaf.join("n".repeat(300));
        let got = check_safe_dir(&host, &long);
        assert!(matches!(got, Err(PathError::Unreadable { .. })), "{got:?}");
    }
}
