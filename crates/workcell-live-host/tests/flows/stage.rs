//! The stage dir: whose it is, what `make` leaves and when it opens, `restage` and `remove`. The
//! owners are seen through the `Chown` seam, so no test needs root.

use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use workcell_live_host::Claim;
use workcell_live_host::archive::Tree;
use workcell_live_host::docker::Image;
use workcell_live_host::image_run::{BINARIES, ImageRunError};
use workcell_live_host::paths::Host;
use workcell_live_host::runner::{Cmd, Done, RunError, Runner};
use workcell_live_host::settings::{Bed, Settings};
use workcell_live_host::signal::Stop::{self, Interrupt};
use workcell_live_host::stage::{Inputs, Stage, StageError, chown, remove};
use workcell_live_host::teardown::Outcome;
use workcell_live_host::work::WorkDir;
use workcell_testkit::TempDir;

use crate::fake::{Answer, FAIL, Fake};

/// What is below the stage dir after `make`, with the modes. The marker is left out.
const MADE: &str = "bin:755 bin/agentgateway:755 bin/workcell:755 bin/workcell-live-checks:755 \
    gen:755 gen/agentgateway:700 gen/agentgateway/certs:700 gen/agentgateway/certs/key:600 \
    gen/agentgateway/config.yaml:600 gen/harness:755 gen/harness/settings.json:644 \
    measured-versions:644 workflows:755 workflows/a.yaml:644 workflows/b.yaml:644";
const MARK: &str = ".created-by-wce2e-run-sh";
/// The files of the generated tree.
const GEN: [&str; 3] = [
    "agentgateway/certs/key",
    "agentgateway/config.yaml",
    "harness/settings.json",
];

/// A ustar stream; a name that ends in `/` is a directory.
fn gen_tree() -> Tree {
    let mut bytes = Vec::new();
    let dirs = ["agentgateway/", "agentgateway/certs/", "harness/"];
    for name in [dirs[0], dirs[1], GEN[0], GEN[1], dirs[2], GEN[2]] {
        let dir = name.ends_with('/');
        let content = if dir { "" } else { name };
        let mut block = [0; 512];
        block[..name.len()].copy_from_slice(name.as_bytes());
        block[124..136].copy_from_slice(format!("{:011o}\0", content.len()).as_bytes());
        block[148..156].fill(b' ');
        block[156] = if dir { b'5' } else { b'0' };
        block[257..265].copy_from_slice(b"ustar\x0000");
        let sum: u32 = block.iter().map(|&b| u32::from(b)).sum();
        block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        bytes.extend_from_slice(&block);
        bytes.extend_from_slice(content.as_bytes());
        bytes.resize(bytes.len().next_multiple_of(512), 0);
    }
    bytes.resize(bytes.len() + 1024, 0);
    Tree::parse(&bytes).ok().unwrap()
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn mode_of(path: &Path) -> u32 {
    path.symlink_metadata().unwrap().mode() & 0o7777
}

fn dir(path: &Path, mode: u32) {
    fs::create_dir(path).unwrap();
    chmod(path, mode);
}

/// Every path below `root` with its mode and content (of a link, its target). Follows no link.
fn snapshot(root: &Path) -> BTreeMap<String, (u32, Vec<u8>)> {
    let mut all = BTreeMap::new();
    let mut open = vec![root.to_path_buf()];
    while let Some(at) = open.pop() {
        for entry in fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            let meta = path.symlink_metadata().unwrap();
            let content = if meta.is_symlink() {
                let to = fs::read_link(&path).unwrap();
                to.into_os_string().into_encoded_bytes()
            } else if meta.is_dir() {
                open.push(path.clone());
                Vec::new()
            } else {
                fs::read(&path).unwrap()
            };
            let name = path.strip_prefix(root).unwrap().to_str().unwrap();
            let name = name.to_owned();
            all.insert(name, (meta.mode() & 0o7777, content));
        }
    }
    all
}

struct Fixture {
    tmp: TempDir,
    host: Host,
    settings: Settings,
    work: Claim<WorkDir>,
    repo: PathBuf,
}

fn fixture(bed: Bed) -> Fixture {
    let tmp = TempDir::new("live-host-stage");
    chmod(tmp.path(), 0o755);
    let var_tmp = tmp.path().join("var_tmp");
    dir(&var_tmp, 0o1777);
    let host = Host {
        root_uid: tmp.path().metadata().unwrap().uid(),
        trust_root: tmp.path().to_path_buf(),
        var_tmp: var_tmp.clone(),
        ..Host::real()
    };
    let env = [
        ("HOME", "/home/user".into()),
        ("WORKCELL_E2E_WORK", tmp.path().join("workcell-e2e")),
        ("WORKCELL_E2E_STAGE", var_tmp.join("wce2e")),
    ];
    let get = |name: &str| env.iter().find(|(n, _)| *n == name).map(|(_, v)| v.into());
    let settings = Settings::read(bed, &host, get).ok().unwrap();
    let work = Claim::Ours(WorkDir::prepare(&host, bed, &settings.work).unwrap());
    let repo = tmp.path().join("repo");
    let e2e = repo.join("scripts/live-e2e");
    fs::create_dir_all(e2e.join("workflows/sub.yaml")).unwrap();
    for (name, text) in [
        ("measured-versions", "1.0\r\n"),
        ("workflows/a.yaml", "a: 1\r\n"),
        ("workflows/b.yaml", "b: 1\r\n"),
        ("workflows/notes.md", "no"),
    ] {
        fs::write(e2e.join(name), text).unwrap();
    }
    symlink("a.yaml", e2e.join("workflows/link.yaml")).unwrap();
    Fixture {
        tmp,
        host,
        settings,
        work,
        repo,
    }
}

/// Looks at the stage dir at each command: its mode, and the record of it.
struct Watch<'a> {
    fake: Fake,
    stage: &'a Path,
    record: PathBuf,
    seen: Vec<(u32, Option<(u32, String)>)>,
}

impl Runner for Watch<'_> {
    fn run(&mut self, cmd: &Cmd) -> Result<Done, RunError> {
        let record = fs::read_to_string(&self.record).ok();
        let record = record.map(|text| (mode_of(&self.record), text));
        self.seen.push((mode_of(self.stage), record));
        self.fake.run(cmd)
    }

    fn take_stop(&mut self) -> Option<Stop> {
        self.fake.take_stop()
    }
}

impl Fixture {
    fn stage(&self) -> &Path {
        &self.settings.stage
    }

    fn workdir(&self) -> &WorkDir {
        let Claim::Ours(work) = &self.work else {
            panic!("the work dir is ours");
        };
        work
    }

    fn record(&self) -> PathBuf {
        self.workdir().path().join("staging")
    }

    fn source(&self, name: &str) -> PathBuf {
        self.repo.join("scripts/live-e2e").join(name)
    }

    fn claim(&self) -> Claim<Stage> {
        Stage::claim(&self.host, &self.settings, &self.work)
    }

    /// The command lines that read the binaries; the last one that runs gives `last`.
    fn script(&self, count: usize, last: Option<Answer>) -> Vec<(&'static str, Answer)> {
        let label = match self.settings.bed {
            Bed::Pod => "run.sh",
            Bed::Container => "container.sh",
        };
        let line = |name| {
            let line = format!(
                "docker run --rm --init --log-driver none --user 1000:1000 --cap-drop ALL \
                 --security-opt \
                 no-new-privileges --network none --read-only --label \
                 workcell-e2e.managed-by={label} --entrypoint cat sha256:01 /opt/workcell/bin/{name}"
            );
            (&*line.leak(), Answer::Exit(0, name))
        };
        let mut script: Vec<_> = BINARIES.into_iter().take(count).map(line).collect();
        if let (Some(answer), Some(end)) = (last, script.last_mut()) {
            end.1 = answer;
        }
        script
    }

    fn make_with(
        &self,
        runner: &mut dyn Runner,
        chown: &mut dyn FnMut(&Path, u32, u32) -> io::Result<()>,
    ) -> Result<Stage, StageError> {
        let inputs = Inputs {
            host: &self.host,
            settings: &self.settings,
            work: self.workdir(),
            image: &Image {
                id: "sha256:01".into(),
            },
            repo: &self.repo,
            tree: &gen_tree(),
        };
        Stage::make(&inputs, runner, chown)
    }

    fn make(&self) -> Result<Stage, StageError> {
        let mut fake = Fake::new(&self.script(3, None));
        let made = self.make_with(&mut fake, &mut |_, _, _| Ok(()));
        if made.is_ok() {
            fake.finish();
        }
        made
    }
}

/// Puts one thing at or beside the stage path.
fn put(f: &Fixture, what: &str) {
    let (stage, beside) = (f.stage(), f.tmp.path().join("beside"));
    let record = |of: &Path| fs::write(f.record(), format!("{}\n", of.display())).unwrap();
    match what {
        "dir" => dir(stage, 0o700),
        "file" => fs::write(stage, "").unwrap(),
        "data" => fs::write(stage.join("data"), "kept").unwrap(),
        "mark" => fs::write(stage.join(MARK), "").unwrap(),
        "770" => chmod(stage, 0o770),
        "707" => chmod(stage, 0o707),
        "link" => {
            dir(&beside, 0o755);
            fs::write(beside.join(MARK), "").unwrap();
            symlink(&beside, stage).unwrap();
        }
        "dangling" => symlink("nowhere", stage).unwrap(),
        "mark-link" => {
            fs::write(&beside, "").unwrap();
            symlink(&beside, stage.join(MARK)).unwrap();
        }
        "mark-dir" => dir(&stage.join(MARK), 0o700),
        "record" => record(stage),
        "other-record" => record(&beside),
        "record-dir" => dir(&f.record(), 0o700),
        "no-parent" => fs::remove_dir(&f.host.var_tmp).unwrap(),
        "open-parent" => chmod(&f.host.var_tmp, 0o777),
        _ => panic!("{what}"),
    }
}

#[test]
fn claim_tells_the_answers_apart_and_make_changes_nothing_of_others() {
    let cases = [
        ("absent", "", ""),
        ("absent", "", "no-parent"),
        ("ours", "", "dir mark"),
        ("ours", "", "dir record"),
        ("foreign", "a link or not", "link"),
        ("foreign", "a link or not", "dangling"),
        ("foreign", "a link or not", "file"),
        ("foreign", "no marker", "dir data record"),
        ("foreign", "no marker", "dir"),
        ("foreign", "no marker", "dir other-record"),
        ("foreign", "writable by group", "dir mark 770"),
        ("foreign", "writable by group", "dir mark 707"),
        ("foreign", "no marker", "dir mark-link"),
        ("foreign", "no marker", "dir mark-dir"),
        ("unknown", "cannot read", "dir record-dir"),
        ("unknown", "writable by group", "dir data open-parent"),
    ];
    for (want, why, things) in cases {
        let f = fixture(Bed::Pod);
        things.split_whitespace().for_each(|what| put(&f, what));
        let (got, said) = match f.claim() {
            Claim::Absent => ("absent", String::new()),
            Claim::Ours(_) => ("ours", String::new()),
            Claim::Foreign(said) => ("foreign", said),
            Claim::Unknown(said) => ("unknown", said),
        };
        assert_eq!(got, want, "{things}: {said}");
        assert!(said.contains(why), "{things}: {said}");
        if got == "foreign" || got == "unknown" {
            let before = snapshot(f.tmp.path());
            let mut fake = Fake::new(&[]);
            let made = f.make_with(&mut fake, &mut |_, _, _| panic!("chown"));
            let error = made.unwrap_err();
            let refused = match error {
                StageError::Foreign(_) => "foreign",
                StageError::Unknown(_) => "unknown",
                _ => "other",
            };
            assert_eq!(refused, want, "{things}: {error}");
            assert!(fake.calls.is_empty(), "{things}");
            assert_eq!(snapshot(f.tmp.path()), before, "{things}");
        }
    }
}

#[test]
fn an_empty_unmarked_dir_needs_a_known_work_dir() {
    let f = fixture(Bed::Pod);
    dir(f.stage(), 0o700);
    fs::write(f.record(), format!("{}\n", f.stage().display())).unwrap();
    let claim = |work: Claim<WorkDir>| Stage::claim(&f.host, &f.settings, &work);
    let unknown = claim(Claim::Unknown("work dir: why".into()));
    assert!(
        matches!(&unknown, Claim::Unknown(why) if why == "work dir: why"),
        "{unknown:?}"
    );
    for work in [Claim::Absent, Claim::Foreign(String::new())] {
        let got = claim(work);
        assert!(matches!(got, Claim::Foreign(_)), "{got:?}");
    }
}

#[test]
fn only_var_tmp_may_be_a_sticky_parent() {
    let f = fixture(Bed::Pod);
    let var_tmp = &f.host.var_tmp;
    assert!(matches!(f.claim(), Claim::Absent));
    f.make().unwrap();
    assert!(matches!(f.claim(), Claim::Ours(_)));
    for mode in [0o777, 0o775] {
        chmod(var_tmp, mode);
        assert!(matches!(f.claim(), Claim::Unknown(_)), "{mode:o}");
    }
    chmod(var_tmp, 0o1777);
    let elsewhere = Host {
        var_tmp: f.tmp.path().join("other"),
        ..f.host.clone()
    };
    let got = Stage::claim(&elsewhere, &f.settings, &f.work);
    assert!(matches!(got, Claim::Unknown(_)), "{got:?}");
    let real = f.tmp.path().join("real");
    fs::rename(var_tmp, &real).unwrap();
    symlink(&real, var_tmp).unwrap();
    assert!(matches!(f.claim(), Claim::Unknown(_)));

    let container = fixture(Bed::Container);
    assert_eq!(container.stage(), container.workdir().path().join("stage"));
    container.make().unwrap();
    assert!(matches!(container.claim(), Claim::Ours(_)));
    let mark = container.stage().join(".created-by-wce2e-container-sh");
    assert!(mark.is_file());
}

#[test]
fn make_leaves_exactly_these_paths_and_stays_closed_until_the_end() {
    let f = fixture(Bed::Pod);
    let stage = f.stage();
    let mut watch = Watch {
        fake: Fake::new(&f.script(3, None)),
        stage,
        record: f.record(),
        seen: Vec::new(),
    };
    let gateway = stage.join("gen/agentgateway");
    let mut owned = Vec::new();
    f.make_with(&mut watch, &mut |path, uid, gid| {
        assert_eq!((mode_of(stage), mode_of(&gateway)), (0o700, 0o700));
        for (name, (mode, _)) in snapshot(&gateway) {
            let is_dir = gateway.join(&name).is_dir();
            let want = if is_dir { 0o700 } else { 0o600 };
            assert_eq!(mode, want, "{name}");
        }
        assert_eq!((uid, gid), (1001, 1001));
        owned.push(path.to_path_buf());
        Ok(())
    })
    .unwrap();
    watch.fake.finish();
    let record = Some((0o600, format!("{}\n", stage.display())));
    assert_eq!(watch.seen, vec![(0o700, record); 3]);
    for (i, path) in owned.iter().enumerate() {
        let later = owned[i + 1..].iter().any(|p| p.starts_with(path));
        assert!(!later, "{} before what is in it", path.display());
    }
    owned.sort();
    let want = ["", "/certs", "/certs/key", "/config.yaml"];
    let want = want.map(|tail| PathBuf::from(format!("{}{tail}", gateway.display())));
    assert_eq!(owned, want);

    assert_eq!(mode_of(stage), 0o755);
    let mut made = snapshot(stage);
    let mark = made.remove(MARK);
    assert_eq!(mark, Some((0o600, Vec::new())));
    let modes = made
        .iter()
        .map(|(name, (mode, _))| format!("{name}:{mode:o}"));
    let want: Vec<_> = MADE.split_whitespace().collect();
    assert_eq!(modes.collect::<Vec<_>>(), want);
    let text = |name: &str| String::from_utf8(made[name].1.clone()).unwrap();
    for name in BINARIES {
        assert_eq!(text(&format!("bin/{name}")), name);
    }
    for name in GEN {
        assert_eq!(text(&format!("gen/{name}")), name);
    }
    assert_eq!(text("measured-versions"), "1.0\n");
    assert_eq!(text("workflows/a.yaml"), "a: 1\n");
    assert_eq!(text("workflows/b.yaml"), "b: 1\n");
}

#[test]
fn make_replaces_our_old_stage_and_follows_no_link() {
    let f = fixture(Bed::Pod);
    let outside = f.tmp.path().join("outside");
    dir(&outside, 0o755);
    fs::write(outside.join("kept"), "kept").unwrap();
    // A record that is a link is replaced, not written through.
    symlink(outside.join("kept"), f.record()).unwrap();
    f.make().unwrap();
    let first = snapshot(f.stage());
    fs::write(f.stage().join("gen/extra"), "").unwrap();
    symlink(&outside, f.stage().join("bin/link")).unwrap();
    symlink(&outside, f.stage().join("link")).unwrap();
    f.make().unwrap();
    assert_eq!(snapshot(f.stage()), first);
    assert_eq!(fs::read_to_string(outside.join("kept")).unwrap(), "kept");
}

#[test]
fn a_make_that_stops_stays_closed_and_the_next_one_succeeds() {
    for case in ["binary", "interrupt", "chown", "no workflow"] {
        let f = fixture(Bed::Pod);
        let (count, last) = match case {
            "binary" => (2, Some(FAIL)),
            "interrupt" => (2, Some(Answer::Interrupted(Interrupt))),
            _ => (3, None),
        };
        let (from, aside) = (f.source("workflows"), f.tmp.path().join("aside"));
        if case == "no workflow" {
            fs::rename(&from, &aside).unwrap();
            dir(&from, 0o755);
        }
        let mut fake = Fake::new(&f.script(count, last));
        let error = f
            .make_with(&mut fake, &mut |_, _, _| match case {
                "chown" => Err(io::ErrorKind::PermissionDenied.into()),
                _ => Ok(()),
            })
            .unwrap_err();
        fake.finish();
        let ran = match &error {
            StageError::Image(ImageRunError::Run(e)) => Some(e),
            _ => None,
        };
        let right = match case {
            "binary" => matches!(ran, Some(RunError::Failed { .. })),
            "interrupt" => matches!(ran, Some(RunError::Interrupted(Interrupt))),
            "chown" => matches!(&error, StageError::Io { .. }),
            _ => matches!(&error, StageError::NoWorkflows(dir) if *dir == from),
        };
        assert!(right, "{case}: {error}");
        assert_eq!(mode_of(f.stage()), 0o700, "{case}");
        assert!(matches!(f.claim(), Claim::Ours(_)), "{case}");
        if case == "no workflow" {
            fs::remove_dir(&from).unwrap();
            fs::rename(&aside, &from).unwrap();
        }
        f.make().unwrap();
        assert_eq!(mode_of(f.stage()), 0o755, "{case}");
    }
}

#[test]
fn restage_renews_the_repo_files_only() {
    let f = fixture(Bed::Pod);
    let stage = f.make().unwrap();
    let workflows = f.stage().join("workflows");
    let inode = workflows.metadata().unwrap().ino();
    let target = f.tmp.path().join("target");
    fs::write(&target, "kept").unwrap();
    for name in ["workflows/a.yaml", "measured-versions"] {
        fs::remove_file(f.stage().join(name)).unwrap();
        symlink(&target, f.stage().join(name)).unwrap();
    }
    fs::write(f.stage().join("bin/workcell"), "old").unwrap();
    fs::write(f.stage().join("gen/extra"), "").unwrap();
    fs::write(f.source("workflows/a.yaml"), "a: 2\r\n").unwrap();
    fs::write(f.source("measured-versions"), "2.0\r\n").unwrap();
    fs::remove_file(f.source("workflows/b.yaml")).unwrap();
    let mut want = snapshot(f.stage());
    want.remove("workflows/b.yaml");
    want.insert("workflows/a.yaml".into(), (0o644, b"a: 2\n".to_vec()));
    want.insert("measured-versions".into(), (0o644, b"2.0\n".to_vec()));
    stage.restage(&f.repo).unwrap();
    assert_eq!(snapshot(f.stage()), want);
    assert_eq!(workflows.metadata().unwrap().ino(), inode);
    assert_eq!(fs::read_to_string(&target).unwrap(), "kept");

    let outside = f.tmp.path().join("outside");
    dir(&outside, 0o755);
    fs::write(outside.join("kept"), "").unwrap();
    fs::remove_dir_all(&workflows).unwrap();
    symlink(&outside, &workflows).unwrap();
    stage.restage(&f.repo).unwrap();
    assert_eq!(snapshot(f.stage()), want);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);

    // All of the repo is read before anything changes.
    fs::remove_file(f.source("measured-versions")).unwrap();
    let error = stage.restage(&f.repo).unwrap_err();
    assert!(matches!(error, StageError::Io { .. }), "{error}");
    fs::remove_file(f.source("workflows/a.yaml")).unwrap();
    let error = stage.restage(&f.repo).unwrap_err();
    assert!(matches!(error, StageError::NoWorkflows(_)), "{error}");
    assert_eq!(snapshot(f.stage()), want);
}

#[test]
fn remove_has_four_outcomes_and_follows_no_link() {
    let f = fixture(Bed::Pod);
    let removed = || remove(&f.host, &f.settings, &f.work);
    assert!(matches!(removed(), Outcome::Nothing(_)));

    let target = f.tmp.path().join("target");
    dir(&target, 0o755);
    fs::write(target.join(MARK), "").unwrap();
    symlink(&target, f.stage()).unwrap();
    assert!(matches!(removed(), Outcome::LeftAlone(_)));
    assert!(f.stage().is_symlink() && target.join(MARK).is_file());
    fs::remove_file(f.stage()).unwrap();

    f.make().unwrap();
    chmod(&f.host.var_tmp, 0o777);
    assert!(matches!(removed(), Outcome::Failed(_)));
    assert!(f.stage().join("bin/workcell").is_file() && f.record().is_file());
    chmod(&f.host.var_tmp, 0o1777);

    symlink(&target, f.stage().join("link")).unwrap();
    symlink(&target, f.stage().join("gen/link")).unwrap();
    assert!(matches!(removed(), Outcome::Done(_)));
    assert!(!f.stage().exists() && !f.record().exists());
    assert!(target.join(MARK).is_file());
}

/// What a kill leaves between the marker and the directory, in either direction.
#[test]
fn an_empty_recorded_dir_is_made_anew_and_removed() {
    let f = fixture(Bed::Pod);
    let left_by_a_kill = || {
        dir(f.stage(), 0o700);
        fs::write(f.record(), format!("{}\n", f.stage().display())).unwrap();
    };
    left_by_a_kill();
    f.make().unwrap();
    assert!(f.stage().join(MARK).is_file());
    let removed = || remove(&f.host, &f.settings, &f.work);
    assert!(matches!(removed(), Outcome::Done(_)));
    left_by_a_kill();
    assert!(matches!(removed(), Outcome::Done(_)));
    assert!(!f.stage().exists() && !f.record().exists());
}

#[test]
fn the_real_chown_follows_no_link() {
    let tmp = TempDir::new("live-host-chown");
    let meta = tmp.path().metadata().unwrap();
    let link = tmp.path().join("link");
    symlink("nowhere", &link).unwrap();
    chown(&link, meta.uid(), meta.gid()).unwrap();
}
