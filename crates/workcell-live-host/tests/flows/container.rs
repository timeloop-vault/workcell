//! Container mode's `up`, `check` and `down`. The container scenarios of the shell driver's former stub
//! tests are among them.

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::panic::{AssertUnwindSafe, catch_unwind};

use workcell_live_host::commands::{check, down, up};
use workcell_live_host::signal::Stop::{Hangup, Interrupt, Terminate};

use crate::container_bed::{
    EGRESS, INFO, KEY, Line, PS, RM, START, STOP, Unit, absent, image, our_image, ours, preflight,
    says, there,
};
use crate::fake::{Answer, FAIL, OK};

#[test]
fn up_runs_the_whole_flow_with_a_placeholder() {
    let mut u = Unit::new();
    let script = u.up_script();
    let ran = u.run(up, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    for part in [
        "WARNING: no token file at",
        "token state: placeholder",
        "up: done (container wce2e-container)",
    ] {
        assert!(ran.out.contains(part), "{}", ran.out);
    }
    let record = fs::read_to_string(u.work.join("completed")).unwrap();
    assert_eq!(record, "claude\nworkcell-e2e-container:dev\nsha256:01\n");
    for file in [
        "stage/bin/workcell-live-checks",
        "stage/measured-versions",
        "stage/workflows/hello.yaml",
        "stage/gen/agentgateway/config.yaml",
        "secret/wce2e/token",
        "token-state",
    ] {
        assert!(u.has(file), "{file}");
    }
    assert!(u.loaded());
}

#[test]
fn masked_systempaths_lack_the_option_and_no_wait_skips_the_egress() {
    let mut u = Unit::new();
    u.env = vec![
        ("WORKCELL_E2E_SYSTEMPATHS", "masked".into()),
        ("WORKCELL_E2E_EGRESS_WAIT", "0".into()),
    ];
    let mut script = u.before_image(absent(), false);
    script.extend(u.image_and_stage(false));
    script.extend(absent());
    script.push((u.run_line(""), OK));
    script.extend(ours());
    script.push((START, OK));
    let ran = u.run(up, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(ran.out.contains("egress wait skipped"), "{}", ran.out);
}

#[test]
fn a_real_token_is_copied_and_shown_nowhere() {
    let mut u = Unit::new();
    let key = u.world.tmp.join("key");
    fs::write(&key, format!("{KEY}\n")).unwrap();
    fs::set_permissions(&key, Permissions::from_mode(0o600)).unwrap();
    let script = u.up_script();
    let ran = u.run(up, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    let copy = fs::read_to_string(u.work.join("secret/wce2e/token")).unwrap();
    assert_eq!(copy, KEY);
    ran.fake.assert_hidden(KEY, ran.out.as_bytes());
}

#[test]
fn a_failed_or_stopped_up_leaves_no_token_copy_and_no_record() {
    // The command, its answer and the exit code. After the last command, the record is written.
    for (at, answer, code) in [
        (START, FAIL, 1),
        (START, Answer::Interrupted(Terminate), 143),
        (START, Answer::Interrupted(Interrupt), 130),
        (START, Answer::Interrupted(Hangup), 129),
        (EGRESS, Answer::Interrupted(Terminate), 143),
        (EGRESS, Answer::Interrupted(Interrupt), 130),
        (EGRESS, Answer::Interrupted(Hangup), 129),
        (EGRESS, Answer::ThenStop(Terminate), 143),
        (EGRESS, Answer::ThenStop(Interrupt), 130),
        (EGRESS, Answer::ThenStop(Hangup), 129),
    ] {
        let mut u = Unit::new();
        let mut script = u.up_script();
        let end = script.iter().position(|(line, _)| *line == at).unwrap();
        script.truncate(end);
        script.push((at, answer));
        let ran = u.run(up, &script);
        assert_eq!(ran.code, code, "{answer:?}: {}", ran.out);
        assert_eq!(u.left(), ["stage"], "{answer:?} at {at}");
    }
}

#[test]
fn a_failure_before_the_token_step_keeps_the_copy_but_not_the_record() {
    for bad_wait in [false, true] {
        let mut u = Unit::new();
        u.up();
        let script = if bad_wait {
            u.env = vec![("WORKCELL_E2E_EGRESS_WAIT", "x".into())];
            vec![]
        } else {
            vec![(INFO, FAIL)]
        };
        let ran = u.run(up, &script);
        assert_eq!(ran.code, 1, "{}", ran.out);
        assert_eq!(u.left(), ["secret", "token-state", "stage"]);
    }
}

#[test]
fn up_refuses_what_is_not_its_own_before_it_changes_it() {
    let foreign = there("cid9 true \n");
    for (container, part) in [
        (foreign, "was not made by this bed; it is left alone"),
        (vec![(PS, FAIL)], "cannot ask docker about container"),
    ] {
        let mut u = Unit::new();
        let script = preflight(container);
        let ran = u.run(up, &script);
        assert_eq!(ran.code, 1);
        assert!(ran.out.contains(part), "{}", ran.out);
        assert!(!u.work.exists() && !u.loaded());
    }
    let mut u = Unit::new();
    let mut script = u.before_image(absent(), false);
    script.push(image("sha256:09 someone\n"));
    let ran = u.run(up, &script);
    assert_eq!(ran.code, 1);
    assert!(ran.out.contains("set WORKCELL_E2E_IMAGE"), "{}", ran.out);
    assert_eq!(u.left(), [""; 0]);
}

#[test]
fn up_refuses_a_host_or_repo_that_lacks_what_it_needs() {
    // The file of the repo that is missing, or none for the profiles list of the kernel.
    for missing in [
        None,
        Some("spikes/sandbox-in-pod/apparmor/workcell-srt"),
        Some("spikes/sandbox-in-pod/seccomp/spike-bwrap.json"),
        Some("scripts/live-e2e/Dockerfile"),
        Some("scripts/live-e2e/measured-versions"),
    ] {
        let mut u = Unit::new();
        u.up();
        let (file, said) = match missing {
            None => (
                u.world.host.aa_profiles.clone(),
                "AppArmor is not enabled on this host".to_owned(),
            ),
            Some(name) => {
                let file = u.repo.join(name);
                let said = format!("missing {}", file.display());
                (file, said)
            }
        };
        fs::remove_file(file).unwrap();
        refused_in_preflight(&mut u, &preflight(vec![]), &said);
    }
    let mut u = Unit::new();
    u.up();
    let script = [(INFO, OK), ("docker buildx version", FAIL)];
    refused_in_preflight(&mut u, &script, "docker buildx version");
}

/// `up` after a completed one fails with `said`. No command follows the script, no token copy is
/// made and the record of the earlier `up` is gone.
#[track_caller]
fn refused_in_preflight(u: &mut Unit, script: &[Line], said: &str) {
    fs::remove_dir_all(u.work.join("secret")).unwrap();
    let ran = u.run(up, script);
    assert_eq!(ran.code, 1, "{said}: {}", ran.out);
    assert!(ran.out.contains(said), "{said}: {}", ran.out);
    assert_eq!(u.left(), ["token-state", "stage"], "{said}");
}

#[test]
fn a_user_who_is_not_root_is_refused_with_no_command() {
    for part in [up, check, down] {
        let mut u = Unit::new();
        u.up();
        let mut ctx = u.ctx();
        ctx.host.root_uid += 1;
        let ran = u.run_in(&mut ctx, part, &[]);
        assert_eq!(ran.code, 1, "{}", ran.out);
        let said = "run as root on the Docker host";
        assert!(ran.out.contains(said), "{}", ran.out);
        assert!(u.has("completed") && u.has("secret") && u.loaded());
    }
}

#[test]
fn an_old_container_of_ours_is_removed_by_id_first() {
    let mut u = Unit::new();
    let mut script = u.before_image(there("cid1 false container.sh\n"), false);
    script.extend(u.image_and_stage(false));
    // `run_unit` removes the old one by id before the run line.
    script.extend(u.run_unit(ours()));
    script.extend([(START, OK), (EGRESS, OK)]);
    let ran = u.run(up, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
}

#[test]
fn a_container_that_does_not_run_shows_its_logs_and_fails() {
    let mut u = Unit::new();
    let mut script = u.before_image(absent(), false);
    script.extend(u.image_and_stage(false));
    script.extend(absent());
    script.push((u.run_line(" --security-opt systempaths=unconfined"), OK));
    script.extend(there("cid1 false container.sh\n"));
    script.push(("docker logs --tail 20 wce2e-container", OK));
    let ran = u.run(up, &script);
    assert_eq!(ran.code, 1);
    assert!(ran.out.contains("is not running"), "{}", ran.out);
    assert_eq!(u.left(), ["stage"]);
}

#[test]
fn a_container_that_cannot_be_claimed_after_the_run_says_why() {
    for (after, said) in [
        (there("cid9 true someone\n"), "was not made by this bed"),
        (vec![(PS, FAIL)], "cannot ask docker about container"),
    ] {
        let mut u = Unit::new();
        let mut script = u.before_image(absent(), false);
        script.extend(u.image_and_stage(false));
        script.extend(absent());
        script.push((u.run_line(" --security-opt systempaths=unconfined"), OK));
        script.extend(after);
        let ran = u.run(up, &script);
        assert_eq!(ran.code, 1, "{}", ran.out);
        assert!(ran.out.contains(said), "{}", ran.out);
        assert!(!ran.out.contains("is not running"), "{}", ran.out);
        assert_eq!(u.left(), ["stage"]);
    }
}

#[test]
fn a_failed_chown_of_the_token_leaves_no_copy() {
    let mut u = Unit::new();
    let mut script = u.before_image(absent(), false);
    script.extend(u.image_and_stage(false));
    let mut ctx = u.ctx();
    ctx.chown = Box::new(|path, _, _| {
        if path.ends_with("secret/wce2e/token") {
            Err(io::ErrorKind::PermissionDenied.into())
        } else {
            Ok(())
        }
    });
    let ran = u.run_in(&mut ctx, up, &script);
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(ran.out.contains("secret/wce2e/token"), "{}", ran.out);
    assert_eq!(u.left(), ["stage"]);
}

#[test]
fn the_control_url_goes_only_to_run_and_only_on_stdin() {
    let url = "https://control.example.com";
    let mut u = Unit::new();
    u.env = vec![("WORKCELL_E2E_CONTROL_URL", url.into())];
    let script = u.up_script();
    let up_ran = u.run(up, &script);
    assert_eq!(up_ran.code, 0, "{}", up_ran.out);
    let (line, saved) = u.check_lines();
    let mut script = ours();
    script.extend([our_image(), (line, says(saved))]);
    let check_ran = u.run(check, &script);
    assert_eq!(check_ran.code, 0, "{}", check_ran.out);

    let mut steps = Vec::new();
    for ran in [&up_ran, &check_ran] {
        ran.fake.assert_hidden(url, ran.out.as_bytes());
        for call in &ran.fake.calls {
            let Some(stdin) = &call.stdin else { continue };
            let step = ["start", "egress", "run"]
                .into_iter()
                .find(|step| call.args.iter().any(|arg| arg == step));
            if let Some(step @ ("start" | "egress")) = step {
                assert!(stdin.is_empty(), "{step}");
            }
            let held = String::from_utf8_lossy(stdin).contains(url);
            assert_eq!(
                held,
                step == Some("run") && call.program == "docker",
                "{step:?}"
            );
            if held {
                assert_eq!(stdin, format!("control-url={url}\n").as_bytes());
            }
            steps.extend(step.filter(|_| call.args.first().is_some_and(|a| a == "exec")));
        }
    }
    assert_eq!(steps, ["start", "egress", "run"]);
}

#[test]
fn the_next_up_recovers_from_a_killed_one() {
    // The commands that ran before the kill, and what they left: an image and a container.
    for (kill_at, made, running) in [
        ("docker buildx build", false, false),
        (
            "--entrypoint cat sha256:01 /opt/workcell/bin/agentgateway",
            true,
            false,
        ),
        (START, true, true),
    ] {
        let mut u = Unit::new();
        let mut script = u.up_script();
        let end = script.iter().position(|(line, _)| line.contains(kill_at));
        script.truncate(end.unwrap());
        // The fake panics at the first command after the script: no cleanup runs.
        let killed = catch_unwind(AssertUnwindSafe(|| u.run(up, &script)));
        assert!(killed.is_err(), "{kill_at}");
        assert_eq!(u.has("secret"), running, "{kill_at}");

        let before = if running { ours() } else { absent() };
        let mut script = u.before_image(before.clone(), true);
        script.extend(u.image_and_stage(made));
        script.extend(u.run_unit(before));
        script.extend([(START, OK), (EGRESS, OK)]);
        let ran = u.run(up, &script);
        assert_eq!(ran.code, 0, "{kill_at}: {}", ran.out);
        assert_eq!(u.left(), ["secret", "token-state", "completed", "stage"]);
    }
}

#[test]
fn check_restages_and_passes_the_exit_code_on() {
    let mut u = Unit::new();
    u.up();
    let workflow = "scripts/live-e2e/workflows/hello.yaml";
    fs::write(u.repo.join(workflow), "new\n").unwrap();
    let (line, saved) = u.check_lines();
    // The exit code of the run, whether it was whole, and that of `check`.
    for (exit, whole, code) in [(0, true, 0), (1, true, 1), (3, true, 3), (0, false, 1)] {
        let text = if whole { saved } else { "cut\n" };
        let mut script = ours();
        script.extend([our_image(), (line, Answer::Exit(exit, text))]);
        let ran = u.run(check, &script);
        assert_eq!(ran.code, code, "{}", ran.out);
        fs::remove_dir_all(u.work.join("results")).unwrap();
    }
    let staged = u.work.join("stage/workflows/hello.yaml");
    assert_eq!(fs::read_to_string(staged).unwrap(), "new\n");
}

#[test]
fn check_is_refused_without_its_unit_record_image_and_stage() {
    let with = |mut script: Vec<_>, line| {
        script.push(line);
        script
    };
    let marker = "stage/.created-by-wce2e-container-sh";
    // What is removed from the work dir, the script and what the refusal says.
    let cases = [
        ("", absent(), "does not exist"),
        ("", there("cid9 true \n"), "was not made by this bed"),
        ("", vec![(PS, FAIL)], "cannot ask docker"),
        ("", there("cid1 false container.sh\n"), "is not running"),
        ("completed", ours(), "no completed up"),
        (
            "",
            with(ours(), image("sha256:02 container.sh\n")),
            "names another image",
        ),
        (marker, with(ours(), our_image()), "has no marker"),
        ("stage", with(ours(), our_image()), "no stage dir"),
    ];
    for (removed, script, part) in cases {
        let mut u = Unit::new();
        u.up();
        let path = u.work.join(removed);
        if removed == "stage" {
            fs::remove_dir_all(path).unwrap();
        } else if !removed.is_empty() {
            fs::remove_file(path).unwrap();
        }
        let ran = u.run(check, &script);
        assert_eq!(ran.code, 1, "{part}: {}", ran.out);
        assert!(ran.out.contains(part), "{part}: {}", ran.out);
    }
    let mut u = Unit::new();
    u.up();
    u.env = vec![("WORKCELL_E2E_IMAGE", "other:dev".into())];
    let ran = u.run(check, &ours());
    assert!(ran.out.contains("use the same tag"), "{}", ran.out);
}

#[test]
fn down_removes_all_that_up_made() {
    let mut u = Unit::new();
    u.up();
    let script = u.down_script();
    let ran = u.run(down, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(u.left().is_empty() && !u.loaded(), "{}", ran.out);

    // Nothing there at all.
    let mut u = Unit::new();
    let ran = u.run(down, &absent());
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(!u.work.exists());
}

#[test]
fn down_of_a_stopped_container_of_ours_runs_no_stop() {
    let mut u = Unit::new();
    u.up();
    let mut script = there("cid1 false container.sh\n");
    let unload = u.line("apparmor_parser -R {records}/profile");
    script.extend([(RM, OK), (unload, OK)]);
    let ran = u.run(down, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(u.left().is_empty() && !u.loaded(), "{}", ran.out);
}

#[test]
fn down_without_the_work_marker_keeps_the_token_copy_and_fails() {
    let mut u = Unit::new();
    u.up();
    fs::remove_file(u.work.join(".created-by-wce2e-container-sh")).unwrap();
    let script = u.down_script();
    let ran = u.run(down, &script);
    assert_eq!(ran.code, 1, "{}", ran.out);
    let loud = format!(
        "COULD NOT REMOVE THE TOKEN COPY {}; remove it by hand",
        u.work.join("secret").display()
    );
    assert!(ran.out.contains(&loud), "{}", ran.out);
    // The stage dir has its own marker, so it goes.
    assert_eq!(u.left(), ["secret", "token-state", "completed"]);
}

#[test]
fn down_goes_on_past_a_failure_and_a_stop_signal() {
    // The answers of `stop` and `rm`, the exit code, whether the profile stays loaded and whether
    // the failed stop is noted.
    for (stop, remove, code, kept, noted) in [
        (FAIL, OK, 0, false, true),
        (OK, FAIL, 1, true, false),
        (Answer::Interrupted(Interrupt), OK, 130, false, true),
        (Answer::ThenStop(Terminate), OK, 143, false, false),
        (OK, Answer::Interrupted(Hangup), 129, true, false),
    ] {
        let mut u = Unit::new();
        u.up();
        let mut script = u.down_script();
        script[2] = (STOP, stop);
        script[3] = (RM, remove);
        if kept {
            script.pop();
        }
        let ran = u.run(down, &script);
        assert_eq!(ran.code, code, "{stop:?} {remove:?}: {}", ran.out);
        assert!(u.left().is_empty(), "{}", ran.out);
        assert_eq!(u.loaded(), kept, "{}", ran.out);
        let said = ran.out.contains("stop failed, removed anyway");
        assert_eq!(said, noted, "{}", ran.out);
    }
}

#[test]
fn down_that_cannot_tell_removes_only_the_token_copy() {
    for (first, code) in [(FAIL, 1), (Answer::Interrupted(Interrupt), 130)] {
        let mut u = Unit::new();
        u.up();
        let ran = u.run(down, &[(PS, first), (PS, FAIL)]);
        assert_eq!(ran.code, code, "{}", ran.out);
        assert!(ran.out.contains("cannot tell"), "{}", ran.out);
        assert!(ran.out.contains("left: container wce2e-container"));
        assert_eq!(u.left(), ["completed", "stage"]);
        assert!(u.loaded());
    }
}

#[test]
fn a_stop_signal_at_the_lookup_still_removes_everything() {
    // Before `down` runs a command, and during its first one.
    for (before, stop, code) in [
        (true, Terminate, 143),
        (true, Interrupt, 130),
        (false, Terminate, 143),
        (false, Hangup, 129),
    ] {
        let mut u = Unit::new();
        u.up();
        let mut script = u.down_script();
        if before {
            u.pending = Some(stop);
        } else {
            script.insert(0, (PS, Answer::Interrupted(stop)));
        }
        let ran = u.run(down, &script);
        assert_eq!(ran.code, code, "{before}: {}", ran.out);
        assert!(u.left().is_empty() && !u.loaded(), "{}", ran.out);
    }
}

#[test]
fn down_leaves_a_foreign_container_alone() {
    let mut u = Unit::new();
    u.up();
    let mut script = there("cid9 true someone\n");
    script.push((u.line("apparmor_parser -R {records}/profile"), says("")));
    let ran = u.run(down, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(ran.out.contains("container: left alone"), "{}", ran.out);
    assert_eq!(u.left(), [""; 0]);
}
