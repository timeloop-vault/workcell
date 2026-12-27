//! The failure paths of pod mode that only opencode mode has, or where it has more to hide.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;

use workcell_live_host::pod_commands::{check, up};
use workcell_live_host::signal::Stop::{Interrupt, Terminate};

use crate::container_bed::{KEY, Ran};
use crate::fake::{Answer, FAIL, OK};
use crate::kube::{CREATE as CREATE_SECRET, GET_POD};
use crate::pod::until;
use crate::pod_bed::{
    ABSENT, CONTROL, EXEC, PodUnit, There, UPSTREAM, assert_opencode_hidden as assert_hidden,
};

/// The bytes that the last command got on stdin.
fn last_stdin(ran: &Ran) -> String {
    let stdin = ran.fake.calls.last().unwrap().stdin.clone();
    String::from_utf8(stdin.expect("no stdin")).unwrap()
}

#[test]
fn a_failed_or_stopped_opencode_up_shows_no_key_and_no_host() {
    let upstream = format!("upstream={UPSTREAM}\n");
    let with_key = format!("{upstream}key={KEY}\n");
    // The command, its answer, the exit code and, where it is the last one, its stdin.
    for (at, answer, code, stdin) in [
        ("render-config", FAIL, 1, None),
        ("render-config", Answer::Interrupted(Interrupt), 130, None),
        (CREATE_SECRET, FAIL, 1, None),
        (CREATE_SECRET, Answer::Interrupted(Terminate), 143, None),
        (" start ", FAIL, 1, Some(&with_key)),
        (
            " start ",
            Answer::Interrupted(Terminate),
            143,
            Some(&with_key),
        ),
        (" egress ", FAIL, 1, Some(&upstream)),
        (
            " egress ",
            Answer::ThenStop(Interrupt),
            130,
            Some(&upstream),
        ),
    ] {
        let mut u = PodUnit::new();
        u.use_opencode(KEY);
        let script = until(u.up_script(There::default()), at, answer);
        let ran = u.run(up, &script);
        assert_eq!(ran.code, code, "{at} {answer:?}: {}", ran.out);
        assert!(!u.has("completed"), "{at} {answer:?}");
        assert_hidden(&ran);
        if let Some(stdin) = stdin {
            assert_eq!(&last_stdin(&ran), stdin, "{at} {answer:?}");
        }
    }
}

#[test]
fn a_failed_opencode_check_run_shows_no_key_and_no_host() {
    let stdin = format!("upstream={UPSTREAM}\nkey={KEY}\ncontrol-url={CONTROL}\n");
    for (answer, code) in [
        (FAIL, 1),
        (Answer::Exit(3, ""), 3),
        (Answer::Interrupted(Interrupt), 130),
        (Answer::NoStart, 1),
    ] {
        let mut u = PodUnit::new();
        u.use_opencode(KEY);
        u.up();
        let mut script = u.check_script(answer);
        let stopped = matches!(answer, Answer::Interrupted(_));
        if stopped {
            let file = "{work}/results/check-20240229-123456.txt";
            let line = u.line(&format!("{EXEC} stop-check --saved-as {file}"));
            script.push((line, OK));
        }
        let ran = u.run(check, &script);
        assert_eq!(ran.code, code, "{answer:?}: {}", ran.out);
        assert_hidden(&ran);
        // The run's stdin: `stop-check`, the last command of a stopped run, gets none.
        let run = &ran.fake.calls[ran.fake.calls.len() - 1 - usize::from(stopped)];
        let got = run.stdin.as_deref();
        assert!(got == Some(stdin.as_bytes()), "wrong stdin: {answer:?}");
    }
}

#[test]
fn opencode_check_and_up_are_refused_without_their_settings() {
    for (missing, said) in [
        ("WORKCELL_E2E_UPSTREAM", "needs WORKCELL_E2E_UPSTREAM"),
        ("WORKCELL_E2E_MODEL", "needs WORKCELL_E2E_MODEL"),
        ("key file", "needs the API key file"),
    ] {
        let mut u = PodUnit::new();
        u.use_opencode(KEY);
        u.up();
        if missing == "key file" {
            fs::remove_file(u.world.tmp.join("key")).unwrap();
        } else {
            u.env.retain(|(name, _)| *name != missing);
        }
        // With no command: not even the pod is asked about.
        for part in [check, up] {
            let ran = u.run(part, &[]);
            assert_eq!(ran.code, 1, "{missing}: {}", ran.out);
            assert!(ran.out.contains(said), "{missing}: {}", ran.out);
            // The refusal may name an example host.
            ran.fake.assert_hidden(KEY, ran.out.as_bytes());
        }
        assert!(!u.has("results") && !u.has("completed"), "{missing}");
        assert!(u.stage().is_dir() && u.loaded(), "{missing}");
    }
}

/// Key files that are refused: the content, the mode and the reason. Another owner needs root.
const REFUSED: [(&str, u32, &str); 3] = [
    (KEY, 0o644, "must be mode 600"),
    ("", 0o600, "is empty"),
    (" \n\t\n", 0o600, "holds only whitespace"),
];

fn spoil_key(u: &PodUnit, content: &str, mode: u32) {
    let file = u.world.tmp.join("key");
    fs::write(&file, content).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_refused_key_file_stops_up_before_anything_and_check_before_the_stage_dir() {
    for (content, mode, said) in REFUSED {
        for after_up in [false, true] {
            let mut u = PodUnit::new();
            u.use_opencode(KEY);
            if after_up {
                u.up();
            }
            spoil_key(&u, content, mode);
            let ran = u.run(up, &[]);
            assert_eq!(ran.code, 1, "{said}: {}", ran.out);
            assert!(ran.out.contains(said), "{said}: {}", ran.out);
            assert_hidden(&ran);
            assert!(!u.has("completed"), "{said}");
            assert_eq!(u.work.exists(), after_up, "{said}");
            assert_eq!(u.loaded(), after_up, "{said}");
        }
        let mut u = PodUnit::new();
        u.use_opencode(KEY);
        u.up();
        spoil_key(&u, content, mode);
        // A `check` that went on would put this into the stage dir.
        let workflow = u.repo.join("scripts/live-e2e/workflows/hello.yaml");
        fs::write(workflow, "new\n").unwrap();
        let staged = u.stage().join("workflows/hello.yaml");
        let before = fs::read_to_string(&staged).unwrap();
        // With no command: not even the pod is asked about.
        let ran = u.run(check, &[]);
        assert_eq!(ran.code, 1, "{said}: {}", ran.out);
        assert!(ran.out.contains(said), "{said}: {}", ran.out);
        assert_hidden(&ran);
        assert!(!u.has("results"), "{said}");
        assert_eq!(fs::read_to_string(&staged).unwrap(), before, "{said}");
    }
}

#[test]
fn a_key_file_that_goes_during_up_is_refused_before_the_secret() {
    let mut u = PodUnit::new();
    u.use_opencode(KEY);
    let mut script = u.to_old_pod(There::default());
    script.push((GET_POD, ABSENT));
    script.extend(u.cat_lines());
    let key = u.world.tmp.join("key");
    let ran = u.run_seeing(up, &script, &mut |cmd| {
        // The stage dir is being made: all of the preflight has passed.
        if cmd.to_string().contains("--entrypoint cat") && key.exists() {
            fs::remove_file(&key).unwrap();
        }
    });
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(ran.out.contains("needs the API key file"), "{}", ran.out);
    assert_hidden(&ran);
    assert!(!u.has("completed") && !u.has("token-state"));
}
