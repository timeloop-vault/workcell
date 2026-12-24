use super::*;

const HOST: &str = "model-proxy.workcell.internal";
const KEY_FILE: &str = "/run/secrets/example-model-key";

/// A config with a gateway. `sandbox` is spliced in before `model_proxy`. Secret `k` has a
/// file source and secret `e` an env source.
fn gateway_yaml(sandbox: &str) -> String {
    format!(
        "{}secrets:\n  k:\n    file: {KEY_FILE}\n  e:\n    env: EXAMPLE_MODEL_KEY\n{sandbox}\
         model_proxy:\n  url: http://{HOST}:4000\n  gateway:\n    provider: anthropic\n    \
         secret: k\n    upstream: https://api.example.com/v1\n",
        minimal("claude-code")
    )
}

fn srt_lists(files: &[GeneratedFile]) -> (Vec<String>, Vec<String>) {
    match engine_sandbox(files) {
        SandboxConfig::Srt {
            allowed_domains,
            deny_read,
            ..
        } => (allowed_domains, deny_read),
        SandboxConfig::None {} => panic!("expected srt"),
    }
}

fn domains(files: &[GeneratedFile]) -> Vec<String> {
    srt_lists(files).0
}

fn loopback_port(files: &[GeneratedFile]) -> Option<u16> {
    match engine_sandbox(files) {
        SandboxConfig::Srt {
            model_loopback_port,
            ..
        } => model_loopback_port,
        SandboxConfig::None {} => panic!("expected srt"),
    }
}

#[test]
fn the_file_list_with_and_without_a_gateway() {
    let with = gateway_yaml("");
    assert_eq!(
        paths(&files_for(&with, CLAUDE)),
        [
            AGENTGATEWAY_CONFIG_PATH,
            CLAUDE_SETTINGS_PATH,
            ENGINE_JSON_PATH
        ]
    );
    assert_eq!(
        paths(&files_for(&with, OPENCODE)),
        [
            AGENTGATEWAY_CONFIG_PATH,
            ENGINE_JSON_PATH,
            OPENCODE_CONFIG_PATH
        ]
    );
    assert_eq!(
        paths(&files_for(&with_proxy(""), CLAUDE)),
        [CLAUDE_SETTINGS_PATH, ENGINE_JSON_PATH]
    );
    assert_eq!(
        paths(&files_for(&with_proxy(""), OPENCODE)),
        [ENGINE_JSON_PATH, OPENCODE_CONFIG_PATH]
    );
}

#[test]
fn claude_gets_the_host_and_the_loopback_port() {
    let out = files_for(&gateway_yaml(""), CLAUDE);
    assert_eq!(domains(&out), [HOST]);
    assert_eq!(loopback_port(&out), Some(4000));
    let yaml = gateway_yaml("sandbox:\n  kind: srt\n  allowed_domains: [z.example.com]\n");
    assert_eq!(domains(&files_for(&yaml, CLAUDE)), ["z.example.com", HOST]);
}

#[test]
fn the_host_is_added_once_and_keeps_the_configured_order() {
    for (listed, want) in [
        (
            format!("[{HOST}, z.example.com]"),
            vec![HOST, "z.example.com"],
        ),
        ("[z.example.com]".to_string(), vec!["z.example.com", HOST]),
    ] {
        let yaml = gateway_yaml(&format!(
            "sandbox:\n  kind: srt\n  allowed_domains: {listed}\n"
        ));
        assert_eq!(domains(&files_for(&yaml, CLAUDE)), want, "{listed}");
    }
}

#[test]
fn opencode_gets_neither_the_host_nor_the_port() {
    assert_eq!(
        domains(&files_for(&gateway_yaml(""), OPENCODE)),
        Vec::<String>::new()
    );
    assert_eq!(loopback_port(&files_for(&gateway_yaml(""), OPENCODE)), None);
    let yaml = gateway_yaml("sandbox:\n  kind: srt\n  allowed_domains: [z.example.com]\n");
    assert_eq!(domains(&files_for(&yaml, OPENCODE)), ["z.example.com"]);
}

#[test]
fn opencode_with_openai_compatible_opens_the_host_and_the_port() {
    let yaml = openai_yaml(
        "opencode",
        "http://model-proxy.example.com:4000",
        "openai-compatible",
    );
    let out = files_for(&yaml, OPENCODE);
    assert_eq!(domains(&out), ["model-proxy.example.com"]);
    assert_eq!(loopback_port(&out), Some(4000));
}

#[test]
fn opencode_with_anthropic_opens_nothing() {
    let yaml = openai_yaml(
        "opencode",
        "http://model-proxy.example.com:4000",
        "anthropic",
    );
    assert_eq!(domains(&files_for(&yaml, OPENCODE)), Vec::<String>::new());
}

#[test]
fn opencode_with_a_proxy_but_no_gateway_opens_nothing() {
    assert_eq!(
        domains(&files_for(&with_proxy(""), OPENCODE)),
        Vec::<String>::new()
    );
}

#[test]
fn a_file_secret_joins_deny_read_once_for_both_harnesses() {
    for harness in [CLAUDE, OPENCODE] {
        let out = files_for(&gateway_yaml(""), harness);
        assert_eq!(srt_lists(&out).1, [KEY_FILE]);
        let yaml = gateway_yaml("sandbox:\n  kind: srt\n  deny_read: [/run/other]\n");
        assert_eq!(
            srt_lists(&files_for(&yaml, harness)).1,
            ["/run/other", KEY_FILE]
        );
        let yaml = gateway_yaml(&format!(
            "sandbox:\n  kind: srt\n  deny_read: [{KEY_FILE}, /run/other]\n"
        ));
        assert_eq!(
            srt_lists(&files_for(&yaml, harness)).1,
            [KEY_FILE, "/run/other"]
        );
    }
}

#[test]
fn sandbox_none_adds_nothing_but_still_emits_the_gateway_file() {
    let yaml = gateway_yaml("sandbox:\n  kind: none\n");
    for harness in [CLAUDE, OPENCODE] {
        let out = files_for(&yaml, harness);
        assert_eq!(engine_sandbox(&out), SandboxConfig::None {});
        assert!(paths(&out).contains(&AGENTGATEWAY_CONFIG_PATH));
    }
}

#[test]
fn opencode_openai_compatible_with_sandbox_none_adds_no_domains() {
    let yaml = openai_yaml(
        "opencode",
        "http://model-proxy.example.com:4000",
        "openai-compatible",
    )
    .replace("model_proxy:", "sandbox:\n  kind: none\nmodel_proxy:");
    let out = files_for(&yaml, OPENCODE);
    assert_eq!(engine_sandbox(&out), SandboxConfig::None {});
    assert!(paths(&out).contains(&AGENTGATEWAY_CONFIG_PATH));
}

#[test]
fn opencode_openai_compatible_env_secret_stays_out_of_opencode_json() {
    let yaml = openai_yaml(
        "opencode",
        "http://model-proxy.example.com:4000",
        "openai-compatible",
    )
    .replace(
        "file: /run/secrets/example-model-key",
        "env: EXAMPLE_MODEL_KEY",
    );
    let out = files_for(&yaml, OPENCODE);
    let gateway = &find(&out, AGENTGATEWAY_CONFIG_PATH).contents;
    assert!(
        gateway.contains("      apiKey: $EXAMPLE_MODEL_KEY\n"),
        "{gateway}"
    );
    let opencode = &find(&out, OPENCODE_CONFIG_PATH).contents;
    assert!(opencode.contains(PLACEHOLDER_CREDENTIAL), "{opencode}");
    assert!(!opencode.contains("EXAMPLE_MODEL_KEY"), "{opencode}");
}

#[test]
fn an_env_secret_renders_the_variable_form_and_adds_no_deny_read() {
    let yaml = gateway_yaml("").replace("secret: k\n", "secret: e\n");
    for harness in [CLAUDE, OPENCODE] {
        let out = files_for(&yaml, harness);
        assert_eq!(srt_lists(&out).1, Vec::<String>::new());
        let text = &find(&out, AGENTGATEWAY_CONFIG_PATH).contents;
        assert!(
            text.contains("      apiKey: $EXAMPLE_MODEL_KEY\n"),
            "{text}"
        );
        assert!(
            !text.contains("file:") && !text.contains(KEY_FILE),
            "{text}"
        );
        assert!(
            !find(&out, ENGINE_JSON_PATH)
                .contents
                .contains("EXAMPLE_MODEL_KEY")
        );
    }
}

#[test]
fn no_upstream_means_no_base_url() {
    let yaml = gateway_yaml("").replace("    upstream: https://api.example.com/v1\n", "");
    let out = files_for(&yaml, CLAUDE);
    let text = &find(&out, AGENTGATEWAY_CONFIG_PATH).contents;
    assert!(!text.contains("baseUrl"), "{text}");
    assert!(text.contains("        file: /run/secrets/example-model-key\n"));
}

#[test]
fn the_gateway_output_is_deterministic_lf_and_ends_in_one_newline() {
    for harness in [CLAUDE, OPENCODE] {
        let first = files_for(&gateway_yaml(""), harness);
        assert_eq!(first, files_for(&gateway_yaml(""), harness));
        for f in &first {
            assert!(f.contents.ends_with('\n') && !f.contents.ends_with("\n\n"));
            assert!(!f.contents.contains('\r'), "{}", f.path);
        }
    }
}

#[test]
fn a_gateway_tree_holds_references_and_no_secret_value() {
    for harness in [CLAUDE, OPENCODE] {
        let files = files_for(&gateway_yaml(""), harness);
        for f in &files {
            let rest = f.contents.replace(PLACEHOLDER_CREDENTIAL, "");
            assert!(
                !rest.contains("sk-") && !rest.contains("Bearer"),
                "{}",
                f.path
            );
            if f.path != AGENTGATEWAY_CONFIG_PATH && f.path != ENGINE_JSON_PATH {
                assert!(!f.contents.contains(KEY_FILE), "{}", f.path);
            }
        }
        assert!(
            find(&files, AGENTGATEWAY_CONFIG_PATH)
                .contents
                .contains(KEY_FILE)
        );
    }
}

const SUB_FILE: &str = "/run/secrets/example-subscription-token";

/// `gateway_yaml` with `auth: subscription` and a token file at `SUB_FILE`.
fn subscription_yaml(sandbox: &str) -> String {
    gateway_yaml(sandbox)
        .replace(KEY_FILE, SUB_FILE)
        .replace("secret: k\n", "secret: k\n    auth: subscription\n")
}

#[test]
fn a_subscription_file_secret_joins_deny_read_and_stays_in_one_file() {
    for harness in [CLAUDE, OPENCODE] {
        let files = files_for(&subscription_yaml(""), harness);
        assert_eq!(srt_lists(&files).1, [SUB_FILE]);
        let yaml = subscription_yaml("sandbox:\n  kind: srt\n  deny_read: [/run/other]\n");
        assert_eq!(
            srt_lists(&files_for(&yaml, harness)).1,
            ["/run/other", SUB_FILE]
        );
        for f in &files {
            if f.path == AGENTGATEWAY_CONFIG_PATH {
                assert!(f.contents.contains(SUB_FILE));
            } else if f.path != ENGINE_JSON_PATH {
                assert!(!f.contents.contains(SUB_FILE), "{}", f.path);
            }
        }
    }
}

#[test]
fn a_subscription_tree_holds_no_token_value() {
    for harness in [CLAUDE, OPENCODE] {
        let files = files_for(&subscription_yaml(""), harness);
        for f in &files {
            let mut rest = f.contents.replace(PLACEHOLDER_CREDENTIAL, "");
            if f.path == AGENTGATEWAY_CONFIG_PATH {
                // The one legitimate `Bearer` is the header prefix the gateway adds. Any
                // other occurrence, or a token after it, would still trip the check.
                assert_eq!(rest.matches("prefix: \"Bearer \"").count(), 1, "{rest}");
                rest = rest.replace("prefix: \"Bearer \"", "");
            }
            assert!(
                !rest.contains("sk-") && !rest.contains("Bearer"),
                "{}",
                f.path
            );
            if f.path != AGENTGATEWAY_CONFIG_PATH {
                assert!(!f.contents.contains("oauth-2025-04-20"), "{}", f.path);
            }
        }
    }
}

#[test]
fn claude_env_is_unchanged_by_a_gateway() {
    let engine = engine(&files_for(&gateway_yaml(""), CLAUDE));
    let env = &engine.agents["a"].env_fixed;
    assert_eq!(env["ANTHROPIC_BASE_URL"], format!("http://{HOST}:4000"));
    assert_eq!(env["CLAUDE_CODE_OAUTH_TOKEN"], PLACEHOLDER_CREDENTIAL);
    assert_eq!(env.len(), 3);
}

#[test]
fn a_config_built_with_a_bad_gateway_is_not_generated() {
    let mut config = load(&gateway_yaml("")).unwrap();
    config.model_proxy.as_mut().unwrap().url = format!("https://{HOST}:4000");
    assert!(matches!(
        generate(&config),
        Err(GenerateError::Gateway(crate::GatewayError::UrlNotHttp))
    ));
}
