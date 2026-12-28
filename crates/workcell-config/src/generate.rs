//! The generator: a validated [`WorkcellConfig`] to the fixed output tree, and the writer.
//!
//! The tree holds `engine.json` always, plus the permissions file of the selected harness, plus
//! the agentgateway config when `model_proxy.gateway` is set.
//! Secret values never reach any file. The reference to the gateway's key (a file path or a
//! variable name) appears in the agentgateway config, and a file path also in the srt
//! `deny_read` list of `engine.json`. The forge credentials of `forge.git` and `forge.api`, and
//! the credential of each of the `endpoints`, are referenced the same way.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use workcell_engine::acp::{CLAUDE_EXECUTABLE_ENV, OPENCODE_CONFIG_ENV, PLACEHOLDER_CREDENTIAL};
use workcell_engine::{
    AgentConfig, ENGINE_CONFIG_VERSION, EngineConfig, GatewayConfig, GitRouteConfig, HarnessKind,
    SandboxConfig,
};

use crate::endpoints;
use crate::error::{GenerateError, WriteError};
use crate::forge::{self, GitRoutePlan};
use crate::forge_api::{self, ApiPlan};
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
    let api = forge_api::plan(config, gateway.as_ref())?;
    let endpoints = endpoints::plan(config, gateway.as_ref())?;
    let apis = forge_api::all(api.as_ref(), &endpoints);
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
        forge_api: api.as_ref().map(|api| api.engine.clone()),
        http_timeout_seconds: config.http_timeout_seconds,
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
            &apis,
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
        endpoints: endpoints::engine_endpoints(&endpoints),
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
            contents: plan.render(git.as_ref(), &apis)?,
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
/// as do the files of the forge and endpoint credentials. `sandbox: none` is left as it is.
fn sandbox_config(
    config: &WorkcellConfig,
    proxy_host: Option<&str>,
    gateway: Option<&GatewayPlan>,
    git: Option<&GitRoutePlan>,
    apis: &[&ApiPlan],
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
        .chain(apis.iter().map(|api| api.secret_file()))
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
mod tests;
