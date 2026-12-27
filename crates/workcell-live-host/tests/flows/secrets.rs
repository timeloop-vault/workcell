//! The stdin of each step of the unit's program: secrets travel there and nowhere else (S3).

use std::ffi::OsString;
use std::fmt::Write;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use workcell_live_host::paths::Host;
use workcell_live_host::runner::{Cmd, Runner};
use workcell_live_host::secrets::{Owners, Step};
use workcell_live_host::settings::{Bed, Settings};
use workcell_testkit::TempDir;

use crate::fake::{Fake, OK};

const KEY: &str = "sk-test-not-a-real-key";
const URL: &str = "http://models.example.com/v1";
const CONTROL: &str = "https://control.example.com";

#[test]
fn each_step_gets_its_secrets_on_stdin_only() {
    let tmp = TempDir::new("live-host-flow-secrets");
    let key = tmp.path().join("key");
    fs::write(&key, format!("{KEY}\n")).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let env = [
        ("HOME", "/home/user"),
        ("WORKCELL_E2E_MODE", "opencode"),
        ("WORKCELL_E2E_UPSTREAM", URL),
        ("WORKCELL_E2E_MODEL", "m"),
        ("WORKCELL_E2E_CONTROL_URL", CONTROL),
        ("WORKCELL_E2E_TOKEN_FILE", key.to_str().unwrap()),
    ];
    let get = |name: &str| {
        let set = env.iter().find(|(n, _)| *n == name);
        set.map(|(_, v)| OsString::from(v))
    };
    let settings = Settings::read(Bed::Pod, &Host::real(), get).ok().unwrap();
    let host = Host {
        root_uid: key.metadata().unwrap().uid(),
        ..Host::real()
    };
    let owners = Owners::new(&host, get).unwrap();

    let render = Step::RenderConfig { template: "a: 1\n" };
    let upstream = format!("upstream={URL}\n");
    let with_key = format!("{upstream}key={KEY}\n");
    let cases = [
        (
            "tool render-config",
            render,
            format!("{upstream}---\na: 1\n"),
        ),
        ("tool egress", Step::Egress, upstream.clone()),
        ("tool start", Step::Start, with_key.clone()),
        (
            "tool run",
            Step::Run,
            format!("{with_key}control-url={CONTROL}\n"),
        ),
    ];
    let script = cases.each_ref().map(|(line, ..)| (*line, OK));
    let mut fake = Fake::new(&script);
    let mut output = String::new();
    for (line, step, _) in &cases {
        let mut words = line.split(' ');
        let stdin = step.stdin(&settings, &owners).ok().unwrap();
        let cmd = Cmd::new(words.next().unwrap()).args(words).stdin(stdin);
        writeln!(output, "{cmd}").unwrap();
        fake.check(&cmd).unwrap();
    }
    fake.finish();
    for (call, (line, _, want)) in fake.calls.iter().zip(&cases) {
        assert!(call.stdin.as_deref() == Some(want.as_bytes()), "{line}");
    }

    // A refused key file says so without what it holds.
    fs::set_permissions(&key, fs::Permissions::from_mode(0o640)).unwrap();
    let error = Step::Start.stdin(&settings, &owners).err().unwrap();
    write!(output, "{error} {error:?}").unwrap();
    for secret in [KEY, URL, CONTROL] {
        fake.assert_hidden(secret, output.as_bytes());
    }
}
