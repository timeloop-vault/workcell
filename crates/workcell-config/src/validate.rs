//! Parsing `workcell.yaml` and checking the rules the shape cannot express.

use serde_saphyr::options::DuplicateKeyPolicy;
use workcell_engine::acp::OPENCODE_CONFIG_ENV;
use workcell_engine::{EngineConfigError, is_bare_or_absolute_command, is_loopback_entry};

use crate::error::{ConfigError, GitIdentityError, ModelProxyUrlError};
use crate::model::{GitIdentity, SandboxKind, SecretSource, WorkcellConfig, harness_name};

/// The only config version this crate reads.
pub const CONFIG_VERSION: u32 = 1;

/// Parse and validate a `workcell.yaml` text.
///
/// Unknown fields, repeated keys and every rule in [`ConfigError`] are refused; nothing is
/// ignored and no later value replaces an earlier one.
///
/// # Errors
///
/// Returns [`ConfigError`] when the text is not valid YAML, repeats a key, has an unknown
/// field, or breaks a validation rule.
pub fn load(yaml: &str) -> Result<WorkcellConfig, ConfigError> {
    let mut options = serde_saphyr::Options::default();
    // YAML 1.2 booleans, and a repeated mapping key is an error, never "last one wins".
    options.strict_booleans = true;
    options.duplicate_keys = DuplicateKeyPolicy::Error;
    let config: WorkcellConfig =
        serde_saphyr::from_str_with_options(yaml, options).map_err(|err| yaml_error(&err))?;
    validate(&config)?;
    Ok(config)
}

fn yaml_error(err: &serde_saphyr::Error) -> ConfigError {
    if let serde_saphyr::Error::DuplicateMappingKey { key, .. } = err.original_error() {
        return ConfigError::DuplicateKey { key: key.clone() };
    }
    let location = err.location();
    ConfigError::Yaml {
        message: err.without_snippet().to_string(),
        line: location.map(|l| l.line()),
        column: location.map(|l| l.column()),
    }
}

/// `[A-Za-z0-9_-]+`
fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// `[A-Za-z_][A-Za-z0-9_]*`
fn is_env_name(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn validate(config: &WorkcellConfig) -> Result<(), ConfigError> {
    if config.version != CONFIG_VERSION {
        return Err(ConfigError::UnsupportedVersion {
            found: config.version,
            expected: CONFIG_VERSION,
        });
    }

    // Secret env sources, to keep them out of any agent's passthrough. Never printed.
    let mut secret_envs: Vec<(&str, &str)> = Vec::new();
    for (name, source) in &config.secrets {
        if !is_name(name) {
            return Err(ConfigError::InvalidSecretName { name: name.clone() });
        }
        match source {
            SecretSource::File(path) if path.is_empty() => {
                return Err(ConfigError::EmptySecretFile {
                    secret: name.clone(),
                });
            }
            SecretSource::File(_) => {}
            SecretSource::Env(var) if !is_env_name(var) => {
                return Err(ConfigError::InvalidSecretEnvName {
                    secret: name.clone(),
                });
            }
            SecretSource::Env(var) => secret_envs.push((name, var)),
        }
    }

    for (name, agent) in &config.agents {
        if !is_name(name) {
            return Err(ConfigError::InvalidAgentName { name: name.clone() });
        }
        if let Some(identity) = &agent.git_identity {
            check_git_identity(identity).map_err(|problem| ConfigError::GitIdentity {
                agent: name.clone(),
                problem,
            })?;
        }
    }

    // Every harness entry is checked, selected or not, so switching never surfaces a new error.
    for (key, settings) in &config.harnesses {
        let harness = harness_name(key.0);
        if settings.command.as_deref() == Some("") {
            return Err(ConfigError::EmptyCommand {
                harness: harness.to_string(),
            });
        }
        if let Some(command) = &settings.command {
            check_command(format!("harnesses.{harness}.command"), command)?;
        }
        for env in &settings.env {
            if !is_env_name(env) {
                return Err(ConfigError::InvalidEnvName {
                    harness: harness.to_string(),
                    env: env.clone(),
                });
            }
            // Environment names are case-insensitive on Windows, so compare that way everywhere.
            if env.eq_ignore_ascii_case(OPENCODE_CONFIG_ENV) {
                return Err(ConfigError::ReservedEnv {
                    harness: harness.to_string(),
                    env: env.clone(),
                });
            }
            if let Some((secret, _)) = secret_envs
                .iter()
                .find(|(_, var)| var.eq_ignore_ascii_case(env))
            {
                return Err(ConfigError::SecretEnvPassedThrough {
                    harness: harness.to_string(),
                    secret: (*secret).to_string(),
                });
            }
        }
    }
    validate_environment(config)
}

/// The rules of an agent's `git_identity`.
fn check_git_identity(identity: &GitIdentity) -> Result<(), GitIdentityError> {
    for (field, value) in [("name", &identity.name), ("email", &identity.email)] {
        if value.trim().is_empty() {
            return Err(GitIdentityError::Empty { field });
        }
        if value
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            return Err(GitIdentityError::ControlChar { field });
        }
    }
    if identity.name.contains(['<', '>']) {
        return Err(GitIdentityError::NameAngleBracket);
    }
    let email = identity.email.as_str();
    let shaped = email.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty() && !domain.is_empty() && !domain.contains('@')
    });
    if !shaped || email.contains(|c: char| c.is_whitespace() || c == '<' || c == '>') {
        return Err(GitIdentityError::EmailShape);
    }
    Ok(())
}

/// Same test the engine applies to `sessions_root`.
pub(crate) fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || std::path::Path::new(path).is_absolute()
}

/// Whether a list of allowed hosts holds an empty entry.
fn has_empty_domain(domains: &[String]) -> bool {
    domains.iter().any(String::is_empty)
}

/// The engine's rule for a command, so that no engine config is written that it refuses.
fn check_command(field: String, command: &str) -> Result<(), ConfigError> {
    if is_bare_or_absolute_command(command) {
        return Ok(());
    }
    Err(ConfigError::RelativeCommand {
        field,
        value: command.to_owned(),
    })
}

/// Refuse the first loopback entry of the allow-list `list`, by the engine's rule.
fn check_no_loopback(list: &'static str, entries: &[String]) -> Result<(), ConfigError> {
    match entries.iter().find(|entry| is_loopback_entry(entry)) {
        Some(entry) => Err(ConfigError::LoopbackDomain {
            list,
            entry: entry.clone(),
        }),
        None => Ok(()),
    }
}

/// The `sessions_root`, `workspace`, `command_timeout_seconds`, `http_timeout_seconds`,
/// `command_allowed_domains`, `harness_user`, `sandbox`, `model_proxy`, `forge` and `endpoints`
/// sections.
fn validate_environment(config: &WorkcellConfig) -> Result<(), ConfigError> {
    if let Some(root) = &config.sessions_root
        && !is_absolute(root)
    {
        return Err(ConfigError::RelativeSessionsRoot);
    }
    if config.workspace.as_deref().is_some_and(|w| !is_absolute(w)) {
        return Err(ConfigError::RelativeWorkspace);
    }
    if config.command_timeout_seconds == Some(0) {
        return Err(ConfigError::ZeroCommandTimeout);
    }
    if config.http_timeout_seconds == Some(0) {
        return Err(ConfigError::ZeroHttpTimeout);
    }
    if has_empty_domain(&config.command_allowed_domains) {
        return Err(ConfigError::EmptyCommandAllowedDomain);
    }
    check_no_loopback("command_allowed_domains", &config.command_allowed_domains)?;
    if let Some(user) = &config.harness_user {
        // One range check, the engine's, so the two cannot drift.
        user.validate().map_err(|err| match err {
            EngineConfigError::InvalidHarnessUser { field } => {
                ConfigError::InvalidHarnessUser { field }
            }
            other => ConfigError::EngineRule(other),
        })?;
    }
    if let Some(sandbox) = &config.sandbox {
        match sandbox.kind {
            SandboxKind::None => {
                let keys = [
                    ("command", sandbox.command.is_some()),
                    ("weaker_nested", sandbox.weaker_nested.is_some()),
                    ("allowed_domains", sandbox.allowed_domains.is_some()),
                    ("deny_read", sandbox.deny_read.is_some()),
                ];
                if let Some((key, _)) = keys.into_iter().find(|(_, present)| *present) {
                    return Err(ConfigError::SandboxNoneWithOption { key });
                }
                if !config.command_allowed_domains.is_empty() {
                    return Err(ConfigError::CommandAllowedDomainsWithoutSandbox);
                }
            }
            SandboxKind::Srt => {
                if sandbox.command.as_deref() == Some("") {
                    return Err(ConfigError::EmptySandboxCommand);
                }
                if let Some(command) = &sandbox.command {
                    check_command("sandbox.command".to_owned(), command)?;
                }
                if let Some(path) = sandbox.deny_read.iter().flatten().find(|p| !is_absolute(p)) {
                    return Err(ConfigError::RelativeDenyRead { path: path.clone() });
                }
                if sandbox
                    .allowed_domains
                    .as_deref()
                    .is_some_and(has_empty_domain)
                {
                    return Err(ConfigError::EmptyAllowedDomain);
                }
                check_no_loopback(
                    "sandbox.allowed_domains",
                    sandbox.allowed_domains.as_deref().unwrap_or_default(),
                )?;
            }
        }
    }
    model_proxy_host(config)?;
    let gateway = crate::gateway::plan(config)?;
    if config
        .forge
        .as_ref()
        .is_some_and(|forge| forge.git.is_none() && forge.api.is_none())
    {
        return Err(ConfigError::EmptyForge);
    }
    crate::forge::plan(config, gateway.as_ref())?;
    crate::forge_api::plan(config, gateway.as_ref())?;
    crate::endpoints::plan(config, gateway.as_ref())?;
    Ok(())
}

/// The model proxy host, checked against the sandbox kind. `None` when there is no proxy.
///
/// Under srt (also the default with no `sandbox` section) every request leaves through srt's
/// proxy, which refuses single-label names, and srt's `NO_PROXY` makes an IPv4 literal bypass
/// it. So the host must be a name with two or more labels and not an IPv4 literal. The host also
/// goes into the sandbox's allow-list, so it must be one the engine accepts there
/// ([`is_loopback_entry`]). With `sandbox: none` those rules do not apply.
pub(crate) fn model_proxy_host(
    config: &WorkcellConfig,
) -> Result<Option<String>, ModelProxyUrlError> {
    let Some(proxy) = &config.model_proxy else {
        return Ok(None);
    };
    let host = host_of_url(&proxy.url)?;
    let srt = config
        .sandbox
        .as_ref()
        .is_none_or(|s| s.kind == SandboxKind::Srt);
    if srt {
        if host
            .split('.')
            .all(|l| l.chars().all(|c| c.is_ascii_digit()))
        {
            return Err(ModelProxyUrlError::Ipv4UnderSrt);
        }
        if !host.contains('.') {
            return Err(ModelProxyUrlError::SingleLabelUnderSrt);
        }
        if is_loopback_entry(&host) {
            return Err(ModelProxyUrlError::LoopbackUnderSrt);
        }
    }
    Ok(Some(host))
}

/// The host of an `http` or `https` URL, lowercased, with no scheme, port or path.
///
/// A small parser over `std`. It refuses a query or fragment, user information, an empty host,
/// bracketed IPv6 forms, a trailing dot, a host with an empty label, a label over 63 characters,
/// a label with characters outside letters, digits and `-` or one that starts or ends with `-`,
/// and a non-numeric port. The errors never quote the URL.
pub(crate) fn host_of_url(url: &str) -> Result<String, ModelProxyUrlError> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or(ModelProxyUrlError::Scheme)?;
    if rest.contains(['?', '#']) {
        return Err(ModelProxyUrlError::QueryOrFragment);
    }
    let authority = &rest[..rest.find('/').unwrap_or(rest.len())];
    if authority.contains('@') {
        return Err(ModelProxyUrlError::UserInfo);
    }
    if authority.contains('[') || authority.contains(']') {
        return Err(ModelProxyUrlError::Ipv6);
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if host.is_empty() {
        return Err(ModelProxyUrlError::EmptyHost);
    }
    if host.ends_with('.') {
        return Err(ModelProxyUrlError::TrailingDot);
    }
    let label_ok = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    if !host.split('.').all(label_ok) {
        return Err(ModelProxyUrlError::BadHost);
    }
    if let Some(port) = port
        && (port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()))
    {
        return Err(ModelProxyUrlError::BadPort);
    }
    Ok(host.to_ascii_lowercase())
}

#[cfg(test)]
pub(crate) const SAMPLE: &str = r"
version: 1
harness: claude-code
harnesses:
  claude-code:
    command: claude-agent-acp
    args: []
    env: [EXAMPLE_FLAG]
  opencode:
    command: opencode
    args: [acp]
agents:
  coder:
    permissions:
      read: allow
      search: allow
      edit: ask
      execute: ask
  reviewer:
    permissions:
      read: allow
      search: allow
secrets:
  example-model-key:
    file: /run/secrets/example-model-key
  example-git-token:
    env: EXAMPLE_GIT_TOKEN
";

#[cfg(test)]
mod tests;
