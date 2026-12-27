//! The seccomp file: ownership, the kill points of install and remove, and use by pods.

use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use workcell_live_host::Claim;
use workcell_live_host::paths::Host;
use workcell_live_host::seccomp::{SeccompError, claim, install, remove};
use workcell_live_host::signal::Stop::Interrupt;
use workcell_live_host::teardown::Outcome;
use workcell_testkit::TempDir;

use crate::fake::{Answer, FAIL, Fake, OK};

const GET: &str = "k3s kubectl --kubeconfig=/etc/rancher/k3s/k3s.yaml --context=default \
     --namespace=default get pods --all-namespaces -o jsonpath={..localhostProfile}";

// The names, below `kubelet/seccomp`.
const DIR: &str = "profiles/";
const DIR_RECORD: &str = "profiles.wce2e";
const FILE: &str = "profiles/spike-bwrap.json";
const RECORD: &str = "profiles/spike-bwrap.json.wce2e";
const INTENT: &str = "profiles/spike-bwrap.json.wce2e.new";
const PART: &str = "profiles/spike-bwrap.json.wce2e.part";

// The hashes are those that `sha256sum` prints for the contents.
const NEW: &str = "first\nsecond\n";
const NEW_HASH: &str = "dbea9325179efe46ea2add94f7b6b745ca983fabb208dc6d34aa064623d7ee23\n";
const OLD: &str = "older\n";
const OLD_HASH: &str = "f5851620a22110d6ebb73809df89c6321e79b4483dd2eb84ea77948505561463\n";

/// Files and their contents. A name with a trailing `/` is a directory.
type Files = [(&'static str, &'static str)];

/// The finished state of an install that made the directory.
const DONE: &Files = &[(DIR, ""), (DIR_RECORD, ""), (FILE, NEW), (RECORD, NEW_HASH)];

struct Node {
    tmp: TempDir,
    host: Host,
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

impl Node {
    /// A host with `kubelet/seccomp` and these files in it.
    fn new(files: &Files) -> Self {
        let tmp = TempDir::new("live-host-seccomp");
        let host = Host {
            root_uid: tmp.path().metadata().unwrap().uid(),
            trust_root: tmp.path().to_path_buf(),
            seccomp_node: tmp.path().join("kubelet/seccomp").join(FILE),
            ..Host::real()
        };
        let node = Self { tmp, host };
        fs::create_dir_all(node.path("")).unwrap();
        for dir in ["", "kubelet", "kubelet/seccomp"] {
            chmod(&node.tmp.path().join(dir), 0o755);
        }
        for (name, content) in files {
            if name.ends_with('/') {
                fs::create_dir(node.path(name)).unwrap();
                chmod(&node.path(name), 0o755);
            } else {
                fs::write(node.path(name), content).unwrap();
            }
        }
        fs::write(node.tmp.path().join("repo.json"), "first\r\nsecond\r\n").unwrap();
        node
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join("kubelet/seccomp").join(name)
    }

    /// All that is below `kubelet/seccomp`.
    fn files(&self) -> BTreeMap<String, String> {
        let mut found = BTreeMap::new();
        let mut dirs = vec![String::new()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(self.path(&dir)).unwrap() {
                let entry = entry.unwrap();
                let mut name = format!("{dir}{}", entry.file_name().to_string_lossy());
                if entry.file_type().unwrap().is_dir() {
                    name.push('/');
                    dirs.push(name.clone());
                    found.insert(name, String::new());
                } else {
                    let content = fs::read_to_string(entry.path()).unwrap();
                    found.insert(name, content);
                }
            }
        }
        found
    }

    #[track_caller]
    fn holds(&self, want: &Files) {
        let want = want.iter().map(|&(n, c)| (n.to_owned(), c.to_owned()));
        assert_eq!(self.files(), want.collect());
    }

    fn claim(&self) -> &'static str {
        match claim(&self.host) {
            Claim::Absent => "absent",
            Claim::Ours(_) => "ours",
            Claim::Foreign(_) => "foreign",
            Claim::Unknown(_) => "unknown",
        }
    }

    fn install(&self) -> Result<(), SeccompError> {
        let source = self.tmp.path().join("repo.json");
        install(&self.host, &source, &mut Vec::new())
    }

    /// Removes with a cluster that gets `answer`; `None`: it must not be asked.
    #[track_caller]
    fn remove(&self, answer: Option<Answer>) -> (&'static str, String) {
        let script: Vec<_> = answer.map(|answer| (GET, answer)).into_iter().collect();
        let mut fake = Fake::new(&script);
        let got = remove(&self.host, &mut fake);
        fake.finish();
        match got {
            Outcome::Done(why) => ("done", why),
            Outcome::Nothing(why) => ("nothing", why),
            Outcome::LeftAlone(why) => ("left alone", why),
            Outcome::Failed(why) => ("failed", why),
            Outcome::Skipped(why) => ("skipped", why.to_owned()),
        }
    }
}

#[test]
fn a_fresh_install_and_its_removal() {
    let node = Node::new(&[]);
    node.install().unwrap();
    node.holds(DONE);
    for name in [FILE, RECORD, DIR_RECORD] {
        let mode = node.path(name).metadata().unwrap().mode();
        assert_eq!(mode & 0o7777, 0o644, "{name}");
    }
    assert_eq!(node.claim(), "ours");
    assert_eq!(node.remove(Some(OK)).0, "done");
    node.holds(&[]);
}

#[test]
fn a_fresh_node_keeps_only_the_seccomp_directory() {
    let node = Node::new(&[]);
    fs::remove_dir_all(node.path("")).unwrap();
    node.install().unwrap();
    node.holds(DONE);
    assert_eq!(node.remove(Some(OK)).0, "done");
    node.holds(&[]);
}

#[test]
fn a_file_that_is_not_ours_is_neither_owned_nor_changed() {
    let cases: [(&Files, bool); 5] = [
        (&[(DIR, ""), (FILE, NEW)], true),
        (&[(DIR, ""), (FILE, OLD)], false),
        (&[(DIR, ""), (FILE, OLD), (RECORD, NEW_HASH)], false),
        // A record that is a directory proves nothing.
        (
            &[
                (DIR, ""),
                (FILE, NEW),
                ("profiles/spike-bwrap.json.wce2e/", ""),
            ],
            true,
        ),
        (
            &[
                (DIR, ""),
                (FILE, OLD),
                ("profiles/spike-bwrap.json.wce2e/", ""),
            ],
            false,
        ),
    ];
    for (files, equal) in cases {
        let node = Node::new(files);
        assert_eq!(node.claim(), "foreign", "{files:?}");
        match node.install() {
            Ok(()) => assert!(equal, "{files:?}"),
            Err(e) => assert!(!equal && matches!(e, SeccompError::Foreign(_)), "{e}"),
        }
        node.holds(files);
        assert_eq!(node.claim(), "foreign", "{files:?}");
        assert_eq!(node.remove(None).0, "left alone", "{files:?}");
        node.holds(files);
    }
}

#[test]
fn a_link_to_an_equal_file_is_used_and_not_owned() {
    let node = Node::new(&[(DIR, ""), ("equal", NEW)]);
    symlink(node.path("equal"), node.path(FILE)).unwrap();
    node.install().unwrap();
    assert!(node.path(FILE).symlink_metadata().unwrap().is_symlink());
    assert_eq!(node.claim(), "foreign");
    assert_eq!(node.remove(None).0, "left alone");
    node.holds(&[(DIR, ""), ("equal", NEW), (FILE, NEW)]);
}

#[test]
fn an_older_file_with_a_record_of_it_is_replaced() {
    let node = Node::new(&[(DIR, ""), (FILE, OLD), (RECORD, OLD_HASH)]);
    assert_eq!(node.claim(), "ours");
    node.install().unwrap();
    node.holds(&[(DIR, ""), (FILE, NEW), (RECORD, NEW_HASH)]);
}

#[test]
fn every_kill_point_of_install() {
    const HALF: &str = "first\nse";
    const D: (&str, &str) = (DIR, "");
    const M: (&str, &str) = (DIR_RECORD, "");
    const F: (&str, &str) = (FILE, OLD);
    const R: (&str, &str) = (RECORD, OLD_HASH);
    const P: (&str, &str) = (PART, NEW);
    const I: (&str, &str) = (INTENT, NEW_HASH);
    // The state, the claim, and what a remove does.
    let cases: [(&Files, &str, &str); 11] = [
        // Over no file.
        (&[M], "absent", "nothing"),
        (&[M, D], "absent", "done"),
        (&[M, D, P], "absent", "done"),
        (&[M, D, (PART, HALF)], "absent", "done"),
        (&[M, D, P, I], "absent", "done"),
        (&[M, D, (FILE, NEW), I], "ours", "done"),
        // Over an older file of ours.
        (&[M, D, F, R, P], "ours", "done"),
        (&[M, D, F, R, (PART, HALF)], "ours", "done"),
        (&[M, D, F, R, P, I], "ours", "done"),
        (&[M, D, (FILE, NEW), R, I], "ours", "done"),
        (&[M, D, F, R, I, (PART, "")], "ours", "done"),
    ];
    for (files, claimed, removed) in cases {
        let node = Node::new(files);
        assert_eq!(node.claim(), claimed, "{files:?}");
        node.install().unwrap();
        node.holds(DONE);
        assert_eq!(node.claim(), "ours", "{files:?}");

        let node = Node::new(files);
        let answer = (claimed == "ours").then_some(OK);
        assert_eq!(node.remove(answer).0, removed, "{files:?}");
        node.holds(&[]);
    }
}

#[test]
fn a_stale_intent_with_its_part_proves_nothing() {
    let node = Node::new(&[(DIR, ""), (FILE, NEW), (PART, NEW), (INTENT, NEW_HASH)]);
    assert_eq!(node.claim(), "foreign");
    node.install().unwrap();
    assert_eq!(node.claim(), "foreign");
    node.holds(&[(DIR, ""), (FILE, NEW)]);
}

#[test]
fn every_kill_point_of_remove() {
    let cases: [(&Files, &str); 4] = [
        (&[(DIR, ""), (DIR_RECORD, ""), (RECORD, NEW_HASH)], "done"),
        (
            &[
                (DIR, ""),
                (DIR_RECORD, ""),
                (INTENT, NEW_HASH),
                (PART, NEW),
                (RECORD, OLD_HASH),
            ],
            "done",
        ),
        (&[(DIR, ""), (DIR_RECORD, "")], "done"),
        (&[(DIR_RECORD, "")], "nothing"),
    ];
    for (files, want) in cases {
        let node = Node::new(files);
        assert_eq!(node.remove(None).0, want, "{files:?}");
        node.holds(&[]);
    }
}

#[test]
fn a_file_is_removed_only_when_no_pod_uses_it() {
    let used = Answer::Exit(0, "a.json profiles/spike-bwrap.json b.json");
    let other = Answer::Exit(0, "profiles/spike-bwrap.json.old profiles/other.json");
    let cases = [
        (used, "left alone"),
        (other, "done"),
        (FAIL, "failed"),
        (Answer::NoStart, "failed"),
        (Answer::Interrupted(Interrupt), "failed"),
    ];
    // Proven by the record, and by the intent only.
    let by_intent: &Files = &[(DIR, ""), (DIR_RECORD, ""), (FILE, NEW), (INTENT, NEW_HASH)];
    for files in [DONE, by_intent] {
        for (answer, want) in cases {
            let node = Node::new(files);
            assert_eq!(node.remove(Some(answer)).0, want, "{files:?} {answer:?}");
            node.holds(if want == "done" { &[] } else { files });
        }
    }
}

#[test]
fn only_an_empty_directory_of_the_beds_making_is_removed() {
    let node = Node::new(&[(DIR, "")]);
    node.install().unwrap();
    node.holds(&[(DIR, ""), (FILE, NEW), (RECORD, NEW_HASH)]);
    assert_eq!(node.remove(Some(OK)).0, "done");
    node.holds(&[(DIR, "")]);

    let node = Node::new(&[]);
    node.install().unwrap();
    fs::write(node.path("profiles/other.json"), "x").unwrap();
    let (kind, why) = node.remove(Some(OK));
    assert_eq!(kind, "done");
    assert!(
        why.contains("is left because it holds other files"),
        "{why}"
    );
    node.holds(&[(DIR, ""), (DIR_RECORD, ""), ("profiles/other.json", "x")]);
}

#[test]
fn nothing_is_done_in_an_unsafe_directory() {
    for files in [&[][..], DONE] {
        let node = Node::new(files);
        chmod(&node.path(""), 0o775);
        let got = node.install();
        assert!(matches!(got, Err(SeccompError::Path(_))), "{got:?}");
        assert_eq!(node.claim(), "unknown");
        assert_eq!(node.remove(None).0, "failed");
        node.holds(files);
    }
}
