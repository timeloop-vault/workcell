//! The kube module: the claims, the removals, the Secret and the wait for the node.

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use workcell_live_host::kube::{KubeError, Object, claim, create_secret, remove, wait_node_ready};
use workcell_live_host::paths::Host;
use workcell_live_host::runner::{Cmd, Done, RunError, Runner};
use workcell_live_host::secrets::{CI_START, FORGE_API, FORGE_BASIC, Owners, Token};
use workcell_live_host::settings::{Bed, Settings};
use workcell_live_host::signal::Stop::{self, Interrupt};
use workcell_live_host::teardown::Outcome;
use workcell_live_host::work::WorkDir;
use workcell_testkit::TempDir;

use crate::fake::{Answer, FAIL, Fake, OK};

type Line = (&'static str, Answer);

macro_rules! k {
    ($rest:literal) => {
        concat!(
            "k3s kubectl --kubeconfig=/etc/rancher/k3s/k3s.yaml --context=default \
             --namespace=default ",
            $rest
        )
    };
}
pub(crate) use k;

pub const GET_POD: &str = k!("get pod wce2e --ignore-not-found -o \
     jsonpath={.metadata.uid} {.metadata.labels.workcell-e2e\\.managed-by}");
pub const GET_SECRET: &str = k!("get secret wce2e-model-token --ignore-not-found -o \
     jsonpath={.metadata.uid} {.metadata.labels.workcell-e2e\\.managed-by}");
pub const RM_POD: &str = k!("delete pod wce2e --ignore-not-found --wait=true");
pub const RM_SECRET: &str = k!("delete secret wce2e-model-token --ignore-not-found --wait=true");
pub const CREATE: &str = k!("create --save-config=false -f -");
pub const WAIT: &str = k!("wait --for=condition=Ready node --all --timeout=180s");
pub const DESCRIBE: &str = k!("describe nodes");

pub const OURS: Answer = Answer::Exit(0, "uid-1 run.sh");
pub const FOREIGN: Answer = Answer::Exit(0, "uid-1 someone");
const STOPPED: Answer = Answer::Interrupted(Interrupt);

/// Every call is `k3s kubectl` with the three flags that pick the cluster (R9). They beat
/// `KUBECONFIG`, and a `Cmd` cannot set a variable, so the flags on each call are the proof.
#[track_caller]
fn assert_pinned(fake: &Fake) {
    let flags = [
        "kubectl",
        "--kubeconfig=/etc/rancher/k3s/k3s.yaml",
        "--context=default",
        "--namespace=default",
    ];
    for call in &fake.calls {
        assert_eq!(call.program, "k3s");
        assert!(call.args.iter().take(4).eq(&flags), "{:?}", call.args);
    }
}

/// Runs `body` against the script, of which every command must run.
fn run<T>(script: &[Line], body: impl FnOnce(&mut Fake) -> T) -> T {
    let mut fake = Fake::new(script);
    let got = body(&mut fake);
    fake.finish();
    assert_pinned(&fake);
    got
}

#[test]
fn claim_answers() {
    let cases = [
        ("ours", OURS),
        ("foreign", FOREIGN),
        ("foreign", Answer::Exit(0, "uid-1 container.sh")),
        ("foreign", Answer::Exit(0, "uid-1 ")),
        ("absent", OK),
        ("unknown", FAIL),
        ("unknown", Answer::NoStart),
        ("unknown", STOPPED),
        ("unknown", Answer::Exit(0, " run.sh")),
        ("unknown", Answer::Exit(0, "uid-1")),
    ];
    for (object, line) in [(Object::Pod, GET_POD), (Object::Secret, GET_SECRET)] {
        for (want, answer) in cases {
            let got = run(&[(line, answer)], |fake| claim(object, fake));
            let kind = match got {
                workcell_live_host::Claim::Absent => "absent",
                workcell_live_host::Claim::Ours(_) => "ours",
                workcell_live_host::Claim::Foreign(_) => "foreign",
                workcell_live_host::Claim::Unknown(_) => "unknown",
            };
            assert_eq!(kind, want, "{object:?} {answer:?}");
        }
    }
}

#[test]
fn only_an_object_of_ours_is_removed() {
    for (object, get, rm) in [
        (Object::Pod, GET_POD, RM_POD),
        (Object::Secret, GET_SECRET, RM_SECRET),
    ] {
        let cases: [(&str, &[Line]); 5] = [
            ("nothing", &[(get, OK)]),
            ("left alone", &[(get, FOREIGN)]),
            ("failed", &[(get, FAIL)]),
            ("done", &[(get, OURS), (rm, OK)]),
            ("failed", &[(get, OURS), (rm, FAIL)]),
        ];
        for (want, script) in cases {
            let got = run(script, |fake| remove(object, fake));
            let kind = match got {
                Outcome::Nothing(_) => "nothing",
                Outcome::LeftAlone(_) => "left alone",
                Outcome::Failed(_) => "failed",
                Outcome::Done(_) => "done",
                Outcome::Skipped(_) => "skipped",
            };
            assert_eq!(kind, want, "{object:?}: {got:?}");
        }
    }
}

/// The token file, the script, the token's bytes and its state.
type Made<'a> = (Option<&'a [u8]>, &'a [Line], &'a [u8], &'a str);

/// A work dir and the token of a claude mode run. `None`: no token file, so the placeholder.
fn setup(content: Option<&[u8]>) -> (TempDir, WorkDir, Token) {
    let tmp = TempDir::new("live-host-kube");
    fs::set_permissions(tmp.path(), Permissions::from_mode(0o755)).unwrap();
    let key = tmp.path().join("key");
    if let Some(content) = content {
        fs::write(&key, content).unwrap();
        fs::set_permissions(&key, Permissions::from_mode(0o600)).unwrap();
    }
    let host = Host {
        root_uid: tmp.path().metadata().unwrap().uid(),
        trust_root: tmp.path().to_path_buf(),
        ..Host::real()
    };
    let get = |name: &str| match name {
        "HOME" => Some(OsString::from("/home/user")),
        "WORKCELL_E2E_TOKEN_FILE" => Some(key.clone().into_os_string()),
        _ => None,
    };
    let settings = Settings::read(Bed::Pod, &host, get).ok().unwrap();
    let owners = Owners::new(&host, get).unwrap();
    let token = Token::read(&settings, &owners).ok().unwrap();
    let work = WorkDir::prepare(&host, Bed::Pod, &tmp.path().join("workcell-e2e")).unwrap();
    (tmp, work, token)
}

fn record(work: &WorkDir) -> Option<String> {
    fs::read_to_string(work.path().join("token-state")).ok()
}

/// Neither the token nor its base64 is in a file of the work dir.
#[track_caller]
fn assert_not_on_disk(work: &WorkDir, token: &[u8]) {
    let encoded = STANDARD.encode(token);
    for entry in fs::read_dir(work.path()).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap();
        for secret in [token, encoded.as_bytes()] {
            assert!(!bytes.windows(secret.len()).any(|part| part == secret));
        }
    }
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
fn the_secret_is_made_anew_with_its_values_on_stdin_only() {
    let absent: &[Line] = &[(GET_SECRET, OK), (CREATE, OK)];
    let ours: &[Line] = &[(GET_SECRET, OURS), (RM_SECRET, OK), (CREATE, OK)];
    let placeholder: &[u8] = b"workcell-placeholder-not-a-secret";
    let cases: [Made; 3] = [
        (None, absent, placeholder, "placeholder"),
        (
            Some(b"sk-test-\xff\xfe-not-real\n"),
            ours,
            b"sk-test-\xff\xfe-not-real",
            "real",
        ),
        (
            Some(br#"sk-test-"quoted\-not-real"#),
            absent,
            br#"sk-test-"quoted\-not-real"#,
            "real",
        ),
    ];
    for (content, script, bytes, state) in cases {
        let (_tmp, work, token) = setup(content);
        let mut runner = AtCreate {
            inner: Fake::new(script),
            work: &work,
            seen: Vec::new(),
        };
        create_secret(&token, &work, &mut runner).unwrap();
        let fake = runner.inner;
        fake.finish();
        assert_pinned(&fake);
        let line = Some(format!("{state}\n"));
        assert_eq!(runner.seen, std::slice::from_ref(&line));
        assert_eq!(record(&work), line);

        let stdin = fake.calls.last().unwrap().stdin.as_deref().unwrap();
        let mut manifest: Value = serde_json::from_slice(stdin).unwrap();
        let data = manifest.as_object_mut().unwrap().remove("data").unwrap();
        let want = json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {
                "name": "wce2e-model-token",
                "labels": {"workcell-e2e.managed-by": "run.sh", "workcell-e2e/token": state},
            },
            "type": "Opaque",
        });
        assert_eq!(manifest, want);
        assert_eq!(data.as_object().unwrap().len(), 4);
        let decoded = |key: &str| STANDARD.decode(data[key].as_str().unwrap()).unwrap();
        assert_eq!(decoded("token"), bytes);
        // The file holds the pre-encoded value, as the token copy of container mode does.
        assert_eq!(decoded("forge-basic"), FORGE_BASIC.as_bytes());
        assert_eq!(decoded("forge-api"), FORGE_API.as_bytes());
        assert_eq!(decoded("ci-start"), CI_START.as_bytes());

        for secret in [
            String::from_utf8_lossy(bytes),
            STANDARD.encode(bytes).into(),
        ] {
            fake.assert_hidden(&secret, b"");
        }
        assert_not_on_disk(&work, bytes);
    }
}

#[test]
fn a_secret_that_cannot_be_replaced_or_made_is_an_error() {
    const TOKEN: &[u8] = b"sk-test-not-a-real-token";
    // The script, the error and whether the record is written.
    let cases: [(&[Line], &str, bool); 6] = [
        (&[(GET_SECRET, FOREIGN)], "foreign", false),
        (&[(GET_SECRET, FAIL)], "unknown", false),
        (&[(GET_SECRET, OURS), (RM_SECRET, FAIL)], "run", false),
        (&[(GET_SECRET, OK), (CREATE, FAIL)], "run", true),
        (&[(GET_SECRET, OK), (CREATE, STOPPED)], "run", true),
        (&[(GET_SECRET, OK), (CREATE, Answer::NoStart)], "run", true),
    ];
    for (i, (script, want, recorded)) in cases.into_iter().enumerate() {
        let (_tmp, work, token) = setup(Some(TOKEN));
        let mut fake = Fake::new(script);
        let error = create_secret(&token, &work, &mut fake).unwrap_err();
        fake.finish();
        assert_pinned(&fake);
        let kind = match error {
            KubeError::Foreign(_) => "foreign",
            KubeError::Unknown(_) => "unknown",
            KubeError::Run(_) => "run",
            KubeError::Io { .. } | KubeError::NotReady => "other",
        };
        assert_eq!(kind, want, "case {i}: {error}");
        assert_eq!(record(&work).is_some(), recorded, "case {i}");
        let shown = format!("{error} {error:?}");
        for secret in [TOKEN.to_vec(), STANDARD.encode(TOKEN).into_bytes()] {
            fake.assert_hidden(&String::from_utf8(secret).unwrap(), shown.as_bytes());
        }
        assert_not_on_disk(&work, TOKEN);
    }
}

#[test]
fn no_secret_is_created_without_its_record() {
    let (_tmp, work, token) = setup(None);
    fs::create_dir(work.path().join("token-state")).unwrap();
    let got = run(&[(GET_SECRET, OK)], |fake| {
        create_secret(&token, &work, fake)
    });
    assert!(matches!(got, Err(KubeError::Io { .. })), "{got:?}");
}

#[test]
fn waiting_for_the_node() {
    let lines: Vec<String> = (1..=50).map(|n| format!("line {n}\n")).collect();
    let long: &'static str = lines.concat().leak();
    let tail = lines[10..].concat();
    let described = (DESCRIBE, Answer::Exit(0, long));
    let not_ready = "node is not Ready";
    let interrupted = "interrupted by SIGINT";
    let no_start = format!("cannot start {WAIT}: entity not found");
    // The script, the error (empty: none) and the output.
    let cases: [(&[Line], &str, &str); 6] = [
        (&[(WAIT, OK)], "", ""),
        (&[(WAIT, FAIL), described], not_ready, &tail),
        (&[(WAIT, FAIL), (DESCRIBE, FAIL)], not_ready, ""),
        (&[(WAIT, STOPPED)], interrupted, ""),
        (&[(WAIT, Answer::NoStart)], &no_start, ""),
        (&[(WAIT, FAIL), (DESCRIBE, STOPPED)], interrupted, ""),
    ];
    for (i, (script, want, shown)) in cases.into_iter().enumerate() {
        let mut out = Vec::new();
        let got = run(script, |fake| wait_node_ready(fake, &mut out));
        let message = got.map_or_else(|e| e.to_string(), |()| String::new());
        assert_eq!(message, want, "case {i}");
        assert_eq!(String::from_utf8(out).unwrap(), shown, "case {i}");
    }
}
