//! Golden and behaviour tests for the config generator.
//!
//! The golden files live in `tests/fixtures/sample/expected/`. To regenerate them after an
//! intended change, run `UPDATE_GOLDEN=1 cargo test -p workcell-config --test generate golden`
//! and review the diff. The files must stay LF; `.gitattributes` enforces that.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use workcell_config::{
    CLAUDE_SETTINGS_PATH, ConfigError, ENGINE_JSON_PATH, GeneratedFile, OPENCODE_CONFIG_PATH,
    generate, load, write_tree,
};
use workcell_engine::acp::{AcpExecutor, OPENCODE_CONFIG_ENV};
use workcell_engine::{EngineConfig, HarnessKind, PermissionAction, PermissionKind};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn sample_files() -> Vec<GeneratedFile> {
    let yaml = fs::read_to_string(fixtures().join("sample/workcell.yaml")).unwrap();
    generate(&load(&yaml).unwrap()).unwrap()
}

fn find<'a>(files: &'a [GeneratedFile], path: &str) -> &'a GeneratedFile {
    files
        .iter()
        .find(|f| f.path == path)
        .unwrap_or_else(|| panic!("generated tree has no {path}"))
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// Relative paths (forward slashes) of every file under `dir`, sorted.
fn list_files(dir: &Path) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if entry.file_type().unwrap().is_dir() {
                walk(&entry.path(), &format!("{name}/"), out);
            } else {
                out.push(name);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out);
    out.sort();
    out
}

#[test]
fn golden() {
    let expected = fixtures().join("sample/expected");
    let files = sample_files();
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        assert!(
            std::env::var_os("CI").is_none(),
            "UPDATE_GOLDEN is set in CI; refusing to rewrite the golden files"
        );
        fs::remove_dir_all(&expected).ok();
        write_tree(&files, &expected).unwrap();
        return;
    }
    let generated: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(generated, list_files(&expected), "set of paths differs");
    for f in &files {
        let want = fs::read(expected.join(&f.path)).unwrap();
        assert!(
            want == f.contents.as_bytes(),
            "{} differs from its golden file; run with UPDATE_GOLDEN=1 if intended",
            f.path
        );
    }
}

#[test]
fn generation_is_deterministic() {
    assert_eq!(sample_files(), sample_files());
}

#[test]
fn every_tool_asks() {
    let files = sample_files();
    let claude = json(&find(&files, CLAUDE_SETTINGS_PATH).contents);
    assert_eq!(claude["permissions"]["ask"], serde_json::json!(["*"]));
    assert_eq!(claude["permissions"]["defaultMode"], "default");

    let opencode = json(&find(&files, OPENCODE_CONFIG_PATH).contents);
    let rules = opencode["permissions"].as_array().unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0]["action"], "*");
    assert_eq!(rules[0]["resource"], "*");
    assert_eq!(rules[0]["effect"], "ask");
}

#[test]
fn the_engine_loads_the_generated_config() {
    let files = sample_files();
    let config = EngineConfig::from_json(&find(&files, ENGINE_JSON_PATH).contents).unwrap();
    assert_eq!(config.agents["coder"].harness, HarnessKind::ClaudeCode);
    assert_eq!(config.agents["reviewer"].harness, HarnessKind::Opencode);

    let table = config.agent_table();
    assert_eq!(table.len(), 2);

    let coder = &table["coder"];
    assert_eq!(coder.harness.name(), "claude-code");
    let spec = coder.harness.launch();
    assert_eq!(spec.command, "claude-agent-acp");
    assert!(spec.args.is_empty());
    assert_eq!(
        spec.env_passthrough,
        ["CLAUDE_CODE_EXECUTABLE", "EXAMPLE_FLAG"]
    );
    assert!(spec.env_fixed.is_empty());
    assert_eq!(coder.permissions.len(), 4);
    assert_eq!(
        coder.permissions[&PermissionKind::Read],
        PermissionAction::Allow
    );
    assert_eq!(
        coder.permissions[&PermissionKind::Search],
        PermissionAction::Allow
    );
    assert_eq!(
        coder.permissions[&PermissionKind::Edit],
        PermissionAction::Ask
    );
    assert_eq!(
        coder.permissions[&PermissionKind::Execute],
        PermissionAction::Ask
    );

    let reviewer = &table["reviewer"];
    assert_eq!(reviewer.harness.name(), "opencode");
    let spec = reviewer.harness.launch();
    assert_eq!(spec.command, "opencode");
    assert_eq!(spec.args, ["acp"]);
    assert!(spec.env_passthrough.is_empty());
    assert_eq!(
        json(&spec.env_fixed[OPENCODE_CONFIG_ENV]),
        json(&find(&files, OPENCODE_CONFIG_PATH).contents)
    );
    assert_eq!(reviewer.permissions.len(), 2);
    assert_eq!(
        reviewer.permissions[&PermissionKind::Read],
        PermissionAction::Allow
    );

    // Building an executor runs nothing.
    let _executor = AcpExecutor::from_agents(table);
}

#[test]
fn no_generated_file_mentions_a_secret() {
    for f in sample_files() {
        for needle in [
            "example-model-key",
            "/run/secrets",
            "example-git-token",
            "EXAMPLE_GIT_TOKEN",
        ] {
            assert!(!f.contents.contains(needle), "{} has {needle}", f.path);
        }
    }
}

/// A unique temp directory that is removed on drop, also when an assertion fails.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn write_tree_round_trips_the_bytes() {
    let dir =
        TempDir(std::env::temp_dir().join(format!("workcell-config-it-{}", std::process::id())));
    let files = sample_files();
    write_tree(&files, &dir.0).unwrap();
    let written = list_files(&dir.0);
    assert_eq!(
        written,
        files.iter().map(|f| f.path.clone()).collect::<Vec<_>>()
    );
    for f in &files {
        assert_eq!(
            fs::read(dir.0.join(&f.path)).unwrap(),
            f.contents.as_bytes()
        );
    }
}

fn invalid(name: &str) -> ConfigError {
    let path = fixtures().join("invalid").join(format!("{name}.yaml"));
    load(&fs::read_to_string(path).unwrap()).expect_err(name)
}

#[test]
fn invalid_configs_fail_with_the_specific_error() {
    assert!(matches!(invalid("unknown-field"), ConfigError::Yaml { .. }));
    assert!(matches!(
        invalid("unknown-harness"),
        ConfigError::Yaml { .. }
    ));
    assert!(matches!(invalid("bad-action"), ConfigError::Yaml { .. }));
    assert!(matches!(
        invalid("secret-two-sources"),
        ConfigError::Yaml { .. }
    ));
    assert!(matches!(
        invalid("secret-inline-value"),
        ConfigError::Yaml { .. }
    ));
    let e = invalid("secret-bare-scalar");
    assert!(matches!(e, ConfigError::Yaml { .. }));
    assert!(!e.to_string().contains("sk-test-not-a-real-key"));
    assert!(matches!(
        invalid("version-2"),
        ConfigError::UnsupportedVersion {
            found: 2,
            expected: 1
        }
    ));
    assert!(matches!(
        invalid("duplicate-agent"),
        ConfigError::DuplicateKey { .. }
    ));
    assert!(matches!(
        invalid("reserved-env"),
        ConfigError::ReservedEnv { agent, env }
            if agent == "a" && env == "OPENCODE_CONFIG_CONTENT"
    ));
    assert!(matches!(
        invalid("secret-env-passed-through"),
        ConfigError::SecretEnvPassedThrough { agent, secret }
            if agent == "a" && secret == "example-git-token"
    ));
}
