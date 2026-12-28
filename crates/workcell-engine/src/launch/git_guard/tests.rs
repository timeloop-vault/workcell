use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

/// A unique temp directory, removed on drop, also when a test panics.
struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "workcell-git-guard-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const CONFIG: &str = "[core]\n\tbare = false\n";

fn dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
}

fn file(path: &Path, content: &str) {
    dir(path.parent().unwrap());
    fs::write(path, content).unwrap();
}

/// A git directory with `HEAD` and `config`.
fn git_dir(git: &Path) {
    file(&git.join("HEAD"), "ref: refs/heads/main\n");
    file(&git.join("config"), CONFIG);
}

/// A repository with the working tree `worktree`. Returns its `.git`.
fn repo(worktree: &Path) -> PathBuf {
    let git = worktree.join(".git");
    git_dir(&git);
    git
}

/// A repository that already has every path the guard would create.
fn full_repo(worktree: &Path) -> PathBuf {
    let git = repo(worktree);
    dir(&git.join("hooks"));
    file(&git.join("commondir"), ".\n");
    file(&git.join("config.worktree"), "");
    git
}

fn repository_deny(git: &Path) -> Vec<PathBuf> {
    ["config", "hooks", "commondir", "config.worktree"]
        .iter()
        .map(|name| git.join(name))
        .collect()
}

fn module_deny(module: &Path) -> Vec<PathBuf> {
    vec![module.join("config"), module.join("hooks")]
}

#[cfg(unix)]
fn mode(meta: &Metadata) -> u32 {
    std::os::unix::fs::PermissionsExt::mode(&meta.permissions())
}

#[cfg(not(unix))]
fn mode(meta: &Metadata) -> u32 {
    u32::from(meta.permissions().readonly())
}

/// Everything under `directory`: path, mode and content. Links are recorded, not followed.
fn snapshot(directory: &Path) -> Vec<(PathBuf, u32, String)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        let content = if meta.is_symlink() {
            format!("link to {}", fs::read_link(&path).unwrap().display())
        } else if meta.is_dir() {
            out.extend(snapshot(&path));
            "directory".to_owned()
        } else {
            format!("file {:?}", fs::read(&path).unwrap())
        };
        out.push((path, mode(&meta), content));
    }
    out.sort();
    out
}

/// `prepare` on `workspace` fails with `expected` and changes nothing under `root`.
fn assert_refused(root: &Path, workspace: &Path, cwd: &Path, expected: &GitGuardError) {
    let before = snapshot(root);
    assert_eq!(prepare(Some(workspace), cwd).as_ref(), Err(expected));
    assert_eq!(snapshot(root), before);
}

fn repositories(workspace: Option<&Path>, cwd: &Path) -> Vec<PathBuf> {
    prepare(workspace, cwd).unwrap().repositories
}

// A. Finding repositories.

#[test]
fn a_repository_at_the_workspace_root_is_found() {
    let temp = TempRoot::new();
    let root = temp.path();
    repo(root);
    assert_eq!(repositories(Some(root), root), [root]);
}

#[test]
fn the_scan_reaches_three_levels_below_the_root_and_no_further() {
    let temp = TempRoot::new();
    let root = temp.path();
    let one = root.join("one");
    let two = root.join("x").join("two");
    let three = root.join("y").join("y").join("three");
    let four = root.join("z").join("z").join("z").join("four");
    for worktree in [&one, &two, &three, &four] {
        repo(worktree);
    }
    assert_eq!(repositories(Some(root), root), [one, two, three]);
    assert!(!four.join(".git").join("hooks").exists());
}

#[test]
fn the_ancestors_of_cwd_are_searched_at_any_depth() {
    let temp = TempRoot::new();
    let root = temp.path();
    let deep = root.join("a").join("b").join("c").join("d").join("e");
    let cwd = deep.join("f").join("g");
    dir(&cwd);
    repo(root);
    repo(&deep);
    assert_eq!(
        repositories(Some(root), &cwd),
        [root.to_path_buf(), deep.clone()]
    );
}

#[test]
fn a_cwd_outside_the_workspace_has_no_ancestor_walk() {
    let temp = TempRoot::new();
    let root = temp.path();
    let workspace = root.join("workspace");
    let outer = root.join("outer");
    let cwd = outer.join("cwd");
    let three = cwd.join("a").join("b").join("c");
    let four = cwd.join("d").join("e").join("f").join("g");
    for worktree in [root, &workspace, &outer, &cwd, &three, &four] {
        repo(worktree);
    }
    let expected = [cwd.clone(), three];
    assert_eq!(repositories(Some(&workspace), &cwd), expected);
    assert_eq!(repositories(None, &cwd), expected);
}

#[test]
fn a_repository_inside_another_worktree_is_found_too() {
    let temp = TempRoot::new();
    let root = temp.path();
    let inner = root.join("vendor").join("inner");
    repo(root);
    repo(&inner);
    assert_eq!(repositories(Some(root), root), [root.to_path_buf(), inner]);
}

#[test]
fn nothing_descends_into_a_git_directory() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    repo(&git.join("sub"));
    assert_eq!(repositories(Some(root), root), [root]);
    assert!(!git.join("sub").join(".git").join("hooks").exists());
}

#[test]
fn a_git_file_gives_no_rule_and_a_git_directory_without_head_is_protected() {
    let temp = TempRoot::new();
    let root = temp.path();
    file(&root.join("linked").join(".git"), "gitdir: ../elsewhere\n");
    let before = snapshot(root);
    assert_eq!(prepare(Some(root), root), Ok(GuardPlan::default()));
    assert_eq!(snapshot(root), before);

    let git = root.join("headless").join(".git");
    file(&git.join("config"), CONFIG);
    let plan = prepare(Some(root), root).unwrap();
    assert_eq!(plan.deny_write, repository_deny(&git));

    let empty = root.join("empty").join(".git");
    dir(&empty);
    let path = empty.join("config");
    assert_refused(root, root, root, &GitGuardError::MissingConfig { path });
}

#[test]
fn no_git_anywhere_gives_an_empty_plan_and_creates_nothing() {
    let temp = TempRoot::new();
    let root = temp.path();
    file(&root.join("a").join("b").join("file"), "text");
    let before = snapshot(root);
    assert_eq!(prepare(Some(root), root), Ok(GuardPlan::default()));
    assert_eq!(prepare(None, root), Ok(GuardPlan::default()));
    assert_eq!(snapshot(root), before);
}

#[test]
fn a_relative_cwd_or_workspace_is_refused() {
    let temp = TempRoot::new();
    let relative = Path::new("relative");
    let expected = Err(GitGuardError::RelativePath {
        path: relative.into(),
    });
    assert_eq!(prepare(None, relative), expected);
    assert_eq!(prepare(Some(temp.path()), relative), expected);
    assert_eq!(prepare(Some(relative), temp.path()), expected);
}

// B. The plan.

#[test]
fn the_deny_list_of_one_repository_is_the_four_paths() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    let plan = prepare(Some(root), root).unwrap();
    assert_eq!(plan.deny_write, repository_deny(&git));
    assert!(plan.deny_write.iter().all(|path| path.is_absolute()));
}

#[test]
fn submodule_git_directories_follow_in_sorted_order() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    let modules = git.join("modules");
    let a = modules.join("a");
    let nested = a.join("modules").join("d");
    let slashed = modules.join("b").join("c");
    for module in [&slashed, &a, &nested] {
        git_dir(module);
    }
    let mut expected = repository_deny(&git);
    for module in [&a, &nested, &slashed] {
        expected.extend(module_deny(module));
    }
    assert_eq!(prepare(Some(root), root).unwrap().deny_write, expected);
}

#[test]
fn repositories_reached_twice_come_out_once_and_sorted() {
    let temp = TempRoot::new();
    let root = temp.path();
    let first = root.join("a");
    let second = root.join("b");
    let cwd = second.join("src");
    dir(&cwd);
    let mut expected = repository_deny(&repo(&first));
    expected.extend(repository_deny(&repo(&second)));
    let plan = prepare(Some(root), &cwd).unwrap();
    assert_eq!(plan.repositories, [first, second]);
    assert_eq!(plan.deny_write, expected);
}

#[test]
fn a_plan_round_trips_through_json() {
    let temp = TempRoot::new();
    let root = temp.path();
    repo(root);
    let plan = prepare(Some(root), root).unwrap();
    let text = serde_json::to_string(&plan).unwrap();
    assert_eq!(serde_json::from_str::<GuardPlan>(&text).unwrap(), plan);
}

// C. Creation.

#[test]
fn missing_paths_are_created() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    prepare(Some(root), root).unwrap();
    assert!(git.join("hooks").is_dir());
    assert_eq!(fs::read(git.join("commondir")).unwrap(), b".\n");
    assert_eq!(fs::read(git.join("config.worktree")).unwrap(), b"");
}

#[test]
fn existing_paths_are_left_as_they_are() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    file(&git.join("hooks").join("pre-commit"), "#!/bin/sh\n");
    file(&git.join("commondir"), "../other");
    file(&git.join("config.worktree"), "[core]\n");
    #[cfg(unix)]
    for (name, bits) in [
        ("config", 0o600),
        ("hooks", 0o700),
        ("commondir", 0o400),
        ("config.worktree", 0o640),
    ] {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(git.join(name), fs::Permissions::from_mode(bits)).unwrap();
    }
    let before = snapshot(root);
    prepare(Some(root), root).unwrap();
    assert_eq!(snapshot(root), before);
}

#[test]
fn a_module_gets_a_missing_hooks_directory_and_nothing_else() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = full_repo(root);
    let module = git.join("modules").join("a");
    git_dir(&module);
    let mut expected = snapshot(root);
    prepare(Some(root), root).unwrap();
    let hooks = module.join("hooks");
    assert!(hooks.is_dir());
    let mut after = snapshot(root);
    after.retain(|(path, ..)| *path != hooks);
    expected.sort();
    assert_eq!(after, expected);
}

#[test]
fn a_repository_without_config_is_refused() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = root.join(".git");
    file(&git.join("HEAD"), "ref: refs/heads/main\n");
    let path = git.join("config");
    assert_refused(root, root, root, &GitGuardError::MissingConfig { path });
}

#[test]
fn a_module_without_config_gets_no_rule() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    let module = git.join("modules").join("a");
    file(&module.join("HEAD"), "ref: refs/heads/main\n");
    let plan = prepare(Some(root), root).unwrap();
    assert_eq!(plan.deny_write, repository_deny(&git));
    assert!(!module.join("hooks").exists());
}

#[test]
fn a_second_call_gives_the_same_plan_and_changes_nothing() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    git_dir(&git.join("modules").join("a"));
    let first = prepare(Some(root), root).unwrap();
    let after_first = snapshot(root);
    assert_eq!(prepare(Some(root), root).unwrap(), first);
    assert_eq!(snapshot(root), after_first);
}

// D. Refusals leave nothing behind.

/// Two repositories that both lack every creatable path; `fault` breaks the second one and says
/// which error it expects.
fn second_is_refused(fault: impl FnOnce(&Path) -> GitGuardError) {
    let temp = TempRoot::new();
    let root = temp.path();
    let first = repo(&root.join("a"));
    git_dir(&first.join("modules").join("m"));
    let second = repo(&root.join("b"));
    let expected = fault(&second);
    assert_refused(root, root, root, &expected);
}

#[test]
fn a_fault_in_the_second_repository_creates_nothing_in_the_first() {
    second_is_refused(|git| {
        let path = git.join("config");
        fs::remove_file(&path).unwrap();
        GitGuardError::MissingConfig { path }
    });
    // The last check of a repository itself.
    second_is_refused(|git| {
        let path = git.join("config.worktree");
        dir(&path);
        GitGuardError::NotRegularFile { path }
    });
    // A module, checked after everything else.
    second_is_refused(|git| {
        let module = git.join("modules").join("z");
        git_dir(&module);
        let path = module.join("hooks");
        file(&path, "not a directory");
        GitGuardError::NotDirectory { path }
    });
}

// E. Symbolic links.

#[cfg(unix)]
mod symbolic_links {
    use super::*;
    use std::os::unix::fs::symlink;

    fn refused_at(root: &Path, workspace: &Path, cwd: &Path, link: &Path) {
        let path = link.into();
        assert_refused(root, workspace, cwd, &GitGuardError::SymbolicLink { path });
    }

    /// Put a link at `name` in a repository, to an existing target made by `target` and then to
    /// nothing. Both are refused and nothing is written, at the target either.
    fn link_in_git(name: &str, target: impl Fn(&Path)) {
        for dangling in [false, true] {
            let temp = TempRoot::new();
            let root = temp.path();
            let workspace = root.join("workspace");
            let outside = root.join("outside");
            if !dangling {
                target(&outside);
            }
            let git = repo(&workspace);
            let link = git.join(name);
            dir(link.parent().unwrap());
            if link.exists() {
                fs::remove_file(&link).unwrap();
            }
            symlink(&outside, &link).unwrap();
            refused_at(root, &workspace, &workspace, &link);
            assert_eq!(outside.exists(), !dangling);
        }
    }

    #[test]
    fn git_itself_as_a_link_is_refused() {
        for dangling in [false, true] {
            let temp = TempRoot::new();
            let root = temp.path();
            let workspace = root.join("workspace");
            let outside = root.join("outside");
            if !dangling {
                git_dir(&outside);
            }
            dir(&workspace);
            let link = workspace.join(".git");
            symlink(&outside, &link).unwrap();
            refused_at(root, &workspace, &workspace, &link);
        }
    }

    #[test]
    fn config_as_a_link_is_refused() {
        link_in_git("config", |target| file(target, CONFIG));
    }

    #[test]
    fn hooks_as_a_link_is_refused() {
        link_in_git("hooks", dir);
    }

    #[test]
    fn commondir_as_a_link_is_refused() {
        link_in_git("commondir", |target| file(target, ".\n"));
    }

    #[test]
    fn config_worktree_as_a_link_is_refused() {
        link_in_git("config.worktree", |target| file(target, ""));
    }

    #[test]
    fn a_link_inside_hooks_is_refused() {
        link_in_git("hooks/pre-commit", |target| file(target, "#!/bin/sh\n"));
    }

    #[test]
    fn modules_as_a_link_is_refused() {
        link_in_git("modules", dir);
    }

    #[test]
    fn a_module_name_component_as_a_link_is_refused() {
        link_in_git("modules/a", git_dir);
        link_in_git("modules/b/c", git_dir);
        link_in_git("modules/b", |target| git_dir(&target.join("c")));
    }

    #[test]
    fn a_modules_config_or_hooks_as_a_link_is_refused() {
        for (name, directory) in [("config", false), ("hooks", true)] {
            for dangling in [false, true] {
                let temp = TempRoot::new();
                let root = temp.path();
                let workspace = root.join("workspace");
                let outside = root.join("outside");
                if !dangling {
                    if directory {
                        dir(&outside);
                    } else {
                        file(&outside, CONFIG);
                    }
                }
                let module = repo(&workspace).join("modules").join("a");
                git_dir(&module);
                let link = module.join(name);
                if !directory {
                    fs::remove_file(&link).unwrap();
                }
                symlink(&outside, &link).unwrap();
                refused_at(root, &workspace, &workspace, &link);
            }
        }
    }

    #[test]
    fn a_link_between_the_workspace_root_and_cwd_is_refused() {
        let temp = TempRoot::new();
        let root = temp.path();
        let workspace = root.join("workspace");
        let real = root.join("outside");
        dir(&real.join("sub"));
        repo(&real);
        dir(&workspace.join("a"));
        let link = workspace.join("a").join("link");
        symlink(&real, &link).unwrap();
        refused_at(root, &workspace, &link.join("sub"), &link);
        refused_at(root, &workspace, &link, &link);
    }

    #[test]
    fn a_linked_directory_elsewhere_is_not_entered() {
        let temp = TempRoot::new();
        let root = temp.path();
        let workspace = root.join("workspace");
        let outside = root.join("outside");
        repo(&outside);
        dir(&workspace);
        symlink(&outside, workspace.join("alias")).unwrap();
        symlink(root.join("nothing"), workspace.join("dangling")).unwrap();
        let before = snapshot(root);
        assert_eq!(
            prepare(Some(&workspace), &workspace),
            Ok(GuardPlan::default())
        );
        assert_eq!(snapshot(root), before);
    }

    #[test]
    fn a_link_inside_a_module_git_directory_is_refused() {
        for name in [
            "link",
            "refs/heads/link",
            "objects/ab/link",
            "hooks/pre-commit",
        ] {
            for dangling in [false, true] {
                let temp = TempRoot::new();
                let root = temp.path();
                let workspace = root.join("workspace");
                let outside = root.join("outside");
                if !dangling {
                    file(&outside, "text");
                }
                let module = repo(&workspace).join("modules").join("lib");
                git_dir(&module);
                let link = module.join(name);
                dir(link.parent().unwrap());
                symlink(&outside, &link).unwrap();
                refused_at(root, &workspace, &workspace, &link);
            }
        }
    }
}

// F. Hard links.

#[cfg(unix)]
mod hard_links {
    use super::*;

    /// Give `name` in a full repository with a module a second link in the worktree.
    fn refused(name: &str) {
        let temp = TempRoot::new();
        let root = temp.path();
        let git = full_repo(root);
        git_dir(&git.join("modules").join("a"));
        file(&git.join("hooks").join("pre-commit"), "#!/bin/sh\n");
        let path = git.join(name);
        fs::hard_link(&path, root.join("second")).unwrap();
        assert_refused(root, root, root, &GitGuardError::HardLink { path });
    }

    #[test]
    fn a_hard_linked_protected_file_is_refused() {
        refused("config");
        refused("commondir");
        refused("config.worktree");
        refused("modules/a/config");
        refused("hooks/pre-commit");
    }

    #[test]
    fn other_hard_links_and_directories_in_hooks_are_fine() {
        let temp = TempRoot::new();
        let root = temp.path();
        let git = repo(root);
        dir(&git.join("hooks").join("lib").join("inner"));
        file(&root.join("file"), "text");
        fs::hard_link(root.join("file"), root.join("second")).unwrap();
        assert_eq!(repositories(Some(root), root), [root]);
    }
}

// G. Wrong kinds.

#[test]
fn a_protected_file_that_is_a_directory_is_refused() {
    for name in ["config", "commondir", "config.worktree"] {
        let temp = TempRoot::new();
        let root = temp.path();
        let git = repo(root);
        git_dir(&git.join("modules").join("a"));
        let path = git.join(name);
        if path.exists() {
            fs::remove_file(&path).unwrap();
        }
        dir(&path);
        assert_refused(root, root, root, &GitGuardError::NotRegularFile { path });
    }
}

#[test]
fn a_protected_directory_that_is_a_file_is_refused() {
    for name in ["hooks", "modules", "modules/a/hooks"] {
        let temp = TempRoot::new();
        let root = temp.path();
        let git = repo(root);
        if name.starts_with("modules/") {
            git_dir(&git.join("modules").join("a"));
        }
        let path = git.join(name);
        file(&path, "not a directory");
        assert_refused(root, root, root, &GitGuardError::NotDirectory { path });
    }
}

// H. Depth.

/// `count` directories, each inside the one before, below `start`.
fn chain(start: &Path, count: usize) -> PathBuf {
    (0..count).fold(start.to_path_buf(), |path, _| path.join("n"))
}

#[test]
fn directories_below_modules_are_entered_sixteen_deep_and_no_deeper() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    // The git directory is the sixteenth. Its `hooks` is not entered.
    let module = chain(&git.join("modules"), 15).join("m");
    git_dir(&module);
    let mut expected = repository_deny(&git);
    expected.extend(module_deny(&module));
    assert_eq!(prepare(Some(root), root).unwrap().deny_write, expected);

    let path = module.join("objects");
    dir(&path);
    assert_refused(root, root, root, &GitGuardError::ModulesTooDeep { path });
}

#[test]
fn the_depth_counts_through_nested_modules() {
    let temp = TempRoot::new();
    let root = temp.path();
    let outer = repo(root).join("modules").join("a");
    git_dir(&outer);
    // `a` is one directory below `.git/modules` and `a/modules` two, so fourteen more reach 16.
    let deepest = chain(&outer.join("modules"), 14);
    dir(&deepest);
    prepare(Some(root), root).unwrap();

    let path = deepest.join("n");
    dir(&path);
    assert_refused(root, root, root, &GitGuardError::ModulesTooDeep { path });
}

// I. Unreadable and unwritable directories.

/// Sets the mode of a directory and restores it on drop, so that the temp directory can go.
#[cfg(unix)]
struct Mode(PathBuf);

#[cfg(unix)]
impl Mode {
    fn set(path: &Path, bits: u32) -> Self {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
        Self(path.to_path_buf())
    }
}

#[cfg(unix)]
impl Drop for Mode {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

#[cfg(unix)]
#[test]
fn an_unreadable_directory_is_refused() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(&root.join("a"));
    let locked = root.join("b");
    dir(&locked);
    let guard = Mode::set(&locked, 0o000);
    if fs::read_dir(&locked).is_ok() {
        // Running as root: the mode refuses nothing, so there is nothing to test.
        eprintln!("an_unreadable_directory_is_refused: returned early, the mode is not enforced");
        return;
    }
    let result = prepare(Some(root), root);
    drop(guard);
    assert!(
        matches!(&result, Err(GitGuardError::Unreadable { path, .. }) if *path == locked),
        "{result:?}"
    );
    assert!(!git.join("hooks").exists());
}

#[cfg(unix)]
#[test]
fn a_path_that_cannot_be_created_is_reported() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    let guard = Mode::set(&git, 0o555);
    if fs::create_dir(git.join("probe")).is_ok() {
        // Running as root: the mode refuses nothing, so there is nothing to test.
        eprintln!(
            "a_path_that_cannot_be_created_is_reported: returned early, the mode is not enforced"
        );
        return;
    }
    let result = prepare(Some(root), root);
    drop(guard);
    let hooks = git.join("hooks");
    assert!(
        matches!(&result, Err(GitGuardError::Create { path, .. }) if *path == hooks),
        "{result:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_repository_path_that_is_not_utf8_is_refused() {
    use std::os::unix::ffi::OsStrExt;
    let temp = TempRoot::new();
    let root = temp.path();
    let worktree = root.join(std::ffi::OsStr::from_bytes(b"not-\xff"));
    repo(&worktree);
    let expected = GitGuardError::NotUtf8 { path: worktree };
    assert_refused(root, root, root, &expected);
    let json = serde_json::to_value(&expected).unwrap();
    assert!(json["path"].as_str().unwrap().ends_with("not-\u{fffd}"));
}

// J. The wire form.

#[test]
fn every_error_round_trips_with_its_kind_and_path() {
    let path = PathBuf::from("/work/.git/config");
    let reason = "denied".to_owned();
    let cases = [
        (
            GitGuardError::DotComponent { path: path.clone() },
            "dot-component",
        ),
        (
            GitGuardError::RelativePath { path: path.clone() },
            "relative-path",
        ),
        (
            GitGuardError::Unreadable {
                path: path.clone(),
                reason: reason.clone(),
            },
            "unreadable",
        ),
        (
            GitGuardError::SymbolicLink { path: path.clone() },
            "symbolic-link",
        ),
        (GitGuardError::HardLink { path: path.clone() }, "hard-link"),
        (
            GitGuardError::NotRegularFile { path: path.clone() },
            "not-regular-file",
        ),
        (
            GitGuardError::NotDirectory { path: path.clone() },
            "not-directory",
        ),
        (
            GitGuardError::MissingConfig { path: path.clone() },
            "missing-config",
        ),
        (
            GitGuardError::ModulesTooDeep { path: path.clone() },
            "modules-too-deep",
        ),
        (GitGuardError::NotUtf8 { path: path.clone() }, "not-utf8"),
        (
            GitGuardError::GlobCharacter { path: path.clone() },
            "glob-character",
        ),
        (
            GitGuardError::Create {
                path: path.clone(),
                reason,
            },
            "create",
        ),
    ];
    for (error, kind) in cases {
        let json = serde_json::to_value(&error).unwrap();
        assert_eq!(json["kind"], kind);
        assert_eq!(json["path"], "/work/.git/config");
        assert_eq!(
            serde_json::from_value::<GitGuardError>(json).unwrap(),
            error
        );
    }
}

// K. Glob characters.

/// The glob characters that can be in a file name: Windows allows neither `*` nor `?`.
fn glob_characters() -> &'static [char] {
    if cfg!(windows) {
        &['[', ']', '{', '}']
    } else {
        &['*', '?', '[', ']', '{', '}']
    }
}

#[test]
fn a_glob_character_in_a_repository_directory_is_refused_before_anything_is_created() {
    for character in glob_characters() {
        let temp = TempRoot::new();
        let root = temp.path();
        // Sorts first and lacks every creatable path.
        repo(&root.join("a"));
        let worktree = root.join(format!("b{character}b"));
        repo(&worktree);
        let expected = GitGuardError::GlobCharacter { path: worktree };
        assert_refused(root, root, root, &expected);
    }
}

#[test]
fn a_glob_character_in_a_submodule_name_is_refused_before_anything_is_created() {
    for character in glob_characters() {
        let temp = TempRoot::new();
        let root = temp.path();
        let module = repo(root).join("modules").join(format!("m{character}m"));
        git_dir(&module);
        let path = module.join("config");
        assert_refused(root, root, root, &GitGuardError::GlobCharacter { path });
    }
}

// L. Paths that appear between the checks and the creation.

#[test]
fn a_path_that_appeared_and_passes_the_checks_is_accepted_as_it_is() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    dir(&git.join("hooks"));
    file(&git.join("commondir"), "../other");
    file(&git.join("config.worktree"), "[core]\n");
    let before = snapshot(root);
    for missing in [
        Missing::Hooks(git.join("hooks")),
        Missing::CommonDir(git.join("commondir")),
        Missing::WorktreeConfig(git.join("config.worktree")),
    ] {
        assert_eq!(create(&missing), Ok(()), "{missing:?}");
    }
    assert_eq!(snapshot(root), before);
}

#[test]
fn a_path_that_appeared_with_the_wrong_kind_is_refused() {
    let temp = TempRoot::new();
    let root = temp.path();
    let hooks = root.join("hooks");
    file(&hooks, "");
    assert_eq!(
        create(&Missing::Hooks(hooks.clone())),
        Err(GitGuardError::NotDirectory { path: hooks })
    );
    // Windows answers an existing directory with "access denied", which is a `Create` error.
    #[cfg(unix)]
    for missing in [Missing::CommonDir, Missing::WorktreeConfig] {
        let path = root.join("directory");
        dir(&path);
        assert_eq!(
            create(&missing(path.clone())),
            Err(GitGuardError::NotRegularFile { path })
        );
    }
}

#[cfg(unix)]
#[test]
fn a_link_that_appeared_is_refused() {
    let temp = TempRoot::new();
    let root = temp.path();
    let target = root.join("outside");
    for (n, missing) in [Missing::Hooks, Missing::CommonDir, Missing::WorktreeConfig]
        .into_iter()
        .enumerate()
    {
        let path = root.join(format!("link{n}"));
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert_eq!(
            create(&missing(path.clone())),
            Err(GitGuardError::SymbolicLink { path })
        );
        assert!(!target.exists());
    }
}

/// Run two calls of [`prepare`] at once on each of `count` fresh repositories and check the plans
/// and what is there afterwards. Returns what `commondir` held right after a call returned, for
/// every return at which it was not yet complete.
fn race_two_calls(count: usize) -> Vec<String> {
    let temp = TempRoot::new();
    let mut incomplete = Vec::new();
    for n in 0..count {
        let root = temp.path().join(n.to_string());
        let git = repo(&root);
        let barrier = std::sync::Barrier::new(2);
        // Each caller reads `commondir` as soon as its own call returns, as its step would.
        let call = || {
            barrier.wait();
            let result = prepare(Some(&root), &root);
            (result, fs::read(git.join("commondir")))
        };
        let (first, second) = std::thread::scope(|scope| {
            let other = scope.spawn(call);
            (call(), other.join().unwrap())
        });
        for (result, common_dir) in [first, second] {
            assert_eq!(result.unwrap().deny_write, repository_deny(&git), "{n}");
            if !common_dir.as_ref().is_ok_and(|content| content == b".\n") {
                incomplete.push(format!("{n}: {common_dir:?}"));
            }
        }
        assert!(git.join("hooks").is_dir());
        assert_eq!(fs::read(git.join("commondir")).unwrap(), b".\n");
        assert_eq!(fs::read(git.join("config.worktree")).unwrap(), b"");
        // Removed at once: thousands of them in each of many processes fill the temp file system.
        fs::remove_dir_all(&root).unwrap();
    }
    incomplete
}

#[test]
fn two_calls_at_once_on_a_fresh_repository_both_succeed() {
    race_two_calls(200);
}

/// `commondir` is renamed into place, so a second call at the same time never accepts it while it
/// is still empty. Creating it and then writing it failed here on Linux 9 to 16 times in 20000.
#[test]
fn a_call_returns_only_once_commondir_is_complete() {
    let incomplete = race_two_calls(20_000);
    assert!(
        incomplete.is_empty(),
        "{} returns with an incomplete commondir, first: {:?}",
        incomplete.len(),
        &incomplete[..incomplete.len().min(5)]
    );
}

// M. Markers planted below `.git/modules`, and submodule names that look like markers.

#[test]
fn a_marker_planted_above_a_submodule_does_not_hide_it() {
    for (config, head, hooks) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
        (true, true, true),
    ] {
        let temp = TempRoot::new();
        let root = temp.path();
        let git = repo(root);
        let vendor = git.join("modules").join("vendor");
        let lib = vendor.join("lib");
        git_dir(&lib);
        dir(&lib.join("hooks"));
        let mut expected = repository_deny(&git);
        expected.extend(module_deny(&lib));
        assert_eq!(prepare(Some(root), root).unwrap().deny_write, expected);

        if config {
            file(&vendor.join("config"), CONFIG);
        }
        if head {
            file(&vendor.join("HEAD"), "ref: refs/heads/main\n");
        }
        if hooks {
            dir(&vendor.join("hooks"));
        }
        let mut expected = repository_deny(&git);
        if config {
            expected.extend(module_deny(&vendor));
        }
        expected.extend(module_deny(&lib));
        assert_eq!(
            prepare(Some(root), root).unwrap().deny_write,
            expected,
            "config {config}, HEAD {head}, hooks {hooks}"
        );
        assert_eq!(vendor.join("hooks").is_dir(), config || hooks);
    }
}

#[test]
fn removing_head_between_two_calls_keeps_the_protection() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    let module = git.join("modules").join("a");
    git_dir(&module);
    let mut expected = repository_deny(&git);
    expected.extend(module_deny(&module));
    assert_eq!(prepare(Some(root), root).unwrap().deny_write, expected);

    fs::remove_file(git.join("HEAD")).unwrap();
    assert_eq!(prepare(Some(root), root).unwrap().deny_write, expected);
    fs::remove_file(module.join("HEAD")).unwrap();
    assert_eq!(prepare(Some(root), root).unwrap().deny_write, expected);
}

#[test]
fn submodules_named_config_and_hooks_are_found_below_a_part_of_their_name() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    let vendor = git.join("modules").join("vendor");
    let libs = git.join("modules").join("libs");
    let named_config = vendor.join("config");
    let named_hooks = libs.join("hooks");
    git_dir(&named_config);
    git_dir(&named_hooks);
    let mut expected = repository_deny(&git);
    expected.extend(module_deny(&named_hooks));
    expected.extend(module_deny(&named_config));
    assert_eq!(prepare(Some(root), root).unwrap().deny_write, expected);
    // Neither `vendor` nor `libs` is taken for a module git directory.
    assert!(!vendor.join("hooks").exists());
    assert!(!libs.join("config").exists());
}

/// With a `config` planted in `libs`, the submodule `libs/hooks` is no longer listed on its own:
/// it is denied as a whole, as the `hooks` of `libs`.
#[test]
fn a_config_planted_above_a_submodule_named_hooks_denies_it_as_a_whole() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = repo(root);
    let libs = git.join("modules").join("libs");
    git_dir(&libs.join("hooks"));
    prepare(Some(root), root).unwrap();

    file(&libs.join("config"), CONFIG);
    let mut expected = repository_deny(&git);
    expected.extend(module_deny(&libs));
    assert_eq!(prepare(Some(root), root).unwrap().deny_write, expected);
}

#[test]
fn a_file_named_config_inside_a_module_is_protected_like_a_module_config() {
    let temp = TempRoot::new();
    let root = temp.path();
    let git = full_repo(root);
    let module = git.join("modules").join("lib");
    git_dir(&module);
    let objects = module.join("objects");
    file(&objects.join("ab").join("cdef"), "object");
    dir(&objects.join("info"));
    dir(&objects.join("pack"));
    let heads = module.join("refs").join("heads");
    file(&heads.join("main"), "0000000\n");
    let mut expected = repository_deny(&git);
    expected.extend(module_deny(&module));
    assert_eq!(prepare(Some(root), root).unwrap().deny_write, expected);

    // A branch named `config`. The accepted cost named on `find_modules`: `refs/heads` now looks
    // like a git directory, so the branch file is denied and `hooks` is created beside it.
    file(&heads.join("config"), "0000000\n");
    expected.extend(module_deny(&heads));
    assert_eq!(prepare(Some(root), root).unwrap().deny_write, expected);
    assert!(heads.join("hooks").is_dir());
    assert!(!objects.join("hooks").exists());
}

// N. Coverage below the working directory.

#[test]
fn the_scan_also_reaches_three_levels_below_a_deep_cwd() {
    let temp = TempRoot::new();
    let root = temp.path();
    let cwd = root.join("a").join("b").join("c").join("d");
    let one = cwd.join("sub");
    let three = cwd.join("x").join("y").join("z");
    let four = three.join("w");
    for worktree in [&one, &three, &four] {
        repo(worktree);
    }
    assert_eq!(repositories(Some(root), &cwd), [one, three]);
    assert!(!four.join(".git").join("hooks").exists());
}

#[test]
fn a_repository_in_reach_of_both_the_root_and_cwd_appears_once() {
    let temp = TempRoot::new();
    let root = temp.path();
    let cwd = root.join("a");
    let worktree = cwd.join("sub");
    let git = repo(&worktree);
    let plan = prepare(Some(root), &cwd).unwrap();
    assert_eq!(plan.repositories, [worktree]);
    assert_eq!(plan.deny_write, repository_deny(&git));
}

// O. `.` and `..` components.

/// `prepare` refuses `dotted`, naming it as it was given, and creates nothing under `root`.
fn assert_dot_refused(root: &Path, workspace: Option<&Path>, cwd: &Path, dotted: &Path) {
    let before = snapshot(root);
    let error = prepare(workspace, cwd).unwrap_err();
    assert_eq!(
        error,
        GitGuardError::DotComponent {
            path: dotted.into()
        }
    );
    // Path equality drops a `.` in the middle, so the text is compared too.
    let json = serde_json::to_value(&error).unwrap();
    assert_eq!(json["kind"], "dot-component");
    assert_eq!(json["path"], dotted.to_str().unwrap());
    assert_eq!(snapshot(root), before);
}

#[test]
fn a_cwd_or_workspace_with_a_dot_component_is_refused() {
    let temp = TempRoot::new();
    let root = temp.path();
    repo(root);
    dir(&root.join("a").join("b"));
    for cwd in [
        root.join("a").join("..").join("a"),
        root.join("a").join("b").join(".."),
        root.join("a").join(".").join("b"),
    ] {
        assert_dot_refused(root, Some(root), &cwd, &cwd);
        assert_dot_refused(root, None, &cwd, &cwd);
    }
    let workspace = root.join("a").join("..");
    assert_dot_refused(root, Some(&workspace), root, &workspace);
}

// P. Ownership of unreadable directories.

#[cfg(unix)]
#[test]
fn only_a_directory_known_to_belong_to_another_user_counts_as_foreign() {
    use std::os::unix::fs::MetadataExt;
    let temp = TempRoot::new();
    assert!(!owned_by_another(temp.path()));
    assert!(!owned_by_another(&temp.path().join("missing")));
    // `/` is only read. It is foreign unless the test runs as its owner, root.
    let me = rustix::process::geteuid().as_raw();
    let owner = fs::symlink_metadata("/").unwrap().uid();
    assert_eq!(owned_by_another(Path::new("/")), owner != me);
}
