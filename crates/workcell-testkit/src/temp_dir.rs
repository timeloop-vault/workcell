//! A temporary directory that belongs to one test.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// The next number to try in a directory name, shared by all threads of the process.
static NEXT: AtomicU32 = AtomicU32::new(0);

/// A directory of its own under the system temp dir, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    /// Creates a new, empty directory with `tag` in its name.
    ///
    /// # Panics
    ///
    /// When the directory cannot be created.
    #[must_use]
    pub fn new(tag: &str) -> Self {
        Self(create_unique(&std::env::temp_dir(), tag, &NEXT))
    }

    /// The directory itself.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// The path of `name` inside the directory. Nothing is created.
    #[must_use]
    pub fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        self.0.join(name)
    }

    /// Writes the file `name` inside the directory.
    ///
    /// # Panics
    ///
    /// When the file cannot be written, for example because its parent does not exist.
    pub fn write(&self, name: &str, contents: impl AsRef<[u8]>) {
        let path = self.join(name);
        if let Err(error) = std::fs::write(&path, contents) {
            panic!("write {}: {error}", path.display());
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // A failed cleanup says nothing about the code under test.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Creates a directory in `base` that did not exist before.
///
/// `create_dir` fails when the name exists, so the file system decides who gets a name, across
/// threads and processes. That still holds when two processes share a pid (pid namespaces with a
/// shared temp dir) or a killed process left a directory behind. A directory that this call did
/// not create is never removed or reused.
fn create_unique(base: &Path, tag: &str, counter: &AtomicU32) -> PathBuf {
    loop {
        let number = counter.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!(
            "workcell-test-{tag}-{}-{number}",
            std::process::id()
        ));
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => panic!("create {}: {error}", dir.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Barrier;

    use super::*;

    #[test]
    fn dirs_made_at_once_exist_and_differ() {
        const THREADS: usize = 16;
        let start = Barrier::new(THREADS);
        let dirs: Vec<TempDir> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..THREADS)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        TempDir::new("many")
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(dirs.iter().all(|dir| dir.path().is_dir()));
        let paths: HashSet<&Path> = dirs.iter().map(TempDir::path).collect();
        assert_eq!(paths.len(), THREADS);
    }

    #[test]
    fn drop_removes_the_dir_and_its_content() {
        let dir = TempDir::new("drop");
        dir.write("file", "content");
        std::fs::create_dir(dir.join("nested")).unwrap();
        dir.write("nested/file", "content");
        let path = dir.path().to_path_buf();
        drop(dir);
        assert!(!path.exists());
    }

    #[test]
    fn create_unique_skips_an_existing_name() {
        let base = TempDir::new("unique");
        let name = |number| format!("workcell-test-tag-{}-{number}", std::process::id());
        let taken = base.join(name(0));
        std::fs::create_dir(&taken).unwrap();
        std::fs::write(taken.join("file"), "content").unwrap();

        let made = create_unique(base.path(), "tag", &AtomicU32::new(0));

        assert_eq!(made, base.join(name(1)));
        assert!(made.is_dir());
        assert_eq!(std::fs::read(taken.join("file")).unwrap(), b"content");
    }
}
