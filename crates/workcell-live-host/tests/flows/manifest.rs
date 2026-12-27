//! The manifest module: the repo's own `pod.yaml` with the settings of a run written in.

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

use workcell_live_host::docker::{LABEL_KEY, label_value};
use workcell_live_host::kube;
use workcell_live_host::manifest::{ManifestError, read, render};
use workcell_live_host::paths::Host;
use workcell_live_host::settings::{Bed, Settings};
use workcell_testkit::TempDir;

const IMAGE: &str = "      image: workcell-e2e-pod:dev";
const HOST_PATH: &str = "      hostPath: {path: /var/tmp/wce2e, type: Directory}";
const PROFILE: &str = "      localhostProfile: workcell-srt";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn original() -> String {
    let text = fs::read_to_string(repo().join("scripts/live-e2e/pod.yaml")).unwrap();
    text.replace('\r', "")
}

fn settings(env: &[(&str, &str)]) -> Settings {
    let got = Settings::read(Bed::Pod, &Host::real(), |name| {
        let set = env.iter().find(|(n, _)| *n == name).map(|(_, v)| *v);
        set.or((name == "HOME").then_some("/home/user"))
            .map(OsString::from)
    });
    got.ok().unwrap()
}

/// The lines that differ, as they are in `after`.
fn changed<'a>(before: &str, after: &'a str) -> Vec<&'a str> {
    assert_eq!(before.lines().count(), after.lines().count());
    let pairs = before.lines().zip(after.lines());
    pairs.filter(|(a, b)| a != b).map(|(_, b)| b).collect()
}

#[test]
fn only_the_three_lines_of_the_repo_manifest_change() {
    let env = [
        ("WORKCELL_E2E_IMAGE", "example.com/pod:t1"),
        ("WORKCELL_E2E_STAGE", "/var/tmp/wce2e-t1"),
        ("WORKCELL_E2E_AA_NAME", "workcell-srt-t1"),
    ];
    let text = read(&repo(), &settings(&env)).unwrap();
    let want = [
        "      localhostProfile: workcell-srt-t1",
        "      image: example.com/pod:t1",
        "      hostPath: {path: /var/tmp/wce2e-t1, type: Directory}",
    ];
    assert_eq!(changed(&original(), &text), want);
    assert!(text.contains("      localhostProfile: profiles/spike-bwrap.json\n"));
    assert_eq!(read(&repo(), &settings(&[])).unwrap(), original());
    // A value that is another line's default is not taken for that line.
    let env = [("WORKCELL_E2E_IMAGE", "workcell-srt")];
    let text = read(&repo(), &settings(&env)).unwrap();
    assert_eq!(changed(&original(), &text), ["      image: workcell-srt"]);
}

#[test]
fn the_repo_manifest_names_what_the_program_looks_for() {
    let text = original();
    for line in [
        format!("  name: {}", kube::POD),
        format!("        secretName: {}", kube::SECRET),
        format!("    {LABEL_KEY}: {}", label_value(Bed::Pod)),
    ] {
        assert_eq!(text.lines().filter(|l| *l == line).count(), 1, "{line}");
    }
}

#[test]
fn each_line_must_be_there_exactly_once() {
    let whole = format!("{IMAGE}\n{HOST_PATH}\n{PROFILE}\n");
    assert_eq!(render(&whole, &settings(&[])).unwrap(), whole);
    for (what, line) in [
        ("image", IMAGE),
        ("hostPath", HOST_PATH),
        ("AppArmor profile", PROFILE),
    ] {
        for (hits, new) in [
            (0, String::new()),
            // A near miss: other indentation.
            (0, format!("  {line}\n")),
            (2, format!("{line}\n{line}\n")),
        ] {
            let text = whole.replace(&format!("{line}\n"), &new);
            let error = render(&text, &settings(&[])).unwrap_err();
            let want =
                format!("pod.yaml: the {what} line must be there exactly once, found {hits} times");
            assert_eq!(error.to_string(), want);
        }
    }
}

#[test]
fn the_file_is_read_without_cr() {
    let tmp = TempDir::new("live-host-manifest");
    let error = read(tmp.path(), &settings(&[])).unwrap_err();
    assert!(matches!(error, ManifestError::Io { .. }), "{error}");
    let dir = tmp.path().join("scripts/live-e2e");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("pod.yaml"), original().replace('\n', "\r\n")).unwrap();
    assert_eq!(read(tmp.path(), &settings(&[])).unwrap(), original());
}
