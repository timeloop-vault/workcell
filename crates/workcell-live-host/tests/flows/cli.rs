//! Exit codes of the binary: the argument and setting scenarios of `test-drivers.sh`.

use std::process::Command;

type Env<'a> = &'a [(&'a str, &'a str)];

/// Runs the binary with a cleared environment. Returns the exit code and stderr.
fn host(args: &[&str], env: Env) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_workcell-live-host"))
        .args(args)
        .env_clear()
        .env("HOME", "/home/user")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    (out.status.code(), String::from_utf8(out.stderr).unwrap())
}

#[test]
fn a_wrong_command_line_exits_2() {
    for args in [
        &[][..],
        &["container"],
        &["container", "nope"],
        &["pod"],
        &["pod", "probe"],
        &["nope", "up"],
        &["pod", "up", "extra"],
    ] {
        let (code, err) = host(args, &[]);
        assert_eq!(code, Some(2), "{args:?}: {err}");
        assert!(err.starts_with("usage:"), "{err}");
    }
}

#[test]
fn a_refused_setting_exits_1() {
    let key = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    let two_lines = [
        ("WORKCELL_E2E_MODE", "opencode"),
        ("WORKCELL_E2E_UPSTREAM", "http://a.example.com/v1\nkey=x"),
        ("WORKCELL_E2E_MODEL", "m"),
        ("WORKCELL_E2E_TOKEN_FILE", key),
    ];
    let cases: [(&str, Env, &str); 10] = [
        ("pod", &[("WORKCELL_E2E_MODE", "x")], "claude or opencode"),
        ("container", &[("WORKCELL_E2E_WORK", "rel")], "absolute"),
        (
            "container",
            &[("WORKCELL_E2E_WORK", "/tmp/other")],
            "start with",
        ),
        (
            "container",
            &[("WORKCELL_E2E_WORK", "/tmp/../workcell-e2e")],
            "..",
        ),
        ("container", &[("WORKCELL_E2E_IMAGE", "a b")], "image name"),
        ("container", &[("WORKCELL_E2E_AA_NAME", "other")], "AA_NAME"),
        (
            "container",
            &[("WORKCELL_E2E_EGRESS_WAIT", "x")],
            "number of seconds",
        ),
        ("pod", &[("WORKCELL_E2E_STAGE", "/etc/x")], "directly under"),
        (
            "pod",
            &[("WORKCELL_E2E_MODE", "opencode")],
            "WORKCELL_E2E_UPSTREAM",
        ),
        ("pod", &two_lines, "one line"),
    ];
    for (bed, env, part) in cases {
        let (code, err) = host(&[bed, "up"], env);
        assert_eq!(code, Some(1), "{env:?}: {err}");
        assert!(err.contains(part), "{env:?}: {err}");
        assert!(!err.contains("example.com/v1\n"), "{err}");
    }
}

#[test]
fn accepted_settings_reach_the_not_yet_message() {
    // The old stage names are plain names now (R6). `down` needs no opencode setting and no wait,
    // and `check` needs no wait.
    let cases: [(&str, &str, Env); 4] = [
        ("pod", "up", &[("WORKCELL_E2E_STAGE", "/var/tmp/wclive1")]),
        ("pod", "down", &[("WORKCELL_E2E_MODE", "opencode")]),
        ("pod", "check", &[("WORKCELL_E2E_EGRESS_WAIT", "x")]),
        ("container", "probe", &[]),
    ];
    for (bed, command, env) in cases {
        let (code, err) = host(&[bed, command], env);
        assert_eq!(code, Some(1), "{err}");
        assert!(err.contains("not in this program yet"), "{err}");
    }
}
