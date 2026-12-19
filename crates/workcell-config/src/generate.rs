//! The generator: a validated [`WorkcellConfig`] to the fixed output tree, and the writer.
//!
//! The tree holds `engine.json` always, plus the permissions file of the selected harness.
//! Secrets never reach any file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use workcell_engine::acp::{CLAUDE_EXECUTABLE_ENV, OPENCODE_CONFIG_ENV};
use workcell_engine::{AgentConfig, ENGINE_CONFIG_VERSION, EngineConfig, HarnessKind};

use crate::error::{GenerateError, WriteError};
use crate::model::{Agent, HarnessSettings, WorkcellConfig};

/// Path of the engine config in the output tree.
pub const ENGINE_JSON_PATH: &str = "engine.json";
/// Path of the Claude Code settings file in the output tree.
pub const CLAUDE_SETTINGS_PATH: &str = "claude-code/.claude/settings.json";
/// Path of the opencode config file in the output tree.
pub const OPENCODE_CONFIG_PATH: &str = "opencode/opencode.json";

/// The Claude Code settings that make every tool call ask, compact JSON. From
/// docs/adr/0013-harness-permission-policy.md; the same for every agent, workflow and step.
pub const CLAUDE_ASK_ALL_JSON: &str = r#"{"permissions":{"ask":["*"],"defaultMode":"default"}}"#;

/// The opencode config that makes every tool call ask, compact JSON. From
/// docs/adr/0013-harness-permission-policy.md. The engine passes it to opencode in
/// `OPENCODE_CONFIG_CONTENT`, and `opencode/opencode.json` holds the same value pretty-printed.
pub const OPENCODE_ASK_ALL_JSON: &str =
    r#"{"permissions":[{"action":"*","resource":"*","effect":"ask"}]}"#;

/// One generated file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    /// Path relative to the output directory, with forward slashes.
    pub path: String,
    /// The content: LF line endings and one trailing newline.
    pub contents: String,
}

/// Generate the output tree for the harness the config selects, sorted by path. The result
/// depends only on `config`.
pub fn generate(config: &WorkcellConfig) -> Result<Vec<GeneratedFile>, GenerateError> {
    generate_for(config, config.harness)
}

/// Generate the output tree with `harness` in place of the one the config selects (the
/// command-line override). Every agent is bound to `harness`, using that harness's entry in
/// `harnesses` or the defaults. Only that harness's permissions file is written.
pub fn generate_for(
    config: &WorkcellConfig,
    harness: HarnessKind,
) -> Result<Vec<GeneratedFile>, GenerateError> {
    let engine = EngineConfig {
        version: ENGINE_CONFIG_VERSION,
        agents: config
            .agents
            .iter()
            .map(|(name, agent)| {
                (
                    name.clone(),
                    agent_config(harness, config.harness_settings(harness), agent),
                )
            })
            .collect(),
    };
    let mut files = vec![GeneratedFile {
        path: ENGINE_JSON_PATH.to_string(),
        contents: engine.to_json()?,
    }];
    files.push(match harness {
        HarnessKind::ClaudeCode => pretty_file(CLAUDE_SETTINGS_PATH, CLAUDE_ASK_ALL_JSON)?,
        HarnessKind::Opencode => pretty_file(OPENCODE_CONFIG_PATH, OPENCODE_ASK_ALL_JSON)?,
    });
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn pretty_file(path: &str, compact: &str) -> Result<GeneratedFile, GenerateError> {
    let value: serde_json::Value = serde_json::from_str(compact)?;
    let mut contents = serde_json::to_string_pretty(&value)?;
    contents.push('\n');
    Ok(GeneratedFile {
        path: path.to_string(),
        contents,
    })
}

/// Apply the harness defaults and build the engine's view of one agent.
fn agent_config(
    harness: HarnessKind,
    settings: Option<&HarnessSettings>,
    agent: &Agent,
) -> AgentConfig {
    let (command, args) = match harness {
        HarnessKind::ClaudeCode => ("claude-agent-acp", Vec::new()),
        HarnessKind::Opencode => ("opencode", vec!["acp".to_string()]),
    };
    let mut passthrough: BTreeSet<String> = settings
        .map(|s| s.env.iter().cloned().collect())
        .unwrap_or_default();
    let mut env_fixed = BTreeMap::new();
    match harness {
        HarnessKind::ClaudeCode => {
            passthrough.insert(CLAUDE_EXECUTABLE_ENV.to_string());
        }
        HarnessKind::Opencode => {
            env_fixed.insert(
                OPENCODE_CONFIG_ENV.to_string(),
                OPENCODE_ASK_ALL_JSON.to_string(),
            );
        }
    }
    AgentConfig {
        harness,
        command: settings
            .and_then(|s| s.command.clone())
            .unwrap_or_else(|| command.to_string()),
        args: settings.and_then(|s| s.args.clone()).unwrap_or(args),
        env_passthrough: passthrough.into_iter().collect(),
        env_fixed,
        permissions: agent.permissions.clone(),
    }
}

/// Write `files` under `out_dir`, creating directories as needed. Contents are written byte for
/// byte. A path that is empty, absolute or contains `..` is refused before anything is written.
///
/// An I/O error part way through can leave a partial tree behind. Files from an earlier run that
/// are no longer generated are not removed.
pub fn write_tree(files: &[GeneratedFile], out_dir: &Path) -> Result<(), WriteError> {
    for file in files {
        check_path(&file.path)?;
    }
    for file in files {
        let target = out_dir.join(&file.path);
        let io = |source| WriteError::Io {
            path: target.clone(),
            source,
        };
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
        std::fs::write(&target, file.contents.as_bytes()).map_err(io)?;
    }
    Ok(())
}

fn check_path(path: &str) -> Result<(), WriteError> {
    let ok = !path.is_empty()
        && !path.contains('\\')
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
    if ok {
        Ok(())
    } else {
        Err(WriteError::UnsafePath {
            path: path.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::{SAMPLE, load};
    use workcell_engine::EngineConfig;

    const CLAUDE: HarnessKind = HarnessKind::ClaudeCode;
    const OPENCODE: HarnessKind = HarnessKind::Opencode;

    fn files_for(yaml: &str, harness: HarnessKind) -> Vec<GeneratedFile> {
        generate_for(&load(yaml).unwrap(), harness).unwrap()
    }

    fn find<'a>(files: &'a [GeneratedFile], path: &str) -> &'a GeneratedFile {
        files.iter().find(|f| f.path == path).unwrap()
    }

    fn engine(files: &[GeneratedFile]) -> EngineConfig {
        EngineConfig::from_json(&find(files, ENGINE_JSON_PATH).contents).unwrap()
    }

    fn paths(files: &[GeneratedFile]) -> Vec<&str> {
        files.iter().map(|f| f.path.as_str()).collect()
    }

    fn minimal(harness: &str) -> String {
        format!("version: 1\nharness: {harness}\nagents:\n  a: {{}}\n  b: {{}}\n")
    }

    #[test]
    fn generate_equals_generate_for_the_selected_harness() {
        let config = load(SAMPLE).unwrap();
        assert_eq!(
            generate(&config).unwrap(),
            generate_for(&config, CLAUDE).unwrap()
        );
        let other = load(&SAMPLE.replacen("harness: claude-code", "harness: opencode", 1)).unwrap();
        assert_eq!(
            generate(&other).unwrap(),
            generate_for(&other, OPENCODE).unwrap()
        );
    }

    #[test]
    fn each_selection_writes_only_its_own_file() {
        let claude = files_for(SAMPLE, CLAUDE);
        assert_eq!(paths(&claude), [CLAUDE_SETTINGS_PATH, ENGINE_JSON_PATH]);
        let opencode = files_for(SAMPLE, OPENCODE);
        assert_eq!(paths(&opencode), [ENGINE_JSON_PATH, OPENCODE_CONFIG_PATH]);
    }

    #[test]
    fn claude_binds_every_agent_with_its_settings() {
        let engine = engine(&files_for(SAMPLE, CLAUDE));
        assert_eq!(engine.agents.len(), 2);
        for agent in engine.agents.values() {
            assert_eq!(agent.harness, CLAUDE);
            assert_eq!(agent.command, "claude-agent-acp");
            assert!(agent.args.is_empty());
            assert_eq!(
                agent.env_passthrough,
                ["CLAUDE_CODE_EXECUTABLE", "EXAMPLE_FLAG"]
            );
            assert!(agent.env_fixed.is_empty());
        }
        assert_eq!(engine.agents["coder"].permissions.len(), 4);
        assert_eq!(engine.agents["reviewer"].permissions.len(), 2);
    }

    #[test]
    fn opencode_binds_every_agent_with_its_settings() {
        let out = files_for(SAMPLE, OPENCODE);
        let engine = engine(&out);
        assert_eq!(engine.agents.len(), 2);
        for agent in engine.agents.values() {
            assert_eq!(agent.harness, OPENCODE);
            assert_eq!(agent.command, "opencode");
            assert_eq!(agent.args, ["acp"]);
            assert!(agent.env_passthrough.is_empty());
            assert_eq!(agent.env_fixed[OPENCODE_CONFIG_ENV], OPENCODE_ASK_ALL_JSON);
        }
        let from_env: serde_json::Value =
            serde_json::from_str(&engine.agents["coder"].env_fixed[OPENCODE_CONFIG_ENV]).unwrap();
        let from_file: serde_json::Value =
            serde_json::from_str(&find(&out, OPENCODE_CONFIG_PATH).contents).unwrap();
        assert_eq!(from_env, from_file);
    }

    #[test]
    fn a_selected_harness_without_an_entry_uses_the_defaults() {
        let claude = engine(&files_for(&minimal("claude-code"), CLAUDE));
        let a = &claude.agents["a"];
        assert_eq!(
            (a.command.as_str(), a.args.is_empty()),
            ("claude-agent-acp", true)
        );
        assert_eq!(a.env_passthrough, ["CLAUDE_CODE_EXECUTABLE"]);
        let opencode = engine(&files_for(&minimal("claude-code"), OPENCODE));
        let b = &opencode.agents["b"];
        assert_eq!(
            (b.command.as_str(), b.args.as_slice()),
            ("opencode", ["acp".to_string()].as_slice())
        );
        assert!(b.env_passthrough.is_empty());
    }

    #[test]
    fn overrides_win_and_passthrough_is_sorted_and_unique() {
        let yaml = "version: 1\nharness: claude-code\nharnesses:\n  claude-code:\n    command: other\n    \
                    args: [--x]\n    env: [ZED, ALPHA, ZED, CLAUDE_CODE_EXECUTABLE]\nagents:\n  a: {}\n";
        let engine = engine(&files_for(yaml, CLAUDE));
        let a = &engine.agents["a"];
        assert_eq!(a.command, "other");
        assert_eq!(a.args, ["--x"]);
        assert_eq!(
            a.env_passthrough,
            ["ALPHA", "CLAUDE_CODE_EXECUTABLE", "ZED"]
        );
    }

    #[test]
    fn generation_is_deterministic_and_sorted() {
        for harness in [CLAUDE, OPENCODE] {
            let first = files_for(SAMPLE, harness);
            assert_eq!(first, files_for(SAMPLE, harness));
            let mut sorted = first.clone();
            sorted.sort_by(|a, b| a.path.cmp(&b.path));
            assert_eq!(first, sorted);
        }
        assert_ne!(files_for(SAMPLE, CLAUDE), files_for(SAMPLE, OPENCODE));
    }

    #[test]
    fn contents_are_lf_with_one_trailing_newline() {
        for harness in [CLAUDE, OPENCODE] {
            for f in files_for(SAMPLE, harness) {
                assert!(
                    f.contents.ends_with("}\n") && !f.contents.ends_with("\n\n"),
                    "{}",
                    f.path
                );
                assert!(!f.contents.contains('\r'), "{}", f.path);
            }
        }
    }

    #[test]
    fn no_file_contains_a_secret_name_or_source() {
        for harness in [CLAUDE, OPENCODE] {
            for f in files_for(SAMPLE, harness) {
                for needle in [
                    "example-model-key",
                    "example-git-token",
                    "/run/secrets/example",
                    "EXAMPLE_GIT_TOKEN",
                ] {
                    assert!(!f.contents.contains(needle), "{} has {needle}", f.path);
                }
            }
        }
    }

    #[test]
    fn write_tree_writes_bytes_verbatim() {
        let dir = std::env::temp_dir().join(format!("workcell-config-test-{}", std::process::id()));
        let out = files_for(SAMPLE, CLAUDE);
        write_tree(&out, &dir).unwrap();
        for f in &out {
            let bytes = std::fs::read(dir.join(&f.path)).unwrap();
            assert_eq!(bytes, f.contents.as_bytes());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_tree_refuses_unsafe_paths_before_writing() {
        let dir =
            std::env::temp_dir().join(format!("workcell-config-unsafe-{}", std::process::id()));
        for bad in ["../x", "a/../x", "/abs", "", "a\\b", "./x"] {
            let files = [
                GeneratedFile {
                    path: "ok.txt".into(),
                    contents: "x\n".into(),
                },
                GeneratedFile {
                    path: bad.into(),
                    contents: "x\n".into(),
                },
            ];
            assert!(
                matches!(write_tree(&files, &dir), Err(WriteError::UnsafePath { .. })),
                "{bad}"
            );
        }
        assert!(!dir.exists());
    }
}
