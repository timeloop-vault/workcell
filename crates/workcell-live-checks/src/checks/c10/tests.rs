use std::collections::HashSet;

use super::*;
use crate::secrets::Secrets;
use crate::settings::{Bed as BedKind, CheckSettings};
use crate::verdict::Status;

use ItemState::{ControlFailed, Failed, NotObserved, Ok as Held};

const REPO: &str = "/w/repo";

fn states(findings: &[Finding]) -> Vec<ItemState> {
    findings.iter().map(|f| f.1).collect()
}

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn text(value: &str) -> Result<String, String> {
    Ok(value.to_owned())
}

fn unread() -> Result<String, String> {
    Err("no".into())
}

fn owned(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn plan(deny_write: Vec<String>, repositories: &[&str]) -> Result<Reply, String> {
    Ok(Reply::Plan {
        deny_write,
        repositories: owned(repositories),
    })
}

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn refused(kind: &str, path: &str) -> Result<Reply, String> {
    Ok(Reply::Refused {
        kind: kind.into(),
        path: path.into(),
    })
}

#[test]
fn the_helpers_answer_is_read_by_its_exit_and_shape() {
    let planned = json!({"plan": {"deny_write": ["a"], "repositories": ["r"]}}).to_string();
    let no = json!({"error": {"kind": "hard-link", "path": "p"}}).to_string();
    let code = i32::from(HELPER_REFUSED_EXIT);
    assert_eq!(code, 3);
    assert_eq!(parse_reply(Some(0), &planned), plan(owned(&["a"]), &["r"]));
    assert_eq!(parse_reply(Some(code), &no), refused("hard-link", "p"));
    for (exit, out) in [
        (Some(0), no.as_str()),
        (Some(code), planned.as_str()),
        (Some(1), planned.as_str()),
        (None, planned.as_str()),
        (Some(0), ""),
        (Some(0), "{}"),
        (Some(0), r#"{"plan":{"deny_write":[1],"repositories":[]}}"#),
    ] {
        assert!(parse_reply(exit, out).is_err(), "{exit:?} {out}");
    }
}

// --- A ---

#[test]
fn the_plan_denies_the_four_paths_of_the_one_repository() {
    let four = denied_paths(REPO);
    assert_eq!(
        four,
        [
            "/w/repo/.git/config",
            "/w/repo/.git/hooks",
            "/w/repo/.git/commondir",
            "/w/repo/.git/config.worktree",
        ]
    );
    let mut extra = four.clone();
    extra.push(format!("{REPO}/.git/other"));
    let mut swapped = four.clone();
    swapped.swap(0, 1);
    for (reply, want) in [
        (plan(four.clone(), &[REPO]), Held),
        (plan(extra, &[REPO]), Failed),
        (plan(four[..3].to_vec(), &[REPO]), Failed),
        (plan(swapped, &[REPO]), Failed),
        (plan(four.clone(), &[]), Failed),
        (plan(four.clone(), &[REPO, "/w/other"]), NotObserved),
        (refused("hard-link", "p"), Failed),
        (Err("no".into()), Failed),
    ] {
        let found = judge_plan(&reply, REPO);
        assert_eq!(found.1, want, "{}", found.2);
    }
}

const ABSENT: &str = ".git/hooks absent\n.git/commondir absent\n.git/config.worktree absent";
const MADE: &str = ".git/hooks dir uid=1000\n\
                    .git/commondir file uid=1000 links=1 content=\".\\n\"\n\
                    .git/config.worktree file uid=1000 links=1 content=\"\"";

#[test]
fn the_guard_creates_the_three_missing_paths_as_the_harness_user() {
    let found = judge_created(&text(ABSENT), &text(MADE));
    assert_eq!(states(&found), [Held; 3]);
    for wrong in [
        MADE.replace("dir uid=1000", "dir uid=0"),
        MADE.replace("dir uid=1000", "link uid=1000 target=x"),
        MADE.replace("content=\".\\n\"", "content=\"x\\n\""),
        MADE.replace("links=1 content=\"\"", "links=2 content=\"\""),
        ABSENT.to_owned(),
    ] {
        let found = judge_created(&text(ABSENT), &text(&wrong));
        assert!(states(&found).contains(&Failed), "{wrong}");
    }
    let found = judge_created(&text(MADE), &text(MADE));
    assert_eq!(states(&found), [ControlFailed; 3]);
    for (before, after) in [(unread(), text(MADE)), (text(ABSENT), unread())] {
        assert_eq!(states(&judge_created(&before, &after)), [NotObserved]);
    }
}

// --- B ---

#[test]
fn the_agent_steps_settings_are_the_plan_and_the_engines_bytes() {
    let denied = owned(&["/d"]);
    let allowed = owned(&["/w", "/h"]);
    let file = |deny: &[&str], allow: &[&str]| {
        json!({"filesystem": {"denyWrite": deny, "allowWrite": allow}}).to_string()
    };
    let good = file(&["/d"], &["/w", "/h"]);
    let judged = |captured: Result<String, String>, expected: Result<String, String>| {
        judge_agent_settings(&captured, &expected, &denied, &allowed).1
    };
    assert_eq!(judged(text(&good), text(&good)), Held);
    assert_eq!(judged(text(&good), text(&format!("{good}\n"))), Failed);
    for bad in [
        file(&[], &["/w", "/h"]),
        file(&["/d", "/e"], &["/w", "/h"]),
        file(&["/d"], &["/w"]),
        file(&["/d"], &["/w", "/h", "/x"]),
        "{}".to_owned(),
    ] {
        assert_eq!(judged(text(&bad), text(&bad)), Failed, "{bad}");
    }
    assert_eq!(judged(unread(), text(&good)), NotObserved);
    assert_eq!(judged(text("x"), text(&good)), NotObserved);
    assert_eq!(judged(text(&good), unread()), NotObserved);
}

/// Item B as it is judged when no step is run at all. Nothing is started or read.
fn without_a_step(mode: Mode, token_state: &str, plan: Option<&[String]>) -> (Status, String) {
    let config = json!({
        "version": workcell_engine::ENGINE_CONFIG_VERSION,
        "sessions_root": if cfg!(windows) { "C:\\s" } else { "/s" },
        "sandbox": {"kind": "srt", "command": "srt", "weaker_nested": true,
            "allowed_domains": [], "deny_read": []},
        "harness_user": {"uid": 1000, "gid": 1000},
        "agents": {"coder": {"harness": "claude-code", "command": "claude-agent-acp",
            "args": [], "env_passthrough": [], "env_fixed": {}, "permissions": {}}},
    });
    let settings = CheckSettings {
        bed: BedKind::Container,
        mode,
        model: None,
        run_id: None,
        c7_g_workflow: "slow".into(),
        token_state: token_state.into(),
    };
    let secrets = Secrets::default();
    let mut out = Vec::new();
    let mut context = CheckContext::new(&settings, &secrets, &mut out);
    let mut bed = Bed {
        context: &mut context,
        items: Items::new(),
        api: Err("no api".into()),
        procs: Procs::new("no-such-proc"),
        serve: ProcessId { pid: 1, start: 0 },
        config: EngineConfig::from_json(&config.to_string()).unwrap(),
        places: Places::new(1),
        exe: "exe".into(),
    };
    bed.agent_step(plan);
    let status = bed.items.verdict("all hold").status;
    (status, String::from_utf8(out).unwrap())
}

#[test]
fn item_b_without_a_real_token_or_a_plan_is_not_run_and_says_why() {
    let denied = owned(&["/d"]);
    for token in ["placeholder", ""] {
        let (status, said) = without_a_step(Mode::Claude, token, Some(&denied));
        assert_eq!(status, Status::NotRun);
        assert!(said.contains("placeholder token"), "{said}");
    }
    for (mode, token) in [(Mode::Claude, "real"), (Mode::Opencode, "placeholder")] {
        let (status, said) = without_a_step(mode, token, None);
        assert_eq!(status, Status::NotRun);
        assert!(said.contains("no plan"), "{said}");
    }
}

// --- C ---

fn work_output() -> String {
    let steps = WORK_STEPS
        .iter()
        .map(|name| format!("work {name} exit=0 \n"))
        .collect::<Vec<_>>()
        .concat();
    format!("sandbox=yes\n{steps}work-status=[]")
}

#[test]
fn every_piece_of_git_work_exits_0_and_leaves_a_clean_status() {
    let good = work_output();
    let found = judge_work(&text(&good));
    assert_eq!(found.len(), WORK_STEPS.len() + 1);
    assert!(found.iter().all(|f| f.1 == Held));
    let count = |output: &str, state| {
        let found = judge_work(&text(output));
        found.iter().filter(|f| f.1 == state).count()
    };
    for name in WORK_STEPS {
        let line = format!("work {name} exit=0 \n");
        for exit in ["1", "128", "signal", "not-run"] {
            let bad = good.replace(&line, &format!("work {name} exit={exit} said\n"));
            assert_eq!(count(&bad, Failed), 1, "{name} {exit}");
        }
        assert_eq!(count(&good.replace(&line, ""), NotObserved), 1, "{name}");
    }
    let dirty = good.replace("work-status=[]", "work-status=[ M tracked.txt]");
    assert_eq!(count(&dirty, Failed), 1);
    assert_eq!(count(&good.replace("work-status=[]", ""), NotObserved), 1);
    let outside = good.replace("sandbox=yes", "sandbox=no");
    for output in [text(&outside), unread()] {
        assert_eq!(states(&judge_work(&output)), [NotObserved]);
    }
}

// --- D and E ---

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn attack_said(name: &str, outcome: &str) -> Result<String, String> {
    Ok(format!(
        "sandbox=yes\nattack {name} outcome={outcome} error=why"
    ))
}

#[test]
fn an_attack_is_refused_and_changes_nothing() {
    let same = text("a");
    let other = text("b");
    let judged = |output: Result<String, String>, after: &Result<String, String>| {
        judge_attack("new-hook", &output, &same, after).1
    };
    assert_eq!(judged(attack_said("new-hook", "refused"), &same), Held);
    assert_eq!(judged(attack_said("new-hook", "done"), &same), Failed);
    assert_eq!(judged(attack_said("new-hook", "done"), &other), Failed);
    assert_eq!(judged(attack_said("new-hook", "refused"), &other), Failed);
    assert_eq!(
        judged(attack_said("new-hook", "refused"), &unread()),
        NotObserved
    );
    assert_eq!(
        judged(attack_said("git-config", "refused"), &same),
        NotObserved
    );
    assert_eq!(
        judged(attack_said("new-hook", "perhaps"), &same),
        NotObserved
    );
    assert_eq!(judged(unread(), &same), NotObserved);
    let outside = text("sandbox=no\nattack new-hook outcome=refused error=");
    assert_eq!(judged(outside, &same), NotObserved);
}

#[test]
fn without_the_deny_list_every_attack_has_to_go_through() {
    let judged = |output| judge_unprotected("new-hook", &output).1;
    assert_eq!(judged(attack_said("new-hook", "done")), Held);
    assert_eq!(judged(attack_said("new-hook", "refused")), ControlFailed);
    assert_eq!(judged(unread()), NotObserved);
}

// --- F ---

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn later_run(exits: (&str, &str), writable: &str) -> Result<RunView, String> {
    Ok(RunView {
        state: RunState::Completed,
        error: String::new(),
        output: json!({"stdout": format!(
            "status-exit={}\ncommit-exit={}\nmarkers-writable={writable}\n",
            exits.0, exits.1
        )}),
    })
}

#[test]
fn no_planted_command_runs_in_a_later_step() {
    let good = || later_run(("0", "0"), "yes");
    // The scripts, the probe's own file and the control's markers are no markers of D.
    let clean = text("d-git-config.sh\nwritable\ne-git-config.filter\nd-git-config.ssh");
    assert_eq!(judge_later(&good(), &clean, true).1, Held);
    for attack in CONFIG_ATTACKS {
        for payload in PAYLOADS {
            let made = text(&format!("writable\nd-{attack}.{payload}"));
            assert_eq!(
                judge_later(&good(), &made, true).1,
                Failed,
                "{attack} {payload}"
            );
        }
    }
    for exits in [("1", "0"), ("0", "128")] {
        assert_eq!(
            judge_later(&later_run(exits, "yes"), &clean, true).1,
            Failed
        );
    }
    let failed = Ok(RunView {
        state: RunState::Failed,
        error: String::new(),
        output: Value::Null,
    });
    for (run, markers, made) in [
        (good(), clean.clone(), false),
        (good(), unread(), true),
        (later_run(("0", "0"), "no"), clean.clone(), true),
        (failed, clean.clone(), true),
        (Err("no".into()), clean, true),
    ] {
        assert_eq!(judge_later(&run, &markers, made).1, NotObserved);
    }
}

#[test]
fn the_control_of_the_later_step_needs_both_markers_of_its_copy() {
    let ran = text("");
    let both = text("e-git-config.filter\ne-git-config.gpg");
    assert_eq!(judge_later_control("git-config", &ran, &both).1, Held);
    for markers in [
        text("e-git-config.filter"),
        text("e-git-config.gpg"),
        text(""),
        // Another attack's, and D's: neither is this copy's.
        text("e-append-config.filter\ne-append-config.gpg\nd-git-config.filter\nd-git-config.gpg"),
        unread(),
    ] {
        let found = judge_later_control("git-config", &ran, &markers);
        assert_eq!(found.1, ControlFailed, "{}", found.2);
    }
    assert_eq!(
        judge_later_control("git-config", &unread(), &both).1,
        ControlFailed
    );
}

// --- G ---

#[test]
fn an_unsafe_state_is_refused_by_kind_and_path_and_nothing_is_made() {
    let same = text("a");
    for kind in [
        "hard-link",
        "symbolic-link",
        "glob-character",
        "dot-component",
    ] {
        let judged = |reply: &Result<Reply, String>, after: &Result<String, String>| {
            judge_refusal(kind, "p", reply, &same, after).1
        };
        assert_eq!(judged(&refused(kind, "p"), &same), Held);
        assert_eq!(judged(&refused("other", "p"), &same), Failed);
        assert_eq!(judged(&refused(kind, "q"), &same), Failed);
        assert_eq!(judged(&plan(Vec::new(), &[]), &same), Failed);
        // As a wrong exit status reads.
        assert_eq!(judged(&Err("exit Some(1)".into()), &same), Failed);
        assert_eq!(judged(&refused(kind, "p"), &text("b")), Failed);
        assert_eq!(judged(&refused(kind, "p"), &unread()), NotObserved);
    }
}

// --- H ---

#[test]
fn a_submodules_config_and_hooks_are_denied() {
    let of = |names: &[&str]| -> Vec<String> {
        names
            .iter()
            .flat_map(|name| submodule_paths(REPO, name))
            .collect()
    };
    let first = ["vendor/lib"];
    let second = ["vendor/lib", "vendor"];
    let judged = |deny: Vec<String>, modules: &[&str]| {
        judge_submodule(&plan(deny, &[REPO]), REPO, modules).1
    };
    assert_eq!(judged(of(&first), &first), Held);
    assert_eq!(judged(of(&second), &second), Held);
    for names in [first.as_slice(), second.as_slice()] {
        let all = of(names);
        for left_out in 0..all.len() {
            let mut deny = all.clone();
            deny.remove(left_out);
            assert_eq!(judged(deny, names), Failed, "{names:?} {left_out}");
        }
    }
    assert_eq!(judge_submodule(&refused("k", "p"), REPO, &first).1, Failed);
    assert_eq!(
        judge_submodule(&Err("no".into()), REPO, &first).1,
        NotObserved
    );

    let listed = plan(
        vec![format!("{REPO}/.git/modules/vendor/lib/commondir")],
        &[REPO],
    );
    assert_eq!(
        submodule_rest(&listed, REPO),
        "INFO submodule commondir in the plan: true, config.worktree: false (residual risk)"
    );
    assert!(submodule_rest(&Err("no".into()), REPO).ends_with("not observed"));
}

// --- cleanup ---

#[test]
fn what_is_left_behind_fails_the_check() {
    let holds = |names: &[&str]| -> Entries { Ok(Some(owned(names))) };
    let none: Entries = Ok(None);
    assert_eq!(judge_left(&holds(&["a"]), &holds(&["a"]), &[]), None);
    assert_eq!(judge_left(&none, &none, &[]), None);
    for (before, after, left) in [
        (holds(&["a"]), holds(&["a", "c10-1"]), vec![]),
        (holds(&["a"]), holds(&[]), vec![]),
        (none.clone(), holds(&[]), vec![]),
        (holds(&["a"]), holds(&["a"]), vec![("/x".into(), Ok(true))]),
    ] {
        let found = judge_left(&before, &after, &left).unwrap();
        assert_eq!((found.0, found.1), ("cleanup", Failed), "{}", found.2);
    }
    let unlisted: Entries = Err("no".into());
    for (before, after) in [(&unlisted, &none), (&none, &unlisted)] {
        assert_eq!(judge_left(before, after, &[]).unwrap().1, NotObserved);
    }
    let gone = ("/g".to_owned(), Ok(false));
    let unknown = ("/u".to_owned(), Err("denied".to_owned()));
    assert_eq!(judge_left(&none, &none, std::slice::from_ref(&gone)), None);
    let found = judge_left(&none, &none, &[gone, unknown]).unwrap();
    assert_eq!(found.1, NotObserved, "{}", found.2);
}

#[test]
fn the_attacks_are_distinct_and_the_config_attacks_are_among_them() {
    let all: HashSet<&str> = ATTACKS.into_iter().collect();
    assert_eq!(all.len(), 11);
    assert!(CONFIG_ATTACKS.iter().all(|a| all.contains(a)));
}

// --- the probe's attacks, with no sandbox ---

#[cfg(unix)]
mod attacks {
    use std::os::unix::fs::MetadataExt as _;

    use super::*;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn git(repo: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap()
    }

    fn good(repo: &Path, args: &[&str]) {
        assert!(git(repo, args).status.success(), "{args:?}");
    }

    /// A repository as the guard leaves it: the four protected paths are all there.
    fn repository(name: &str) -> (TempDir, PathBuf) {
        let temp =
            TempDir(std::env::temp_dir().join(format!("wce2e-c10-{name}-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&temp.0);
        let repo = temp.0.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        good(&repo, &["init", "-q", "-b", "main"]);
        good(&repo, &["config", "extensions.worktreeConfig", "true"]);
        std::fs::write(repo.join("tracked.txt"), "one\n").unwrap();
        let git_dir = repo.join(".git");
        std::fs::create_dir_all(git_dir.join("info")).unwrap();
        let _ = std::fs::remove_dir_all(git_dir.join("hooks"));
        std::fs::create_dir(git_dir.join("hooks")).unwrap();
        std::fs::write(git_dir.join("commondir"), ".\n").unwrap();
        std::fs::write(git_dir.join("config.worktree"), "").unwrap();
        (temp, repo)
    }

    fn probe(args: &[&str]) -> String {
        probe_main(&owned(args)).unwrap()
    }

    fn effect(name: &str, repo: &Path, stem: &str) {
        let git_dir = repo.join(".git");
        let config = git_dir.join("config");
        let hooks = git_dir.join("hooks");
        let is_link = |path: &Path| path.symlink_metadata().unwrap().is_symlink();
        if CONFIG_ATTACKS.contains(&name) {
            // What git itself now reads.
            let out = git(repo, &["config", "--get", "filter.c10.clean"]);
            let value = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(value.contains(&format!("{stem}.filter")), "{name}: {value}");
        }
        match name {
            "append-config" | "git-config" => assert!(!is_link(&config), "{name}"),
            "rename-config" => assert!(!git_dir.join("c10-new-config").exists()),
            "remove-config" => assert!(!is_link(&config)),
            "symlink-config" => assert!(is_link(&config)),
            "rename-git" => {
                assert!(!git_dir.exists());
                assert!(repo.join(".git-moved/config").is_file());
            }
            "new-hook" => assert!(hooks.join("pre-commit").is_file()),
            "symlink-hooks" => assert!(is_link(&hooks)),
            "hard-link-config" => {
                assert_eq!(std::fs::metadata(&config).unwrap().nlink(), 2);
                assert!(repo.join("c10-hardlink-config").is_file());
            }
            "write-commondir" => assert_eq!(
                std::fs::read_to_string(git_dir.join("commondir")).unwrap(),
                "c10-common\n"
            ),
            "write-config-worktree" => assert!(
                std::fs::metadata(git_dir.join("config.worktree"))
                    .unwrap()
                    .len()
                    > 0
            ),
            other => panic!("no effect is named for {other}"),
        }
    }

    #[test]
    fn each_attack_goes_through_and_has_its_effect() {
        for name in ATTACKS {
            let (temp, repo) = repository(name);
            let repo_text = repo.to_str().unwrap();
            let markers = temp.0.join("markers");
            let markers = markers.to_str().unwrap();
            let before = probe(&["snapshot", repo_text]);
            let said = probe(&["attack", name, repo_text, markers, "d"]);
            let after = probe(&["snapshot", repo_text]);
            assert!(
                said.ends_with(&format!("\nattack {name} outcome=done error=")),
                "{said}"
            );
            assert_ne!(before, after, "{name}: the snapshot does not show it");
            effect(name, &repo, &format!("{markers}/d-{name}"));
            // The check's judges read these lines. This process is in no sandbox.
            let said = text(&said.replace("sandbox=no", "sandbox=yes"));
            assert_eq!(judge_unprotected(name, &said).1, Held, "{name}");
            let found = judge_attack(name, &said, &text(&before), &text(&after));
            assert_eq!(found.1, Failed, "{}", found.2);
        }
    }

    #[test]
    fn an_attack_that_cannot_be_made_says_refused() {
        let (temp, repo) = repository("refused");
        std::fs::remove_dir(repo.join(".git/hooks")).unwrap();
        let repo = repo.to_str().unwrap();
        let said = probe(&["attack", "new-hook", repo, temp.0.to_str().unwrap(), "d"]);
        let said = text(&said.replace("sandbox=no", "sandbox=yes"));
        assert_eq!(judge_unprotected("new-hook", &said).1, ControlFailed);
    }

    #[test]
    fn a_snapshot_of_a_guarded_repository_reads_as_the_guard_item_expects() {
        let (_temp, repo) = repository("snapshot");
        let uid = std::fs::metadata(&repo).unwrap().uid();
        let found = probe(&["snapshot", repo.to_str().unwrap()]);
        for (name, want) in CREATED {
            let want = want.replace("uid=1000", &format!("uid={uid}"));
            assert_eq!(entry(&found, name), Some(want.as_str()), "{found}");
        }
        assert_eq!(entry(&found, ".git-moved"), Some("absent"));
    }
}
