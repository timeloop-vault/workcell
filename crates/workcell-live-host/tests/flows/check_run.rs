//! One run of the checks: its command line, its results file and its exit code.

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use workcell_live_host::check_run::{CheckRun, check_run};
use workcell_live_host::paths::Host;
use workcell_live_host::runner::Cmd;
use workcell_live_host::secrets::{Owners, TokenState};
use workcell_live_host::settings::{Bed, Settings};
use workcell_live_host::signal::Stop;
use workcell_live_host::token_copy::write_state;
use workcell_live_host::work::WorkDir;
use workcell_testkit::TempDir;

use crate::fake::{Answer, Fake, OK};

const KEY: &str = "sk-test-not-a-real-key";
const URL: &str = "http://models.example.com/v1";
const CONTROL: &str = "https://control.example.com";
/// 2024-02-29 12:34:56 UTC.
const NOW: u64 = 1_709_210_096;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW)
}

struct Fixture {
    tmp: TempDir,
    work: WorkDir,
    /// The results file of a run at [`now`].
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new("live-host-check-run");
        fs::set_permissions(tmp.path(), Permissions::from_mode(0o755)).unwrap();
        let host = Host {
            root_uid: tmp.path().metadata().unwrap().uid(),
            trust_root: tmp.path().to_path_buf(),
            ..Host::real()
        };
        let path = tmp.path().join("work");
        let work = WorkDir::prepare(&host, Bed::Container, &path).unwrap();
        let file = path.join("results/check-20240229-123456.txt");
        Self { tmp, work, file }
    }

    /// The command line of a run in claude mode.
    fn line(&self, token_state: &str) -> &'static str {
        format!(
            "tool exec unit run --bed container --mode claude --token-state {token_state} \
             --measured-versions /stage/measured-versions --image workcell-e2e-container:dev \
             --unit wce2e --started 2024-02-29T12:34:56Z --saved-as {} --c7-g-workflow slow",
            self.file.display()
        )
        .leak()
    }

    /// What a whole run prints.
    fn whole(&self) -> &'static str {
        format!("checks\nsaved: {}\n", self.file.display()).leak()
    }

    fn run(&self, bed: Bed, env: &[(&str, &str)], fake: &mut Fake) -> (u8, String) {
        let get = |name: &str| {
            let set = env
                .iter()
                .chain(&[("HOME", "/home/user")])
                .find(|v| v.0 == name);
            set.map(|v| OsString::from(v.1))
        };
        let settings = Settings::read(bed, &Host::real(), get).ok().unwrap();
        let host = Host {
            root_uid: self.tmp.path().metadata().unwrap().uid(),
            ..Host::real()
        };
        let owners = Owners::new(&host, |_| None).ok().unwrap();
        let inputs = CheckRun {
            settings: &settings,
            owners: &owners,
            work: &self.work,
            unit: "wce2e",
            exec: || Cmd::new("tool").args(["exec", "unit"]),
        };
        let mut out = Vec::new();
        let code = check_run(inputs, now(), fake, &mut out);
        fake.finish();
        (code, String::from_utf8(out).unwrap())
    }

    /// A run in claude mode that is answered with `answer`.
    fn answered(&self, answer: Answer) -> (u8, String) {
        let mut fake = Fake::new(&[(self.line("unknown"), answer)]);
        self.run(Bed::Container, &[], &mut fake)
    }
}

fn mode_of(path: &std::path::Path) -> u32 {
    path.symlink_metadata().unwrap().mode() & 0o7777
}

#[test]
fn a_whole_run_is_saved_and_passes() {
    let f = Fixture::new();
    let (code, out) = f.answered(Answer::Exit(0, f.whole()));
    assert_eq!((code, out.as_str()), (0, ""));
    assert_eq!(fs::read_to_string(&f.file).unwrap(), f.whole());
    assert_eq!(mode_of(&f.file), 0o600);
    assert_eq!(mode_of(f.file.parent().unwrap()), 0o700);
}

#[test]
fn the_exit_code_is_the_programs_unless_a_pass_is_cut_off() {
    let other: &str = "checks\nsaved: /elsewhere/check-20240229-123456.txt\n";
    for (code, text, want) in [
        (1, "checks\n", 1),
        (3, "checks\n", 3),
        (0, "checks\n", 1),
        (0, "", 1),
        (0, other, 1),
    ] {
        let f = Fixture::new();
        let (got, out) = f.answered(Answer::Exit(code, text));
        assert_eq!(got, want, "{code} {text:?}");
        let cut = format!(
            "the run was cut off: {} does not end with the program's last line\n",
            f.file.display()
        );
        assert_eq!(out, if code == 0 { &cut } else { "" });
    }
    // The last line without its end, and after other text on its line, is not the line.
    for (before, after) in [("", ""), ("x ", "\n")] {
        let f = Fixture::new();
        let text = format!("{before}saved: {}{after}", f.file.display()).leak();
        assert_eq!(f.answered(Answer::Exit(0, text)).0, 1, "{text:?}");
    }
    let f = Fixture::new();
    assert_eq!(f.answered(Answer::Exit(256, "")).0, 1);
}

#[test]
fn a_failed_save_is_said_and_is_never_a_pass() {
    for (code, want, after) in [
        (Some(0), 1, ""),
        (Some(3), 3, ""),
        (None, 1, "the checks were ended by a signal\n"),
        (Some(256), 1, "the checks ended with the exit code 256\n"),
    ] {
        let f = Fixture::new();
        let (got, out) = f.answered(Answer::Unsaved(code, f.whole()));
        assert_eq!(got, want, "{out}");
        let said = format!("{} is incomplete: ", f.file.display());
        assert!(out.starts_with(&said) && out.ends_with(after), "{out}");
    }
}

#[test]
fn a_run_that_cannot_start_or_is_stopped_is_1() {
    for (answer, part) in [
        (Answer::NoStart, "cannot start tool exec unit run"),
        (
            Answer::Interrupted(Stop::Terminate),
            "interrupted by SIGTERM",
        ),
    ] {
        let f = Fixture::new();
        let mut script = vec![(f.line("unknown"), answer)];
        if matches!(answer, Answer::Interrupted(_)) {
            let line = format!("tool exec unit stop-check --saved-as {}", f.file.display());
            script.push((line.leak(), OK));
        }
        let (code, out) = f.run(Bed::Container, &[], &mut Fake::new(&script));
        assert_eq!(code, 1);
        assert!(out.contains(part), "{out}");
    }
}

#[test]
fn the_token_state_of_the_record_goes_along() {
    for state in [TokenState::Real, TokenState::Placeholder] {
        let f = Fixture::new();
        write_state(&f.work, state).unwrap();
        let mut fake = Fake::new(&[(f.line(state.as_str()), Answer::Exit(0, f.whole()))]);
        assert_eq!(f.run(Bed::Container, &[], &mut fake).0, 0);
    }
}

#[test]
fn opencode_mode_sends_its_secrets_on_stdin_only() {
    let f = Fixture::new();
    let key = f.tmp.path().join("key");
    fs::write(&key, format!("{KEY}\n")).unwrap();
    fs::set_permissions(&key, Permissions::from_mode(0o600)).unwrap();
    let env = [
        ("WORKCELL_E2E_MODE", "opencode"),
        ("WORKCELL_E2E_UPSTREAM", URL),
        ("WORKCELL_E2E_MODEL", "m"),
        ("WORKCELL_E2E_CONTROL_URL", CONTROL),
        ("WORKCELL_E2E_TOKEN_FILE", key.to_str().unwrap()),
        ("WCE2E_C7_G_WORKFLOW", "other"),
    ];
    let line = format!(
        "tool exec unit run --bed pod --mode opencode --token-state unknown \
         --measured-versions /stage/measured-versions --image workcell-e2e-pod:dev \
         --unit wce2e --started 2024-02-29T12:34:56Z --saved-as {} --c7-g-workflow other \
         --model m",
        f.file.display()
    )
    .leak();
    let mut fake = Fake::new(&[(line, Answer::Exit(0, f.whole()))]);
    let (code, out) = f.run(Bed::Pod, &env, &mut fake);
    assert_eq!(code, 0, "{out}");
    let want = format!("upstream={URL}\nkey={KEY}\ncontrol-url={CONTROL}\n");
    let got = fake.calls[0].stdin.as_deref();
    assert!(got == Some(want.as_bytes()), "wrong stdin");
    for secret in [KEY, URL, CONTROL] {
        fake.assert_hidden(secret, out.as_bytes());
    }
}

#[test]
fn refused_settings_start_nothing_and_leave_no_file() {
    let f = Fixture::new();
    let key = f.tmp.path().join("key");
    fs::write(&key, KEY).unwrap();
    fs::set_permissions(&key, Permissions::from_mode(0o640)).unwrap();
    let mode = ("WORKCELL_E2E_MODE", "opencode");
    let model = ("WORKCELL_E2E_MODEL", "m");
    let file = ("WORKCELL_E2E_TOKEN_FILE", key.to_str().unwrap());
    let upstream = ("WORKCELL_E2E_UPSTREAM", URL);
    for (env, part) in [
        (&[mode, model, file][..], "WORKCELL_E2E_UPSTREAM"),
        (&[mode, model, file, upstream], "must be mode 600"),
    ] {
        let mut fake = Fake::new(&[]);
        let (code, out) = f.run(Bed::Pod, env, &mut fake);
        assert_eq!(code, 1);
        assert!(out.contains(part), "{out}");
        fake.assert_hidden(KEY, out.as_bytes());
        assert!(!f.file.parent().unwrap().exists());
    }
}

#[test]
fn results_that_is_no_directory_stops_the_run() {
    for link in [true, false] {
        let f = Fixture::new();
        let results = f.file.parent().unwrap();
        let elsewhere = f.tmp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        if link {
            symlink(&elsewhere, results).unwrap();
        } else {
            fs::write(results, "x").unwrap();
        }
        let mut fake = Fake::new(&[]);
        let (code, out) = f.run(Bed::Container, &[], &mut fake);
        assert_eq!(code, 1);
        assert!(out.contains("results"), "{out}");
        assert_eq!(fs::read_dir(elsewhere).unwrap().count(), 0);
    }
}

#[test]
fn a_file_of_the_same_second_is_not_overwritten() {
    let f = Fixture::new();
    fs::create_dir(f.file.parent().unwrap()).unwrap();
    fs::write(&f.file, "older").unwrap();
    let mut fake = Fake::new(&[]);
    let (code, out) = f.run(Bed::Container, &[], &mut fake);
    assert_eq!(code, 1);
    assert!(out.contains("check-20240229-123456.txt"), "{out}");
    assert_eq!(fs::read_to_string(&f.file).unwrap(), "older");
}
