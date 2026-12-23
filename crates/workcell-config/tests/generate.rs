//! Golden and behaviour tests for the config generator.
//!
//! The golden files live in `tests/fixtures/sample/expected/` (the file's own selection,
//! claude-code) and `expected-opencode/` (`generate_for` with opencode). To regenerate them after an
//! intended change, run `UPDATE_GOLDEN=1 cargo test -p workcell-config --test generate golden`
//! and review the diff. The files must stay LF; `.gitattributes` enforces that.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use workcell_config::{
    AGENTGATEWAY_CONFIG_PATH, CLAUDE_SETTINGS_PATH, ConfigError, ENGINE_JSON_PATH, ForgeError,
    GatewayError, GeneratedFile, GitIdentityError, OPENCODE_CONFIG_PATH, generate, generate_for,
    load, write_tree,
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

fn sample_files_for(harness: HarnessKind) -> Vec<GeneratedFile> {
    let yaml = fs::read_to_string(fixtures().join("sample/workcell.yaml")).unwrap();
    generate_for(&load(&yaml).unwrap(), harness).unwrap()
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

fn check_golden(dir: &str, files: &[GeneratedFile]) {
    let expected = fixtures().join(dir);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        assert!(
            std::env::var_os("CI").is_none(),
            "UPDATE_GOLDEN is set in CI; refusing to rewrite the golden files"
        );
        fs::remove_dir_all(&expected).ok();
        write_tree(files, &expected).unwrap();
        return;
    }
    let generated: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(generated, list_files(&expected), "set of paths differs");
    for f in files {
        let want = fs::read(expected.join(&f.path)).unwrap();
        assert!(
            want == f.contents.as_bytes(),
            "{dir}/{} differs from its golden file; run with UPDATE_GOLDEN=1 if intended",
            f.path
        );
    }
}

#[test]
fn golden() {
    check_golden("sample/expected", &sample_files());
}

#[test]
fn golden_opencode() {
    check_golden(
        "sample/expected-opencode",
        &sample_files_for(HarnessKind::Opencode),
    );
}

fn proxy_files(harness: HarnessKind) -> Vec<GeneratedFile> {
    let yaml = fs::read_to_string(fixtures().join("proxy/workcell.yaml")).unwrap();
    generate_for(&load(&yaml).unwrap(), harness).unwrap()
}

#[test]
fn golden_proxy() {
    check_golden("proxy/expected", &proxy_files(HarnessKind::ClaudeCode));
}

#[test]
fn golden_proxy_opencode() {
    check_golden(
        "proxy/expected-opencode",
        &proxy_files(HarnessKind::Opencode),
    );
}

fn gateway_files(harness: HarnessKind) -> Vec<GeneratedFile> {
    let yaml = fs::read_to_string(fixtures().join("gateway/workcell.yaml")).unwrap();
    generate_for(&load(&yaml).unwrap(), harness).unwrap()
}

#[test]
fn golden_gateway() {
    check_golden("gateway/expected", &gateway_files(HarnessKind::ClaudeCode));
}

#[test]
fn golden_gateway_opencode() {
    check_golden(
        "gateway/expected-opencode",
        &gateway_files(HarnessKind::Opencode),
    );
}

#[test]
fn golden_gateway_subscription() {
    let yaml = fs::read_to_string(fixtures().join("gateway-subscription/workcell.yaml")).unwrap();
    let files = generate_for(&load(&yaml).unwrap(), HarnessKind::ClaudeCode).unwrap();
    check_golden("gateway-subscription/expected", &files);
}

#[test]
fn golden_gateway_openai_compatible() {
    let yaml =
        fs::read_to_string(fixtures().join("gateway-openai-compatible/workcell.yaml")).unwrap();
    let files = generate_for(&load(&yaml).unwrap(), HarnessKind::Opencode).unwrap();
    check_golden("gateway-openai-compatible/expected-opencode", &files);
}

fn gateway_egress_files() -> Vec<GeneratedFile> {
    let yaml = fs::read_to_string(fixtures().join("gateway-egress/workcell.yaml")).unwrap();
    generate_for(&load(&yaml).unwrap(), HarnessKind::ClaudeCode).unwrap()
}

#[test]
fn golden_gateway_egress() {
    check_golden("gateway-egress/expected", &gateway_egress_files());
}

#[test]
fn egress_is_in_the_agentgateway_file_only_when_asked_for() {
    let files = gateway_egress_files();
    let with = &find(&files, AGENTGATEWAY_CONFIG_PATH).contents;
    assert!(with.contains("tunnelProtocol: connect"), "{with}");
    for harness in [HarnessKind::ClaudeCode, HarnessKind::Opencode] {
        let files = gateway_files(harness);
        assert!(
            !find(&files, AGENTGATEWAY_CONFIG_PATH)
                .contents
                .contains("binds")
        );
    }
}

fn gateway_launch_files() -> Vec<GeneratedFile> {
    let yaml = fs::read_to_string(fixtures().join("gateway-launch/workcell.yaml")).unwrap();
    generate_for(&load(&yaml).unwrap(), HarnessKind::ClaudeCode).unwrap()
}

#[test]
fn golden_gateway_launch() {
    check_golden("gateway-launch/expected", &gateway_launch_files());
}

#[test]
fn golden_forge_git() {
    let yaml = fs::read_to_string(fixtures().join("forge-git/workcell.yaml")).unwrap();
    let config = load(&yaml).unwrap();
    for (dir, harness) in [
        ("forge-git/expected", HarnessKind::ClaudeCode),
        ("forge-git/expected-opencode", HarnessKind::Opencode),
    ] {
        check_golden(dir, &generate_for(&config, harness).unwrap());
    }
}

fn forge_files(fixture: &str, harness: HarnessKind) -> Vec<GeneratedFile> {
    let path = fixtures().join(fixture).join("workcell.yaml");
    generate_for(&load(&fs::read_to_string(path).unwrap()).unwrap(), harness).unwrap()
}

#[test]
fn golden_forge_git_fetch_only() {
    check_golden(
        "forge-git-fetch-only/expected",
        &forge_files("forge-git-fetch-only", HarnessKind::ClaudeCode),
    );
}

#[test]
fn the_forge_secret_is_only_ever_a_reference() {
    for (fixture, reference) in [
        ("forge-git", "/run/secrets/example-forge-basic"),
        ("forge-git-fetch-only", "$EXAMPLE_FORGE_BASIC"),
    ] {
        for harness in [HarnessKind::ClaudeCode, HarnessKind::Opencode] {
            for f in forge_files(fixture, harness) {
                let rest = f.contents.replace(reference, "");
                for needle in ["forge-basic", "FORGE_BASIC"] {
                    assert!(!rest.contains(needle), "{fixture} {} has {needle}", f.path);
                }
                // A file path is also in the deny-read list; a variable name is only where the
                // gateway reads it.
                let may_name_it = f.path == AGENTGATEWAY_CONFIG_PATH
                    || (fixture == "forge-git" && f.path == ENGINE_JSON_PATH);
                assert_eq!(
                    f.contents.contains(reference),
                    may_name_it,
                    "{fixture} {}",
                    f.path
                );
            }
        }
    }
}

#[test]
fn invalid_forge_configs_fail_with_the_specific_error() {
    for (name, want) in [
        ("forge-git-without-gateway", ForgeError::NeedsGateway),
        ("forge-git-port-clash", ForgeError::PortClash),
    ] {
        assert!(
            matches!(invalid(name), ConfigError::Forge(ref e) if *e == want),
            "{name}"
        );
    }
}

#[test]
fn launch_maps_to_the_engine_gateway_section() {
    let files = gateway_launch_files();
    let text = &find(&files, ENGINE_JSON_PATH).contents;
    assert_eq!(
        json(text)["gateway"],
        serde_json::json!({
            "command": "/usr/local/bin/agentgateway",
            "config": "/etc/workcell/agentgateway/config.yaml",
            "user": {"uid": 1001, "gid": 1001},
            "proxy_host": "model-proxy.workcell.internal",
            "proxy_port": 4000,
            "readiness": "127.0.0.1:15021"
        })
    );
    let config = EngineConfig::from_json(text).unwrap();
    assert_eq!(config.gateway().unwrap().proxy_port, 4000);
}

#[test]
fn no_launch_means_no_gateway_key() {
    for harness in [HarnessKind::ClaudeCode, HarnessKind::Opencode] {
        let files = gateway_files(harness);
        assert!(
            json(&find(&files, ENGINE_JSON_PATH).contents)
                .get("gateway")
                .is_none()
        );
    }
}

#[test]
fn a_relative_launch_command_is_refused() {
    assert!(matches!(
        invalid("gateway-launch-relative-command"),
        ConfigError::Gateway(GatewayError::LaunchPathNotAbsolute { field: "command" })
    ));
}

#[test]
fn bad_launch_user_and_control_characters_are_refused() {
    let base = fs::read_to_string(fixtures().join("gateway-launch/workcell.yaml")).unwrap();
    let err = |from: &str, to: &str| {
        assert!(base.contains(from));
        load(&base.replacen(from, to, 1)).unwrap_err()
    };
    assert!(matches!(
        err("uid: 1001", "uid: 0"),
        ConfigError::Gateway(GatewayError::LaunchUserRange { field: "uid" })
    ));
    assert!(matches!(
        err("gid: 1001", "gid: 65536"),
        ConfigError::Gateway(GatewayError::LaunchUserRange { field: "gid" })
    ));
    assert!(matches!(
        err(
            "/etc/workcell/agentgateway/config.yaml",
            "\"/etc/a\\nb.yaml\""
        ),
        ConfigError::Gateway(GatewayError::LaunchControlChar { field: "config" })
    ));
    assert!(matches!(
        err("config: /etc", "extra: 1\n      config: /etc"),
        ConfigError::Yaml { .. }
    ));
}

#[test]
fn claude_code_with_openai_compatible_writes_nothing_and_fails() {
    let yaml =
        fs::read_to_string(fixtures().join("gateway-openai-compatible/workcell.yaml")).unwrap();
    let err = generate_for(&load(&yaml).unwrap(), HarnessKind::ClaudeCode).unwrap_err();
    assert!(
        err.to_string()
            .contains("Claude Code speaks the Anthropic API")
    );
}

#[test]
fn the_gateway_tree_has_the_agentgateway_file_for_both_harnesses() {
    for harness in [HarnessKind::ClaudeCode, HarnessKind::Opencode] {
        let files = gateway_files(harness);
        assert!(files.iter().any(|f| f.path == AGENTGATEWAY_CONFIG_PATH));
    }
}

#[test]
fn generation_is_deterministic() {
    assert_eq!(sample_files(), sample_files());
    assert_eq!(
        sample_files_for(HarnessKind::Opencode),
        sample_files_for(HarnessKind::Opencode)
    );
}

#[test]
fn the_selected_harness_gets_its_own_file_only() {
    let claude = sample_files();
    let paths: Vec<_> = claude.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, [CLAUDE_SETTINGS_PATH, ENGINE_JSON_PATH]);
    let settings = json(&find(&claude, CLAUDE_SETTINGS_PATH).contents);
    assert_eq!(settings["permissions"]["ask"], serde_json::json!(["*"]));
    assert_eq!(settings["permissions"]["defaultMode"], "default");

    let opencode = sample_files_for(HarnessKind::Opencode);
    let paths: Vec<_> = opencode.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, [ENGINE_JSON_PATH, OPENCODE_CONFIG_PATH]);
    let config = json(&find(&opencode, OPENCODE_CONFIG_PATH).contents);
    let rules = config["permissions"].as_array().unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0]["action"], "*");
    assert_eq!(rules[0]["resource"], "*");
    assert_eq!(rules[0]["effect"], "ask");
}

#[test]
fn the_engine_loads_the_claude_code_config() {
    let files = sample_files();
    let config = EngineConfig::from_json(&find(&files, ENGINE_JSON_PATH).contents).unwrap();
    let table = config.agent_table();
    assert_eq!(table.len(), 2);

    for name in ["coder", "reviewer"] {
        let agent = &table[name];
        assert_eq!(agent.harness.name(), "claude-code");
        let spec = agent.harness.launch();
        assert_eq!(spec.command, "claude-agent-acp");
        assert_eq!(spec.args, Vec::<String>::new());
        assert_eq!(
            spec.env_passthrough,
            ["CLAUDE_CODE_EXECUTABLE", "EXAMPLE_FLAG"]
        );
        assert_eq!(spec.env_fixed.len(), 1);
        assert_eq!(
            spec.env_fixed["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"],
            "1"
        );
    }
    let coder = &table["coder"];
    assert_eq!(coder.permissions.len(), 4);
    assert_eq!(
        coder.permissions[&PermissionKind::Read],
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
    assert_eq!(table["reviewer"].permissions.len(), 2);

    // Building an executor runs nothing.
    let _executor = AcpExecutor::from_agents(table, config.environment());
}

#[test]
fn the_engine_loads_the_opencode_config() {
    let files = sample_files_for(HarnessKind::Opencode);
    let config = EngineConfig::from_json(&find(&files, ENGINE_JSON_PATH).contents).unwrap();
    let table = config.agent_table();
    assert_eq!(table.len(), 2);

    for name in ["coder", "reviewer"] {
        let agent = &table[name];
        assert_eq!(agent.harness.name(), "opencode");
        let spec = agent.harness.launch();
        assert_eq!(spec.command, "opencode");
        assert_eq!(spec.args, ["acp"]);
        assert_eq!(spec.env_passthrough, Vec::<String>::new());
        assert_eq!(
            json(&spec.env_fixed[OPENCODE_CONFIG_ENV]),
            json(&find(&files, OPENCODE_CONFIG_PATH).contents)
        );
    }
    assert_eq!(table["coder"].permissions.len(), 4);
    assert_eq!(table["reviewer"].permissions.len(), 2);
    let _executor = AcpExecutor::from_agents(table, config.environment());
}

#[test]
fn no_generated_file_mentions_a_secret() {
    for f in sample_files()
        .into_iter()
        .chain(sample_files_for(HarnessKind::Opencode))
    {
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
        invalid("agent-names-a-harness"),
        ConfigError::Yaml { .. }
    ));
    assert!(matches!(
        invalid("reserved-env"),
        ConfigError::ReservedEnv { harness, env }
            if harness == "opencode" && env == "OPENCODE_CONFIG_CONTENT"
    ));
    assert!(matches!(
        invalid("secret-env-passed-through"),
        ConfigError::SecretEnvPassedThrough { harness, secret }
            if harness == "opencode" && secret == "example-git-token"
    ));
    // The bad entry is on opencode while the file selects claude-code.
    assert!(matches!(
        invalid("harness-bad-env"),
        ConfigError::InvalidEnvName { harness, env } if harness == "opencode" && env == "1BAD"
    ));
}

#[test]
fn a_git_identity_email_without_an_at_sign_is_refused() {
    let error = invalid("git-identity-email-shape");
    assert!(
        matches!(
            &error,
            ConfigError::GitIdentity { agent, problem: GitIdentityError::EmailShape }
                if agent == "coder"
        ),
        "{error:?}"
    );
}

#[test]
fn a_relative_command_is_refused() {
    // The harness entry is on opencode while the file selects claude-code.
    for (name, want_field, want_value) in [
        ("relative-sandbox-command", "sandbox.command", "tools/srt"),
        (
            "relative-harness-command",
            "harnesses.opencode.command",
            "./opencode",
        ),
    ] {
        let error = invalid(name);
        assert!(
            matches!(
                &error,
                ConfigError::RelativeCommand { field, value }
                    if field == want_field && value == want_value
            ),
            "{name}: {error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains(&format!(
                "{want_field} `{want_value}` must be a bare program name or an absolute path"
            )),
            "{message}"
        );
    }
}

#[test]
fn a_bare_name_and_an_absolute_path_are_accepted_as_commands() {
    for (sandbox, harness_command) in [
        ("srt", "example-agent"),
        ("/usr/bin/srt", "/usr/bin/example-agent"),
    ] {
        let yaml = format!(
            "version: 1\nharness: claude-code\nharnesses:\n  claude-code:\n    command: \
             {harness_command}\nsandbox:\n  kind: srt\n  command: {sandbox}\nagents:\n  a: {{}}\n"
        );
        let files = generate(&load(&yaml).unwrap()).unwrap();
        let engine = &find(&files, ENGINE_JSON_PATH).contents;
        assert_eq!(json(engine)["sandbox"]["command"], sandbox);
        assert_eq!(json(engine)["agents"]["a"]["command"], harness_command);
        EngineConfig::from_json(engine).unwrap();
    }
}

#[test]
fn invalid_gateway_configs_fail_with_the_specific_error() {
    let e = invalid("gateway-relative-secret-file");
    assert!(matches!(
        &e,
        ConfigError::Gateway(GatewayError::RelativeSecretFile { secret })
            if secret == "example-model-key"
    ));
    assert!(!e.to_string().contains("run/secrets"));
    assert!(matches!(
        invalid("gateway-unknown-secret"),
        ConfigError::Gateway(GatewayError::UnknownSecret { secret })
            if secret == "example-model-key"
    ));
    for (name, want) in [
        (
            "gateway-openai-compatible-subscription",
            GatewayError::SubscriptionNeedsAnthropic,
        ),
        (
            "gateway-openai-compatible-no-upstream",
            GatewayError::OpenAiCompatibleNeedsUpstream,
        ),
        (
            "gateway-openai-compatible-no-model",
            GatewayError::OpenAiCompatibleNeedsModel,
        ),
        (
            "gateway-openai-compatible-empty-model",
            GatewayError::ModelInvalid,
        ),
        (
            "gateway-anthropic-with-model",
            GatewayError::ModelNeedsOpenAiCompatible,
        ),
        (
            "gateway-egress-wildcard-host",
            GatewayError::EgressHostInvalid { index: 0 },
        ),
        ("gateway-egress-port-clash", GatewayError::EgressPortClash),
        (
            "gateway-launch-env-secret",
            GatewayError::LaunchNeedsFileSecret,
        ),
    ] {
        assert!(
            matches!(invalid(name), ConfigError::Gateway(ref e) if *e == want),
            "{name}"
        );
    }
    for (name, want_list, want_entry) in [
        (
            "gateway-loopback-allowed-domain",
            "sandbox.allowed_domains",
            "127.0.0.1:4000",
        ),
        (
            "gateway-loopback-command-allowed-domain",
            "command_allowed_domains",
            "localhost:8080",
        ),
        // Refused by the same rule, and not loopback names or addresses themselves.
        (
            "gateway-leading-zero-allowed-domain",
            "sandbox.allowed_domains",
            "192.0.2.010",
        ),
        (
            "gateway-non-ascii-command-allowed-domain",
            "command_allowed_domains",
            "ex\u{e4}mple.com",
        ),
    ] {
        let error = invalid(name);
        assert!(
            matches!(
                error,
                ConfigError::LoopbackDomain { list, ref entry }
                    if list == want_list && entry == want_entry
            ),
            "{name}"
        );
        let message = error.to_string();
        assert!(
            message.contains(
                "is not allowed: it names this host itself, or is not a plain host name or address"
            ),
            "{message}"
        );
    }
}

/// `serve` reads `engine.json` with the engine's loader, which has rules of its own, so what the
/// generator accepts must load there.
#[test]
fn every_accepted_gateway_fixture_generates_an_engine_config_that_loads() {
    let mut loaded = std::collections::BTreeSet::new();
    for entry in fs::read_dir(fixtures()).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        // `invalid` holds no `workcell.yaml`.
        let Ok(yaml) = fs::read_to_string(fixtures().join(&name).join("workcell.yaml")) else {
            continue;
        };
        let config = load(&yaml).unwrap();
        if !yaml.contains("gateway:") {
            continue;
        }
        for harness in [HarnessKind::ClaudeCode, HarnessKind::Opencode] {
            // Claude Code cannot use an OpenAI-compatible upstream; another test pins that.
            if name == "gateway-openai-compatible" && harness == HarnessKind::ClaudeCode {
                continue;
            }
            let files = generate_for(&config, harness).unwrap();
            if let Err(error) = EngineConfig::from_json(&find(&files, ENGINE_JSON_PATH).contents) {
                panic!("{name} for {harness:?}: {error}");
            }
        }
        loaded.insert(name);
    }
    for name in [
        "forge-git",
        "forge-git-fetch-only",
        "gateway",
        "gateway-egress",
        "gateway-launch",
        "gateway-openai-compatible",
        "gateway-subscription",
    ] {
        assert!(loaded.contains(name), "{name} was not checked");
    }
}
