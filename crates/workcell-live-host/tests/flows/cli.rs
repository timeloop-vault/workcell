//! Exit codes of the binary: the argument and setting scenarios of the shell driver's former
//! stub tests.

use std::process::Command;

type Env<'a> = &'a [(&'a str, &'a str)];

/// Runs the binary with a cleared environment. Returns the exit code and stderr.
///
/// No run can change anything, even as root: without `CARGO_MANIFEST_DIR`, which only
/// `env_clear` takes away here and no caller may set, the program does not find the repo and
/// stops before it builds what runs a command or writes a file. So no `env` of these tests may
/// name it.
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
    let cases: [(&str, Env, &str); 7] = [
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
        ("pod", &[("WORKCELL_E2E_STAGE", "/etc/x")], "directly under"),
    ];
    for (bed, env, part) in cases {
        let (code, err) = host(&[bed, "up"], env);
        assert_eq!(code, Some(1), "{env:?}: {err}");
        assert!(err.contains(part), "{env:?}: {err}");
    }
}

#[test]
fn accepted_settings_pass_to_the_search_for_the_repo() {
    // The old stage names are plain names now (R6). What only some commands need is not refused
    // here: the command itself refuses it, and no command is reached.
    let cases: [(&str, Env); 3] = [
        ("up", &[("WORKCELL_E2E_STAGE", "/var/tmp/wclive1")]),
        ("up", &[("WORKCELL_E2E_MODE", "opencode")]),
        ("up", &[("WORKCELL_E2E_EGRESS_WAIT", "x")]),
    ];
    for (command, env) in cases {
        let (code, err) = host(&["pod", command], env);
        assert_eq!(code, Some(1), "{err}");
        assert!(err.contains("cannot find the repo"), "{err}");
        assert!(err.contains("scripts/live-e2e/run.sh"), "{err}");
    }
    let (code, err) = host(&["container", "down"], &[]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("scripts/live-e2e/container.sh"), "{err}");
}
