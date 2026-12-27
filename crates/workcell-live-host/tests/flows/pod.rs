//! Pod mode's `up`, and in one test its `check` in opencode mode.

use std::fs;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use workcell_live_host::pod_commands::{check, up};
use workcell_live_host::signal::Stop::{Hangup, Interrupt, Terminate};

use crate::container_bed::{KEY, Line, says};
use crate::fake::{Answer, FAIL, OK};
use crate::import::{A, NAME, ls};
use crate::kube::{DESCRIBE, FOREIGN, GET_POD, OURS, RM_POD, WAIT as WAIT_NODE};
use crate::pod_bed::{
    ABSENT, CONTROL, CREATE_POD, DESCRIBE_POD, NO_ANSWER, POD_IMAGE, PodUnit, There, UPSTREAM,
    WAIT_POD, safe_dir,
};

const INTERRUPTED: Answer = Answer::Interrupted(Interrupt);

fn read(u: &PodUnit, name: &str) -> String {
    fs::read_to_string(u.work.join(name)).unwrap_or_default()
}

/// The script up to the last command line that holds `at`, which gets `answer` instead.
pub fn until(mut script: Vec<Line>, at: &str, answer: Answer) -> Vec<Line> {
    let end = script.iter().rposition(|(line, _)| line.contains(at));
    script.truncate(end.expect(at) + 1);
    script.last_mut().unwrap().1 = answer;
    script
}

#[test]
fn up_runs_the_whole_flow_with_a_placeholder() {
    let mut u = PodUnit::new();
    let script = u.up_script(There::default());
    let ran = u.run(up, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    for part in [
        "WARNING: no token file at",
        "token state: placeholder",
        "pod wce2e is Ready",
        "up: done (pod wce2e)",
    ] {
        assert!(ran.out.contains(part), "{}", ran.out);
    }
    let record = format!("claude\n{POD_IMAGE}\nsha256:01\n");
    assert_eq!(read(&u, "completed"), record);
    assert_eq!(read(&u, "token-state"), "placeholder\n");
    assert_eq!(read(&u, "imported"), format!("{NAME} {A}\n"));
    for file in [
        "bin/workcell-live-checks",
        "measured-versions",
        "workflows/hello.yaml",
        "gen/agentgateway/config.yaml",
    ] {
        assert!(u.stage().join(file).is_file(), "{file}");
    }
    assert_eq!(fs::read(&u.world.host.seccomp_node).unwrap(), b"{}");
    assert!(u.loaded() && !u.has("secret") && !u.has("importing"));
}

#[test]
fn opencode_keeps_the_key_and_the_hosts_off_command_lines_and_output() {
    let mut u = PodUnit::new();
    u.use_opencode(KEY);
    let script = u.up_script(There::default());
    let up_ran = u.run(up, &script);
    assert_eq!(up_ran.code, 0, "{}", up_ran.out);
    let script = u.check_script(says(u.check_lines().1));
    let check_ran = u.run(check, &script);
    assert_eq!(check_ran.code, 0, "{}", check_ran.out);

    let encoded = STANDARD.encode(KEY);
    let mut steps = Vec::new();
    let mut manifests = Vec::new();
    for ran in [&up_ran, &check_ran] {
        for secret in [KEY, &encoded, "models.example.com", "control.example.com"] {
            ran.fake.assert_hidden(secret, ran.out.as_bytes());
        }
        for call in &ran.fake.calls {
            let Some(stdin) = &call.stdin else { continue };
            let text = String::from_utf8(stdin.clone()).unwrap();
            let names = ["render-config", "start", "egress", "run"];
            let step = names
                .into_iter()
                .find(|step| call.args.iter().any(|arg| arg == step));
            match step {
                Some(step) => steps.push((step, text)),
                None => manifests.push(text),
            }
        }
    }
    let upstream = format!("upstream={UPSTREAM}\n");
    let with_key = format!("{upstream}key={KEY}\n");
    let want = [
        ("render-config", format!("{upstream}---\nb: 2\n")),
        ("start", with_key.clone()),
        ("egress", upstream),
        ("run", format!("{with_key}control-url={CONTROL}\n")),
    ];
    assert_eq!(steps, want);
    let [secret, pod] = &manifests[..] else {
        panic!("{} manifests", manifests.len());
    };
    assert!(secret.contains(r#""kind":"Secret""#) && secret.contains(&encoded));
    let stage = format!("path: {}, type: Directory", u.stage().display());
    for part in [
        "kind: Pod\n",
        &format!("image: {POD_IMAGE}\n"),
        &stage,
        "localhostProfile: workcell-srt\n",
        "workcell-e2e.managed-by: run.sh\n",
    ] {
        assert!(pod.contains(part), "{part}: {pod}");
    }
}

/// What is wrong before `up`.
#[derive(Debug, Clone, Copy)]
enum Wrong {
    Cluster,
    NoManifest,
    BadManifest,
    NoKeyFile,
    BadWait,
}

#[test]
fn up_refuses_before_anything_is_made() {
    let claims = PodUnit::preflight;
    let cut = |pod, secret| until(claims(pod, secret), "get pod", pod);
    let host = || claims(OK, OK)[..3].to_vec();
    let mut not_ready = host();
    let sick = says("node is sick\n");
    not_ready.extend([(WAIT_NODE, FAIL), (DESCRIBE, sick)]);
    // What is wrong, the script and what the output says.
    let cases = [
        (Wrong::Cluster, cut(FOREIGN, ABSENT), "a pod named wce2e"),
        (Wrong::Cluster, claims(ABSENT, FOREIGN), "a secret named"),
        (Wrong::Cluster, cut(NO_ANSWER, ABSENT), "about pod wce2e"),
        (Wrong::Cluster, claims(OURS, NO_ANSWER), "about secret"),
        (Wrong::Cluster, not_ready, "node is sick"),
        (Wrong::NoManifest, host(), "pod.yaml"),
        (Wrong::BadManifest, host(), "exactly once"),
        (Wrong::NoKeyFile, vec![], "API key file"),
        (Wrong::BadWait, vec![], "WORKCELL_E2E_EGRESS_WAIT"),
    ];
    for (wrong, script, said) in cases {
        for after_up in [false, true] {
            let mut u = PodUnit::new();
            if after_up {
                u.up();
            }
            // The command lines of the script hold no path of the bed.
            let yaml = u.repo.join("scripts/live-e2e/pod.yaml");
            match wrong {
                Wrong::Cluster => {}
                Wrong::NoManifest => fs::remove_file(yaml).unwrap(),
                Wrong::BadManifest => fs::write(yaml, "kind: Pod\n").unwrap(),
                Wrong::NoKeyFile => {
                    u.use_opencode(KEY);
                    fs::remove_file(u.world.tmp.join("key")).unwrap();
                }
                Wrong::BadWait => u.env = vec![("WORKCELL_E2E_EGRESS_WAIT", "x".into())],
            }
            let ran = u.run(up, &script);
            assert_eq!(ran.code, 1, "{said}: {}", ran.out);
            assert!(ran.out.contains(said), "{said}: {}", ran.out);
            assert!(!u.has("completed"), "{said}");
            assert_eq!(u.has("token-state"), after_up, "{said}");
            assert_eq!(u.work.exists(), after_up, "{said}");
            assert_eq!(u.loaded(), after_up, "{said}");
        }
    }
}

#[test]
fn up_leaves_what_is_foreign_as_it_is() {
    // A k3s image that this bed did not import.
    let mut u = PodUnit::new();
    let mut script = u.to_import(There::default());
    script.push(ls(&[(NAME, A)]));
    let ran = u.run(up, &script);
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(ran.out.contains("not imported by this bed"), "{}", ran.out);

    // A docker image tag that is not this bed's: nothing is built over it.
    let mut u = PodUnit::new();
    let mut script = u.to_import(There::default());
    script.truncate(script.len() - u.build_lines(false).len());
    script.push(u.inspect("sha256:09 someone\n"));
    let ran = u.run(up, &script);
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(ran.out.contains("has no label of this bed"), "{}", ran.out);
    assert!(!u.has("completed"));

    let mut u = PodUnit::new();
    let node = u.world.host.seccomp_node.clone();
    safe_dir(node.parent().unwrap());
    fs::write(&node, "theirs").unwrap();
    let script = u.to_import(There::default());
    let apparmor = script
        .iter()
        .position(|(l, _)| l.contains("apparmor_parser -r"));
    let ran = u.run(up, &script[..=apparmor.unwrap()]);
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(ran.out.contains("differs from the repo"), "{}", ran.out);
    assert_eq!(fs::read_to_string(node).unwrap(), "theirs");

    let mut u = PodUnit::new();
    safe_dir(&u.stage());
    fs::write(u.stage().join("theirs"), "theirs").unwrap();
    let mut script = u.to_old_pod(There::default());
    script.push((GET_POD, ABSENT));
    let ran = u.run(up, &script);
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(ran.out.contains("has no marker"), "{}", ran.out);
    assert_eq!(fs::read_dir(u.stage()).unwrap().count(), 1);
    assert!(!u.has("completed"));
}

#[test]
fn an_old_pod_goes_before_its_stage_dir_changes() {
    let mut u = PodUnit::new();
    u.up();
    let sentinel = u.stage().join("sentinel");
    fs::write(&sentinel, "old").unwrap();
    let script = u.up_script(There::ALL);
    let mut at_delete = None;
    let ran = u.run_seeing(up, &script, &mut |cmd| {
        if cmd.to_string() == RM_POD {
            at_delete = Some(sentinel.exists());
        }
    });
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert_eq!(at_delete, Some(true));
    assert!(!sentinel.exists());
}

#[test]
fn up_stops_if_the_old_pod_may_still_be_there() {
    // The answers of the claim and, if it comes to it, of the delete; then the exit code.
    for (claim, delete, code) in [
        (OURS, Some(FAIL), 1),
        (OURS, Some(INTERRUPTED), 130),
        (NO_ANSWER, None, 1),
        (INTERRUPTED, None, 130),
        (FOREIGN, None, 1),
    ] {
        let mut u = PodUnit::new();
        u.up();
        let sentinel = u.stage().join("sentinel");
        fs::write(&sentinel, "old").unwrap();
        let mut script = u.to_old_pod(There::ALL);
        script.push((GET_POD, claim));
        script.extend(delete.map(|answer| (RM_POD, answer)));
        let ran = u.run(up, &script);
        assert_eq!(ran.code, code, "{claim:?} {delete:?}: {}", ran.out);
        assert_eq!(fs::read_to_string(sentinel).unwrap(), "old");
        assert!(!u.has("completed"), "{claim:?} {delete:?}");
    }
}

#[test]
fn a_failed_or_stopped_up_leaves_no_record() {
    // The command, its answer and the exit code. After the last command the record is written.
    for (at, answer, code) in [
        (CREATE_POD, FAIL, 1),
        (WAIT_POD, FAIL, 1),
        (WAIT_POD, INTERRUPTED, 130),
        (" start ", FAIL, 1),
        (" start ", Answer::Interrupted(Terminate), 143),
        (" start ", INTERRUPTED, 130),
        (" start ", Answer::Interrupted(Hangup), 129),
        (" egress ", FAIL, 1),
        (" egress ", Answer::Interrupted(Terminate), 143),
        (" egress ", INTERRUPTED, 130),
        (" egress ", Answer::Interrupted(Hangup), 129),
        (" egress ", Answer::ThenStop(Terminate), 143),
        (" egress ", Answer::ThenStop(Interrupt), 130),
        (" egress ", Answer::ThenStop(Hangup), 129),
    ] {
        let mut u = PodUnit::new();
        let mut script = until(u.up_script(There::default()), at, answer);
        let not_ready = at == WAIT_POD && code == 1;
        if not_ready {
            script.push((DESCRIBE_POD, says("pod is stuck\n")));
        }
        let ran = u.run(up, &script);
        assert_eq!(ran.code, code, "{at} {answer:?}: {}", ran.out);
        assert_eq!(ran.out.contains("pod is stuck"), not_ready, "{}", ran.out);
        assert!(!u.has("completed"), "{at} {answer:?}");
        assert!(u.has("token-state") && u.stage().is_dir(), "{at}");
    }
}

#[test]
fn the_next_up_recovers_from_a_killed_one() {
    let fresh = There::default();
    // An image in k3s from a whole import, and what else is there.
    let made = |pod, secret| There {
        builder: true,
        image: true,
        k3s: true,
        pod,
        secret,
        ..fresh
    };
    let mut cut_import = made(false, false);
    cut_import.importing = true;
    let mut pod_gone = There::ALL;
    pod_gone.pod = false;
    // Whether an `up` completed before, the first command that did not run, and what is there.
    for (again, kill_at, there) in [
        (false, "images ls", cut_import),
        (true, "--entrypoint cat", pod_gone),
        (false, CREATE_POD, made(false, true)),
        (false, WAIT_POD, made(true, true)),
    ] {
        let mut u = PodUnit::new();
        if again {
            u.up();
        }
        let before = if again { There::ALL } else { fresh };
        let mut script = u.up_script(before);
        let end = script.iter().rposition(|(line, _)| line.contains(kill_at));
        // The first `cat` is the first of the three.
        let end = end.unwrap() - if kill_at.ends_with("cat") { 2 } else { 0 };
        script.truncate(end);
        u.killed_up(&script);
        assert_eq!(u.has("importing"), there.importing, "{kill_at}");
        assert!(!u.has("completed"), "{kill_at}");

        let script = u.up_script(there);
        let ran = u.run(up, &script);
        assert_eq!(ran.code, 0, "{kill_at}: {}", ran.out);
        assert_eq!(read(&u, "imported"), format!("{NAME} {A}\n"), "{kill_at}");
        assert!(u.has("completed") && !u.has("importing"), "{kill_at}");
    }
}
