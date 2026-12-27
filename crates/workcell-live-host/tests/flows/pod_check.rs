//! Pod mode's `check`, and what it and `up` refuse to a user who is not root.

use std::fs;

use workcell_live_host::pod_commands::{all, check, down, purge, up};
use workcell_live_host::settings::Bed;

use crate::container_bed::{KEY, Line, says};
use crate::fake::Answer;
use crate::kube::{FOREIGN, GET_POD, OURS};
use crate::pod_bed::{ABSENT, EXEC, NO_ANSWER, POD_IMAGE, PodUnit, There};

/// The rest of the bed: what `check` runs.
impl PodUnit {
    /// The command line of `check`, and the output of a whole run.
    pub fn check_lines(&self) -> (&'static str, &'static str) {
        let (mode, state, model) = if self.opencode {
            ("opencode", "real", " --model test-model")
        } else {
            ("claude", "placeholder", "")
        };
        let file = "{work}/results/check-20240229-123456.txt";
        let line = format!(
            "{EXEC} run --bed pod --mode {mode} --token-state {state} --measured-versions \
             /stage/measured-versions --image {POD_IMAGE} --unit wce2e \
             --started 2024-02-29T12:34:56Z --saved-as {file} --c7-g-workflow slow{model}"
        );
        (self.line(&line), self.line(&format!("saved: {file}\n")))
    }

    /// A whole `check` that answers `answer` to the run.
    pub fn check_script(&self, answer: Answer) -> Vec<Line> {
        let line = self.check_lines().0;
        vec![(GET_POD, OURS), self.built(), (line, answer)]
    }
}

#[test]
fn check_restages_and_passes_the_exit_code_on() {
    let mut u = PodUnit::new();
    u.up();
    let workflow = "scripts/live-e2e/workflows/hello.yaml";
    fs::write(u.repo.join(workflow), "new\n").unwrap();
    let saved = u.check_lines().1;
    // The exit code of the run, whether it was whole, and that of `check`.
    for (exit, whole, code) in [(0, true, 0), (1, true, 1), (3, true, 3), (0, false, 1)] {
        let text = if whole { saved } else { "cut\n" };
        let script = u.check_script(Answer::Exit(exit, text));
        let ran = u.run(check, &script);
        assert_eq!(ran.code, code, "{}", ran.out);
        fs::remove_dir_all(u.work.join("results")).unwrap();
    }
    let staged = u.stage().join("workflows/hello.yaml");
    assert_eq!(fs::read_to_string(staged).unwrap(), "new\n");
}

#[test]
fn check_is_refused_without_its_pod_record_image_and_stage() {
    let claim = |answer| vec![(GET_POD, answer)];
    let ours = || claim(OURS);
    let image = |id| {
        let mut script = ours();
        script.push(PodUnit::new().inspect(id));
        script
    };
    let built = || image("sha256:01 run.sh\n");
    let marker = ".created-by-wce2e-run-sh";
    // What is removed, the script and what the refusal says.
    let cases = [
        ("", claim(ABSENT), "does not exist"),
        ("", claim(FOREIGN), "was not made by this bed"),
        ("", claim(NO_ANSWER), "cannot ask the cluster"),
        ("completed", ours(), "no completed up"),
        ("", image("sha256:02 run.sh\n"), "names another image"),
        (marker, built(), "has no marker"),
        ("stage", built(), "no stage dir"),
    ];
    for (removed, script, part) in cases {
        let mut u = PodUnit::new();
        u.up();
        match removed {
            "" => {}
            "stage" => fs::remove_dir_all(u.stage()).unwrap(),
            "completed" => fs::remove_file(u.work.join(removed)).unwrap(),
            _ => fs::remove_file(u.stage().join(removed)).unwrap(),
        }
        let ran = u.run(check, &script);
        assert_eq!(ran.code, 1, "{part}: {}", ran.out);
        assert!(ran.out.contains(part), "{part}: {}", ran.out);
    }
    let mut u = PodUnit::new();
    u.up();
    u.env = vec![("WORKCELL_E2E_IMAGE", "other:dev".into())];
    let ran = u.run(check, &ours());
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(ran.out.contains("use the same tag"), "{}", ran.out);
}

#[test]
fn check_is_refused_in_another_mode_than_up() {
    for opencode_up in [false, true] {
        let mut u = PodUnit::new();
        if opencode_up {
            u.use_opencode(KEY);
        }
        u.up();
        if opencode_up {
            u.env.clear();
            u.opencode = false;
            // Claude mode would take the key for its token.
            fs::remove_file(u.world.tmp.join("key")).unwrap();
        } else {
            u.use_opencode(KEY);
        }
        let ran = u.run(check, &[(GET_POD, OURS)]);
        assert_eq!(ran.code, 1, "{}", ran.out);
        assert!(ran.out.contains("use the same mode"), "{}", ran.out);

        // An `up` in this mode over the completed one, and its `check` passes.
        let script = u.up_script(There::ALL);
        let again = u.run(up, &script);
        assert_eq!(again.code, 0, "{}", again.out);
        let script = u.check_script(says(u.check_lines().1));
        let ran = u.run(check, &script);
        assert_eq!(ran.code, 0, "{}", ran.out);
    }
}

#[test]
fn a_user_who_is_not_root_is_refused_with_no_command() {
    for part in [up, check, down, purge, all] {
        let mut u = PodUnit::new();
        u.up();
        assert_eq!(u.bed, Bed::Pod);
        let mut ctx = u.ctx();
        ctx.host.root_uid += 1;
        let ran = u.run_in(&mut ctx, part, &[]);
        assert_eq!(ran.code, 1, "{}", ran.out);
        let said = "run as root on the Docker host";
        assert!(ran.out.contains(said), "{}", ran.out);
        assert!(u.has("completed") && u.loaded());
    }
}
