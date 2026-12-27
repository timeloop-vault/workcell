//! The builder and image module: the claims, the build and the removals. The builder and image
//! scenarios of the shell driver's former stub tests are among them.

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use workcell_live_host::Claim;
use workcell_live_host::docker::{
    Builder, DockerError, build_image, claim_builder, claim_image, ensure_builder, remove_builder,
    remove_image,
};
use workcell_live_host::paths::Host;
use workcell_live_host::runner::{Cmd, Done, RunError, Runner};
use workcell_live_host::settings::{Bed, Settings};
use workcell_live_host::signal::Stop::{self, Interrupt};
use workcell_live_host::teardown::{Outcome, Step, tear_down};
use workcell_live_host::work::WorkDir;
use workcell_testkit::TempDir;

use crate::fake::{Answer, FAIL, Fake, OK};

type Line = (&'static str, Answer);

const IMG: &str = "workcell-e2e-pod:dev";
const NONCE: &str = "0a1b2c3d";
const NODE: &str = "workcell-e2e-pod-0a1b2c3d\n";

const INSPECT: &str = "docker image inspect -f {{.Id}} \
     {{index .Config.Labels \"workcell-e2e.managed-by\"}} workcell-e2e-pod:dev";
const LS: &str = "docker image ls --quiet workcell-e2e-pod:dev";
const BLS: &str = "docker buildx ls";
const BINSPECT: &str = "docker buildx inspect workcell-e2e-pod";
const CREATE: &str = "docker buildx create --name workcell-e2e-pod --node \
     workcell-e2e-pod-0a1b2c3d --driver docker-container";
const BOOT: &str = "docker buildx inspect --bootstrap workcell-e2e-pod";
const RMI: &str = "docker rmi workcell-e2e-pod:dev";
const BRM: &str = "docker buildx rm workcell-e2e-pod";

const fn says(stdout: &'static str) -> Answer {
    Answer::Exit(0, stdout)
}

const LISTED: Line = (
    BLS,
    says(
        "NAME/NODE DRIVER/ENDPOINT\nworkcell-e2e-pod docker-container\n \\_ n unix\ndefault* docker\n",
    ),
);
const UNLISTED: Line = (BLS, says("NAME/NODE DRIVER/ENDPOINT\ndefault* docker\n"));
const NODES: &str = "Name: workcell-e2e-pod\n\nNodes:\nName: workcell-e2e-pod-0a1b2c3d\n";
const INFO: Line = (BINSPECT, says(NODES));
const BROKEN: Line = (
    BINSPECT,
    says("Name: workcell-e2e-pod\nDriver: docker-container\nError: no context\n"),
);
const OURS_B: [Line; 2] = [LISTED, INFO];
const OURS_I: Line = (INSPECT, says("sha256:01 run.sh\n"));
const NEW_I: Line = (INSPECT, says("sha256:02 run.sh\n"));
const FOREIGN_I: Line = (INSPECT, says("sha256:01 \n"));
const NO_I: [Line; 2] = [(INSPECT, FAIL), (LS, OK)];
const UNKNOWN_I: [Line; 2] = [(INSPECT, FAIL), (LS, says("01\n"))];

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

/// A work dir that is ours, in a trust root of its own.
fn tree() -> (TempDir, WorkDir) {
    let tmp = TempDir::new("live-host-docker");
    chmod(tmp.path(), 0o755);
    let path = tmp.path().join("workcell-e2e");
    let work = WorkDir::prepare(&host(tmp.path()), Bed::Pod, &path).unwrap();
    (tmp, work)
}

/// A host that trusts `root` and its owner.
fn host(root: &Path) -> Host {
    Host {
        root_uid: root.metadata().unwrap().uid(),
        trust_root: root.to_path_buf(),
        ..Host::real()
    }
}

/// The claim on a work dir of [`tree`].
fn claim(work: &WorkDir) -> Claim<WorkDir> {
    let root = work.path().parent().unwrap();
    WorkDir::claim(&host(root), Bed::Pod, work.path())
}

fn record(work: &WorkDir) -> Option<String> {
    fs::read_to_string(work.path().join("builder")).ok()
}

fn set_record(work: &WorkDir, text: &str) {
    fs::write(work.path().join("builder"), text).unwrap();
}

/// Runs `body` against the script, of which every command must run.
fn run<T>(script: &[Line], body: impl FnOnce(&mut Fake) -> T) -> T {
    let mut fake = Fake::new(script);
    let got = body(&mut fake);
    fake.finish();
    got
}

fn kind<T>(claim: &Claim<T>) -> &'static str {
    match claim {
        Claim::Absent => "absent",
        Claim::Ours(_) => "ours",
        Claim::Foreign(_) => "foreign",
        Claim::Unknown(_) => "unknown",
    }
}

#[test]
fn claim_image_answers() {
    let no_start = (INSPECT, Answer::NoStart);
    let stopped = (INSPECT, Answer::Interrupted(Interrupt));
    let cases: [(&str, &[Line]); 11] = [
        ("ours", &[OURS_I]),
        ("foreign", &[(INSPECT, says("sha256:01 someone\n"))]),
        ("foreign", &[FOREIGN_I]),
        ("foreign", &[(INSPECT, says("sha256:01 container.sh\n"))]),
        ("absent", &NO_I),
        ("unknown", &UNKNOWN_I),
        ("unknown", &[(INSPECT, FAIL), (LS, FAIL)]),
        ("unknown", &[no_start]),
        ("unknown", &[stopped]),
        ("unknown", &[(INSPECT, says(" run.sh\n"))]),
        ("unknown", &[(INSPECT, OK)]),
    ];
    for (i, (want, script)) in cases.into_iter().enumerate() {
        let got = run(script, |fake| claim_image(Bed::Pod, IMG, fake));
        assert_eq!(kind(&got), want, "case {i}: {got:?}");
        if let Claim::Ours(image) = got {
            assert_eq!(image.id, "sha256:01");
        }
    }
}

#[test]
fn an_image_without_a_tag_is_listed_as_latest() {
    for (image, listed) in [
        ("name", "name:latest"),
        ("host:5000/name", "host:5000/name:latest"),
        ("name:tag", "name:tag"),
        ("name@sha256:01", "name@sha256:01"),
        ("docker.io/library/x:dev", "x:dev"),
        ("docker.io/me/x", "me/x:latest"),
        ("library/x", "x:latest"),
    ] {
        let inspect = INSPECT.replace(IMG, image).leak();
        let list = LS.replace(IMG, listed).leak();
        let script = [(&*inspect, FAIL), (&*list, OK)];
        let got = run(&script, |fake| claim_image(Bed::Pod, image, fake));
        assert_eq!(got, Claim::Absent, "{image}");
    }
}

#[test]
fn claim_builder_answers() {
    // What the record holds, the script and the answer.
    let starred = (BLS, says("workcell-e2e-pod* docker-container\n"));
    let longer = (BLS, says("workcell-e2e-pod2 docker-container\n"));
    let row = (BLS, says("default docker\n  workcell-e2e-pod unix\n"));
    let own_name = (
        BINSPECT,
        says("Name: workcell-e2e-pod-0a1b2c3d\nNodes:\nName: other\n"),
    );
    let other = Some("workcell-e2e-pod-ffffffff\n");
    let broken = [LISTED, BROKEN];
    let cases: [(&str, Option<&str>, &[Line]); 14] = [
        ("absent", Some(NODE), &[UNLISTED]),
        ("ours", Some(NODE), &OURS_B),
        ("ours", Some(NODE), &[starred, INFO]),
        ("absent", Some(NODE), &[longer]),
        ("absent", Some(NODE), &[row]),
        ("foreign", None, &OURS_B),
        ("foreign", Some(""), &OURS_B),
        ("foreign", other, &OURS_B),
        ("foreign", Some(NODE), &[LISTED, own_name]),
        ("unknown", Some(NODE), &[(BLS, FAIL)]),
        ("unknown", Some(NODE), &[LISTED, (BINSPECT, FAIL)]),
        ("unknown", Some(NODE), &broken),
        ("foreign", None, &broken),
        ("foreign", Some(""), &broken),
    ];
    for (i, (want, text, script)) in cases.into_iter().enumerate() {
        let (_tmp, work) = tree();
        if let Some(text) = text {
            set_record(&work, text);
        }
        let got = run(script, |fake| claim_builder(Bed::Pod, &claim(&work), fake));
        assert_eq!(kind(&got), want, "case {i}: {got:?}");
    }
}

#[test]
fn claim_builder_by_the_claim_on_the_work_dir() {
    let cases = [
        ("foreign", Claim::Absent),
        ("foreign", Claim::Foreign("theirs".to_owned())),
        ("unknown", Claim::Unknown("no marker read".to_owned())),
    ];
    for (want, work) in cases {
        let got = run(&OURS_B, |fake| claim_builder(Bed::Pod, &work, fake));
        assert_eq!(kind(&got), want, "{got:?}");
        if let Claim::Unknown(why) = got {
            assert!(why.contains("no marker read"), "{why}");
        }
        let got = run(&[UNLISTED], |fake| claim_builder(Bed::Pod, &work, fake));
        assert_eq!(got, Claim::Absent);
    }
    let (_tmp, work) = tree();
    fs::create_dir(work.path().join("builder")).unwrap();
    let got = run(&OURS_B, |fake| claim_builder(Bed::Pod, &claim(&work), fake));
    assert_eq!(kind(&got), "unknown", "{got:?}");
}

fn ensure(work: &WorkDir, script: &[Line]) -> Result<Builder, DockerError> {
    run(script, |fake| ensure_builder(Bed::Pod, work, NONCE, fake))
}

#[test]
fn a_builder_is_created_once() {
    let (_tmp, work) = tree();
    ensure(&work, &[UNLISTED, (CREATE, OK), (BOOT, OK)]).unwrap();
    assert_eq!(record(&work).as_deref(), Some(NODE));
    ensure(&work, &[LISTED, INFO, (BOOT, OK)]).unwrap();
    assert_eq!(record(&work).as_deref(), Some(NODE));
}

/// Notes what the record holds when the create command arrives.
struct AtCreate<'a> {
    inner: Fake,
    work: &'a WorkDir,
    seen: Vec<Option<String>>,
}

impl Runner for AtCreate<'_> {
    fn run(&mut self, cmd: &Cmd) -> Result<Done, RunError> {
        if cmd.to_string() == CREATE {
            self.seen.push(record(self.work));
        }
        self.inner.run(cmd)
    }

    fn take_stop(&mut self) -> Option<Stop> {
        self.inner.take_stop()
    }
}

#[test]
fn the_record_is_written_before_the_create() {
    let (_tmp, work) = tree();
    let mut runner = AtCreate {
        inner: Fake::new(&[UNLISTED, (CREATE, OK), (BOOT, OK)]),
        work: &work,
        seen: Vec::new(),
    };
    ensure_builder(Bed::Pod, &work, NONCE, &mut runner).unwrap();
    runner.inner.finish();
    assert_eq!(runner.seen, [Some(NODE.to_owned())]);
}

#[test]
fn a_foreign_or_unknown_builder_is_not_created() {
    for text in [None, Some("workcell-e2e-pod-ffffffff\n")] {
        let (_tmp, work) = tree();
        if let Some(text) = text {
            set_record(&work, text);
        }
        let error = ensure(&work, &OURS_B).unwrap_err();
        assert!(matches!(error, DockerError::Foreign(_)), "{error}");
        assert!(error.to_string().contains("no record shows"), "{error}");
        let error = ensure(&work, &[(BLS, FAIL)]).unwrap_err();
        assert!(matches!(error, DockerError::Unknown(_)), "{error}");
        assert_eq!(record(&work).as_deref(), text);
    }
    let (_tmp, work) = tree();
    set_record(&work, NODE);
    let error = ensure(&work, &[LISTED, BROKEN]).unwrap_err();
    assert!(matches!(error, DockerError::Unknown(_)), "{error}");
    let want = "buildx cannot load builder workcell-e2e-pod: no context";
    assert_eq!(error.to_string(), want);
}

#[test]
fn a_failed_create_or_bootstrap_keeps_the_record() {
    let stopped = Answer::Interrupted(Interrupt);
    let cases: [&[Line]; 3] = [
        &[UNLISTED, (CREATE, FAIL)],
        &[UNLISTED, (CREATE, stopped)],
        &[UNLISTED, (CREATE, OK), (BOOT, FAIL)],
    ];
    for script in cases {
        let (_tmp, work) = tree();
        let error = ensure(&work, script).unwrap_err();
        assert!(matches!(error, DockerError::Run(_)), "{error}");
        assert_eq!(record(&work).as_deref(), Some(NODE));
        // A builder that is listed with that node is then the bed's.
        let got = run(&OURS_B, |fake| claim_builder(Bed::Pod, &claim(&work), fake));
        assert_eq!(kind(&got), "ours", "{got:?}");
    }
}

fn settings(bed: Bed, env: &[(&str, &str)]) -> Settings {
    Settings::read(bed, &Host::real(), |name| {
        let set = env.iter().find(|(n, _)| *n == name).map(|(_, v)| *v);
        set.or((name == "HOME").then_some("/home/user"))
            .map(OsString::from)
    })
    .ok()
    .unwrap()
}

/// A repo with the one input a build cannot do without.
fn small_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("scripts/live-e2e")).unwrap();
    fs::write(
        repo.join("scripts/live-e2e/Dockerfile"),
        "FROM a\r\nRUN b\r\n",
    )
    .unwrap();
    repo
}

/// The build command of `bed` in `work`, with the images of its settings.
fn build_line(work: &WorkDir, bed: &str, label: &str, rust: &str, node: &str) -> &'static str {
    let work = work.path().display();
    format!(
        "docker buildx build --builder workcell-e2e-{bed} --load --provenance=false \
         --progress=plain -t workcell-e2e-{bed}:dev -f {work}/Dockerfile \
         --label workcell-e2e.managed-by={label} --build-arg RUST_IMAGE={rust} \
         --build-arg NODE_IMAGE={node} {work}/ctx"
    )
    .leak()
}

fn default_build(work: &WorkDir) -> &'static str {
    let (rust, node) = ("rust:1-bookworm", "node:22-bookworm-slim");
    build_line(work, "pod", "run.sh", rust, node)
}

/// A builder that is ours, with its record in `work`.
fn builder(work: &WorkDir) -> Builder {
    set_record(work, NODE);
    ensure(work, &[LISTED, INFO, (BOOT, OK)]).unwrap()
}

fn build(tmp: &TempDir, work: &WorkDir, script: &[Line]) -> Result<String, DockerError> {
    let repo = tmp.path().join("repo");
    let builder = builder(work);
    let settings = settings(Bed::Pod, &[]);
    let built = run(script, |fake| {
        build_image(&builder, &settings, &repo, work, fake)
    });
    built.map(|image| image.id)
}

#[test]
fn the_build_command_of_each_bed_and_of_custom_images() {
    let (tmp, work) = tree();
    let repo = small_repo(tmp.path());
    let custom = [
        ("WORKCELL_E2E_RUST_IMAGE", "example.com/rust:2"),
        ("WORKCELL_E2E_NODE_IMAGE", "example.com/node:3"),
    ];
    let defaults = ["rust:1-bookworm", "node:22-bookworm-slim"];
    let cases = [
        (Bed::Pod, "run.sh", &[][..], defaults),
        (Bed::Container, "container.sh", &[][..], defaults),
        (Bed::Pod, "run.sh", &custom[..], [custom[0].1, custom[1].1]),
    ];
    for (bed, label, env, [rust, node]) in cases {
        let name = bed.as_str();
        // The builder of each bed has its own names.
        let here = |line: &str| &*line.replace("-pod", &format!("-{name}")).leak();
        set_record(&work, here(NODE));
        let ours = [
            (BLS, says(here("workcell-e2e-pod docker-container\n"))),
            (here(BINSPECT), says(here(NODES))),
            (here(BOOT), OK),
        ];
        let builder = run(&ours, |fake| ensure_builder(bed, &work, NONCE, fake)).unwrap();
        let found = says(format!("sha256:02 {label}\n").leak());
        let script = [
            (here(INSPECT), found),
            (build_line(&work, name, label, rust, node), OK),
            (here(INSPECT), found),
        ];
        let settings = settings(bed, env);
        let image = run(&script, |fake| {
            build_image(&builder, &settings, &repo, &work, fake)
        });
        assert_eq!(image.unwrap().id, "sha256:02");
    }
    let dockerfile = fs::read(work.path().join("Dockerfile")).unwrap();
    assert_eq!(dockerfile, b"FROM a\nRUN b\n");
}

/// All below `root`, relative to it and sorted. Follows no link.
fn listing(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(path.clone());
            }
            let relative = path.strip_prefix(root).unwrap();
            found.push(relative.to_str().unwrap().to_owned());
        }
    }
    found.sort();
    found
}

#[test]
fn the_context_holds_the_cargo_inputs_and_nothing_else() {
    let (tmp, work) = tree();
    let repo = small_repo(tmp.path());
    let outside = tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret"), "").unwrap();
    for file in [
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain",
        "rust-toolchain.toml",
        "rustfmt.toml",
        "crates/x/src/lib.rs",
        "crates/x/run.sh",
        "crates/x/target/out",
        "target/out",
        "spikes/s/main.rs",
        ".git/HEAD",
        ".env",
        "README.md",
    ] {
        let path = repo.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, file).unwrap();
    }
    chmod(&repo.join("crates/x/run.sh"), 0o751);
    symlink(&outside, repo.join("crates/x/link")).unwrap();
    let stale = work.path().join("ctx/stale");
    fs::create_dir_all(&stale).unwrap();

    let script = [OURS_I, (default_build(&work), OK), NEW_I];
    build(&tmp, &work, &script).unwrap();

    let context = work.path().join("ctx");
    let want = [
        "Cargo.lock",
        "Cargo.toml",
        "crates",
        "crates/x",
        "crates/x/link",
        "crates/x/run.sh",
        "crates/x/src",
        "crates/x/src/lib.rs",
        "rust-toolchain",
        "rust-toolchain.toml",
        "rustfmt.toml",
    ];
    assert_eq!(listing(&context), want);
    let mode = context.join("crates/x/run.sh").metadata().unwrap().mode();
    assert_eq!(mode & 0o7777, 0o751);
    assert_eq!(
        fs::read_link(context.join("crates/x/link")).unwrap(),
        outside
    );
}

#[test]
fn optional_inputs_may_be_missing() {
    let (tmp, work) = tree();
    small_repo(tmp.path());
    let [no, list] = NO_I;
    let script = [no, list, (default_build(&work), OK), NEW_I];
    assert_eq!(build(&tmp, &work, &script).unwrap(), "sha256:02");
    assert_eq!(listing(&work.path().join("ctx")), Vec::<String>::new());
}

#[test]
fn a_foreign_or_unknown_image_is_not_built_over() {
    let (tmp, work) = tree();
    small_repo(tmp.path());
    let error = build(&tmp, &work, &[FOREIGN_I]).unwrap_err();
    assert!(matches!(error, DockerError::Foreign(_)), "{error}");
    assert!(error.to_string().contains("set WORKCELL_E2E_IMAGE"));
    let error = build(&tmp, &work, &UNKNOWN_I).unwrap_err();
    assert!(matches!(error, DockerError::Unknown(_)), "{error}");
    assert!(!work.path().join("ctx").exists());
    assert!(!work.path().join("Dockerfile").exists());
}

#[test]
fn a_build_that_fails_or_leaves_no_image_of_ours_is_an_error() {
    let (tmp, work) = tree();
    small_repo(tmp.path());
    let line = default_build(&work);
    let error = build(&tmp, &work, &[OURS_I, (line, FAIL)]).unwrap_err();
    assert!(matches!(error, DockerError::Run(_)), "{error}");
    for after in [&NO_I[..], &[FOREIGN_I], &UNKNOWN_I] {
        let script = [&[OURS_I, (line, OK)], after].concat();
        let error = build(&tmp, &work, &script).unwrap_err();
        assert!(matches!(error, DockerError::NotBuilt(_)), "{error}");
    }
}

#[test]
fn the_build_is_saved_to_a_new_log() {
    let (tmp, work) = tree();
    small_repo(tmp.path());
    let line = default_build(&work);
    let log = work.path().join("build.log");
    let elsewhere = tmp.path().join("elsewhere");
    fs::write(&elsewhere, "kept").unwrap();
    symlink(&elsewhere, &log).unwrap();
    for said in ["first build\n", "second\n"] {
        let script = [OURS_I, (line, Answer::Exit(0, said)), NEW_I];
        build(&tmp, &work, &script).unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), said);
        assert_eq!(log.symlink_metadata().unwrap().mode() & 0o7777, 0o600);
    }
    assert_eq!(fs::read_to_string(elsewhere).unwrap(), "kept");

    for (code, how) in [
        (Some(0), "exited with 0, but"),
        (Some(1), "failed with exit code 1, and"),
        (None, "was ended by a signal, and"),
    ] {
        let script = [OURS_I, (line, Answer::Unsaved(code, ""))];
        let error = build(&tmp, &work, &script).unwrap_err().to_string();
        let said = format!("{how} its output was not all saved: ");
        assert!(error.contains(&said), "{error}");
    }
}

fn outcome(got: &Outcome) -> &'static str {
    match got {
        Outcome::Done(_) => "done",
        Outcome::Nothing(_) => "nothing",
        Outcome::LeftAlone(_) => "left",
        Outcome::Failed(_) => "failed",
        Outcome::Skipped(_) => "skipped",
    }
}

#[test]
fn remove_image_by_claim() {
    let cases: [(&str, &[Line]); 5] = [
        ("done", &[OURS_I, (RMI, OK)]),
        ("failed", &[OURS_I, (RMI, FAIL)]),
        ("nothing", &NO_I),
        ("left", &[FOREIGN_I]),
        ("failed", &UNKNOWN_I),
    ];
    for (want, script) in cases {
        let got = run(script, |fake| remove_image(Bed::Pod, IMG, fake));
        assert_eq!(outcome(&got), want, "{got:?}");
    }
}

#[test]
fn remove_builder_by_claim_keeps_the_record_for_a_retry() {
    let (_tmp, work) = tree();
    set_record(&work, NODE);
    let foreign = (BINSPECT, says("Nodes:\nName: theirs0\n"));
    let cases: [(&str, &[Line]); 6] = [
        ("failed", &[LISTED, BROKEN]),
        ("failed", &[LISTED, INFO, (BRM, FAIL)]),
        ("failed", &[(BLS, FAIL)]),
        ("left", &[LISTED, foreign]),
        ("nothing", &[UNLISTED]),
        // The retry after the failures.
        ("done", &[LISTED, INFO, (BRM, OK)]),
    ];
    for (want, script) in cases {
        let got = run(script, |fake| remove_builder(Bed::Pod, &claim(&work), fake));
        assert_eq!(outcome(&got), want, "{got:?}");
        assert_eq!(record(&work).as_deref(), Some(NODE));
    }
}

const PURGE: &[Step<Claim<WorkDir>>] = &[
    Step {
        name: "image",
        needs: &[],
        act: |_, runner| remove_image(Bed::Pod, IMG, runner),
    },
    Step {
        name: "builder",
        needs: &[],
        act: |work, runner| remove_builder(Bed::Pod, work, runner),
    },
];

#[test]
fn a_bad_image_step_does_not_stop_the_builder_step() {
    let gone = [LISTED, INFO, (BRM, OK)];
    let theirs = [LISTED, (BINSPECT, says("Nodes:\nName: theirs0\n"))];
    let cases: [(u8, &[Line], &[Line]); 3] = [
        (1, &UNKNOWN_I, &gone),
        (1, &[OURS_I, (RMI, FAIL)], &gone),
        (0, &[FOREIGN_I], &theirs),
    ];
    for (want, image, builder) in cases {
        let (_tmp, work) = tree();
        set_record(&work, NODE);
        let script = [image, builder].concat();
        let report = run(&script, |fake| {
            tear_down(PURGE, &mut claim(&work), fake, &mut Vec::new())
        });
        assert_eq!(report.code(), want);
    }
}

#[test]
fn up_then_purge_prunes_nothing_and_removes_only_the_bed_image() {
    let (tmp, work) = tree();
    let repo = small_repo(tmp.path());
    let settings = settings(Bed::Pod, &[]);
    let [no, list] = NO_I;
    let line = default_build(&work);
    let up = [
        UNLISTED,
        (CREATE, OK),
        (BOOT, OK),
        no,
        list,
        (line, OK),
        NEW_I,
    ];
    let purge = [NEW_I, (RMI, OK), LISTED, INFO, (BRM, OK)];
    let mut fake = Fake::new(&[&up[..], &purge].concat());
    let builder = ensure_builder(Bed::Pod, &work, NONCE, &mut fake).unwrap();
    build_image(&builder, &settings, &repo, &work, &mut fake).unwrap();
    let report = tear_down(PURGE, &mut claim(&work), &mut fake, &mut Vec::new());
    fake.finish();
    assert_eq!(report.code(), 0);

    let mut args = fake.calls.iter().flat_map(|call| &call.args);
    assert!(args.all(|arg| !arg.contains("prune")));
    let removed: Vec<_> = fake
        .calls
        .iter()
        .filter(|call| call.args.iter().any(|arg| arg == "rmi"))
        .map(|call| call.args.clone())
        .collect();
    assert_eq!(removed, [["rmi", IMG]]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_nonce_is_eight_characters_of_a_node_name() {
    let nonce = workcell_live_host::docker::nonce().unwrap();
    assert_eq!(nonce.len(), 8, "{nonce}");
    assert!(nonce.chars().all(|c| c.is_ascii_hexdigit()), "{nonce}");
}
