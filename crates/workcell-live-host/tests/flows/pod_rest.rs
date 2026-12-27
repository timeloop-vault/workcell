//! Pod mode's `down`, `purge` and `all`, and the `AppArmor` profile that both modes share.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;

use workcell_live_host::commands;
use workcell_live_host::pod_commands::{all, down, purge, up};
use workcell_live_host::settings::Bed;
use workcell_live_host::signal::Stop::{Interrupt, Terminate};

use crate::container_bed::{BLS, KEY, Line, builder_of, says};
use crate::fake::{Answer, FAIL, OK};
use crate::import::{A, NAME, ls};
use crate::kube::{FOREIGN, GET_POD, GET_SECRET, RM_POD, k};
use crate::pod_bed::{ABSENT, NO_ANSWER, PodUnit, There, assert_opencode_hidden, safe_dir};

pub const STOPPED: Answer = Answer::Interrupted(Terminate);
pub const B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
pub const IN_USE: &str = k!("get pods --all-namespaces -o jsonpath={..localhostProfile}");
pub const RM_K3S: &str =
    "k3s ctr -n k8s.io images rm --sync docker.io/library/workcell-e2e-pod:dev";
pub const RMI: &str = "docker rmi workcell-e2e-pod:dev";
pub const BRM: &str = "docker buildx rm workcell-e2e-pod";

/// What `purge` runs after its `down` on a completed `up`: k3s at 0 to 2, the image at 3 and 4,
/// the builder at 5 to 7 and the seccomp file at 8.
pub fn rest(u: &PodUnit) -> Vec<Line> {
    let k3s = ls(&[(NAME, A)]);
    let mut script = vec![k3s, (RM_K3S, OK), ls(&[]), u.built(), (RMI, OK)];
    script.extend(builder_of("pod", true).into_iter().take(2));
    script.extend([(BRM, OK), (IN_USE, OK)]);
    script
}

fn purge_script(u: &PodUnit) -> Vec<Line> {
    [u.down_script(), rest(u)].concat()
}

/// A `down` with no pod and no Secret; the profile is unloaded if it is there.
pub fn bare_down(u: &PodUnit) -> Vec<Line> {
    let mut script = vec![(GET_POD, ABSENT), (GET_POD, ABSENT), (GET_SECRET, ABSENT)];
    if u.loaded() {
        script.extend(u.down_script().pop());
    }
    script
}

/// Which of the record, the token state, the stage dir and the loaded profile are there.
fn kept(u: &PodUnit) -> [bool; 4] {
    let (record, state) = (u.has("completed"), u.has("token-state"));
    [record, state, u.stage().exists(), u.loaded()]
}

#[test]
fn down_and_purge_change_nothing_when_they_cannot_tell_about_the_pod() {
    for (part, first, code, said) in [
        (down as _, NO_ANSWER, 1, "cannot tell"),
        (down as _, STOPPED, 143, "cannot tell"),
        (purge as _, NO_ANSWER, 1, "purge stops here"),
    ] {
        let mut u = PodUnit::new();
        u.up();
        let ran = u.run(part, &[(GET_POD, first), (GET_POD, NO_ANSWER)]);
        assert_eq!(ran.code, code, "{}", ran.out);
        assert!(ran.out.contains(said), "{}", ran.out);
        assert_eq!(kept(&u), [true; 4]);
        assert!(u.has("imported") && u.world.host.seccomp_node.exists());
    }
    // `up` of `all` clears the record and fails at its own claim; its `down` does no more.
    let mut u = PodUnit::new();
    u.up();
    let mut script = PodUnit::preflight(NO_ANSWER, OK);
    script.pop();
    script.extend([(GET_POD, NO_ANSWER), (GET_POD, NO_ANSWER)]);
    assert_eq!(u.run(all, &script).code, 1);
    assert_eq!(kept(&u), [false, true, true, true]);
}

#[test]
fn a_pod_that_may_still_run_keeps_what_it_uses() {
    // What the second claim and the delete answer, and the exit code.
    for (claim, delete, code) in [
        (None, Some(FAIL), 1),
        (None, Some(STOPPED), 143),
        (Some(NO_ANSWER), None, 1),
    ] {
        let mut u = PodUnit::new();
        u.up();
        let mut script = u.down_script();
        script.pop();
        if let Some(answer) = delete {
            script[3] = (RM_POD, answer);
        } else {
            script[2].1 = claim.unwrap();
            script.remove(3);
        }
        let ran = u.run(down, &script);
        assert_eq!(ran.code, code, "{}", ran.out);
        assert!(ran.out.contains("the pod may still run"), "{}", ran.out);
        assert_eq!(kept(&u), [false, true, true, true]);
        let script = u.down_script();
        assert_eq!(u.run(down, &script).code, 0);
        assert_eq!(kept(&u), [false; 4]);
    }
}

#[test]
fn purge_goes_on_after_a_failed_down_and_a_later_one_removes_the_rest() {
    let mut u = PodUnit::new();
    u.up();
    let mut script = purge_script(&u);
    script[3] = (RM_POD, FAIL);
    script.remove(6);
    *script.last_mut().unwrap() = (IN_USE, says("profiles/spike-bwrap.json"));
    let ran = u.run(purge, &script);
    assert_eq!(ran.code, 1, "{}", ran.out);
    for part in ["purge goes on", "a pod still uses", "kept: the pod"] {
        assert!(ran.out.contains(part), "{part}: {}", ran.out);
    }
    assert_eq!(kept(&u), [false, true, true, true]);
    assert!(u.world.host.seccomp_node.exists());

    let mut script = u.down_script();
    script.extend([ls(&[]), ls(&[])]);
    script.extend(u.build_lines(false).into_iter().take(2));
    script.extend([(BLS, OK), (IN_USE, OK)]);
    let ran = u.run(purge, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(!u.work.exists() && !u.world.host.seccomp_node.exists());
}

#[test]
fn a_stop_signal_at_any_command_of_down_is_recovered_from() {
    // The command that the signal interrupts; after the last one, it comes before the first.
    for at in 0..=7 {
        let mut u = PodUnit::new();
        u.up();
        let mut script = u.down_script();
        let mut code = 143;
        if at == 7 {
            u.pending = Some(Interrupt);
            code = 130;
        } else {
            script[at].1 = STOPPED;
        }
        match at {
            // The second lookup gets its answer.
            0 => script.insert(1, u.down_script()[0]),
            // The pod step fails: no more of it, and no unload.
            2 | 3 => {
                script.drain(at + 1..4);
                script.pop();
            }
            4 => drop(script.remove(5)),
            _ => {}
        }
        let ran = u.run(down, &script);
        assert_eq!(ran.code, code, "{at}: {}", ran.out);
        let script = bare_down(&u);
        let ran = u.run(down, &script);
        assert_eq!(ran.code, 0, "{at}: {}", ran.out);
        assert_eq!(kept(&u), [false; 4], "{at}");
    }
}

#[test]
fn down_goes_through_every_step_and_leaves_what_is_foreign() {
    // The position of the changed answer, the answer, the exit code and what the output says.
    for (at, answer, code, said) in [
        (1, FAIL, 0, "stop failed"),
        (4, NO_ANSWER, 1, "cannot ask the cluster"),
        (5, FAIL, 1, "could not remove secret"),
    ] {
        let mut u = PodUnit::new();
        u.up();
        let mut script = u.down_script();
        script[at].1 = answer;
        if at == 4 {
            script.remove(5);
        }
        let ran = u.run(down, &script);
        assert_eq!(ran.code, code, "{said}: {}", ran.out);
        assert!(ran.out.contains(said), "{said}: {}", ran.out);
        assert_eq!(kept(&u), [false; 4], "{said}");
    }
    let mut u = PodUnit::new();
    u.up();
    let mut script = bare_down(&u);
    for line in &mut script[..3] {
        line.1 = FOREIGN;
    }
    let ran = u.run(down, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(ran.out.contains("Secret: left alone"), "{}", ran.out);
    // Only `purge` removes the seccomp file.
    assert!(u.world.host.seccomp_node.exists());

    // Nothing is there, and opencode mode has no key file and no upstream.
    let mut u = PodUnit::new();
    u.env = vec![("WORKCELL_E2E_MODE", "opencode".into())];
    let script = bare_down(&u);
    assert_eq!(u.run(down, &script).code, 0);
    assert!(!u.work.exists());
}

#[test]
fn purge_removes_all_that_the_bed_made_and_nothing_machine_wide() {
    let mut u = PodUnit::new();
    u.use_opencode(KEY);
    u.up();
    let script = purge_script(&u);
    let ran = u.run(purge, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    let host = &u.world.host;
    for gone in [&host.seccomp_node, &host.aa_records, &u.work] {
        assert!(!gone.exists(), "{}", gone.display());
    }
    for secret in [KEY, "models.example.com", "control.example.com"] {
        ran.fake.assert_hidden(secret, ran.out.as_bytes());
    }
    let count = |word: &str| {
        let calls = ran.fake.calls.iter();
        calls.filter(|c| c.args.iter().any(|a| a == word)).count()
    };
    assert_eq!((count("prune"), count("rmi")), (0, 1));
}

#[test]
fn purge_keeps_the_work_dir_while_it_is_needed() {
    for keeps in ["k3s", "builder", "stage dir", "other name"] {
        let mut u = PodUnit::new();
        u.up();
        let mut script = purge_script(&u);
        let k3s = u.down_script().len();
        match keeps {
            "k3s" => {
                script[k3s + 1].1 = FAIL;
                script.remove(k3s + 2);
            }
            "builder" => script[k3s + 7].1 = FAIL,
            // Writable by all and not sticky: nothing in it can be taken as ours, also by root.
            "stage dir" => {
                let open = Permissions::from_mode(0o777);
                fs::set_permissions(&u.world.host.var_tmp, open).unwrap();
            }
            _ => drop(u.world.up(Bed::Pod, "workcell-srt-x")),
        }
        let ran = u.run(purge, &script);
        assert_eq!(ran.code, 1, "{keeps}: {}", ran.out);
        assert!(u.work.exists(), "{keeps}: {}", ran.out);
        assert!(ran.out.contains("purge can be run again"), "{}", ran.out);
        if keeps == "other name" {
            let way = "WORKCELL_E2E_AA_NAME=workcell-srt-x run.sh down";
            assert!(ran.out.contains(way), "{}", ran.out);
            u.world.down(Bed::Pod, "workcell-srt-x");
            let mut script = bare_down(&u);
            script.extend([ls(&[]), ls(&[])]);
            script.extend(u.build_lines(false).into_iter().take(2));
            script.push((BLS, OK));
            let ran = u.run(purge, &script);
            assert_eq!(ran.code, 0, "{}", ran.out);
            assert!(!u.work.exists());
        }
    }
}

#[test]
fn purge_leaves_what_is_foreign_or_in_use() {
    for in_use in [false, true] {
        let mut u = PodUnit::new();
        let node = u.world.host.seccomp_node.clone();
        if !in_use {
            // Equal to the repo's, but someone else put it there.
            safe_dir(node.parent().unwrap());
            fs::write(&node, "{}").unwrap();
        }
        u.up();
        let mut script = purge_script(&u);
        let said = if in_use {
            *script.last_mut().unwrap() = (IN_USE, says("profiles/spike-bwrap.json"));
            "a pod still uses"
        } else {
            script.pop();
            let k3s = u.down_script().len();
            script.splice(k3s..k3s + 3, [ls(&[(NAME, B)]); 2]);
            "is not the one this bed imported; left alone"
        };
        let ran = u.run(purge, &script);
        assert_eq!(ran.code, 0, "{}", ran.out);
        assert!(ran.out.contains(said), "{}", ran.out);
        assert!(node.exists() && !u.work.exists(), "{}", ran.out);
    }
}

#[test]
fn purge_leaves_a_docker_image_that_is_not_the_beds() {
    let mut u = PodUnit::new();
    u.up();
    let mut script = purge_script(&u);
    // The image's two commands become the claim alone: no `rmi`.
    let at = u.down_script().len() + 3;
    script.splice(at..at + 2, [u.inspect("sha256:09 someone\n")]);
    let ran = u.run(purge, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(ran.out.contains("image: left alone"), "{}", ran.out);
}

#[test]
fn another_profile_name_is_loaded_and_in_the_manifest() {
    let mut u = PodUnit::new();
    u.env = vec![("WORKCELL_E2E_AA_NAME", "workcell-srt-x".into())];
    let mut script = u.up_script(There::default());
    for (line, _) in &mut script {
        *line = line.replace("workcell-srt/", "workcell-srt-x/").leak();
    }
    let ran = u.run(up, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(u.world.kernel.loaded("workcell-srt-x") && !u.loaded());
    let calls = &ran.fake.calls;
    let mut inputs = calls.iter().filter_map(|c| c.stdin.as_deref());
    let line = "\n      localhostProfile: workcell-srt-x\n";
    let holds = |text: &[u8]| String::from_utf8_lossy(text).contains(line);
    assert!(inputs.any(holds));
}

#[test]
fn purge_directly_after_an_up_killed_in_its_import() {
    for foreign in [false, true] {
        let mut u = PodUnit::new();
        let mut script = u.up_script(There::default());
        let end = script.iter().rposition(|(l, _)| l.contains("images ls"));
        script.truncate(end.unwrap());
        u.killed_up(&script);
        assert!(u.has("importing"));

        let mut script = bare_down(&u);
        if foreign {
            script.push(ls(&[(NAME, B)]));
        } else {
            let listed = ls(&[(NAME, A)]);
            script.extend([listed, listed, (RM_K3S, OK), ls(&[])]);
        }
        script.extend(rest(&u).split_off(3));
        let ran = u.run(purge, &script);
        assert_eq!(ran.code, 0, "{}", ran.out);
        let warned = ran.out.contains("not what the interrupted import");
        assert_eq!(warned, foreign, "{}", ran.out);
        assert!(!u.work.exists() && !u.loaded());
    }
}

#[test]
fn the_profile_stays_while_the_other_mode_uses_it() {
    for [first, second] in [[Bed::Container, Bed::Pod], [Bed::Pod, Bed::Container]] {
        let mut u = PodUnit::new();
        u.switch(Bed::Container);
        let script = u.unit.up_script();
        assert_eq!(u.run(commands::up, &script).code, 0);
        u.switch(Bed::Pod);
        u.up();
        for (bed, last) in [(first, false), (second, true)] {
            u.switch(bed);
            let (part, mut script) = match bed {
                Bed::Container => (commands::down as _, u.unit.down_script()),
                Bed::Pod => (down as _, u.down_script()),
            };
            if !last {
                script.pop();
            }
            let ran = u.run(part, &script);
            assert_eq!(ran.code, 0, "{}", ran.out);
            let used = format!("still used by the {} mode", second.as_str());
            assert_eq!(ran.out.contains(&used), !last, "{}", ran.out);
            assert_eq!(u.loaded(), !last);
        }
    }
}

#[test]
fn all_is_up_check_down_and_keeps_the_code_of_check() {
    for opencode in [false, true] {
        let mut u = PodUnit::new();
        if opencode {
            u.use_opencode(KEY);
        }
        let mut script = u.up_script(There::default());
        script.extend(u.check_script(Answer::Exit(3, "")));
        script.extend(u.down_script());
        let ran = u.run(all, &script);
        assert_eq!(ran.code, 3, "{}", ran.out);
        assert_eq!(kept(&u), [false; 4], "{}", ran.out);
        assert_opencode_hidden(&ran);
    }
}
