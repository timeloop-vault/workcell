//! The generator: a validated [`WorkcellConfig`] to the fixed output tree, and the writer.
//!
//! The tree holds `engine.json` always, plus the permissions file of the selected harness, plus
//! the agentgateway config when `model_proxy.gateway` is set.
//! Secret values never reach any file. The reference to the gateway's key (a file path or a
//! variable name) appears in the agentgateway config, and a file path also in the srt
//! `deny_read` list of `engine.json`. The forge credential of `forge.git` is referenced the same
//! way.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use workcell_engine::acp::{CLAUDE_EXECUTABLE_ENV, OPENCODE_CONFIG_ENV, PLACEHOLDER_CREDENTIAL};
use workcell_engine::{
    AgentConfig, ENGINE_CONFIG_VERSION, EngineConfig, GatewayConfig, GitRouteConfig, HarnessKind,
    SandboxConfig,
};

use crate::error::{GenerateError, WriteError};
use crate::forge::{self, GitRoutePlan};
use crate::gateway::{self, GatewayPlan};
use crate::model::{Agent, GatewayProvider, HarnessSettings, SandboxKind, WorkcellConfig};
use crate::validate::model_proxy_host;

/// The name a sandboxed step uses for the git route. The container must resolve it to
/// `127.0.0.1`, like the model proxy name.
pub const GIT_ROUTE_HOST: &str = "git-route.workcell.internal";

/// Path of the engine config in the output tree.
pub const ENGINE_JSON_PATH: &str = "engine.json";
/// Path of the agentgateway config in the output tree (only with `model_proxy.gateway`).
pub const AGENTGATEWAY_CONFIG_PATH: &str = "agentgateway/config.yaml";
/// Path of the Claude Code settings file in the output tree.
pub const CLAUDE_SETTINGS_PATH: &str = "claude-code/.claude/settings.json";
/// Path of the opencode config file in the output tree.
pub const OPENCODE_CONFIG_PATH: &str = "opencode/opencode.json";

/// The Claude Code settings that make every tool call ask, compact JSON. Defined in the engine
/// (one source); re-exported here.
pub use workcell_engine::acp::CLAUDE_ASK_ALL_JSON;

/// Where the engine puts its per-run session directories when `workcell.yaml` has no
/// `sessions_root` key.
pub const DEFAULT_SESSIONS_ROOT: &str = "/var/lib/workcell/sessions";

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
///
/// # Errors
///
/// Returns [`GenerateError`] when the model proxy URL or gateway section is not usable, when
/// Claude Code is combined with an `openai-compatible` gateway, or when a document cannot be
/// serialised.
pub fn generate(config: &WorkcellConfig) -> Result<Vec<GeneratedFile>, GenerateError> {
    generate_for(config, config.harness)
}

/// Generate the output tree with `harness` in place of the one the config selects (the
/// command-line override). Every agent is bound to `harness`, using that harness's entry in
/// `harnesses` or the defaults. Only that harness's permissions file is written.
///
/// # Errors
///
/// The same as [`generate`].
pub fn generate_for(
    config: &WorkcellConfig,
    harness: HarnessKind,
) -> Result<Vec<GeneratedFile>, GenerateError> {
    let proxy_url = config.model_proxy.as_ref().map(|p| p.url.as_str());
    let proxy_host = model_proxy_host(config)?;
    let gateway = gateway::plan(config)?;
    if harness == HarnessKind::ClaudeCode
        && gateway
            .as_ref()
            .is_some_and(|plan| plan.provider() == GatewayProvider::OpenAiCompatible)
    {
        return Err(GenerateError::ClaudeCodeNeedsAnthropic);
    }
    let git = forge::plan(config, gateway.as_ref())?;
    let opencode_json = opencode_config_json(gateway.as_ref(), proxy_url)?;
    let engine = EngineConfig {
        version: ENGINE_CONFIG_VERSION,
        sessions_root: config
            .sessions_root
            .clone()
            .unwrap_or_else(|| DEFAULT_SESSIONS_ROOT.to_string()),
        harness_user: config.harness_user,
        workspace: config.workspace.clone(),
        command_timeout_seconds: config.command_timeout_seconds,
        command_allowed_domains: config.command_allowed_domains.clone(),
        gateway: gateway_config(gateway.as_ref(), proxy_host.as_deref()),
        git_route: git.as_ref().map(|git| GitRouteConfig {
            host: GIT_ROUTE_HOST.to_string(),
            port: git.port,
        }),
        sandbox: sandbox_config(
            config,
            // Open the proxy only for a harness that is given settings pointing at it.
            if uses_model_proxy(harness, gateway.as_ref()) {
                proxy_host.as_deref()
            } else {
                None
            },
            gateway.as_ref(),
            git.as_ref(),
            harness,
        ),
        agents: config
            .agents
            .iter()
            .map(|(name, agent)| {
                (
                    name.clone(),
                    agent_config(
                        harness,
                        config.harness_settings(harness),
                        agent,
                        proxy_url,
                        &opencode_json,
                    ),
                )
            })
            .collect(),
    };
    // Refuse a config the engine would refuse to load (for example a credential-named
    // pass-through in `harnesses.<h>.env`).
    engine.validate()?;
    let mut files = vec![GeneratedFile {
        path: ENGINE_JSON_PATH.to_string(),
        contents: engine.to_json()?,
    }];
    files.push(match harness {
        HarnessKind::ClaudeCode => pretty_file(CLAUDE_SETTINGS_PATH, CLAUDE_ASK_ALL_JSON)?,
        // The reference file mirrors the `OPENCODE_CONFIG_CONTENT` variable.
        HarnessKind::Opencode => pretty_file(OPENCODE_CONFIG_PATH, &opencode_json)?,
    });
    if let Some(plan) = &gateway {
        files.push(GeneratedFile {
            path: AGENTGATEWAY_CONFIG_PATH.to_string(),
            contents: plan.render(git.as_ref())?,
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// The engine's `gateway` section: only when `launch` is set.
fn gateway_config(plan: Option<&GatewayPlan>, proxy_host: Option<&str>) -> Option<GatewayConfig> {
    let plan = plan?;
    let launch = plan.launch()?;
    Some(GatewayConfig {
        command: launch.command.clone(),
        config: launch.config.clone(),
        user: launch.user,
        // A gateway implies a model proxy URL, hence a host.
        proxy_host: proxy_host.unwrap_or_default().to_string(),
        proxy_port: plan.port,
        readiness: GatewayPlan::readiness_addr(),
    })
}

/// Whether `harness` is given settings that point at the model proxy: Claude Code always,
/// opencode only with a gateway whose provider is openai-compatible (with anthropic it gets
/// nothing: untested with opencode 2.x).
fn uses_model_proxy(harness: HarnessKind, gateway: Option<&GatewayPlan>) -> bool {
    match harness {
        HarnessKind::ClaudeCode => true,
        HarnessKind::Opencode => {
            gateway.is_some_and(|plan| plan.provider() == GatewayProvider::OpenAiCompatible)
        }
    }
}

/// The engine's sandbox config: as configured or the strict srt default. The model proxy host
/// is appended to an srt domain list when not already there. With a gateway, a harness that
/// uses the model proxy (see `uses_model_proxy`) also gets the gateway's port as
/// `model_loopback_port`, and a file-source key path joins the deny-read list for both harnesses,
/// as does the file of the forge credential. `sandbox: none` is left as it is.
fn sandbox_config(
    config: &WorkcellConfig,
    proxy_host: Option<&str>,
    gateway: Option<&GatewayPlan>,
    git: Option<&GitRoutePlan>,
    harness: HarnessKind,
) -> SandboxConfig {
    let extra_domains: Vec<String> = proxy_host.map(str::to_string).into_iter().collect();
    let model_loopback_port = gateway
        .filter(|_| uses_model_proxy(harness, gateway))
        .map(|plan| plan.port);
    let extra_deny: Vec<&str> = gateway
        .and_then(GatewayPlan::secret_file)
        .into_iter()
        .chain(git.and_then(GitRoutePlan::secret_file))
        .collect();
    let Some(settings) = &config.sandbox else {
        return srt_config(
            None,
            false,
            Vec::new(),
            Vec::new(),
            &extra_domains,
            &extra_deny,
            model_loopback_port,
        );
    };
    match settings.kind {
        SandboxKind::None => SandboxConfig::None {},
        SandboxKind::Srt => srt_config(
            settings.command.clone(),
            settings.weaker_nested.unwrap_or(false),
            settings.allowed_domains.clone().unwrap_or_default(),
            settings.deny_read.clone().unwrap_or_default(),
            &extra_domains,
            &extra_deny,
            model_loopback_port,
        ),
    }
}

fn srt_config(
    command: Option<String>,
    weaker_nested: bool,
    mut allowed_domains: Vec<String>,
    mut deny_read: Vec<String>,
    extra_domains: &[String],
    extra_deny: &[&str],
    model_loopback_port: Option<u16>,
) -> SandboxConfig {
    for domain in extra_domains {
        if !allowed_domains.contains(domain) {
            allowed_domains.push(domain.clone());
        }
    }
    for path in extra_deny {
        if !deny_read.iter().any(|p| p == path) {
            deny_read.push((*path).to_string());
        }
    }
    SandboxConfig::Srt {
        command: command.unwrap_or_else(|| "srt".to_string()),
        weaker_nested,
        allowed_domains,
        deny_read,
        model_loopback_port,
    }
}

/// The opencode config, compact JSON: the ask-everything permissions, plus model settings
/// pointing at the model proxy when the gateway provider is openai-compatible.
fn opencode_config_json(
    gateway: Option<&GatewayPlan>,
    proxy_url: Option<&str>,
) -> Result<String, GenerateError> {
    let mut value: serde_json::Value = serde_json::from_str(OPENCODE_ASK_ALL_JSON)?;
    // A gateway implies a `model_proxy` section, so the URL is always present for a loaded
    // config; the `None` case only skips the model block.
    if let (Some(plan), Some(url)) = (gateway, proxy_url)
        && plan.provider() == GatewayProvider::OpenAiCompatible
        && let Some(model) = plan.model()
        && let Some(object) = value.as_object_mut()
    {
        object.insert("model".to_string(), "workcell/default".into());
        object.insert(
            "providers".to_string(),
            serde_json::json!({
                "workcell": {
                    "name": "Workcell model proxy",
                    "package": "@opencode/ai/providers/openai-compatible",
                    "settings": {
                        "baseURL": format!("{}/v1", url.trim_end_matches('/')),
                        "apiKey": PLACEHOLDER_CREDENTIAL,
                    },
                    "models": { "default": { "modelID": model } },
                }
            }),
        );
    }
    Ok(serde_json::to_string(&value)?)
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
    proxy_url: Option<&str>,
    opencode_json: &str,
) -> AgentConfig {
    let (command, args) = match harness {
        HarnessKind::ClaudeCode => ("claude-agent-acp", Vec::new()),
        HarnessKind::Opencode => ("opencode", vec!["acp".to_string()]),
    };
    let mut passthrough: BTreeSet<String> =
        settings.map_or_else(BTreeSet::new, |s| s.env.iter().cloned().collect());
    let mut env_fixed = BTreeMap::new();
    match harness {
        HarnessKind::ClaudeCode => {
            passthrough.insert(CLAUDE_EXECUTABLE_ENV.to_string());
            env_fixed.insert(
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
                "1".to_string(),
            );
            if let Some(url) = proxy_url {
                env_fixed.insert("ANTHROPIC_BASE_URL".to_string(), url.to_string());
                env_fixed.insert(
                    "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
                    PLACEHOLDER_CREDENTIAL.to_string(),
                );
            }
        }
        HarnessKind::Opencode => {
            // `model_proxy.url` is validated. It becomes opencode model settings only with
            // gateway provider openai-compatible (see `opencode_config_json`); with anthropic
            // nothing is emitted, as those settings are untested with opencode 2.x. See
            // ADR-0017. The variable carries the same JSON as `opencode/opencode.json`.
            env_fixed.insert(OPENCODE_CONFIG_ENV.to_string(), opencode_json.to_string());
        }
    }
    if let Some(identity) = &agent.git_identity {
        for (name, value) in [
            ("GIT_AUTHOR_NAME", &identity.name),
            ("GIT_AUTHOR_EMAIL", &identity.email),
            ("GIT_COMMITTER_NAME", &identity.name),
            ("GIT_COMMITTER_EMAIL", &identity.email),
        ] {
            // The agent's own identity wins over a pass-through of the same name. Environment
            // names are case-insensitive on Windows.
            passthrough.retain(|passed| !passed.eq_ignore_ascii_case(name));
            env_fixed.insert(name.to_string(), value.clone());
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
///
/// # Errors
///
/// Returns [`WriteError`] when a path is unsafe (checked before anything is written) or an I/O
/// operation fails.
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
                serde_json::from_str(&engine(&out).agents["a"].env_fixed[OPENCODE_CONFIG_ENV])
                    .unwrap();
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
}
