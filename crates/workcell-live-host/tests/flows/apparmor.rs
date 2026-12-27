//! The shared `AppArmor` profile: whose the load is, and what `up`, `down` and `purge` do with it.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use workcell_live_host::Claim;
use workcell_live_host::apparmor::{AaError, AppArmor};
use workcell_live_host::runner::RunError;
use workcell_live_host::settings::Bed::{self, Container, Pod};
use workcell_live_host::teardown::Outcome;

use crate::aa_kernel::{Fault, Hash, NAME, SOURCE, World, chmod, names};

type Change = fn(&mut World);

const OTHER: &str = "workcell-srt-x";

/// What a first load leaves, for the container mode.
const OWNED: [&str; 4] = ["load", "loaded-by-bed", "profile", "user-container"];

macro_rules! text_of {
    ($name:ident, $variant:ident) => {
        #[track_caller]
        fn $name(outcome: Outcome) -> String {
            match outcome {
                Outcome::$variant(text) => text,
                other => panic!("expected {}, got {other:?}", stringify!($variant)),
            }
        }
    };
}

text_of!(done, Done);
text_of!(nothing, Nothing);
text_of!(left, LeftAlone);
text_of!(failed, Failed);

#[track_caller]
fn foreign(world: &World, name: &str, part: &str) {
    match world.claim(name) {
        Claim::Foreign(why) => assert!(why.contains(part), "{why}"),
        other => panic!("expected Foreign, got {other:?}"),
    }
}

/// `up` must refuse the load as not the bed's, run nothing and say both ways out.
#[track_caller]
fn refused(world: &mut World, part: &str) {
    let error = world.acquire(Container, NAME, false).unwrap_err();
    assert!(matches!(error, AaError::NotOurs { .. }), "{error}");
    let text = error.to_string();
    for want in [part, "WORKCELL_E2E_AA_NAME=", "WORKCELL_E2E_AA_REPLACE=1"] {
        assert!(text.contains(want), "{text}");
    }
    assert_eq!(world.ran().len(), 0);
}

#[test]
fn first_load_is_recorded_and_released() {
    let mut w = World::new();
    fs::write(&w.source, SOURCE.replace('\n', "\r\n")).unwrap();
    nothing(w.down(Container, NAME));
    assert!(matches!(w.claim(NAME), Claim::Absent));
    let out = w.up(Container, NAME);
    assert_eq!(out, "workcell-srt loaded\n");
    let file = w.record(NAME, "profile");
    let line = format!("apparmor_parser -r {}", file.display());
    assert_eq!(w.kernel.calls, [line]);
    assert_eq!(w.records(NAME), OWNED);
    let dir = &w.kernel.dirs(NAME)[0];
    let hash = fs::read_to_string(dir.join("sha256")).unwrap();
    let load = format!("workcell-srt.1 {} \n", hash.trim_end());
    let records = w.snapshot(NAME);
    assert_eq!(records["load"], load);
    assert_eq!(records["loaded-by-bed"], "");
    assert_eq!(records["user-container"], "");
    assert_eq!(records["profile"], SOURCE);
    assert!(matches!(w.claim(NAME), Claim::Ours(_)));
    w.ran();
    assert_eq!(done(w.down(Container, NAME)), "unloaded workcell-srt");
    assert_eq!(w.ran(), ["-R"]);
    assert!(!w.kernel.loaded(NAME));
    assert_eq!(w.records(NAME), ["profile"]);
    left(w.down(Container, NAME));

    // Unloaded by hand: the records go, and no command runs.
    w.up(Container, NAME);
    w.ran();
    w.kernel.unload(NAME);
    assert!(nothing(w.down(Container, NAME)).contains("is not loaded"));
    assert_eq!(w.ran().len(), 0);
    assert_eq!(w.records(NAME), ["profile"]);
}

#[test]
fn the_last_of_both_modes_unloads() {
    for (first, second) in [(Pod, Container), (Container, Pod)] {
        for order in [[first, second], [second, first]] {
            let mut w = World::new();
            w.up(first, NAME);
            w.up(second, NAME);
            assert_eq!(w.ran(), ["-r", "-r"]);
            let text = left(w.down(order[0], NAME));
            let want = format!("still used by the {} mode", order[1].as_str());
            assert!(text.contains(&want), "{text}");
            assert!(w.kernel.loaded(NAME) && w.ran().is_empty());
            let mark = format!("user-{}", order[1].as_str());
            assert_eq!(w.records(NAME), ["load", "loaded-by-bed", "profile", &mark]);
            done(w.down(order[1], NAME));
            assert_eq!(w.ran(), ["-R"]);
            assert!(!w.kernel.loaded(NAME));
            assert_eq!(w.records(NAME), ["profile"]);
        }
    }
}

#[test]
fn a_foreign_load_is_refused_and_left() {
    let mut w = World::new();
    w.kernel.load(NAME, "theirs");
    foreign(&w, NAME, "no record");
    refused(&mut w, "no record");
    assert!(!w.host.aa_records.exists());
    nothing(w.down(Container, NAME));
    assert!(w.kernel.loaded(NAME) && w.ran().is_empty());
}

#[test]
fn a_load_of_someone_else_after_ours_is_left() {
    // Unloaded and loaded again with the same content, or replaced in place with another.
    for same_content in [true, false] {
        let mut w = World::new();
        w.up(Container, NAME);
        w.ran();
        if same_content {
            w.kernel.unload(NAME);
            w.kernel.load(NAME, SOURCE);
        } else {
            w.kernel.load(NAME, "theirs");
        }
        foreign(&w, NAME, "was loaded again");
        let before = w.snapshot(NAME);
        fs::write(&w.source, format!("{SOURCE}# newer\n")).unwrap();
        refused(&mut w, "was loaded again");
        assert_eq!(w.snapshot(NAME), before);
        let text = left(w.down(Container, NAME));
        assert!(text.contains("was loaded again"), "{text}");
        assert!(w.kernel.loaded(NAME) && w.ran().is_empty());
        assert_eq!(w.records(NAME), ["profile"]);
    }
}

#[test]
fn replace_takes_a_foreign_load_without_owning_it() {
    let mut w = World::new();
    w.kernel.load(NAME, "theirs");
    w.acquire(Container, NAME, true).unwrap();
    assert_eq!(w.records(NAME), ["load", "profile", "user-container"]);
    foreign(&w, NAME, "does not own it");
    w.up(Container, NAME);
    assert_eq!(w.ran(), ["-r", "-r"]);
    left(w.down(Container, NAME));
    assert!(w.kernel.loaded(NAME) && w.ran().is_empty());
    assert_eq!(w.records(NAME), ["load", "profile"]);

    // Ownership stays only while the load is still ours.
    let mut w = World::new();
    w.up(Container, NAME);
    w.acquire(Container, NAME, true).unwrap();
    assert_eq!(w.records(NAME), OWNED);
    assert!(matches!(w.claim(NAME), Claim::Ours(_)));

    w.kernel.unload(NAME);
    w.kernel.load(NAME, SOURCE);
    w.acquire(Container, NAME, true).unwrap();
    assert_eq!(w.records(NAME), ["load", "profile", "user-container"]);
    w.ran();
    left(w.down(Container, NAME));
    assert!(w.kernel.loaded(NAME) && w.ran().is_empty());
}

#[test]
fn a_load_without_a_hash_is_never_ours() {
    // What is wrong before `up`, and what happens after it.
    let none: Change = |_| {};
    let no_hash: Change = |w| w.kernel.hash = Hash::None;
    let cases: [(&str, Change, Change); 5] = [
        (
            "no policy dir",
            |w| w.host.aa_policy = w.tmp.join("no"),
            none,
        ),
        ("no hash file", no_hash, none),
        ("blank hash", |w| w.kernel.hash = Hash::Blank, none),
        ("hash gone", none, |w| {
            fs::remove_file(w.kernel.dirs(NAME)[0].join("sha256")).unwrap();
        }),
        ("old record", no_hash, |w| {
            fs::write(w.record(NAME, "load"), "workcell-srt.1 \n").unwrap();
        }),
    ];
    for (case, before, after) in cases {
        let mut w = World::new();
        before(&mut w);
        let out = w.up(Container, NAME);
        if case != "hash gone" {
            assert!(out.contains("WARNING: cannot identify this load"), "{out}");
            assert_eq!(w.records(NAME), OWNED[1..], "{case}");
        }
        after(&mut w);
        w.ran();
        assert!(matches!(w.claim(NAME), Claim::Foreign(_)), "{case}");
        refused(&mut w, "is loaded");
        left(w.down(Container, NAME));
        assert!(w.kernel.loaded(NAME) && w.ran().is_empty());
        assert!(!w.record(NAME, "loaded-by-bed").exists(), "{case}");
    }
}

#[test]
fn what_cannot_be_told_is_kept() {
    let cases: [(&str, Change); 3] = [
        ("no list", |w| fs::remove_file(&w.kernel.profiles).unwrap()),
        ("unreadable hash", |w| {
            let hash = w.kernel.dirs(NAME)[0].join("sha256");
            fs::remove_file(&hash).unwrap();
            fs::create_dir(&hash).unwrap();
        }),
        ("unsafe dir", |w| {
            chmod(&w.host.aa_records.join(NAME), 0o775);
        }),
    ];
    for (case, spoil) in cases {
        let unsafe_dir = case == "unsafe dir";
        let mut w = World::new();
        w.up(Container, NAME);
        w.ran();
        spoil(&mut w);
        let before = w.snapshot(NAME);
        assert!(matches!(w.claim(NAME), Claim::Unknown(_)), "{case}");
        for replace in [false, true] {
            let error = w.acquire(Container, NAME, replace).unwrap_err();
            let right = if unsafe_dir {
                matches!(error, AaError::Path(_))
            } else {
                matches!(error, AaError::Unknown { .. })
            };
            assert!(right, "{case}: {error}");
        }
        let text = failed(w.down(Container, NAME));
        let by_hand = format!("apparmor_parser -R {}", w.record(NAME, "profile").display());
        let want = if unsafe_dir {
            "writable by group"
        } else {
            &by_hand
        };
        assert!(text.contains(want), "{case}: {text}");
        assert_eq!(w.snapshot(NAME), before, "{case}");
        assert_eq!(w.ran().len(), 0, "{case}");
    }
}

#[test]
fn another_name_renames_the_repo_profile_and_stays_apart() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../spikes/sandbox-in-pod/apparmor/workcell-srt");
    let source = fs::read_to_string(&repo).unwrap().replace('\r', "");
    let mut w = World::new();
    w.source = repo;
    w.up(Pod, OTHER);
    let renamed = w.snapshot(OTHER)["profile"].clone();
    let want = source
        .replace("profile workcell-srt ", "profile workcell-srt-x ")
        .replace("peer=workcell-srt", "peer=workcell-srt-x");
    assert_eq!(renamed, want);
    let changed = source.lines().zip(renamed.lines()).filter(|(a, b)| a != b);
    assert_eq!(changed.count(), 5, "the header and four peer rules");

    // The longer name alone does not count as the shorter one.
    assert!(matches!(w.claim(NAME), Claim::Absent));
    w.up(Pod, NAME);
    assert!(w.snapshot(NAME)["load"].starts_with("workcell-srt.2 "));
    assert_eq!(w.snapshot(NAME)["load"].lines().count(), 1);
    assert!(matches!(w.claim(NAME), Claim::Ours(_)));
    assert!(matches!(w.claim(OTHER), Claim::Ours(_)));
    w.ran();
    done(w.down(Pod, NAME));
    assert_eq!(w.ran(), ["-R"]);
    assert!(!w.kernel.loaded(NAME) && w.kernel.loaded(OTHER));
    assert!(matches!(w.claim(OTHER), Claim::Ours(_)));
}

#[test]
fn purge_stops_for_a_profile_under_another_name() {
    let others = |w: &World, bed: Bed| AppArmor::new(&w.host, bed, NAME).other_names();
    for (bed, not_bed, script) in [(Pod, Container, "run.sh"), (Container, Pod, "container.sh")] {
        let mut w = World::new();
        nothing(others(&w, bed));
        w.up(bed, OTHER);
        let want = format!("WORKCELL_E2E_AA_NAME={OTHER} {script} down");
        let text = failed(others(&w, bed));
        assert!(text.contains(&want), "{text}");
        nothing(others(&w, not_bed));
        // Its own name is not another.
        nothing(AppArmor::new(&w.host, bed, OTHER).other_names());

        // Owned with no mark: either mode may have to finish it.
        fs::remove_file(w.record(OTHER, &format!("user-{}", bed.as_str()))).unwrap();
        assert!(failed(others(&w, bed)).contains(OTHER));
        assert!(failed(others(&w, not_bed)).contains(OTHER));

        done(w.down(bed, OTHER));
        nothing(others(&w, bed));
    }
}

#[test]
fn a_rename_that_did_not_take_is_refused() {
    let head = "profile workcell-srt flags {\n";
    let cases = [
        ("abi <abi/4.0>,\n".to_owned(), "exactly one"),
        (format!("{head}}}\n{head}}}\n"), "exactly one"),
        (format!("  {head}  }}\n"), "exactly one"),
        (
            format!("{head}  signal peer=\"workcell-srt\",\n}}\n"),
            "old name",
        ),
        (
            format!("{head}  signal peer=workcell-srt)\n}}\n"),
            "old name",
        ),
    ];
    for (source, why) in cases {
        let mut w = World::new();
        fs::write(&w.source, &source).unwrap();
        let error = w.acquire(Pod, OTHER, false).unwrap_err();
        assert!(matches!(error, AaError::Profile { .. }), "{error}");
        assert!(error.to_string().contains(why), "{source:?}: {error}");
        assert!(!w.host.aa_records.exists() && w.ran().is_empty());
        assert!(!w.kernel.loaded(OTHER));
    }
    // The old name in a comment is fine.
    let mut w = World::new();
    fs::write(&w.source, format!("{head}  # not workcell-srt\n}}\n")).unwrap();
    w.up(Pod, OTHER);
    assert!(w.kernel.loaded(OTHER));
}

#[test]
fn a_failed_or_cut_off_load_is_recovered_or_reported() {
    for fault in [Fault::Fail, Fault::InterruptBefore, Fault::Idle] {
        let mut w = World::new();
        w.kernel.fault = Some(fault);
        let error = w.acquire(Container, NAME, false).unwrap_err();
        let right = match fault {
            Fault::Fail => matches!(error, AaError::Run(RunError::Failed { .. })),
            Fault::Idle => matches!(error, AaError::NotLoaded(_)),
            _ => matches!(error, AaError::Run(RunError::Interrupted(_))),
        };
        assert!(right, "{fault:?}: {error}");
        assert_eq!(w.ran(), ["-r"]);
        assert!(!w.kernel.loaded(NAME));
        assert_eq!(w.records(NAME), OWNED[1..], "{fault:?}");
        w.up(Container, NAME);
        assert!(matches!(w.claim(NAME), Claim::Ours(_)), "{fault:?}");
    }

    // A stale record of the load is gone, and the intent written, before the command runs.
    let mut w = World::new();
    w.up(Container, NAME);
    w.kernel.unload(NAME);
    w.kernel.fault = Some(Fault::Fail);
    w.acquire(Container, NAME, false).unwrap_err();
    assert_eq!(w.kernel.seen[1], OWNED[1..]);

    let mut w = World::new();
    w.kernel.fault = Some(Fault::InterruptAfter);
    let error = w.acquire(Container, NAME, false).unwrap_err();
    assert!(matches!(error, AaError::Run(RunError::Interrupted(_))));
    assert_eq!(w.ran(), ["-r"]);
    assert_eq!(w.records(NAME), OWNED[1..]);
    refused(&mut w, "no record");
    left(w.down(Container, NAME));
    assert!(w.kernel.loaded(NAME) && w.ran().is_empty());
    assert_eq!(w.records(NAME), ["profile"]);
}

#[test]
fn a_failed_unload_keeps_the_records_for_a_rerun() {
    let cases: [(Change, &str, &[&str]); 4] = [
        (
            |w| w.kernel.fault = Some(Fault::Fail),
            "exit code 1",
            &["-R"],
        ),
        (
            |w| w.kernel.fault = Some(Fault::Idle),
            "still loaded",
            &["-R"],
        ),
        (
            |w| fs::remove_file(w.record(NAME, "profile")).unwrap(),
            "cannot use",
            &[],
        ),
        (
            |w| fs::write(w.record(NAME, "profile"), "profile x {\n}\n").unwrap(),
            "names another profile",
            &[],
        ),
    ];
    for (spoil, part, runs) in cases {
        let mut w = World::new();
        w.up(Container, NAME);
        w.ran();
        spoil(&mut w);
        let before = w.snapshot(NAME);
        let text = failed(w.down(Container, NAME));
        assert!(text.contains(part), "{text}");
        assert!(text.contains("are kept"), "{text}");
        // A copy that is missing or names another profile is no advice.
        let advised = text.contains("unload it with: apparmor_parser -R");
        assert_eq!(advised, !runs.is_empty(), "{text}");
        assert_eq!(w.ran(), runs, "{part}");
        assert!(w.kernel.loaded(NAME), "{part}");
        assert_eq!(w.snapshot(NAME), before, "{part}");

        fs::write(w.record(NAME, "profile"), SOURCE).unwrap();
        done(w.down(Container, NAME));
        assert!(!w.kernel.loaded(NAME), "{part}");
        assert_eq!(w.records(NAME), ["profile"]);
    }
}

#[test]
fn remove_records_takes_the_directory_and_not_its_parent() {
    let mut w = World::new();
    let remove = |w: &World| AppArmor::new(&w.host, Pod, NAME).remove_records();
    nothing(remove(&w));
    w.up(Pod, NAME);
    w.up(Pod, OTHER);
    done(w.down(Pod, NAME));
    done(w.down(Pod, OTHER));
    let text = done(remove(&w));
    let root = &w.host.aa_records;
    assert!(text.contains(OTHER), "{text}");
    assert!(!root.exists() && root.parent().unwrap().is_dir());
    nothing(remove(&w));
}

#[test]
fn remove_records_keeps_and_names_what_is_needed_or_unknown() {
    let w = World::new();
    let root = &w.host.aa_records;
    let outside = w.tmp.join("outside");
    let dirs: [(&str, &[&str]); 4] = [
        ("in-use", &["profile", "user-pod"]),
        ("owned", &["loaded-by-bed", "profile"]),
        (
            "odd",
            &["load", "load.new", "notes", "profile", "profile.new"],
        ),
        ("unused", &["load", "profile"]),
    ];
    let fill = |dir: &Path, files: &[&str]| {
        fs::create_dir_all(dir).unwrap();
        for file in files {
            fs::write(dir.join(file), "").unwrap();
        }
    };
    for (name, files) in dirs {
        fill(&root.join(name), files);
    }
    fill(&outside, &["profile"]);
    symlink(&outside, root.join("link")).unwrap();
    // The directories above the records must pass the path rule whatever the umask is.
    for dir in root.ancestors().take(3) {
        chmod(dir, 0o755);
    }

    let text = left(AppArmor::new(&w.host, Pod, NAME).remove_records());
    for (name, why) in [
        ("in-use", "the profile is still in use"),
        ("owned", "the profile is still in use"),
        ("odd", "holds notes"),
        ("link", "is not a directory"),
    ] {
        let want = format!("{}: {why}", root.join(name).display());
        assert!(text.contains(&want), "{text}");
    }
    let removed = format!("removed {}", root.join("unused").display());
    assert!(text.contains(&removed), "{text}");
    assert_eq!(names(root).unwrap(), ["in-use", "link", "odd", "owned"]);
    assert_eq!(names(&root.join("in-use")).unwrap(), dirs[0].1);
    assert_eq!(names(&root.join("owned")).unwrap(), dirs[1].1);
    assert_eq!(names(&root.join("odd")).unwrap(), ["notes"]);
    assert_eq!(names(&outside).unwrap(), ["profile"]);
}
