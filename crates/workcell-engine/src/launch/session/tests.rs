use super::*;
use crate::acp::{ClaudeCode, Harness, Opencode};
use crate::launch::env::{owned_env, session_env};
#[cfg(not(unix))]
use crate::launch::testing::USER;
use crate::launch::testing::{CANARY, TempRoot, lookup, srt};

/// Every file under `dir`, as (path, contents).
fn all_files(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all_files(&path, out);
        } else {
            let text = fs::read_to_string(&path).unwrap();
            out.push((path, text));
        }
    }
}

#[test]
fn locate_lays_out_the_session_directory() {
    let root = Path::new("sessions");
    let dir = SessionDir::locate(root, "run-1.a_b", "coder").unwrap();
    let base = root.join("run-1.a_b").join("coder");
    assert_eq!(dir.root, base);
    assert_eq!(dir.home, base.join("home"));
    assert_eq!(dir.tmp, base.join("tmp"));
    assert_eq!(dir.srt_settings, base.join("srt-settings.json"));
}

#[test]
fn locate_refuses_unsafe_names() {
    let root = Path::new("sessions");
    for bad in [
        "", ".", "..", "a/b", "a\\b", "a b", "é", "a:b", "../x", "a\0", "a.", "run.",
    ] {
        assert!(
            matches!(
                SessionDir::locate(root, bad, "coder"),
                Err(SessionError::UnsafeName {
                    kind: NameKind::RunId,
                    ..
                })
            ),
            "run id {bad:?}"
        );
        assert!(
            matches!(
                SessionDir::locate(root, "run", bad),
                Err(SessionError::UnsafeName {
                    kind: NameKind::Agent,
                    ..
                })
            ),
            "agent {bad:?}"
        );
    }
}

#[test]
fn prepare_creates_the_tree_and_writes_the_claude_settings() {
    let tmp = TempRoot::new("prepare");
    let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
    let files = ClaudeCode::new().session_files();
    dir.prepare(&files).unwrap();
    assert!(dir.home.is_dir() && dir.tmp.is_dir());
    let written = fs::read_to_string(dir.home.join(".claude").join("settings.json")).unwrap();
    assert_eq!(written, files[0].contents);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for d in [&dir.root, &dir.home, &dir.tmp] {
            assert_eq!(fs::metadata(d).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }
}

#[test]
fn prepare_is_idempotent_and_overwrites_a_changed_file() {
    let tmp = TempRoot::new("idem");
    let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
    let files = ClaudeCode::new().session_files();
    dir.prepare(&files).unwrap();
    let target = dir.home.join(".claude").join("settings.json");
    fs::write(&target, "changed").unwrap();
    fs::write(dir.home.join("history"), "kept").unwrap();
    dir.prepare(&files).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), files[0].contents);
    assert_eq!(
        fs::read_to_string(dir.home.join("history")).unwrap(),
        "kept"
    );
}

#[test]
fn prepare_with_no_files_still_creates_the_directories() {
    let tmp = TempRoot::new("nofiles");
    let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
    dir.prepare(&Opencode::new().session_files()).unwrap();
    assert!(dir.home.is_dir() && dir.tmp.is_dir());
}

#[test]
fn a_refused_file_path_writes_nothing() {
    let tmp = TempRoot::new("refuse");
    let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
    let good = SessionFile {
        path: "ok.txt".to_owned(),
        contents: "x".to_owned(),
    };
    let bads = [
        "",
        "/abs",
        "C:/abs",
        "../escape",
        "a/../b",
        "./a",
        "a/./b",
        "a\\b",
        "a//b",
        "a/",
        "a:b",
        ".claude/x:stream",
    ];
    for bad in bads {
        let files = [
            good.clone(),
            SessionFile {
                path: bad.to_owned(),
                contents: "y".to_owned(),
            },
        ];
        assert!(
            matches!(
                dir.prepare(&files),
                Err(SessionError::UnsafeName {
                    kind: NameKind::FilePath,
                    ..
                })
            ),
            "path {bad:?}"
        );
        assert!(!tmp.0.join("run").exists(), "path {bad:?} wrote something");
    }
}

#[test]
fn write_agent_srt_settings_writes_for_srt_and_skips_none() {
    let tmp = TempRoot::new("srtfile");
    let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
    dir.prepare(&[]).unwrap();
    dir.write_agent_srt_settings(&SandboxConfig::None {}, Path::new("work"), None, &[], None)
        .unwrap();
    assert!(!dir.srt_settings.exists());
    dir.write_agent_srt_settings(
        &srt(&["example.com"], &[]),
        Path::new("work"),
        None,
        &[],
        None,
    )
    .unwrap();
    let text = fs::read_to_string(&dir.srt_settings).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["network"]["allowedDomains"][0], "example.com");
    assert_eq!(
        value["filesystem"]["allowWrite"].as_array().unwrap().len(),
        3
    );
}

#[test]
fn only_agent_step_settings_get_the_model_listener() {
    let tmp = TempRoot::new("model-port");
    let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
    dir.prepare(&[]).unwrap();
    let listed = ["registry.example.com", "model-proxy.workcell.internal"];
    let allowed = || {
        let text = fs::read_to_string(&dir.srt_settings).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["network"]["allowedDomains"].clone()
    };
    for (port, want_agent) in [
        (Some(4000), vec![listed[0], listed[1], "127.0.0.1:4000"]),
        (None, listed.to_vec()),
    ] {
        let mut sandbox = srt(&listed, &[]);
        if let SandboxConfig::Srt {
            model_loopback_port,
            ..
        } = &mut sandbox
        {
            *model_loopback_port = port;
        }
        dir.write_agent_srt_settings(&sandbox, Path::new("work"), None, &[], None)
            .unwrap();
        assert_eq!(allowed(), serde_json::json!(want_agent), "{port:?}");
        // What command steps call.
        dir.write_srt_settings_with(&sandbox, Path::new("work"), None, None)
            .unwrap();
        assert_eq!(allowed(), serde_json::json!(listed), "{port:?}");
    }
}

fn srt_with_model_port(port: Option<u16>) -> SandboxConfig {
    let mut sandbox = srt(&["example.com"], &["/run/secrets"]);
    if let SandboxConfig::Srt {
        model_loopback_port,
        ..
    } = &mut sandbox
    {
        *model_loopback_port = port;
    }
    sandbox
}

#[test]
fn agent_srt_settings_json_is_what_the_executor_writes() {
    let tmp = TempRoot::new("public-settings");
    let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
    dir.prepare(&[]).unwrap();
    let cwd = tmp.0.join("work");
    let start = tmp.0.join("start");
    let denied = [cwd.join(".git"), cwd.join("sub")];
    for port in [None, Some(4000)] {
        let sandbox = srt_with_model_port(port);
        for start in [None, Some(start.as_path())] {
            for deny_write in [&[][..], &denied[..]] {
                let public = agent_srt_settings_json(&sandbox, &cwd, &dir, start, deny_write);
                dir.write_agent_srt_settings(&sandbox, &cwd, start, deny_write, None)
                    .unwrap();
                assert_eq!(
                    fs::read(&dir.srt_settings).unwrap(),
                    public.unwrap().into_bytes(),
                    "{port:?} {start:?} {deny_write:?}"
                );
            }
        }
    }
}

#[test]
fn no_canary_reaches_a_file_or_the_environment() {
    let tmp = TempRoot::new("canary");
    let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
    let harness = ClaudeCode::new();
    dir.prepare(&harness.session_files()).unwrap();
    dir.write_agent_srt_settings(
        &srt(&["example.com"], &["/run/secrets"]),
        Path::new("work"),
        None,
        &[],
        None,
    )
    .unwrap();
    let owned = owned_env(&dir, &harness).unwrap();
    let env = session_env(&harness.launch(), &owned, lookup);
    assert!(!env.vars.values().any(|v| v.contains(CANARY)));
    let mut files = Vec::new();
    all_files(&tmp.0, &mut files);
    assert!(files.len() >= 2);
    for (path, text) in files {
        assert!(!text.contains(CANARY), "{}", path.display());
    }
}

#[test]
fn prepare_creates_the_run_marker() {
    let tmp = TempRoot::new("marker");
    let dir = SessionDir::locate(&tmp.0, "run", "coder").unwrap();
    dir.prepare(&[]).unwrap();
    assert!(tmp.0.join("run").join(RUN_MARKER).is_file());
    dir.prepare(&[]).unwrap();
}

#[cfg(not(unix))]
#[test]
fn prepare_as_with_a_user_is_unsupported_and_creates_nothing() {
    let tmp = TempRoot::new("nounix");
    let sessions = tmp.0.join("s");
    let dir = SessionDir::locate(&sessions, "run", "coder").unwrap();
    assert!(matches!(
        dir.prepare_as(&[], Some(USER)),
        Err(SessionError::HarnessUserUnsupported)
    ));
    assert!(matches!(
        dir.write_agent_srt_settings(&srt(&[], &[]), Path::new("work"), None, &[], Some(USER)),
        Err(SessionError::HarnessUserUnsupported)
    ));
    assert!(!sessions.exists());
}

#[cfg(unix)]
mod harness_user {
    use super::*;
    use crate::launch::testing::{nested_file, own_gid, user_with};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    fn gid_of(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().gid()
    }

    #[test]
    fn prepare_as_and_write_agent_srt_settings_set_modes_and_group() {
        let tmp = TempRoot::new("hu-modes");
        let gid = own_gid(&tmp);
        let user = user_with(gid);
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        dir.prepare_as(&nested_file(), Some(user)).unwrap();
        dir.write_agent_srt_settings(
            &srt(&["example.com"], &[]),
            Path::new("work"),
            None,
            &[],
            Some(user),
        )
        .unwrap();
        let run_dir = dir.root.parent().unwrap();
        let checks: Vec<(PathBuf, u32)> = vec![
            (run_dir.to_path_buf(), 0o750),
            (dir.root.clone(), 0o750),
            (dir.home.clone(), 0o2770),
            (dir.tmp.clone(), 0o2770),
            (dir.home.join(".config"), 0o2770),
            (dir.home.join(".config/app"), 0o2770),
            (dir.home.join(".config/app/settings.json"), 0o660),
            (dir.srt_settings.clone(), 0o640),
        ];
        for (path, want) in checks {
            assert_eq!(mode(&path), want, "mode of {}", path.display());
            assert_eq!(gid_of(&path), gid, "gid of {}", path.display());
        }
        assert_eq!(
            fs::read_to_string(dir.home.join(".config/app/settings.json")).unwrap(),
            "inside"
        );
    }

    #[test]
    fn prepare_as_again_fixes_wrong_modes() {
        let tmp = TempRoot::new("hu-fix");
        let gid = own_gid(&tmp);
        let user = user_with(gid);
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        dir.prepare_as(&nested_file(), Some(user)).unwrap();
        let run_dir = dir.root.parent().unwrap().to_path_buf();
        let file = dir.home.join(".config/app/settings.json");
        let paths = [
            run_dir.clone(),
            dir.root.clone(),
            dir.home.clone(),
            dir.tmp.clone(),
            dir.home.join(".config"),
            file.clone(),
        ];
        for p in &paths {
            fs::set_permissions(p, fs::Permissions::from_mode(0o777)).unwrap();
        }
        dir.prepare_as(&nested_file(), Some(user)).unwrap();
        assert_eq!(mode(&run_dir), 0o750);
        assert_eq!(mode(&dir.root), 0o750);
        assert_eq!(mode(&dir.home), 0o2770);
        assert_eq!(mode(&dir.tmp), 0o2770);
        assert_eq!(mode(&dir.home.join(".config")), 0o2770);
        assert_eq!(mode(&file), 0o660);
    }

    #[test]
    fn prepare_as_none_keeps_owner_only_modes() {
        let tmp = TempRoot::new("hu-none");
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        dir.prepare_as(&nested_file(), None).unwrap();
        let run_dir = dir.root.parent().unwrap();
        for p in [
            run_dir,
            &dir.root,
            &dir.home,
            &dir.tmp,
            &dir.home.join(".config"),
        ] {
            assert_eq!(mode(p), 0o700, "{}", p.display());
        }
    }

    /// A gid the process is not a member of, or `None` when it runs as root.
    fn foreign_gid() -> Option<u32> {
        let status = fs::read_to_string("/proc/self/status").ok()?;
        let field = |name: &str| -> Vec<u32> {
            status
                .lines()
                .find_map(|l| l.strip_prefix(name))
                .map_or_else(Vec::new, |v| {
                    v.split_whitespace()
                        .filter_map(|n| n.parse().ok())
                        .collect()
                })
        };
        if field("Uid:").contains(&0) {
            return None;
        }
        let mut known = field("Groups:");
        known.extend(field("Gid:"));
        (54321..=u32::MAX).find(|g| !known.contains(g))
    }

    #[test]
    fn a_gid_the_process_is_not_in_gives_group_chown() {
        let Some(gid) = foreign_gid() else {
            eprintln!("skipped: running as uid 0 (or no /proc), a group change cannot fail");
            return;
        };
        let tmp = TempRoot::new("hu-foreign");
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        match dir.prepare_as(&[], Some(user_with(gid))) {
            Err(SessionError::GroupChown { gid: got, .. }) => assert_eq!(got, gid),
            other => panic!("expected GroupChown, got {other:?}"),
        }
    }

    #[test]
    fn a_symlinked_home_is_refused_and_its_target_is_untouched() {
        let tmp = TempRoot::new("hu-linkhome");
        let gid = own_gid(&tmp);
        let outside = tmp.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
        let (m, g) = (mode(&outside), gid_of(&outside));
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        fs::create_dir_all(&dir.root).unwrap();
        symlink(&outside, &dir.home).unwrap();
        assert!(matches!(
            dir.prepare_as(&nested_file(), Some(user_with(gid))),
            Err(SessionError::NotADirectory { .. })
        ));
        assert_eq!((mode(&outside), gid_of(&outside)), (m, g));
        assert!(
            fs::symlink_metadata(&dir.home)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!outside.join(".config").exists());
    }

    #[test]
    fn a_symlinked_intermediate_directory_is_replaced_and_its_target_is_untouched() {
        let tmp = TempRoot::new("hu-linkmid");
        let gid = own_gid(&tmp);
        let outside = tmp.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
        let (m, g) = (mode(&outside), gid_of(&outside));
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        dir.prepare_as(&[], Some(user_with(gid))).unwrap();
        symlink(&outside, dir.home.join(".config")).unwrap();
        dir.prepare_as(&nested_file(), Some(user_with(gid)))
            .unwrap();
        let config = dir.home.join(".config");
        let meta = fs::symlink_metadata(&config).unwrap();
        assert!(meta.is_dir() && !meta.file_type().is_symlink());
        assert_eq!(mode(&config), 0o2770);
        assert_eq!((mode(&outside), gid_of(&outside)), (m, g));
        assert!(!outside.join("app").exists());
    }
}

#[cfg(unix)]
mod symlinks {
    use super::*;
    use crate::launch::testing::outside;
    use std::os::unix::fs::symlink;

    fn claude_file() -> Vec<SessionFile> {
        vec![SessionFile {
            path: ".claude/settings.json".to_owned(),
            contents: "inside".to_owned(),
        }]
    }

    #[test]
    fn a_symlinked_directory_component_is_replaced() {
        let tmp = TempRoot::new("linkdir");
        let outside = outside(&tmp);
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        dir.prepare(&[]).unwrap();
        symlink(&outside, dir.home.join(".claude")).unwrap();
        dir.prepare(&claude_file()).unwrap();
        let meta = fs::symlink_metadata(dir.home.join(".claude")).unwrap();
        assert!(meta.is_dir() && !meta.file_type().is_symlink());
        assert_eq!(
            fs::read_to_string(dir.home.join(".claude/settings.json")).unwrap(),
            "inside"
        );
        assert_eq!(
            fs::read_to_string(outside.join("settings.json")).unwrap(),
            "outside"
        );
    }

    #[test]
    fn a_symlinked_file_is_replaced() {
        let tmp = TempRoot::new("linkfile");
        let outside = outside(&tmp);
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        dir.prepare(&claude_file()).unwrap();
        let target = dir.home.join(".claude/settings.json");
        fs::remove_file(&target).unwrap();
        symlink(outside.join("settings.json"), &target).unwrap();
        dir.prepare(&claude_file()).unwrap();
        assert!(
            !fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "inside");
        assert_eq!(
            fs::read_to_string(outside.join("settings.json")).unwrap(),
            "outside"
        );
    }

    #[test]
    fn a_symlinked_srt_settings_file_is_replaced() {
        let tmp = TempRoot::new("linksrt");
        let outside = outside(&tmp);
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        dir.prepare(&[]).unwrap();
        symlink(outside.join("settings.json"), &dir.srt_settings).unwrap();
        dir.write_agent_srt_settings(
            &srt(&["example.com"], &[]),
            Path::new("work"),
            None,
            &[],
            None,
        )
        .unwrap();
        assert!(
            !fs::symlink_metadata(&dir.srt_settings)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let text = fs::read_to_string(&dir.srt_settings).unwrap();
        assert!(text.contains("example.com"));
        assert_eq!(
            fs::read_to_string(outside.join("settings.json")).unwrap(),
            "outside"
        );
    }

    #[test]
    fn a_symlinked_home_or_tmp_is_refused() {
        for name in ["home", "tmp"] {
            let tmp = TempRoot::new("linkhome");
            let outside = outside(&tmp);
            let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
            fs::create_dir_all(&dir.root).unwrap();
            symlink(&outside, dir.root.join(name)).unwrap();
            assert!(
                matches!(
                    dir.prepare(&claude_file()),
                    Err(SessionError::NotADirectory { .. })
                ),
                "{name}"
            );
            assert!(!outside.join(".claude").exists());
        }
    }
}

#[cfg(unix)]
mod open_entry {
    use super::*;
    use crate::launch::testing::{TempRoot, hard_linked_file, linked_dir, mkfifo, mode, own_gid};
    use std::os::unix::fs::{MetadataExt, symlink};

    #[test]
    fn a_fifo_in_a_placed_file_path_is_replaced_without_blocking() {
        let tmp = TempRoot::new("oe-fifo-place");
        let gid = own_gid(&tmp);
        let user = HarnessUser { uid: 4242, gid };
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        dir.prepare_as(&[], Some(user)).unwrap();
        let target = dir.home.join("settings.json");
        if mkfifo(&target).is_none() {
            return;
        }
        let files = [SessionFile {
            path: "settings.json".to_owned(),
            contents: "inside".to_owned(),
        }];
        // A blocking open would hang here, and `cargo test` names the hanging test.
        dir.prepare_as(&files, Some(user)).unwrap();
        assert!(fs::metadata(&target).unwrap().is_file());
        assert_eq!(mode(&target), 0o660);
    }

    #[test]
    fn a_symlink_in_the_session_tree_leaves_its_target_alone_with_and_without_a_user() {
        let tmp = TempRoot::new("oe-tree");
        let gid = own_gid(&tmp);
        let (target, _link) = linked_dir(&tmp);
        let before = (mode(&target), fs::metadata(&target).unwrap().gid());
        for (n, user) in [None, Some(HarnessUser { uid: 4242, gid })]
            .into_iter()
            .enumerate()
        {
            let dir = SessionDir::locate(&tmp.0.join("s"), &format!("run{n}"), "coder").unwrap();
            dir.prepare_as(&[], user).unwrap();
            let slot = dir.home.join("slot");
            symlink(&target, &slot).unwrap();
            let files = [SessionFile {
                path: "slot/settings.json".to_owned(),
                contents: "inside".to_owned(),
            }];
            dir.prepare_as(&files, user).unwrap();
            assert!(fs::symlink_metadata(&slot).unwrap().is_dir());
            assert!(!target.join("settings.json").exists());
            assert_eq!(
                (mode(&target), fs::metadata(&target).unwrap().gid()),
                before
            );
        }
    }

    #[test]
    fn a_hard_linked_file_in_a_placed_path_is_replaced_not_written_through() {
        let tmp = TempRoot::new("oe-hardlink-place");
        let gid = own_gid(&tmp);
        let user = HarnessUser { uid: 4242, gid };
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        dir.prepare_as(&[], Some(user)).unwrap();
        let (original, _alias) = hard_linked_file(&tmp);
        let target = dir.home.join("settings.json");
        fs::hard_link(&original, &target).unwrap();
        let files = [SessionFile {
            path: "settings.json".to_owned(),
            contents: "inside".to_owned(),
        }];
        dir.prepare_as(&files, Some(user)).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "inside");
        assert_eq!(mode(&target), 0o660);
        assert_eq!(fs::metadata(&target).unwrap().gid(), gid);
        assert_eq!(fs::metadata(&target).unwrap().nlink(), 1);
        // The other links keep their content and mode.
        assert_eq!(fs::read_to_string(&original).unwrap(), "outside");
        assert_eq!(mode(&original), 0o644);
    }

    #[test]
    fn the_srt_settings_file_is_created_with_group_and_mode_and_replaces_an_entry() {
        let tmp = TempRoot::new("oe-srt");
        let gid = own_gid(&tmp);
        let user = HarnessUser { uid: 4242, gid };
        let dir = SessionDir::locate(&tmp.0.join("s"), "run", "coder").unwrap();
        dir.prepare_as(&[], Some(user)).unwrap();
        // A pre-existing hard link to an outside file sits where the settings go.
        let (original, _alias) = hard_linked_file(&tmp);
        fs::hard_link(&original, &dir.srt_settings).unwrap();
        dir.write_agent_srt_settings(
            &srt(&["example.com"], &[]),
            Path::new("work"),
            None,
            &[],
            Some(user),
        )
        .unwrap();
        assert!(
            fs::read_to_string(&dir.srt_settings)
                .unwrap()
                .contains("example.com")
        );
        assert_eq!(mode(&dir.srt_settings), 0o640);
        assert_eq!(fs::metadata(&dir.srt_settings).unwrap().gid(), gid);
        assert_eq!(fs::metadata(&dir.srt_settings).unwrap().nlink(), 1);
        assert_eq!(fs::read_to_string(&original).unwrap(), "outside");
        assert_eq!(mode(&original), 0o644);
    }
}
