//! The generator: a validated [`WorkcellConfig`] to the fixed output tree, and the writer.
//!
//! The tree holds `engine.json` always, plus one harness permissions file per harness in use.
//! Secrets never reach any file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use workcell_engine::acp::{CLAUDE_EXECUTABLE_ENV, OPENCODE_CONFIG_ENV};
use workcell_engine::{AgentConfig, ENGINE_CONFIG_VERSION, EngineConfig, HarnessKind};

use crate::error::{GenerateError, WriteError};
use crate::model::{Agent, WorkcellConfig};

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

/// Generate the output tree, sorted by path. The result depends only on `config`.
pub fn generate(config: &WorkcellConfig) -> Result<Vec<GeneratedFile>, GenerateError> {
    let engine = EngineConfig {
        version: ENGINE_CONFIG_VERSION,
        agents: config
            .agents
            .iter()
            .map(|(name, agent)| (name.clone(), agent_config(agent)))
            .collect(),
    };
    let mut files = vec![GeneratedFile {
        path: ENGINE_JSON_PATH.to_string(),
        contents: engine.to_json()?,
    }];
    let uses = |kind| config.agents.values().any(|a| a.harness == kind);
    if uses(HarnessKind::ClaudeCode) {
        files.push(pretty_file(CLAUDE_SETTINGS_PATH, CLAUDE_ASK_ALL_JSON)?);
    }
    if uses(HarnessKind::Opencode) {
        files.push(pretty_file(OPENCODE_CONFIG_PATH, OPENCODE_ASK_ALL_JSON)?);
    }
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
fn agent_config(agent: &Agent) -> AgentConfig {
    let (command, args) = match agent.harness {
        HarnessKind::ClaudeCode => ("claude-agent-acp", Vec::new()),
        HarnessKind::Opencode => ("opencode", vec!["acp".to_string()]),
    };
    let mut passthrough: BTreeSet<String> = agent.env.iter().cloned().collect();
    let mut env_fixed = BTreeMap::new();
    match agent.harness {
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
        harness: agent.harness,
        command: agent.command.clone().unwrap_or_else(|| command.to_string()),
        args: agent.args.clone().unwrap_or(args),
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

    fn files(yaml: &str) -> Vec<GeneratedFile> {
        generate(&load(yaml).unwrap()).unwrap()
    }

    fn find<'a>(files: &'a [GeneratedFile], path: &str) -> &'a GeneratedFile {
        files.iter().find(|f| f.path == path).unwrap()
    }

    fn only(harness: &str) -> String {
        format!("version: 1\nagents:\n  a:\n    harness: {harness}\n")
    }

    #[test]
    fn sample_generates_the_whole_tree() {
        let out = files(SAMPLE);
        let paths: Vec<_> = out.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            [CLAUDE_SETTINGS_PATH, ENGINE_JSON_PATH, OPENCODE_CONFIG_PATH]
        );
    }

    #[test]
    fn engine_json_loads_in_the_engine_with_defaults_applied() {
        let out = files(SAMPLE);
        let engine = EngineConfig::from_json(&find(&out, ENGINE_JSON_PATH).contents).unwrap();
        let coder = &engine.agents["coder"];
        assert_eq!(coder.command, "claude-agent-acp");
        assert!(coder.args.is_empty());
        assert_eq!(
            coder.env_passthrough,
            ["CLAUDE_CODE_EXECUTABLE", "EXAMPLE_FLAG"]
        );
        assert!(coder.env_fixed.is_empty());
        let reviewer = &engine.agents["reviewer"];
        assert_eq!(reviewer.command, "opencode");
        assert_eq!(reviewer.args, ["acp"]);
        assert!(reviewer.env_passthrough.is_empty());
        assert_eq!(reviewer.permissions.len(), 2);
    }

    #[test]
    fn overrides_win_and_passthrough_is_sorted_and_unique() {
        let yaml = "version: 1\nagents:\n  a:\n    harness: claude-code\n    command: other\n    \
                    args: [--x]\n    env: [ZED, ALPHA, ZED, CLAUDE_CODE_EXECUTABLE]\n";
        let out = files(yaml);
        let engine = EngineConfig::from_json(&find(&out, ENGINE_JSON_PATH).contents).unwrap();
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
        let first = files(SAMPLE);
        assert_eq!(first, files(SAMPLE));
        let mut sorted = first.clone();
        sorted.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(first, sorted);
    }

    #[test]
    fn opencode_env_and_file_are_the_same_json() {
        let out = files(SAMPLE);
        let engine = EngineConfig::from_json(&find(&out, ENGINE_JSON_PATH).contents).unwrap();
        let env_value = &engine.agents["reviewer"].env_fixed[OPENCODE_CONFIG_ENV];
        let from_env: serde_json::Value = serde_json::from_str(env_value).unwrap();
        let from_file: serde_json::Value =
            serde_json::from_str(&find(&out, OPENCODE_CONFIG_PATH).contents).unwrap();
        assert_eq!(from_env, from_file);
        assert_eq!(env_value, OPENCODE_ASK_ALL_JSON);
    }

    #[test]
    fn only_the_harnesses_in_use_get_files() {
        let claude: Vec<_> = files(&only("claude-code"))
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(claude, [CLAUDE_SETTINGS_PATH, ENGINE_JSON_PATH]);
        let opencode: Vec<_> = files(&only("opencode"))
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(opencode, [ENGINE_JSON_PATH, OPENCODE_CONFIG_PATH]);
    }

    #[test]
    fn contents_are_lf_with_one_trailing_newline() {
        for f in files(SAMPLE) {
            assert!(
                f.contents.ends_with("}\n") && !f.contents.ends_with("\n\n"),
                "{}",
                f.path
            );
            assert!(!f.contents.contains('\r'), "{}", f.path);
        }
    }

    #[test]
    fn no_file_contains_a_secret_name_or_source() {
        for f in files(SAMPLE) {
            for needle in [
                "model-api-key",
                "git-token",
                "/run/secrets/example",
                "EXAMPLE_GIT_TOKEN",
            ] {
                assert!(!f.contents.contains(needle), "{} has {needle}", f.path);
            }
        }
    }

    #[test]
    fn write_tree_writes_bytes_verbatim() {
        let dir = std::env::temp_dir().join(format!("workcell-config-test-{}", std::process::id()));
        let out = files(SAMPLE);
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
