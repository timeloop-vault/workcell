use super::*;
use crate::validate::{SAMPLE, load};
use workcell_engine::EngineConfig;

mod gateway;
mod git_identity;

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

fn openai_yaml(harness: &str, url: &str, provider: &str) -> String {
    let model = if provider == "openai-compatible" {
        "    upstream: http://models.example.com:8000/v1\n    model: example-model\n"
    } else {
        ""
    };
    format!(
        "version: 1\nharness: {harness}\nagents:\n  a: {{}}\nsecrets:\n  example-model-key:\n    \
         file: /run/secrets/example-model-key\nmodel_proxy:\n  url: {url}\n  gateway:\n    \
         provider: {provider}\n    secret: example-model-key\n{model}"
    )
}

#[test]
fn harness_user_is_emitted_only_when_set() {
    let out = files_for(&minimal("claude-code"), CLAUDE);
    assert!(
        !find(&out, ENGINE_JSON_PATH)
            .contents
            .contains("harness_user")
    );
    assert_eq!(engine(&out).harness_user, None);
    let yaml = format!(
        "{}harness_user:\n  uid: 1000\n  gid: 1001\n",
        minimal("claude-code")
    );
    let out = files_for(&yaml, CLAUDE);
    let json: serde_json::Value =
        serde_json::from_str(&find(&out, ENGINE_JSON_PATH).contents).unwrap();
    assert_eq!(
        json["harness_user"],
        serde_json::json!({"uid": 1000, "gid": 1001})
    );
}

#[test]
fn command_allowed_domains_are_emitted_only_when_set() {
    let out = files_for(&minimal("claude-code"), CLAUDE);
    let text = &find(&out, ENGINE_JSON_PATH).contents;
    assert!(!text.contains("command_allowed_domains"));
    let yaml = format!(
        "{}command_allowed_domains: [git.example.com, a.example.org]\n",
        minimal("claude-code")
    );
    let engine = engine(&files_for(&yaml, CLAUDE));
    assert_eq!(
        engine.command_allowed_domains,
        ["git.example.com", "a.example.org"]
    );
}

#[test]
fn workspace_and_command_timeout_are_emitted_only_when_set() {
    let out = files_for(&minimal("claude-code"), CLAUDE);
    let text = &find(&out, ENGINE_JSON_PATH).contents;
    assert!(!text.contains("workspace") && !text.contains("command_timeout"));
    let yaml = format!(
        "{}workspace: /work\ncommand_timeout_seconds: 90\n",
        minimal("claude-code")
    );
    let engine = engine(&files_for(&yaml, CLAUDE));
    assert_eq!(engine.workspace.as_deref(), Some("/work"));
    assert_eq!(engine.command_timeout_seconds, Some(90));
}

/// Generation never depends on the host: a config with a harness user generates, and what it
/// generates loads again, on every platform (only `workcell serve` checks the host).
#[test]
fn a_harness_user_generates_and_reloads_on_every_platform() {
    let yaml = format!(
        "{}harness_user:\n  uid: 1000\n  gid: 1001\n",
        minimal("opencode")
    );
    let out = files_for(&yaml, OPENCODE);
    let text = &find(&out, ENGINE_JSON_PATH).contents;
    let loaded = EngineConfig::from_json(text).unwrap();
    assert_eq!(
        loaded.harness_user.map(|u| (u.uid, u.gid)),
        Some((1000, 1001))
    );
}

#[test]
fn opencode_with_openai_compatible_gets_model_settings() {
    for url in [
        "http://model-proxy.example.com:4000",
        "http://model-proxy.example.com:4000/",
    ] {
        let out = files_for(&openai_yaml("opencode", url, "openai-compatible"), OPENCODE);
        let file: serde_json::Value =
            serde_json::from_str(&find(&out, OPENCODE_CONFIG_PATH).contents).unwrap();
        assert_eq!(file["model"], "workcell/default");
        assert_eq!(file["permissions"][0]["effect"], "ask");
        let provider = &file["providers"]["workcell"];
        assert_eq!(
            provider["settings"]["baseURL"],
            "http://model-proxy.example.com:4000/v1"
        );
        assert_eq!(provider["settings"]["apiKey"], PLACEHOLDER_CREDENTIAL);
        assert_eq!(provider["models"]["default"]["modelID"], "example-model");
        let env: serde_json::Value =
            serde_json::from_str(&engine(&out).agents["a"].env_fixed[OPENCODE_CONFIG_ENV]).unwrap();
        assert_eq!(env, file);
    }
}

#[test]
fn opencode_with_anthropic_or_no_gateway_gets_no_model_settings() {
    let anthropic = files_for(
        &openai_yaml(
            "opencode",
            "http://model-proxy.example.com:4000",
            "anthropic",
        ),
        OPENCODE,
    );
    let none = files_for(&minimal("opencode"), OPENCODE);
    for out in [anthropic, none] {
        let file: serde_json::Value =
            serde_json::from_str(&find(&out, OPENCODE_CONFIG_PATH).contents).unwrap();
        assert_eq!(
            file,
            serde_json::from_str::<serde_json::Value>(OPENCODE_ASK_ALL_JSON).unwrap()
        );
    }
}

#[test]
fn claude_code_with_openai_compatible_is_refused() {
    let yaml = openai_yaml(
        "claude-code",
        "http://model-proxy.example.com:4000",
        "openai-compatible",
    );
    let config = load(&yaml).unwrap();
    let err = generate_for(&config, CLAUDE).unwrap_err();
    assert!(matches!(err, GenerateError::ClaudeCodeNeedsAnthropic));
    assert!(
        err.to_string()
            .contains("cannot use gateway provider openai-compatible")
    );
    // The same config with opencode is fine.
    assert!(generate_for(&config, OPENCODE).is_ok());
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
        assert_eq!(agent.args, Vec::<String>::new());
        assert_eq!(
            agent.env_passthrough,
            ["CLAUDE_CODE_EXECUTABLE", "EXAMPLE_FLAG"]
        );
        assert_eq!(
            agent.env_fixed.iter().collect::<Vec<_>>(),
            [(
                &"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
                &"1".to_string()
            )]
        );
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
        assert_eq!(agent.env_passthrough, Vec::<String>::new());
        assert_eq!(agent.env_fixed[OPENCODE_CONFIG_ENV], OPENCODE_ASK_ALL_JSON);
    }
    let from_env: serde_json::Value =
        serde_json::from_str(&engine.agents["coder"].env_fixed[OPENCODE_CONFIG_ENV]).unwrap();
    let from_file: serde_json::Value =
        serde_json::from_str(&find(&out, OPENCODE_CONFIG_PATH).contents).unwrap();
    assert_eq!(from_env, from_file);
}

#[test]
fn the_engine_config_carries_the_default_sessions_root_and_sandbox() {
    let engine = engine(&files_for(SAMPLE, CLAUDE));
    assert_eq!(engine.sessions_root, "/var/lib/workcell/sessions");
    assert_eq!(
        engine.sandbox,
        SandboxConfig::Srt {
            command: "srt".into(),
            weaker_nested: false,
            allowed_domains: vec![],
            deny_read: vec![],
            model_loopback_port: None,
        }
    );
}

const URL: &str = "http://model-proxy.example.com:8080";

fn with_proxy(extra: &str) -> String {
    format!(
        "{}model_proxy:\n  url: {URL}\n{extra}",
        minimal("claude-code")
    )
}

#[test]
fn sessions_root_and_sandbox_are_emitted_as_configured() {
    let yaml = format!(
        "{}sessions_root: /srv/sessions\nsandbox:\n  kind: srt\n  command: srt-x\n  \
         weaker_nested: true\n  allowed_domains: [b.example.com, a.example.com]\n  \
         deny_read: [/run/secrets]\n",
        minimal("claude-code")
    );
    let engine = engine(&files_for(&yaml, CLAUDE));
    assert_eq!(engine.sessions_root, "/srv/sessions");
    assert_eq!(
        engine.sandbox,
        SandboxConfig::Srt {
            command: "srt-x".into(),
            weaker_nested: true,
            allowed_domains: vec!["b.example.com".into(), "a.example.com".into()],
            deny_read: vec!["/run/secrets".into()],
            model_loopback_port: None,
        }
    );
    let yaml = format!("{}sandbox:\n  kind: none\n", minimal("claude-code"));
    assert_eq!(
        engine_sandbox(&files_for(&yaml, CLAUDE)),
        SandboxConfig::None {}
    );
}

#[test]
fn claude_gets_the_proxy_url_and_the_placeholder() {
    let engine = engine(&files_for(&with_proxy(""), CLAUDE));
    for agent in engine.agents.values() {
        assert_eq!(agent.env_fixed["ANTHROPIC_BASE_URL"], URL);
        assert_eq!(
            agent.env_fixed["CLAUDE_CODE_OAUTH_TOKEN"],
            PLACEHOLDER_CREDENTIAL
        );
        assert_eq!(
            agent.env_fixed["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"],
            "1"
        );
        assert_eq!(agent.env_fixed.len(), 3);
    }
    let SandboxConfig::Srt {
        allowed_domains, ..
    } = &engine.sandbox
    else {
        panic!("expected srt");
    };
    assert_eq!(allowed_domains, &["model-proxy.example.com"]);
}

#[test]
fn opencode_gets_no_model_settings_and_the_file_mirrors_the_variable() {
    let out = files_for(&with_proxy(""), OPENCODE);
    let engine = engine(&out);
    let var = &engine.agents["a"].env_fixed[OPENCODE_CONFIG_ENV];
    let value: serde_json::Value = serde_json::from_str(var).unwrap();
    assert_eq!(
        value["permissions"],
        serde_json::from_str::<serde_json::Value>(OPENCODE_ASK_ALL_JSON).unwrap()["permissions"]
    );
    assert!(value.get("provider").is_none());
    assert_eq!(var, OPENCODE_ASK_ALL_JSON);
    assert!(!var.contains(URL) && !var.contains(PLACEHOLDER_CREDENTIAL));
    let file: serde_json::Value =
        serde_json::from_str(&find(&out, OPENCODE_CONFIG_PATH).contents).unwrap();
    assert_eq!(file, value);
    // Claude-only pairs are absent.
    assert_eq!(engine.agents["a"].env_fixed.len(), 1);
}

#[test]
fn without_a_proxy_nothing_proxy_related_is_emitted() {
    let claude = engine(&files_for(&minimal("claude-code"), CLAUDE));
    assert!(
        !claude.agents["a"]
            .env_fixed
            .contains_key("ANTHROPIC_BASE_URL")
    );
    assert!(
        !claude.agents["a"]
            .env_fixed
            .contains_key("CLAUDE_CODE_OAUTH_TOKEN")
    );
    let opencode = engine(&files_for(&minimal("claude-code"), OPENCODE));
    assert_eq!(
        opencode.agents["a"].env_fixed[OPENCODE_CONFIG_ENV],
        OPENCODE_ASK_ALL_JSON
    );
}

#[test]
fn the_placeholder_is_the_only_credential_like_value() {
    for harness in [CLAUDE, OPENCODE] {
        let files = files_for(&with_proxy(""), harness);
        for f in &files {
            let rest = f.contents.replace(PLACEHOLDER_CREDENTIAL, "");
            assert!(
                !rest.contains("sk-") && !rest.contains("Bearer"),
                "{}",
                f.path
            );
        }
        for agent in engine(&files).agents.values() {
            for (name, value) in &agent.env_fixed {
                let upper = name.to_ascii_uppercase();
                if upper.ends_with("_TOKEN") || upper.ends_with("_KEY") {
                    assert_eq!(value, PLACEHOLDER_CREDENTIAL, "{name}");
                }
            }
        }
    }
}

#[test]
fn the_proxy_host_is_appended_once_and_keeps_the_configured_order() {
    let yaml = with_proxy(
        "sandbox:\n  kind: srt\n  allowed_domains: [z.example.com, model-proxy.example.com, a.example.com]\n",
    );
    let engine = engine(&files_for(&yaml, CLAUDE));
    let SandboxConfig::Srt {
        allowed_domains, ..
    } = engine.sandbox
    else {
        panic!("expected srt");
    };
    assert_eq!(
        allowed_domains,
        ["z.example.com", "model-proxy.example.com", "a.example.com"]
    );
    let yaml = with_proxy("sandbox:\n  kind: srt\n  allowed_domains: [z.example.com]\n");
    let SandboxConfig::Srt {
        allowed_domains, ..
    } = engine_sandbox(&files_for(&yaml, OPENCODE))
    else {
        panic!("expected srt");
    };
    assert_eq!(allowed_domains, ["z.example.com"]);
}

fn engine_sandbox(files: &[GeneratedFile]) -> SandboxConfig {
    engine(files).sandbox
}

#[test]
fn with_sandbox_none_no_domain_is_added() {
    let yaml = with_proxy("sandbox:\n  kind: none\n");
    let engine = engine(&files_for(&yaml, CLAUDE));
    assert_eq!(engine.sandbox, SandboxConfig::None {});
    assert_eq!(engine.agents["a"].env_fixed["ANTHROPIC_BASE_URL"], URL);
}

#[test]
fn a_config_built_with_a_bad_url_is_not_generated() {
    let mut config = load(&minimal("claude-code")).unwrap();
    config.model_proxy = Some(crate::model::ModelProxy {
        url: "ftp://example.com".into(),
        gateway: None,
    });
    assert!(matches!(
        generate(&config),
        Err(GenerateError::ModelProxyUrl(_))
    ));
}

#[test]
fn a_config_the_engine_would_refuse_is_not_generated() {
    let yaml = "version: 1\nharness: claude-code\nharnesses:\n  claude-code:\n    env: [HTTP_PROXY]\nagents:\n  a: {}\n";
    let err = generate_for(&load(yaml).unwrap(), CLAUDE).unwrap_err();
    assert!(matches!(
        err,
        GenerateError::Engine(workcell_engine::EngineConfigError::ProxyEnv { .. })
    ));
    let yaml = yaml.replace("HTTP_PROXY", "EXAMPLE_API_KEY");
    assert!(generate_for(&load(&yaml).unwrap(), CLAUDE).is_err());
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
    assert_eq!(b.env_passthrough, Vec::<String>::new());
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
    let dir = std::env::temp_dir().join(format!("workcell-config-unsafe-{}", std::process::id()));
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
