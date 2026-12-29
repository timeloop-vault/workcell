//! Container mode's token copy and the token-state record. The owners are seen through the `Chown`
//! seam, so no test needs root.

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use workcell_live_host::Claim;
use workcell_live_host::paths::Host;
use workcell_live_host::secrets::{CI_START, FORGE_API, FORGE_BASIC, Owners, Token, TokenState};
use workcell_live_host::settings::{Bed, Settings};
use workcell_live_host::teardown::Outcome;
use workcell_live_host::token_copy::{clear_state, make, read_state, remove, write_state};
use workcell_live_host::work::WorkDir;
use workcell_testkit::TempDir;

const KEY: &str = "sk-test-not-a-real-key";
const PLACEHOLDER: &[u8] = b"workcell-placeholder-not-a-secret";

fn mode_of(path: &Path) -> u32 {
    path.symlink_metadata().unwrap().mode() & 0o7777
}

fn names(dir: &Path) -> Vec<String> {
    let mut all: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    all.sort();
    all
}

struct Fixture {
    tmp: TempDir,
    work: WorkDir,
    /// `<work>/secret`
    tree: PathBuf,
    record: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new("live-host-token-copy");
        fs::set_permissions(tmp.path(), Permissions::from_mode(0o755)).unwrap();
        let host = Host {
            root_uid: tmp.path().metadata().unwrap().uid(),
            trust_root: tmp.path().to_path_buf(),
            ..Host::real()
        };
        let path = tmp.path().join("work");
        let work = WorkDir::prepare(&host, Bed::Container, &path).unwrap();
        Self {
            tmp,
            work,
            tree: path.join("secret"),
            record: path.join("token-state"),
        }
    }

    /// The token of claude mode, with a token file or without one.
    fn token(&self, with_file: bool) -> Token {
        let file = self.tmp.path().join(if with_file { "key" } else { "none" });
        if with_file {
            fs::write(&file, format!("{KEY}\r\n")).unwrap();
            fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        }
        let env = [
            ("HOME", OsString::from("/home/user")),
            ("WORKCELL_E2E_TOKEN_FILE", file.into_os_string()),
        ];
        let get = |name: &str| env.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone());
        let settings = Settings::read(Bed::Container, &Host::real(), get)
            .ok()
            .unwrap();
        let host = Host {
            root_uid: self.tmp.path().metadata().unwrap().uid(),
            ..Host::real()
        };
        let owners = Owners::new(&host, |_| None).ok().unwrap();
        Token::read(&settings, &owners).ok().unwrap()
    }

    fn claimed(&self) -> Claim<WorkDir> {
        let host = Host {
            root_uid: self.tmp.path().metadata().unwrap().uid(),
            trust_root: self.tmp.path().to_path_buf(),
            ..Host::real()
        };
        Claim::<WorkDir>::Ours(WorkDir::prepare(&host, Bed::Container, self.work.path()).unwrap())
    }

    fn make(&self, with_file: bool) -> PathBuf {
        let token = self.token(with_file);
        make(&self.work, &token, &mut |_, _, _| Ok(())).unwrap()
    }
}

#[test]
fn make_leaves_the_layout_and_gives_only_the_three_files_to_the_gateway() {
    for (with_file, content, state) in [
        (true, KEY.as_bytes(), TokenState::Real),
        (false, PLACEHOLDER, TokenState::Placeholder),
    ] {
        let f = Fixture::new();
        let token = f.token(with_file);
        let mut given = Vec::new();
        let inner = make(&f.work, &token, &mut |path, uid, gid| {
            // Closed before the owner changes, and no record yet.
            assert_eq!(mode_of(path), 0o400);
            assert_eq!(mode_of(&f.tree), 0o700);
            assert!(!f.record.exists());
            given.push((path.to_path_buf(), uid, gid));
            Ok(())
        })
        .unwrap();
        assert_eq!(inner, f.tree.join("wce2e"));
        let (file, forge) = (inner.join("token"), inner.join("forge-basic"));
        let api = inner.join("forge-api");
        let ci = inner.join("ci-start");
        assert_eq!(
            given,
            [
                (file.clone(), 1001, 1001),
                (forge.clone(), 1001, 1001),
                (api.clone(), 1001, 1001),
                (ci.clone(), 1001, 1001)
            ]
        );
        assert_eq!(names(&f.tree), ["wce2e"]);
        assert_eq!(
            names(&inner),
            ["ci-start", "forge-api", "forge-basic", "token"]
        );
        assert_eq!((mode_of(&f.tree), mode_of(&inner)), (0o700, 0o755));
        assert_eq!((mode_of(&file), mode_of(&forge)), (0o400, 0o400));
        assert_eq!((mode_of(&api), mode_of(&ci)), (0o400, 0o400));
        assert_eq!(fs::read(&file).unwrap(), content);
        assert_eq!(fs::read(&forge).unwrap(), FORGE_BASIC.as_bytes());
        assert_eq!(fs::read(&api).unwrap(), FORGE_API.as_bytes());
        assert_eq!(fs::read(&ci).unwrap(), CI_START.as_bytes());
        let line = format!("{}\n", state.as_str());
        assert_eq!(fs::read_to_string(&f.record).unwrap(), line);
        assert_eq!(read_state(&f.work), Some(state));
    }
}

#[test]
fn a_second_make_replaces_the_copy_and_follows_no_link() {
    let f = Fixture::new();
    let inner = f.make(true);
    let outside = f.tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep"), "kept").unwrap();
    fs::write(f.tree.join("stray"), "").unwrap();
    symlink(&outside, f.tree.join("link")).unwrap();
    symlink(&outside, inner.join("link")).unwrap();

    let inner = f.make(false);
    assert_eq!(names(&f.tree), ["wce2e"]);
    assert_eq!(
        names(&inner),
        ["ci-start", "forge-api", "forge-basic", "token"]
    );
    assert_eq!(fs::read(inner.join("token")).unwrap(), PLACEHOLDER);
    assert_eq!(read_state(&f.work), Some(TokenState::Placeholder));
    assert_eq!(fs::read_to_string(outside.join("keep")).unwrap(), "kept");
}

#[test]
fn a_failed_chown_leaves_no_record_and_is_recovered_from() {
    for failing in [1, 2, 3, 4] {
        for by_make in [true, false] {
            let f = Fixture::new();
            f.make(false);
            let token = f.token(true);
            let mut calls = 0;
            let error = make(&f.work, &token, &mut |_, _, _| {
                calls += 1;
                if calls == failing {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
            assert_eq!(calls, failing);
            assert!(!error.to_string().contains(KEY), "{error}");
            assert!(!format!("{error:?}").contains(KEY), "{error:?}");
            // The record of the older copy is gone too.
            assert!(!f.record.exists());
            if by_make {
                let inner = f.make(true);
                assert_eq!(fs::read(inner.join("token")).unwrap(), KEY.as_bytes());
                assert_eq!(read_state(&f.work), Some(TokenState::Real));
            } else {
                let got = remove(&f.claimed(), f.work.path());
                assert!(matches!(got, Outcome::Done(_)), "{got:?}");
                assert!(!f.tree.exists());
            }
        }
    }
}

#[test]
fn remove_answers_each_claim() {
    let f = Fixture::new();
    f.make(true);
    for (claim, expected) in [
        (Claim::Absent, "Nothing"),
        (Claim::Unknown("why".into()), "Failed"),
    ] {
        let got = format!("{:?}", remove(&claim, f.work.path()));
        assert!(got.starts_with(expected), "{got}");
        assert!(f.tree.exists() && f.record.exists());
    }
    let done = remove(&f.claimed(), f.work.path());
    assert!(matches!(done, Outcome::Done(_)), "{done:?}");
    assert!(!format!("{done:?}").contains(KEY), "{done:?}");
    assert!(!f.tree.exists() && !f.record.exists());
    let again = remove(&f.claimed(), f.work.path());
    assert!(matches!(again, Outcome::Nothing(_)), "{again:?}");

    // A record alone is removed too.
    write_state(&f.work, TokenState::Real).unwrap();
    let got = remove(&f.claimed(), f.work.path());
    assert!(matches!(got, Outcome::Done(_)), "{got:?}");
    assert!(!f.record.exists());
}

#[test]
fn remove_in_a_foreign_work_dir_fails_only_if_a_copy_may_be_there() {
    let f = Fixture::new();
    let foreign = Claim::Foreign("why".into());
    let got = remove(&foreign, f.work.path());
    assert!(matches!(got, Outcome::LeftAlone(_)), "{got:?}");

    f.make(true);
    // The second path cannot be looked into, as its parent is a file.
    for dir in [f.work.path().to_path_buf(), f.record.clone()] {
        let got = remove(&foreign, &dir);
        let Outcome::Failed(why) = got else {
            panic!("{got:?}");
        };
        let loud = format!(
            "why; COULD NOT REMOVE THE TOKEN COPY {}; remove it by hand",
            dir.join("secret").display()
        );
        assert_eq!(why, loud);
    }
    assert!(f.tree.exists() && f.record.exists());
}

#[test]
fn the_state_record_is_written_read_and_cleared() {
    let f = Fixture::new();
    assert_eq!(read_state(&f.work), None);
    clear_state(&f.work).unwrap();
    for state in [TokenState::Real, TokenState::Placeholder] {
        write_state(&f.work, state).unwrap();
        assert_eq!(read_state(&f.work), Some(state));
    }
    for (text, state) in [
        ("real\r\n", Some(TokenState::Real)),
        ("", None),
        ("real placeholder\n", None),
    ] {
        fs::write(&f.record, text).unwrap();
        assert_eq!(read_state(&f.work), state, "{text:?}");
    }
    clear_state(&f.work).unwrap();
    assert!(!f.record.exists());
    // A record that cannot be read says nothing.
    fs::create_dir(&f.record).unwrap();
    assert_eq!(read_state(&f.work), None);
}
