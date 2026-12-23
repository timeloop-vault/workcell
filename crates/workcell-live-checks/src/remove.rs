//! Removal of a tree whose entries may have different owners, as `rm -rf` does it: what can be
//! removed is removed, whatever else cannot.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// How many of the entries left behind the evidence names.
const NAMED: usize = 5;

/// An entry that could not be removed, and why.
pub(crate) type Left = (PathBuf, io::Error);

/// Removes `path` and everything below it, depth first, never following a symlink. An error does
/// not stop the walk. Returns what could not be removed; a directory that is not empty only
/// because of such an entry is not listed again. What is already gone is not an error.
///
/// The walk goes by path: a process that can write in the tree could swap a directory for a
/// symlink while it runs and lead it outside. So a caller that may remove more than such a process
/// could calls this only when it is shown that no process of the run that owns the tree is left.
/// When that is not shown, the tree stays and the evidence says so.
pub(crate) fn remove_tree(path: &Path) -> Vec<Left> {
    let mut left = Vec::new();
    walk(path, &mut left);
    left
}

/// How many entries are left, and the first of them, on one line.
pub(crate) fn describe(left: &[Left]) -> String {
    let named: Vec<String> = left
        .iter()
        .take(NAMED)
        .map(|(path, error)| format!("{} ({error})", path.display()))
        .collect();
    let more = if left.len() > NAMED { "; ..." } else { "" };
    let line = format!(
        "{} could not be removed: {}{more}",
        left.len(),
        named.join("; ")
    );
    // A name may hold anything, and the line must stay one line.
    line.replace(|c: char| c.is_control(), " ")
}

fn keep(path: &Path, error: io::Error, left: &mut Vec<Left>) {
    if error.kind() != ErrorKind::NotFound {
        left.push((path.to_owned(), error));
    }
}

fn walk(path: &Path, left: &mut Vec<Left>) {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) => return keep(path, error, left),
    };
    if !meta.is_dir() {
        // A directory symlink on Windows is removed with remove_dir, not remove_file.
        if let Err(error) = fs::remove_file(path).or_else(|e| fs::remove_dir(path).map_err(|_| e)) {
            keep(path, error, left);
        }
        return;
    }
    let before = left.len();
    let mut children = Vec::new();
    let mut unlisted = None;
    match fs::read_dir(path) {
        Ok(entries) => {
            for entry in entries {
                match entry {
                    Ok(entry) => children.push(entry.path()),
                    Err(error) => unlisted = Some(error),
                }
            }
        }
        Err(error) => unlisted = Some(error),
    }
    for child in children {
        walk(&child, left);
    }
    // A directory that cannot be listed still goes when it is empty.
    if let Err(error) = fs::remove_dir(path) {
        let explained = error.kind() == ErrorKind::DirectoryNotEmpty && left.len() > before;
        if !explained {
            keep(path, unlisted.unwrap_or(error), left);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique temporary directory, removed on drop.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("wce2e-remove-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_entry_that_stays_does_not_stop_its_siblings() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = Temp::new("stays");
        let tree = temp.0.join("tree");
        let locked = tree.join("locked");
        fs::create_dir_all(&locked).unwrap();
        fs::write(locked.join("kept"), "x").unwrap();
        // Several on each side, so that some are listed after the locked one.
        for name in ["a", "b", "y", "z"] {
            fs::create_dir(tree.join(name)).unwrap();
            fs::write(tree.join(name).join("f"), "x").unwrap();
            fs::write(tree.join(format!("{name}-file")), "x").unwrap();
        }
        let mode = |mode| fs::set_permissions(&locked, fs::Permissions::from_mode(mode)).unwrap();
        mode(0o500);
        // Root writes into it anyway: there is nothing to see then.
        if fs::write(locked.join("probe"), "x").is_ok() {
            mode(0o700);
            return;
        }
        let left = remove_tree(&tree);
        let names: Vec<_> = fs::read_dir(&tree)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        mode(0o700);
        assert_eq!(names, ["locked"]);
        assert_eq!(left.len(), 1, "{}", describe(&left));
        assert_eq!(left[0].0, locked.join("kept"));
        assert_eq!(left[0].1.kind(), ErrorKind::PermissionDenied);
        assert!(remove_tree(&tree).is_empty());
        assert!(!tree.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_removed_and_its_target_stays() {
        let temp = Temp::new("link");
        let tree = temp.0.join("tree");
        let outside = temp.0.join("outside");
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("f"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, tree.join("link")).unwrap();
        std::os::unix::fs::symlink(&outside, temp.0.join("top")).unwrap();
        assert!(remove_tree(&tree).is_empty());
        assert!(remove_tree(&temp.0.join("top")).is_empty());
        assert!(!tree.exists());
        assert!(fs::symlink_metadata(temp.0.join("top")).is_err());
        assert!(outside.join("f").exists());
    }

    #[test]
    fn a_missing_directory_is_fine() {
        let temp = Temp::new("missing");
        assert!(remove_tree(&temp.0.join("none/deeper")).is_empty());
    }

    #[test]
    fn the_description_counts_all_and_names_a_few_on_one_line() {
        let left: Vec<Left> = (0..7)
            .map(|i| (PathBuf::from(format!("p\n{i}")), io::Error::other("no")))
            .collect();
        let text = describe(&left);
        assert!(
            text.starts_with("7 could not be removed: p 0 (no); "),
            "{text}"
        );
        assert!(text.ends_with("p 4 (no); ..."), "{text}");
        assert!(!text.contains('\n'));
    }
}
