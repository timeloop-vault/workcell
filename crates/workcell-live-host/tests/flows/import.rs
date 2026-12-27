//! The image in k3s: the claim, the import, the adoption of an interrupted one and the removal.
//! The image scenarios of the shell driver's former stub tests are among them.

use std::fmt::Write as _;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use workcell_live_host::Claim;
use workcell_live_host::import::{ImportError, claim, import_image, node_name, remove_imported};
use workcell_live_host::paths::Host;
use workcell_live_host::runner::{Cmd, Done, RunError, Runner};
use workcell_live_host::settings::Bed;
use workcell_live_host::signal::Stop::{self, Interrupt};
use workcell_live_host::teardown::Outcome;
use workcell_live_host::work::WorkDir;
use workcell_testkit::TempDir;

use crate::fake::{Answer, FAIL, Fake, OK};

type Line = (&'static str, Answer);

const IMG: &str = "workcell-e2e-pod:dev";
pub const NAME: &str = "docker.io/library/workcell-e2e-pod:dev";
const OTHER: &str = "docker.io/library/other:1";
pub const A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const LS: &str = "k3s ctr -n k8s.io images ls";
const STOPPED: Answer = Answer::Interrupted(Interrupt);

/// `ls`, which shows these names and digests.
pub fn ls(images: &[(&str, &str)]) -> Line {
    let mut text = "REF TYPE DIGEST SIZE PLATFORMS LABELS\n".to_owned();
    for (name, digest) in images {
        let rest = "1.2 GiB linux/amd64 io.cri-containerd.image=managed";
        let kind = "application/vnd.oci.image.index.v1+json";
        writeln!(text, "{name} {kind} {digest} {rest}").unwrap();
    }
    (LS, Answer::Exit(0, text.leak()))
}

fn rm(name: &str, answer: Answer) -> Line {
    let line = format!("k3s ctr -n k8s.io images rm --sync {name}");
    (line.leak(), answer)
}

/// The record line of `name` with `digest`.
fn line(name: &str, digest: &str) -> String {
    format!("{name} {digest}\n")
}

/// An archive as `docker save` writes it, with these files.
fn tar(files: &[(&str, &str)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (name, content) in files {
        let mut header = [0; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[124..136].copy_from_slice(format!("{:011o}\0", content.len()).as_bytes());
        header[156] = b'0';
        header[257..265].copy_from_slice(b"ustar\x0000");
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        bytes.extend_from_slice(&header);
        bytes.extend_from_slice(content.as_bytes());
        bytes.resize(bytes.len().next_multiple_of(512), 0);
    }
    bytes.resize(bytes.len() + 1024, 0);
    bytes
}

fn index(digests: &[&str]) -> String {
    let one = |digest| format!(r#"{{"digest":"{digest}"}}"#);
    let all: Vec<String> = digests.iter().map(one).collect();
    format!(r#"{{"manifests":[{}]}}"#, all.join(","))
}

/// The archive of an image with this digest.
pub fn image(digest: &str) -> Vec<u8> {
    tar(&[("oci-layout", "{}"), ("index.json", &index(&[digest]))])
}

/// A work dir that is ours, and the command lines that name files in it.
struct Tree {
    _tmp: TempDir,
    work: WorkDir,
    save: &'static str,
    import: &'static str,
}

impl Tree {
    fn new() -> Self {
        let tmp = TempDir::new("live-host-import");
        fs::set_permissions(tmp.path(), Permissions::from_mode(0o755)).unwrap();
        let host = Host {
            root_uid: tmp.path().metadata().unwrap().uid(),
            trust_root: tmp.path().to_path_buf(),
            ..Host::real()
        };
        let path = tmp.path().join("workcell-e2e");
        let work = WorkDir::prepare(&host, Bed::Pod, &path).unwrap();
        let tar = work.path().join("image.tar");
        let tar = tar.display();
        Self {
            save: format!("docker save -o {tar} {IMG}").leak(),
            import: format!("k3s ctr -n k8s.io images import {tar}").leak(),
            _tmp: tmp,
            work,
        }
    }

    fn read(&self, record: &str) -> Option<String> {
        fs::read_to_string(self.work.path().join(record)).ok()
    }

    fn write(&self, record: &str, text: &str) {
        fs::write(self.work.path().join(record), text).unwrap();
    }

    /// The two records.
    fn records(&self) -> [Option<String>; 2] {
        [self.read("imported"), self.read("importing")]
    }

    fn claim(&self, answer: Answer) -> &'static str {
        let mut fake = Fake::new(&[(LS, answer)]);
        let got = claim(IMG, &self.work, &mut fake);
        fake.finish();
        match got {
            Claim::Absent => "absent",
            Claim::Ours(_) => "ours",
            Claim::Foreign(_) => "foreign",
            Claim::Unknown(_) => "unknown",
        }
    }

    fn has_tar(&self) -> bool {
        self.work.path().join("image.tar").exists()
    }

    /// The script of an import that nothing stops, of an image that k3s then has as `digest`.
    fn clean(&self, before: Line, digest: &str) -> [Line; 4] {
        let after = ls(&[(NAME, digest)]);
        [before, (self.save, OK), (self.import, OK), after]
    }

    /// Runs `import_image`, where `docker save` writes `saved`.
    fn up(&self, saved: impl Into<Option<Vec<u8>>>, script: &[Line]) -> Up {
        let mut runner = Saving {
            inner: Fake::new(script),
            tree: self,
            saved: saved.into(),
            at_import: None,
        };
        let mut out = Vec::new();
        let got = import_image(IMG, &self.work, &mut runner, &mut out);
        runner.inner.finish();
        Up {
            got,
            out: String::from_utf8(out).unwrap(),
            at_import: runner.at_import,
        }
    }

    /// Runs `remove_imported` and gives the kind of its outcome and the message.
    fn purge(&self, script: &[Line]) -> (&'static str, String) {
        let mut fake = Fake::new(script);
        let got = remove_imported(&self.work, &mut fake);
        fake.finish();
        match got {
            Outcome::Nothing(message) => ("nothing", message),
            Outcome::LeftAlone(message) => ("left alone", message),
            Outcome::Failed(message) => ("failed", message),
            Outcome::Done(message) => ("done", message),
            Outcome::Skipped(message) => ("skipped", message.to_owned()),
        }
    }

    /// An import that is stopped at the import command, which leaves `importing`.
    fn killed(&self, saved: impl Into<Option<Vec<u8>>>) {
        let script = [ls(&[]), (self.save, OK), (self.import, STOPPED)];
        let up = self.up(saved, &script);
        assert!(
            matches!(up.got, Err(ImportError::Run(RunError::Interrupted(_)))),
            "{:?}",
            up.got
        );
        assert_eq!(self.read("imported"), None);
        assert!(self.read("importing").is_some() && !self.has_tar());
    }
}

struct Up {
    got: Result<(), ImportError>,
    out: String,
    /// What `importing` held when the import command arrived.
    at_import: Option<String>,
}

struct Saving<'a> {
    inner: Fake,
    tree: &'a Tree,
    saved: Option<Vec<u8>>,
    at_import: Option<String>,
}

impl Runner for Saving<'_> {
    fn run(&mut self, cmd: &Cmd) -> Result<Done, RunError> {
        let line = cmd.to_string();
        if line == self.tree.save
            && let Some(bytes) = &self.saved
        {
            fs::write(self.tree.work.path().join("image.tar"), bytes).unwrap();
        }
        if line == self.tree.import {
            self.at_import = self.tree.read("importing");
        }
        self.inner.run(cmd)
    }

    fn take_stop(&mut self) -> Option<Stop> {
        self.inner.take_stop()
    }
}

#[test]
fn names_as_containerd_gives_them() {
    let cases = [
        ("a", "docker.io/library/a:latest"),
        ("a:1", "docker.io/library/a:1"),
        ("u/a", "docker.io/u/a:latest"),
        ("registry.example.com/a:2", "registry.example.com/a:2"),
        ("localhost:5000/a", "localhost:5000/a:latest"),
        ("localhost/a", "localhost/a:latest"),
        ("a@sha256:01", "docker.io/library/a@sha256:01"),
    ];
    for (image, name) in cases {
        assert_eq!(node_name(image), name, "{image}");
    }
}

#[test]
fn a_clean_import_is_recorded_and_can_be_repeated() {
    let tree = Tree::new();
    let up = tree.up(image(A), &tree.clean(ls(&[]), A));
    up.got.unwrap();
    assert_eq!(up.out, format!("imported {NAME}\n"));
    assert_eq!(up.at_import, Some(line(NAME, A)));
    assert_eq!(tree.records(), [Some(line(NAME, A)), None]);
    assert!(!tree.has_tar());
    assert_eq!(tree.claim(ls(&[(NAME, A)]).1), "ours");

    let both = line(NAME, A) + &line(NAME, B);
    for before in [A, B] {
        let up = tree.up(image(B), &tree.clean(ls(&[(NAME, before)]), B));
        up.got.unwrap();
        assert_eq!(tree.records(), [Some(both.clone()), None]);
    }
}

#[test]
fn claim_answers_and_changes_no_record() {
    let ours = line(NAME, A);
    let other = line(NAME, B);
    let empty = format!("{NAME} \n");
    let there = ls(&[(NAME, A)]);
    let not = ls(&[(OTHER, A)]).1;
    // `imported`, `importing`, the answer to `ls` and the claim.
    let cases: [(Option<&str>, Option<&str>, Answer, &str); 9] = [
        (Some(&ours), None, not, "absent"),
        (Some(&ours), None, there.1, "ours"),
        (Some(&other), Some(&ours), there.1, "ours"),
        (None, None, there.1, "foreign"),
        (Some(&other), Some(&other), there.1, "foreign"),
        (None, Some(&empty), there.1, "foreign"),
        (Some(&ours), None, FAIL, "unknown"),
        (Some(&ours), None, Answer::NoStart, "unknown"),
        (Some(&ours), None, STOPPED, "unknown"),
    ];
    for (i, (imported, importing, answer, want)) in cases.into_iter().enumerate() {
        let tree = Tree::new();
        for (record, text) in [("imported", imported), ("importing", importing)] {
            if let Some(text) = text {
                tree.write(record, text);
            }
        }
        let before = tree.records();
        assert_eq!(tree.claim(answer), want, "case {i}");
        assert_eq!(tree.records(), before, "case {i}");
    }
    // A directory is a record that cannot be read.
    for record in ["imported", "importing"] {
        let tree = Tree::new();
        fs::create_dir(tree.work.path().join(record)).unwrap();
        assert_eq!(tree.claim(there.1), "unknown", "{record}");
    }
}

#[test]
fn an_image_that_is_not_ours_is_not_overwritten_or_removed() {
    let tree = Tree::new();
    let foreign = ls(&[(NAME, A)]);
    let up = tree.up(None, &[foreign]);
    assert!(matches!(up.got, Err(ImportError::Foreign(_))));
    assert_eq!(tree.records(), [None, None]);
    let up = tree.up(None, &[(LS, FAIL)]);
    assert!(matches!(up.got, Err(ImportError::Unknown(_))));
    assert_eq!(tree.purge(&[]).0, "nothing");

    tree.write("imported", &line(NAME, B));
    let up = tree.up(None, &[foreign]);
    assert!(matches!(up.got, Err(ImportError::Foreign(_))));
    assert_eq!(tree.purge(&[foreign, foreign]).0, "left alone");
}

#[test]
fn what_an_interrupted_import_left_is_adopted() {
    let there = ls(&[(NAME, A), ("sha256:id1", A)]);
    let tree = Tree::new();
    tree.killed(image(A));
    let [before, save, import, after] = tree.clean(there, A);
    tree.up(image(A), &[there, before, save, import, after])
        .got
        .unwrap();
    assert_eq!(tree.records(), [Some(line(NAME, A)), None]);

    let tree = Tree::new();
    tree.killed(image(A));
    let id = ls(&[("sha256:id1", A)]);
    let script = [there, there, rm(NAME, OK), id, rm("sha256:id1", OK)];
    assert_eq!(tree.purge(&script).0, "done");
    assert_eq!(tree.records(), [Some(line(NAME, A)), None]);

    // k3s had got nothing yet.
    let tree = Tree::new();
    tree.killed(image(A));
    assert_eq!(tree.purge(&[ls(&[])]).0, "nothing");
    assert_eq!(tree.records(), [None, None]);
    tree.killed(image(A));
    let [before, save, import, after] = tree.clean(ls(&[]), A);
    tree.up(image(A), &[ls(&[]), before, save, import, after])
        .got
        .unwrap();
    assert_eq!(tree.records(), [Some(line(NAME, A)), None]);
}

#[test]
fn another_digest_than_the_interrupted_import_brought_is_not_taken() {
    let foreign = ls(&[(NAME, B)]);
    let warning = "not what the interrupted import was bringing";
    let tree = Tree::new();
    tree.killed(image(A));
    let up = tree.up(None, &[foreign, foreign]);
    assert!(matches!(up.got, Err(ImportError::Foreign(_))));
    assert!(up.out.starts_with("WARNING: "), "{}", up.out);
    assert!(up.out.contains(warning), "{}", up.out);
    assert_eq!(tree.records(), [None, None]);

    let tree = Tree::new();
    tree.killed(image(A));
    let (kind, why) = tree.purge(&[foreign]);
    assert!(kind == "left alone" && why.contains(warning), "{why}");
    assert_eq!(tree.records(), [None, None]);

    // What an earlier import of ours brought needs no warning.
    tree.write("imported", &line(NAME, B));
    tree.write("importing", &line(NAME, A));
    let (kind, what) = tree.purge(&[foreign, foreign, rm(NAME, OK), ls(&[])]);
    assert!(kind == "done" && !what.contains(warning), "{what}");

    // Three words are not a record of an import.
    tree.write("imported", "");
    tree.write("importing", &format!("{NAME} {B} more\n"));
    assert_eq!(tree.purge(&[]).0, "nothing");
    assert_eq!(tree.read("importing"), None);
}

#[test]
fn no_answer_in_the_adoption_keeps_the_intent() {
    for answer in [FAIL, Answer::NoStart, STOPPED] {
        let tree = Tree::new();
        tree.killed(image(A));
        let before = tree.records();
        let up = tree.up(None, &[(LS, answer)]);
        assert!(matches!(up.got, Err(ImportError::Unknown(_))), "{answer:?}");
        assert_eq!(tree.purge(&[(LS, answer)]).0, "failed", "{answer:?}");
        assert_eq!(tree.records(), before, "{answer:?}");
    }
}

#[test]
fn an_archive_without_one_digest_leaves_nothing_to_adopt() {
    let file = |name: &str, content: &str| Some(tar(&[(name, content)]));
    let indexed = |digests: &[&str]| file("index.json", &index(digests));
    let short = &A[..A.len() - 1];
    let upper = A.to_uppercase().replace("SHA256", "sha256");
    let cases = [
        indexed(&[A, B]),
        indexed(&[]),
        indexed(&[short]),
        indexed(&[&upper]),
        indexed(&[&A.replace("sha256", "sha512")]),
        file("manifest.json", &index(&[A])),
        file("index.json", "not JSON"),
        Some(b"not an archive".to_vec()),
        None,
    ];
    for (i, saved) in cases.into_iter().enumerate() {
        let tree = Tree::new();
        tree.killed(saved);
        let intent = Some(format!("{NAME} \n"));
        assert_eq!(tree.read("importing"), intent, "case {i}");
        let (kind, _) = tree.purge(&[ls(&[(NAME, A)])]);
        assert_eq!(kind, "left alone", "case {i}");
        assert_eq!(tree.records(), [None, None], "case {i}");
    }
}

#[test]
fn a_failed_save_or_import_records_no_image() {
    let old = Some(line(NAME, B));
    let tree = Tree::new();
    tree.write("imported", &line(NAME, B));

    let up = tree.up(image(A), &[ls(&[]), (tree.save, FAIL)]);
    assert!(matches!(up.got, Err(ImportError::Run(_))));
    assert_eq!(tree.records(), [old.clone(), None]);
    assert!(!tree.has_tar());

    let script = [ls(&[]), (tree.save, OK), (tree.import, FAIL)];
    let up = tree.up(image(A), &script);
    assert!(matches!(up.got, Err(ImportError::Run(_))));
    assert_eq!(tree.records(), [old.clone(), Some(line(NAME, A))]);
    assert!(!tree.has_tar());

    let tree = Tree::new();
    let mut script = tree.clean(ls(&[]), A);
    script[3] = ls(&[(OTHER, A)]);
    let up = tree.up(image(A), &script);
    assert!(matches!(up.got, Err(ImportError::NotImported(name)) if name == NAME));
    assert_eq!(tree.records(), [None, Some(line(NAME, A))]);
    assert_eq!(up.out, "");
}

/// The record, the script, the outcome and a part of its message.
type Purge<'a> = (&'a str, &'a [Line], &'a str, &'a str);

#[test]
fn removing_what_was_imported() {
    let one = line(NAME, A);
    let two = one.clone() + &line(OTHER, B);
    let all = ls(&[(NAME, A), ("sha256:id1", A), (OTHER, B)]);
    let ids = ls(&[("sha256:id1", A), ("sha256:id2", B)]);
    let shared = ls(&[("docker.io/u/a:1", A), ("sha256:id1", A)]);
    let new = ls(&[(NAME, B), ("sha256:id2", B)]);
    let (gone, stuck) = (rm(NAME, OK), rm(NAME, FAIL));
    let (id1, id2) = (rm("sha256:id1", OK), rm("sha256:id2", OK));
    let (other, lost) = (rm(OTHER, OK), rm("sha256:id1", FAIL));
    let stuck_first = [all, stuck, all, other, ids, id2];
    let stuck_id = [all, gone, ids, lost];
    let held = "another name in k3s holds the content";
    // A purge that stopped after the name, and a name that was imported twice.
    let again = one.clone() + &line(NAME, B);
    let (left_id, newer) = (ls(&[("sha256:id1", A)]), ls(&[("sha256:id2", B)]));
    let resumed = [left_id, left_id, id1];
    let second = [new, new, new, gone, newer, id2];
    let cases: [Purge; 11] = [
        (&one, &resumed, "done", "removed sha256:id1"),
        (&again, &second, "done", "removed sha256:id2"),
        ("", &[], "nothing", ""),
        (&one, &[ls(&[]), ls(&[])], "nothing", ""),
        (&one, &[all, gone, ids, id1], "done", "removed sha256:id1"),
        (&one, &[all, gone, shared], "done", held),
        (&one, &[new, new], "left alone", "is not the one"),
        (&two, &stuck_first, "failed", "sha256:id2"),
        (&one, &stuck_id, "failed", "not remove sha256:id1"),
        (&two, &[all, gone, (LS, FAIL)], "failed", "stopped"),
        (&two, &[all, rm(NAME, STOPPED)], "failed", "stopped"),
    ];
    for (i, (record, script, want, part)) in cases.into_iter().enumerate() {
        let tree = Tree::new();
        if !record.is_empty() {
            tree.write("imported", record);
        }
        let before = tree.records();
        let (kind, message) = tree.purge(script);
        assert_eq!(kind, want, "case {i}: {message}");
        assert!(message.contains(part), "case {i}: {message}");
        assert_eq!(tree.records(), before, "case {i}");
    }
}

#[test]
fn records_in_the_format_of_the_shell_driver() {
    let tree = Tree::new();
    tree.write("imported", line(NAME, A).trim_end());
    let up = tree.up(image(B), &tree.clean(ls(&[(NAME, A)]), B));
    up.got.unwrap();
    let both = line(NAME, A) + &line(NAME, B);
    assert_eq!(tree.read("imported"), Some(both));

    let malformed = format!("{NAME} {A} more\n{NAME}\n\n{A}\n");
    tree.write("imported", &malformed);
    let up = tree.up(None, &[ls(&[(NAME, A)])]);
    assert!(matches!(up.got, Err(ImportError::Foreign(_))));
    assert_eq!(tree.purge(&[]).0, "nothing");
}

#[test]
fn an_odd_list_of_images_is_no_answer() {
    let row = format!("{NAME} kind {A}\n");
    let short = format!("REF TYPE DIGEST SIZE\n{NAME} kind\n");
    for text in ["", row.leak(), short.leak()] {
        let answer = Answer::Exit(0, text);
        let tree = Tree::new();
        tree.write("imported", &line(NAME, A));
        assert_eq!(tree.claim(answer), "unknown", "{text:?}");
        let before = tree.records();
        assert_eq!(tree.purge(&[(LS, answer)]).0, "failed", "{text:?}");
        assert_eq!(tree.records(), before, "{text:?}");

        tree.write("importing", &line(NAME, B));
        let before = tree.records();
        let up = tree.up(None, &[(LS, answer)]);
        assert!(matches!(up.got, Err(ImportError::Unknown(_))), "{text:?}");
        assert_eq!(tree.records(), before, "{text:?}");
    }
}

#[test]
fn a_tar_that_cannot_be_removed_does_not_hide_the_import() {
    // `remove_file` fails on a directory, for root too.
    let tree = Tree::new();
    fs::create_dir(tree.work.path().join("image.tar")).unwrap();
    let up = tree.up(None, &tree.clean(ls(&[]), A));
    assert!(
        matches!(up.got, Err(ImportError::Io { .. })),
        "{:?}",
        up.got
    );
    assert_eq!(tree.records(), [Some(line(NAME, A)), None]);

    // The error of a failed import wins.
    let script = [ls(&[(NAME, A)]), (tree.save, OK), (tree.import, FAIL)];
    let up = tree.up(None, &script);
    assert!(matches!(up.got, Err(ImportError::Run(_))), "{:?}", up.got);
}

#[test]
fn the_same_line_in_both_records_is_noted_once() {
    let tree = Tree::new();
    tree.write("imported", &line(NAME, A));
    tree.write("importing", &line(NAME, A));
    let there = ls(&[(NAME, A)]);
    let [before, save, import, after] = tree.clean(there, A);
    let script = [there, before, save, import, after];
    tree.up(image(A), &script).got.unwrap();
    assert_eq!(tree.records(), [Some(line(NAME, A)), None]);
}

#[test]
fn another_digest_than_the_archive_names_is_not_recorded() {
    let tree = Tree::new();
    let up = tree.up(image(A), &tree.clean(ls(&[]), B));
    assert!(
        matches!(&up.got, Err(ImportError::OtherDigest(name, listed, in_tar))
            if name == NAME && listed == B && in_tar == A),
        "{:?}",
        up.got
    );
    assert_eq!(tree.records(), [None, Some(line(NAME, A))]);
    let (kind, why) = tree.purge(&[ls(&[(NAME, B)])]);
    let warning = "not what the interrupted import was bringing";
    assert!(kind == "left alone" && why.contains(warning), "{why}");
}

#[test]
fn an_archive_without_one_digest_takes_the_listed_one() {
    let tree = Tree::new();
    let saved = tar(&[("index.json", &index(&[A, B]))]);
    tree.up(saved, &tree.clean(ls(&[]), B)).got.unwrap();
    assert_eq!(tree.records(), [Some(line(NAME, B)), None]);
}

#[test]
fn no_answer_after_the_import_keeps_the_intent() {
    for answer in [FAIL, Answer::Exit(0, "")] {
        let tree = Tree::new();
        tree.write("imported", &line(NAME, B));
        let script = [ls(&[]), (tree.save, OK), (tree.import, OK), (LS, answer)];
        let up = tree.up(image(A), &script);
        assert!(up.got.is_err(), "{answer:?}");
        let want = [Some(line(NAME, B)), Some(line(NAME, A))];
        assert_eq!(tree.records(), want, "{answer:?}");
    }
}
