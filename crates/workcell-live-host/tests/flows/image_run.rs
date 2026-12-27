//! The throwaway containers: their exact command lines, and what is done with their output.

use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use workcell_live_host::archive::Tree;
use workcell_live_host::docker::Image;
use workcell_live_host::image_run::{BINARIES, ImageRunError, bwrap_gate, generate, read_binary};
use workcell_live_host::paths::Host;
use workcell_live_host::runner::{CAPTURE_LIMIT, RunError};
use workcell_live_host::secrets::Owners;
use workcell_live_host::settings::{Bed, Settings};
use workcell_live_host::signal::Stop::Interrupt;
use workcell_live_host::work::WorkDir;
use workcell_testkit::TempDir;

use crate::fake::{Answer, FAIL, Fake, OK};

const KEY: &str = "sk-test-not-a-real-key";
const URL: &str = "http://models.example.com/v1";

const POD: &str = "docker run --rm --init --log-driver none --user 1000:1000 \
     --cap-drop ALL --security-opt no-new-privileges --network none --read-only --label workcell-e2e.managed-by=run.sh";
const CONTAINER: &str = "docker run --rm --init --log-driver none --user 1000:1000 \
     --cap-drop ALL --security-opt no-new-privileges --network none --read-only --label workcell-e2e.managed-by=container.sh";
const GATE: &str = "-v {work}/measured-versions:/measured-versions:ro --entrypoint \
     /opt/workcell/bin/workcell-live-checks sha256:01 bwrap-gate --measured-versions \
     /measured-versions --image";
const GENERATE: &str = "--tmpfs /tmp:rw,nosuid,nodev,uid=1000,gid=1000 -v {work}/config:/cfg:ro \
     --entrypoint bash sha256:01 -c set -e; /opt/workcell/bin/workcell generate --harness \"$1\" \
     /cfg /tmp/gen >&2; tar --format=ustar -cf - -C /tmp/gen . sh";
const RENDER: &str = "-i --entrypoint /opt/workcell/bin/workcell-live-checks sha256:01 \
     render-config --model m";
const CAT: &str = "--entrypoint cat sha256:01 /opt/workcell/bin";

struct Fixture {
    tmp: TempDir,
    repo: PathBuf,
    work: WorkDir,
    settings: Settings,
    owners: Owners,
    image: Image,
}

fn fixture(bed: Bed, mode: &str) -> Fixture {
    let tmp = TempDir::new("live-host-image-run");
    fs::set_permissions(tmp.path(), Permissions::from_mode(0o755)).unwrap();
    let host = Host {
        root_uid: tmp.path().metadata().unwrap().uid(),
        trust_root: tmp.path().to_path_buf(),
        ..Host::real()
    };
    let work = WorkDir::prepare(&host, bed, &tmp.path().join("workcell-e2e")).unwrap();
    let repo = tmp.path().join("repo");
    let scripts = repo.join("scripts/live-e2e");
    fs::create_dir_all(scripts.join("config")).unwrap();
    for (name, text) in [
        ("measured-versions", "1.0\r\n2.0\r\n"),
        ("config/workcell.yaml", "claude: 1\r\n"),
        ("config/workcell-opencode.yaml", "opencode: 1\r\n"),
    ] {
        fs::write(scripts.join(name), text).unwrap();
    }
    let key = tmp.path().join("key");
    fs::write(&key, KEY).unwrap();
    let env = [
        ("HOME", "/home/user"),
        ("WORKCELL_E2E_MODE", mode),
        ("WORKCELL_E2E_UPSTREAM", URL),
        ("WORKCELL_E2E_MODEL", "m"),
        ("WORKCELL_E2E_TOKEN_FILE", key.to_str().unwrap()),
    ];
    let get = |name: &str| env.iter().find(|(n, _)| *n == name).map(|(_, v)| v.into());
    let settings = Settings::read(bed, &Host::real(), get).ok().unwrap();
    Fixture {
        owners: Owners::new(&host, get).unwrap(),
        image: Image {
            id: "sha256:01".into(),
        },
        tmp,
        repo,
        work,
        settings,
    }
}

impl Fixture {
    fn line(&self, rest: &str) -> &'static str {
        let run = match self.settings.bed {
            Bed::Pod => POD,
            Bed::Container => CONTAINER,
        };
        let work = self.work.path().to_str().unwrap();
        format!("{run} {}", rest.replace("{work}", work)).leak()
    }

    fn gate(&self, fake: &mut Fake) -> Result<(), ImageRunError> {
        bwrap_gate(&self.settings, &self.image, &self.repo, &self.work, fake)
    }

    fn generate(&self, fake: &mut Fake) -> Result<Tree, ImageRunError> {
        let (settings, owners, image) = (&self.settings, &self.owners, &self.image);
        generate(settings, owners, image, &self.repo, &self.work, fake)
    }

    fn config(&self) -> PathBuf {
        self.work.path().join("config")
    }
}

fn mode_of(path: &Path) -> u32 {
    path.symlink_metadata().unwrap().mode() & 0o7777
}

fn archive(entries: &[(&str, u8, &str)]) -> &'static str {
    let mut bytes = Vec::new();
    for (name, kind, content) in entries {
        let mut block = [0; 512];
        block[..name.len()].copy_from_slice(name.as_bytes());
        block[124..136].copy_from_slice(format!("{:011o}\0", content.len()).as_bytes());
        block[148..156].fill(b' ');
        block[156] = *kind;
        block[257..265].copy_from_slice(b"ustar\x0000");
        let sum: u32 = block.iter().map(|&b| u32::from(b)).sum();
        block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        bytes.extend_from_slice(&block);
        bytes.extend_from_slice(content.as_bytes());
        bytes.resize(bytes.len().next_multiple_of(512), 0);
    }
    bytes.resize(bytes.len() + 1024, 0);
    String::from_utf8(bytes).unwrap().leak()
}

pub fn good() -> &'static str {
    archive(&[
        ("./agentgateway/", b'5', ""),
        ("./agentgateway/config.yaml", b'0', "a: 1\n"),
    ])
}

#[test]
fn the_gate_runs_the_image_with_a_copy_of_the_measured_versions() {
    for (bed, tag) in [
        (Bed::Pod, "workcell-e2e-pod:dev"),
        (Bed::Container, "workcell-e2e-container:dev"),
    ] {
        let f = fixture(bed, "claude");
        let copy = f.work.path().join("measured-versions");
        let target = f.tmp.path().join("target");
        fs::write(&target, "kept").unwrap();
        symlink(&target, &copy).unwrap();
        let line = f.line(&format!("{GATE} {tag}"));
        let mut fake = Fake::new(&[(line, OK)]);
        f.gate(&mut fake).unwrap();
        fake.finish();
        assert!(fake.calls[0].stdin.is_none() && !fake.calls[0].captured);
        assert!(copy.symlink_metadata().unwrap().is_file());
        assert_eq!(fs::read_to_string(&copy).unwrap(), "1.0\n2.0\n");
        assert_eq!(mode_of(&copy), 0o644);
        assert_eq!(fs::read_to_string(&target).unwrap(), "kept");
    }
}

#[test]
fn a_refusal_of_the_gate_is_told_from_an_interrupt() {
    let f = fixture(Bed::Pod, "claude");
    let line = f.line(&format!("{GATE} workcell-e2e-pod:dev"));
    let run = |answer| f.gate(&mut Fake::new(&[(line, answer)])).unwrap_err();
    let refused = run(FAIL);
    assert!(matches!(refused, ImageRunError::Gate { .. }), "{refused}");
    let text = refused.to_string();
    assert!(text.contains("workcell-e2e-pod:dev") && text.contains("ADR-0035"));
    let stopped = run(Answer::Interrupted(Interrupt));
    assert!(matches!(
        stopped,
        ImageRunError::Run(RunError::Interrupted(Interrupt))
    ));
    let no_start = run(Answer::NoStart);
    assert!(matches!(
        no_start,
        ImageRunError::Run(RunError::Start { .. })
    ));
}

#[test]
fn claude_generate_takes_the_repo_config_and_makes_the_dir_anew() {
    let f = fixture(Bed::Pod, "claude");
    fs::create_dir_all(f.config().join("old")).unwrap();
    fs::write(f.config().join("stale"), "").unwrap();
    let line = f.line(&format!("{GENERATE} claude-code"));
    let mut fake = Fake::new(&[(line, Answer::Exit(0, good()))]);
    let tree = f.generate(&mut fake).ok().unwrap();
    fake.finish();
    assert!(fake.calls[0].stdin.is_none() && fake.calls[0].captured);
    assert_eq!(fake.calls[0].limit, Some(CAPTURE_LIMIT));
    let gateway = tree.file("agentgateway/config.yaml");
    assert_eq!(gateway, Some(&b"a: 1\n"[..]));
    let file = f.config().join("workcell.yaml");
    assert_eq!(fs::read_to_string(&file).unwrap(), "claude: 1\n");
    assert_eq!((mode_of(&f.config()), mode_of(&file)), (0o755, 0o644));
    assert_eq!(fs::read_dir(f.config()).unwrap().count(), 1);
}

#[test]
fn opencode_generate_renders_first_with_the_upstream_on_stdin_only() {
    let f = fixture(Bed::Pod, "opencode");
    let script = [
        (f.line(RENDER), Answer::Exit(0, "rendered: 1\n")),
        (
            f.line(&format!("{GENERATE} opencode")),
            Answer::Exit(0, good()),
        ),
    ];
    let mut fake = Fake::new(&script);
    f.generate(&mut fake).ok().unwrap();
    fake.finish();
    let want = format!("upstream={URL}\n---\nopencode: 1\n");
    let [render, made] = &fake.calls[..] else {
        panic!("two calls");
    };
    assert_eq!(render.stdin.as_deref(), Some(want.as_bytes()));
    assert!(render.captured && made.captured && made.stdin.is_none());
    fake.assert_hidden(URL, b"");
    fake.assert_hidden(KEY, b"");
    let file = f.config().join("workcell.yaml");
    assert_eq!(fs::read_to_string(file).unwrap(), "rendered: 1\n");
}

#[test]
fn a_failed_render_stops_before_generate_and_hides_the_upstream() {
    let f = fixture(Bed::Pod, "opencode");
    for answer in [
        Answer::Exit(1, URL),
        Answer::NoStart,
        Answer::Interrupted(Interrupt),
    ] {
        let mut fake = Fake::new(&[(f.line(RENDER), answer)]);
        let error = f.generate(&mut fake).err().expect("must fail");
        assert!(matches!(error, ImageRunError::Run(_)), "{error}");
        assert_eq!(fake.calls.len(), 1);
        fake.assert_hidden(URL, format!("{error} {error:?}").as_bytes());
        assert!(!f.config().exists());
    }
}

fn listing(f: &Fixture, dir: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let mut all = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path == f.config() {
            continue;
        }
        if path.is_dir() {
            all.extend(listing(f, &path));
            all.push((path, None));
        } else {
            all.push((path.clone(), Some(fs::read(path).unwrap())));
        }
    }
    all.sort();
    all
}

#[test]
fn hostile_or_broken_output_is_an_error_and_writes_nothing() {
    let f = fixture(Bed::Pod, "claude");
    let line = f.line(&format!("{GENERATE} claude-code"));
    let cases = [
        ("Archive(Kind", archive(&[("link", b'2', "")])),
        ("Archive(Name", archive(&[("../escaped", b'0', "x")])),
        ("Archive(Truncated", &good()[..1500]),
        ("Archive(", "not an archive"),
        ("Archive(Truncated", ""),
        ("NoGatewayConfig", archive(&[("agentgateway", b'5', "")])),
        (
            "NoGatewayConfig",
            archive(&[
                ("agentgateway", b'5', ""),
                ("agentgateway/config.yaml", b'5', ""),
            ]),
        ),
    ];
    let before = listing(&f, f.tmp.path());
    for (want, output) in cases {
        let mut fake = Fake::new(&[(line, Answer::Exit(0, output))]);
        let error = f.generate(&mut fake).err().expect(want);
        let shown = format!("{error:?}");
        assert!(shown.starts_with(want), "{want}: {shown}");
        assert!(listing(&f, f.tmp.path()) == before, "{want}");
        assert_eq!(fs::read_dir(f.config()).unwrap().count(), 1, "{want}");
    }
}

#[test]
fn each_binary_is_read_unchanged_and_must_not_be_empty() {
    let f = fixture(Bed::Container, "claude");
    let want = ["workcell", "agentgateway", "workcell-live-checks"];
    assert_eq!(BINARIES, want);
    for name in BINARIES {
        let line = f.line(&format!("{CAT}/{name}"));
        let read = |answer| {
            let mut fake = Fake::new(&[(line, answer)]);
            let got = read_binary(&f.settings, &f.image, name, &mut fake);
            assert!(fake.calls[0].stdin.is_none() && fake.calls[0].captured);
            // 512 MiB: a binary is far over the usual limit.
            assert_eq!(fake.calls[0].limit, Some(512 << 20));
            got
        };
        let bytes = read(Answer::Exit(0, "\x7fELF\r\n\0")).unwrap();
        assert_eq!(bytes, b"\x7fELF\r\n\0");
        let empty = read(OK).unwrap_err();
        assert!(matches!(&empty, ImageRunError::EmptyBinary(n) if n == name));
        let failed = read(FAIL).unwrap_err();
        assert!(matches!(
            failed,
            ImageRunError::Run(RunError::Failed { .. })
        ));
    }
}
