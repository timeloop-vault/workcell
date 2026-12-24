use super::*;

const GIT_NAMES: [&str; 4] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

/// The `GIT_*` entries of an agent's fixed environment.
fn git_env(config: &EngineConfig, agent: &str) -> Vec<(String, String)> {
    let table = config.agent_table();
    table[agent]
        .harness
        .launch()
        .env_fixed
        .iter()
        .filter(|(name, _)| name.starts_with("GIT_"))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// `GIT_NAMES` in the map's order, with the identity as author and committer.
fn identity_env(name: &str, email: &str) -> Vec<(String, String)> {
    let mut env: Vec<_> = GIT_NAMES
        .iter()
        .map(|key| {
            let value = if key.ends_with("_NAME") { name } else { email };
            ((*key).to_string(), value.to_string())
        })
        .collect();
    env.sort();
    env
}

const IDENTITY: &str =
    "    git_identity:\n      name: Workcell Agent\n      email: agent@example.com\n";

#[test]
fn a_git_identity_is_the_agents_author_and_committer_on_both_harnesses() {
    for (harness, kind) in [("claude-code", CLAUDE), ("opencode", OPENCODE)] {
        let yaml = format!(
            "version: 1\nharness: {harness}\nagents:\n  a:\n{IDENTITY}  b:\n    git_identity:\n      \
             name: Second Agent\n      email: second@example.com\n  c: {{}}\n"
        );
        let config = engine(&files_for(&yaml, kind));
        assert_eq!(
            git_env(&config, "a"),
            identity_env("Workcell Agent", "agent@example.com"),
            "{harness}"
        );
        assert_eq!(
            git_env(&config, "b"),
            identity_env("Second Agent", "second@example.com"),
            "{harness}"
        );
        assert_eq!(git_env(&config, "c"), [], "{harness}");
    }
}

#[test]
fn an_agent_without_a_git_identity_is_generated_as_before() {
    for (harness, kind) in [("claude-code", CLAUDE), ("opencode", OPENCODE)] {
        let agent = |files: &[GeneratedFile]| {
            let json: serde_json::Value =
                serde_json::from_str(&find(files, ENGINE_JSON_PATH).contents).unwrap();
            json["agents"]["b"].clone()
        };
        let without = minimal(harness);
        let with = without.replace("  a: {}\n", &format!("  a:\n{IDENTITY}"));
        assert_ne!(with, without);
        let before = files_for(&without, kind);
        assert_eq!(agent(&files_for(&with, kind)), agent(&before), "{harness}");
        assert!(!find(&before, ENGINE_JSON_PATH).contents.contains("GIT_"));
    }
}

#[test]
fn a_git_identity_wins_over_passed_through_names_in_any_case() {
    for (harness, kind) in [("claude-code", CLAUDE), ("opencode", OPENCODE)] {
        let yaml = format!(
            "version: 1\nharness: {harness}\nharnesses:\n  {harness}:\n    env: \
             [GIT_AUTHOR_NAME, git_committer_email, EXAMPLE_FLAG]\nagents:\n  a:\n{IDENTITY}  \
             b: {{}}\n"
        );
        let config = engine(&files_for(&yaml, kind));
        let table = config.agent_table();
        let passed = |agent: &str| {
            let mut names = table[agent].harness.launch().env_passthrough.clone();
            names.retain(|name| name != "CLAUDE_CODE_EXECUTABLE");
            names
        };
        assert_eq!(passed("a"), ["EXAMPLE_FLAG"], "{harness}");
        assert_eq!(
            git_env(&config, "a"),
            identity_env("Workcell Agent", "agent@example.com"),
            "{harness}"
        );
        // The agent without an identity keeps the pass-through entries.
        assert_eq!(
            passed("b"),
            ["EXAMPLE_FLAG", "GIT_AUTHOR_NAME", "git_committer_email"],
            "{harness}"
        );
    }
}
