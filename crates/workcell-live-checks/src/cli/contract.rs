//! The contract with `workcell-live-host`: its real functions write the commands into a recording
//! runner, and the parsers of this command line read them. Nothing is started.

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use workcell_live_host::check_run::{CheckRun, check_run};
use workcell_live_host::commands::{self, Ctx};
use workcell_live_host::container;
use workcell_live_host::docker::Image;
use workcell_live_host::image_run::{bwrap_gate, generate};
use workcell_live_host::paths::Host;
use workcell_live_host::pod;
use workcell_live_host::runner::{Cmd, Done, RunError, Runner};
use workcell_live_host::secrets::{CI_START, FORGE_API, FORGE_BASIC, Owners, TokenState};
use workcell_live_host::settings::{Bed as HostBed, Settings, SystemPaths};
use workcell_live_host::signal::Stop;
use workcell_live_host::token_copy::write_state;
use workcell_live_host::work::WorkDir;
use workcell_testkit::TempDir;

use super::*;

const KEY: &str = "sk-test-not-a-real-key";
const UPSTREAM: &str = "http://models.example.com/v1";
const CONTROL: &str = "https://control.example.com";
const IMAGE: &str = "example/unit:dev";
const MODEL: &str = "example/model:1";

/// Records each command's arguments and stdin, and answers so that the host goes on.
#[derive(Default)]
struct Recorder {
    sent: Vec<(Vec<String>, String)>,
    /// The subcommand that a stop signal interrupts.
    interrupt: Option<&'static str>,
}

impl Runner for Recorder {
    fn run(&mut self, cmd: &Cmd) -> Result<Done, RunError> {
        let args: Vec<String> = cmd
            .get_args()
            .iter()
            .map(|a| a.to_str().unwrap().to_owned())
            .collect();
        // `down` asks docker whether the container is there and ours.
        let stdout = match args.first().map(String::as_str) {
            Some("ps") => "wce2e-container\n",
            Some("inspect") => "cid1 true container.sh\n",
            _ => "",
        };
        let stdin = cmd.get_stdin().map_or(&[][..], |s| s.expose());
        let interrupted = self
            .interrupt
            .is_some_and(|name| args.iter().any(|a| a == name));
        self.sent
            .push((args, String::from_utf8(stdin.to_vec()).unwrap()));
        if interrupted {
            return Err(RunError::Interrupted(Stop::Interrupt));
        }
        Ok(Done {
            code: Some(0),
            stdout: stdout.into(),
            unsaved: None,
        })
    }

    fn take_stop(&mut self) -> Option<Stop> {
        None
    }
}

impl Recorder {
    /// The arguments after the subcommand `name`, and the stdin, of the one command that has it.
    fn sent(&self, name: &str) -> (&[String], &str) {
        let mut found = self.sent.iter().filter_map(|(args, stdin)| {
            let at = args.iter().position(|a| a == name)?;
            Some((&args[at + 1..], stdin.as_str()))
        });
        let one = found.next().expect(name);
        assert!(found.next().is_none(), "{name} was sent twice");
        // The command line knows the name. The extra flag makes it refuse before it acts.
        let mut line = vec![name.to_owned()];
        line.extend_from_slice(one.0);
        line.extend(["--extra".to_owned(), "x".to_owned()]);
        let failure = dispatch(&line).expect_err(name);
        assert_eq!(failure.code, USAGE, "{name}");
        assert_eq!(
            failure.message, "unknown or repeated argument --extra",
            "{name}"
        );
        one
    }
}

/// A host in a temporary directory, the settings of one bed and mode, and the work dir.
struct Bench {
    tmp: TempDir,
    host: Host,
    env: Vec<(&'static str, OsString)>,
    bed: HostBed,
}

impl Bench {
    fn new(bed: HostBed, mode: &str) -> Self {
        let tmp = TempDir::new("live-checks-contract");
        fs::set_permissions(tmp.path(), Permissions::from_mode(0o755)).unwrap();
        let host = Host {
            root_uid: tmp.path().metadata().unwrap().uid(),
            trust_root: tmp.path().to_path_buf(),
            aa_records: tmp.path().join("apparmor"),
            ..Host::real()
        };
        let key = tmp.path().join("key");
        fs::write(&key, format!("{KEY}\n")).unwrap();
        fs::set_permissions(&key, Permissions::from_mode(0o600)).unwrap();
        let env = vec![
            ("WORKCELL_E2E_MODE", mode.into()),
            ("WORKCELL_E2E_WORK", tmp.path().join("workcell-e2e").into()),
            ("WORKCELL_E2E_TOKEN_FILE", key.into()),
            ("WORKCELL_E2E_IMAGE", IMAGE.into()),
            ("WORKCELL_E2E_UPSTREAM", UPSTREAM.into()),
            ("WORKCELL_E2E_MODEL", MODEL.into()),
            ("WORKCELL_E2E_CONTROL_URL", CONTROL.into()),
            ("WCE2E_C7_G_WORKFLOW", "other".into()),
        ];
        Self {
            tmp,
            host,
            env,
            bed,
        }
    }

    fn settings(&self) -> Settings {
        let get = |name: &str| self.env.iter().find(|v| v.0 == name).map(|v| v.1.clone());
        Settings::read(self.bed, &self.host, get).ok().unwrap()
    }

    fn work(&self) -> WorkDir {
        WorkDir::prepare(&self.host, self.bed, &self.settings().work).unwrap()
    }

    fn owners(&self) -> Owners {
        Owners::new(&self.host, |_| None).unwrap()
    }
}

/// The repository, for the files that the host reads from it.
fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The parser takes `args` as they are, and refuses them with a flag it does not know.
fn strict<'a, T>(args: &'a [String], parse: impl Fn(&'a [String]) -> Result<T, Failure>) -> T {
    let more: &'a [String] = [args, &["--extra".to_owned(), "x".to_owned()]]
        .concat()
        .leak();
    assert_eq!(parse(more).err().map(|f| f.code), Some(USAGE), "{args:?}");
    parse(args).unwrap_or_else(|f| panic!("{args:?}: {}", f.message))
}

/// What both modes' stdin gives: the upstream and key in opencode mode only.
fn assert_secrets(got: &Secrets, upstream: bool, key: bool, control: bool) {
    let chars: Vec<_> = KEY.chars().map(String::from).collect();
    let pattern = format!("[{}]", chars.join("]["));
    assert_eq!(got.upstream.as_deref(), upstream.then_some(UPSTREAM));
    assert_eq!(got.key_pattern, key.then_some(pattern));
    assert_eq!(got.control_url.as_deref(), control.then_some(CONTROL));
}

/// The host writes the credential files, and the forge in the unit computes what it takes.
#[test]
fn the_forge_takes_the_credentials_that_the_host_writes() {
    assert_eq!(crate::forge::basic_value(), FORGE_BASIC);
    assert_eq!(crate::forge::api_token(), FORGE_API);
    assert_eq!(crate::forge::ci_token(), CI_START);
}

#[test]
fn run_is_read_as_the_host_settings() {
    for (host_bed, bed, mode_word, mode) in [
        (HostBed::Container, Bed::Container, "claude", Mode::Claude),
        (HostBed::Pod, Bed::Pod, "opencode", Mode::Opencode),
    ] {
        let bench = Bench::new(host_bed, mode_word);
        let (settings, work) = (bench.settings(), bench.work());
        write_state(&work, TokenState::Real).unwrap();
        let mut runner = Recorder::default();
        let inputs = CheckRun {
            settings: &settings,
            owners: &bench.owners(),
            work: &work,
            unit: "example-unit",
            exec: || Cmd::new("exec"),
        };
        check_run(inputs, UNIX_EPOCH, &mut runner, &mut Vec::new());

        let (args, stdin) = runner.sent("run");
        let (read, measured, image) = strict(args, run_settings);
        assert_eq!((read.bed, read.mode), (bed, mode));
        assert_eq!(read.token_state, "real");
        assert_eq!(measured, "/stage/measured-versions");
        assert_eq!(image, IMAGE);
        assert_eq!(read.unit, "example-unit");
        assert_eq!(read.started.as_deref(), Some("1970-01-01T00:00:00Z"));
        let saved = work.path().join("results/check-19700101-000000.txt");
        assert_eq!(read.saved_as.as_deref(), saved.to_str());
        assert_eq!(read.c7_g_workflow, "other");
        let opencode = mode == Mode::Opencode;
        assert_eq!(read.model.as_deref(), opencode.then_some(MODEL));
        let secrets = run_secrets(mode, stdin).ok().unwrap();
        assert_secrets(&secrets, opencode, opencode, true);
    }
}

#[test]
fn the_unit_steps_are_read() {
    for (host_bed, mode_word, mode) in [
        (HostBed::Container, "claude", Mode::Claude),
        (HostBed::Pod, "opencode", Mode::Opencode),
    ] {
        let bench = Bench::new(host_bed, mode_word);
        let (settings, owners) = (bench.settings(), bench.owners());
        let mut runner = Recorder::default();
        container::start(Cmd::new("exec"), &settings, &owners, &mut runner).unwrap();
        let exec = Cmd::new("exec");
        let mut out = Vec::new();
        container::wait_egress(exec, &settings, &owners, 7, &mut runner, &mut out).unwrap();
        let opencode = mode == Mode::Opencode;

        let (args, stdin) = runner.sent("start");
        assert_eq!(strict(args, start_arguments), (mode, false));
        let secrets = start_secrets(mode, stdin).ok().unwrap();
        assert_secrets(&secrets, opencode, opencode, false);

        let (args, stdin) = runner.sent("egress");
        assert_eq!(strict(args, egress_arguments), (mode, 7));
        assert!(!stdin.contains(KEY));
        // As `wait_egress` reads it.
        let secrets = Secrets::from_caller(stdin).unwrap();
        assert_secrets(&secrets, opencode, false, false);
    }
}

#[test]
fn stop_and_the_isolation_probe_are_read() {
    let bench = Bench::new(HostBed::Container, "claude");
    let settings = bench.settings();
    let mut ctx = Ctx::new(bench.host.clone(), settings, bench.tmp.path().to_path_buf());
    let mut runner = Recorder::default();
    commands::down(&mut ctx, &mut runner, &mut Vec::new());
    let (args, stdin) = runner.sent("stop");
    strict(args, stop_arguments);
    assert_eq!(stdin, "");

    let image = Image {
        id: "sha256:01".into(),
    };
    for (variant, want) in [
        (SystemPaths::Unconfined, Systempaths::Unconfined),
        (SystemPaths::Masked, Systempaths::Masked),
    ] {
        let mut runner = Recorder::default();
        let seccomp = bench.tmp.path().join("seccomp.json");
        container::probe(&bench.settings(), &image, variant, &seccomp, &mut runner).unwrap();
        let (args, _) = runner.sent("isolation-probe");
        assert_eq!(strict(args, systempaths), want);
    }
}

/// An interrupted `run` is followed by the `stop-check` that names its results file.
#[test]
fn stop_check_is_read_after_an_interrupted_run() {
    let bench = Bench::new(HostBed::Container, "claude");
    let (settings, work) = (bench.settings(), bench.work());
    write_state(&work, TokenState::Real).unwrap();
    let mut runner = Recorder {
        interrupt: Some("run"),
        ..Recorder::default()
    };
    let inputs = CheckRun {
        settings: &settings,
        owners: &bench.owners(),
        work: &work,
        unit: "example-unit",
        exec: || Cmd::new("exec"),
    };
    check_run(inputs, UNIX_EPOCH, &mut runner, &mut Vec::new());

    let saved = work.path().join("results/check-19700101-000000.txt");
    let (args, stdin) = runner.sent("stop-check");
    assert_eq!(
        strict(args, stop_check_arguments),
        saved.to_str(),
        "{args:?}"
    );
    assert_eq!(stdin, "");
}

/// The refusal of a second `run` names the program and unit that the host execs.
#[test]
fn the_refusal_names_the_host_s_program_and_unit() {
    for (bed, exec) in [(Bed::Container, container::exec()), (Bed::Pod, pod::exec())] {
        let args: Vec<_> = exec
            .get_args()
            .iter()
            .map(|a| a.to_str().unwrap())
            .collect();
        let (program, unit) = (args.last().unwrap(), bed.unit_name());
        assert!(args.contains(&unit), "{args:?}");
        let message = check_record::Refusal::Running(None).message(bed, unit);
        assert!(message.contains(&format!("{unit} ")), "{message}");
        let command = format!(" {program} stop-check");
        assert!(message.ends_with(&command), "{message}");
    }
}

#[test]
fn the_image_steps_are_read() {
    let bench = Bench::new(HostBed::Pod, "opencode");
    let (settings, work) = (bench.settings(), bench.work());
    let image = Image {
        id: "sha256:01".into(),
    };
    let mut runner = Recorder::default();
    bwrap_gate(&settings, &image, &repo(), &work, &mut runner).unwrap();
    // It fails after `render-config`, as the recorder gives no archive.
    let owners = bench.owners();
    let generated = generate(&settings, &owners, &image, &repo(), &work, &mut runner);
    assert!(generated.is_err());

    let (args, stdin) = runner.sent("bwrap-gate");
    let got = strict(args, gate_arguments);
    assert_eq!(got, ("/measured-versions", IMAGE));
    assert_eq!(stdin, "");

    let (args, stdin) = runner.sent("render-config");
    let model = strict(args, render_arguments);
    assert_eq!(model, MODEL);
    assert!(!stdin.contains(KEY) && !stdin.contains(CONTROL));
    // The parser of these lines, on the repository's real template.
    let config = render(stdin, model).unwrap();
    assert!(config.contains(UPSTREAM) && config.contains(MODEL));
}
