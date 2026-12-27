//! Container mode's `probe`, `purge` and `all`.

use workcell_live_host::commands::{all, probe, purge};
use workcell_live_host::settings::Bed;
use workcell_live_host::signal::Stop::Interrupt;

use crate::container_bed::{
    Line, NOW, PS, RM, START, Unit, builder, image, our_image, ours, preflight, says, there,
};
use crate::fake::{Answer, FAIL, OK};

const RMI: &str = "docker rmi workcell-e2e-container:dev";
const BRM: &str = "docker buildx rm workcell-e2e-container";

fn probe_line(u: &Unit, word: &str, systempaths: &str) -> &'static str {
    u.line(&format!(
        "docker run --rm --init --log-driver none --user 0:0 --cap-drop ALL --cap-add SETUID \
         --cap-add SETGID --security-opt no-new-privileges --security-opt apparmor=workcell-srt \
         --security-opt seccomp={{repo}}/spikes/sandbox-in-pod/seccomp/spike-bwrap.json \
         --add-host model-proxy.workcell.internal:127.0.0.1 \
         --add-host git-route.workcell.internal:127.0.0.1 \
         --add-host forge.workcell.internal:127.0.0.1 \
         --label workcell-e2e.managed-by=container.sh{systempaths} --user 1000:1000 \
         --entrypoint /opt/workcell/bin/workcell-live-checks sha256:01 isolation-probe \
         --systempaths {word}"
    ))
}

fn journal() -> &'static str {
    format!("journalctl -k --no-pager --since @{NOW}").leak()
}

/// The image, then each variant with its answer and that of the journal.
pub fn probe_script(u: &Unit, masked: Answer, log: Answer) -> Vec<Line> {
    let unconfined = " --security-opt systempaths=unconfined";
    vec![
        our_image(),
        (probe_line(u, "masked", ""), masked),
        (journal(), log),
        (probe_line(u, "unconfined", unconfined), OK),
        (journal(), log),
    ]
}

#[test]
fn probe_runs_both_variants_and_shows_the_last_audit_lines() {
    let mut u = Unit::new();
    u.up();
    let filler = "x".repeat(500);
    let log = format!(
        "1 apparmor=\"DENIED\"\n2 type=1326\nnoise seccomp\n3 audit: seccomp\n\
         4 type=1326 \x1b[2J\n5 apparmor=\"DENIED\" {filler}\n"
    );
    let ran = u.run(probe, &probe_script(&u, OK, says(log.leak())));
    assert_eq!(ran.code, 0, "{}", ran.out);
    let shown: Vec<_> = ran.out.lines().filter(|l| l.starts_with("    ")).collect();
    assert_eq!(shown.len(), 8, "{}", ran.out);
    assert_eq!(
        shown[..3],
        [
            "    2 type=1326",
            "    3 audit: seccomp",
            "    4 type=1326 ?[2J"
        ]
    );
    assert_eq!(shown[3].len(), 4 + 400, "{}", shown[3]);
}

#[test]
fn probe_falls_back_to_dmesg_and_only_reports_a_failure() {
    for (dmesg, part) in [
        (says("9 type=1326\n"), "    9 type=1326"),
        (FAIL, "cannot read them"),
    ] {
        let mut u = Unit::new();
        u.up();
        let mut script = probe_script(&u, FAIL, FAIL);
        script.insert(5, ("dmesg", dmesg));
        script.insert(3, ("dmesg", dmesg));
        let ran = u.run(probe, &script);
        assert_eq!(ran.code, 0, "{}", ran.out);
        assert!(
            ran.out.contains("probe of the masked variant failed"),
            "{}",
            ran.out
        );
        assert!(ran.out.contains(part), "{}", ran.out);
        assert!(ran.out.contains("from the whole boot"), "{}", ran.out);
    }
}

#[test]
fn an_interrupted_probe_ends() {
    let mut u = Unit::new();
    u.up();
    let mut script = probe_script(&u, Answer::Interrupted(Interrupt), OK);
    script.truncate(2);
    assert_eq!(u.run(probe, &script).code, 130);
}

#[test]
fn probe_needs_a_completed_up_its_image_and_the_profile() {
    let mut u = Unit::new();
    let ran = u.run(probe, &[]);
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(!u.work.exists());

    u.up();
    let ran = u.run(probe, &[image("sha256:02 container.sh\n")]);
    assert_eq!(ran.code, 1);
    assert!(ran.out.contains("names another image"), "{}", ran.out);

    u.world.kernel.unload("workcell-srt");
    let ran = u.run(probe, &[our_image()]);
    assert_eq!(ran.code, 1);
    assert!(ran.out.contains("is not loaded; run up"), "{}", ran.out);
}

#[test]
fn probe_and_purge_refuse_a_non_root_user_first() {
    for part in [probe, purge] {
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

/// `down`, then the image and the builder with these answers for the two removals.
fn purge_script(u: &Unit, rmi: Answer, rm_builder: Answer) -> Vec<Line> {
    let mut script = u.down_script();
    script.extend([our_image(), (RMI, rmi)]);
    script.extend(builder(true).into_iter().take(2));
    script.push((BRM, rm_builder));
    script
}

#[test]
fn purge_removes_the_image_the_builder_the_records_and_the_work_dir() {
    let mut u = Unit::new();
    u.up();
    let script = purge_script(&u, OK, OK);
    let ran = u.run(purge, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(
        !u.work.exists() && !u.world.host.aa_records.exists(),
        "{}",
        ran.out
    );

    // A foreign image is left and fails nothing.
    let mut u = Unit::new();
    u.up();
    let mut script = purge_script(&u, OK, OK);
    script.drain(script.len() - 5..script.len() - 3);
    script.insert(script.len() - 3, image("sha256:09 someone\n"));
    let ran = u.run(purge, &script);
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert!(ran.out.contains("image: left alone"), "{}", ran.out);
}

#[test]
fn purge_keeps_the_work_dir_while_it_is_needed() {
    for other_name in [false, true] {
        let mut u = Unit::new();
        u.up();
        if other_name {
            u.world.up(Bed::Container, "workcell-srt-x");
        }
        let script = purge_script(&u, OK, if other_name { OK } else { FAIL });
        let ran = u.run(purge, &script);
        assert_eq!(ran.code, 1, "{}", ran.out);
        assert!(
            u.work.exists() && ran.out.contains("purge can be run again"),
            "{}",
            ran.out
        );
    }
}

#[test]
fn purge_goes_on_after_a_failed_down_but_not_when_it_cannot_tell() {
    let mut u = Unit::new();
    u.up();
    let mut script = purge_script(&u, OK, OK);
    script[3] = (RM, FAIL);
    script.remove(4);
    let ran = u.run(purge, &script);
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(
        ran.out.contains("purge goes on") && u.loaded(),
        "{}",
        ran.out
    );

    let mut u = Unit::new();
    u.up();
    let ran = u.run(purge, &[(PS, FAIL), (PS, FAIL)]);
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(ran.out.contains("nothing more was removed"), "{}", ran.out);
    assert_eq!(u.left(), ["completed", "stage"]);
}

#[test]
fn all_is_up_probe_check_down_and_keeps_the_code_of_check() {
    let mut u = Unit::new();
    let mut script = u.up_script();
    script.extend(probe_script(&u, OK, OK));
    script.extend(ours());
    script.extend([our_image(), (u.check_lines().0, Answer::Exit(3, ""))]);
    script.extend(u.down_script());
    let ran = u.run(all, &script);
    assert_eq!(ran.code, 3, "{}", ran.out);
    assert!(u.left().is_empty() && !u.loaded());
}

#[test]
fn all_with_a_down_that_cannot_tell_removes_only_the_token_copy() {
    let mut u = Unit::new();
    let mut script = u.up_script();
    script.extend(probe_script(&u, OK, OK));
    script.extend(ours());
    script.extend([our_image(), (u.check_lines().0, OK)]);
    script.extend([(PS, FAIL), (PS, FAIL)]);
    let ran = u.run(all, &script);
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(ran.out.contains("cannot tell"), "{}", ran.out);
    assert!(ran.out.contains("left: container wce2e-container"));
    assert_eq!(u.left(), ["completed", "stage"]);
    assert!(u.loaded());
}

#[test]
fn all_with_a_failing_up_still_runs_down() {
    let mut u = Unit::new();
    let mut script = u.up_script();
    script.truncate(script.len() - 2);
    script.push((START, FAIL));
    script.extend(u.down_script());
    let ran = u.run(all, &script);
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(u.left().is_empty() && !u.loaded(), "{}", ran.out);

    // `up` refuses a foreign container; `down` runs and leaves it too.
    let mut u = Unit::new();
    let mut script = preflight(there("cid9 true \n"));
    script.extend(there("cid9 true \n"));
    assert_eq!(u.run(all, &script).code, 1);
}
