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

/// The `sessions_root`, `workspace`, `command_timeout_seconds`, `command_allowed_domains`,
/// `harness_user`, `sandbox`, `model_proxy` and `forge` sections.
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
    crate::forge::plan(config, gateway.as_ref())?;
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
mod tests {
    use super::*;
    use crate::model::HarnessKey;
    use workcell_engine::{HarnessKind, PermissionAction, PermissionKind};

    fn err(yaml: &str) -> ConfigError {
        load(yaml).unwrap_err()
    }

    /// The sample with one substring replaced.
    fn sample_with(from: &str, to: &str) -> String {
        assert!(SAMPLE.contains(from), "sample lacks {from}");
        SAMPLE.replacen(from, to, 1)
    }

    #[test]
    fn sample_loads() {
        let config = load(SAMPLE).unwrap();
        assert_eq!(config.harness, HarnessKind::ClaudeCode);
        assert_eq!(config.agents.len(), 2);
        assert_eq!(
            config.agents["coder"].permissions[&PermissionKind::Edit],
            PermissionAction::Ask
        );
        let claude = config.harness_settings(HarnessKind::ClaudeCode).unwrap();
        assert_eq!(claude.command.as_deref(), Some("claude-agent-acp"));
        assert_eq!(claude.env, ["EXAMPLE_FLAG"]);
        let opencode = &config.harnesses[&HarnessKey(HarnessKind::Opencode)];
        assert_eq!(opencode.args.as_deref(), Some(&["acp".to_string()][..]));
        assert_eq!(
            config.secrets["example-git-token"],
            SecretSource::Env("EXAMPLE_GIT_TOKEN".into())
        );
    }

    #[test]
    fn optional_parts_may_be_absent() {
        let config = load("version: 1\nharness: opencode\nagents:\n  a: {}\n").unwrap();
        assert!(config.agents["a"].permissions.is_empty());
        assert!(config.harnesses.is_empty() && config.secrets.is_empty());
        assert!(config.harness_settings(HarnessKind::Opencode).is_none());
    }

    #[test]
    fn required_parts_are_required() {
        assert!(matches!(
            err("version: 1\nharness: opencode\n"),
            ConfigError::Yaml { .. }
        ));
        assert!(matches!(
            err("version: 1\nagents:\n  a: {}\n"),
            ConfigError::Yaml { .. }
        ));
        assert!(matches!(
            err("harness: opencode\nagents:\n  a: {}\n"),
            ConfigError::Yaml { .. }
        ));
    }

    #[test]
    fn unknown_fields_are_refused_at_each_level() {
        for yaml in [
            sample_with("version: 1", "version: 1\nextra: 1"),
            sample_with(
                "    permissions:\n      read: allow\n      search: allow\n      edit",
                "    extra: 1\n    permissions:\n      read: allow\n      search: allow\n      edit",
            ),
            sample_with(
                "    command: opencode",
                "    command: opencode\n    extra: 1",
            ),
            sample_with(
                "    env: EXAMPLE_GIT_TOKEN",
                "    env: EXAMPLE_GIT_TOKEN\n    extra: x",
            ),
        ] {
            assert!(matches!(err(&yaml), ConfigError::Yaml { .. }), "{yaml}");
        }
    }

    #[test]
    fn an_agent_may_not_name_a_harness_or_launch_settings() {
        for field in [
            "harness: opencode",
            "command: opencode",
            "args: [acp]",
            "env: [EXAMPLE_FLAG]",
        ] {
            let yaml = sample_with("  coder:\n", &format!("  coder:\n    {field}\n"));
            assert!(matches!(err(&yaml), ConfigError::Yaml { .. }), "{field}");
        }
    }

    #[test]
    fn unknown_harness_and_action_are_refused() {
        for yaml in [
            sample_with("harness: claude-code", "harness: other"),
            sample_with("  opencode:\n    command", "  emacs:\n    command"),
            sample_with("edit: ask", "bogus: ask"),
            sample_with("edit: ask", "edit: maybe"),
        ] {
            assert!(matches!(err(&yaml), ConfigError::Yaml { .. }), "{yaml}");
        }
    }

    #[test]
    fn a_secret_needs_exactly_one_source() {
        let none = "version: 1\nharness: opencode\nagents: {}\nsecrets:\n  s: {}\n";
        assert!(matches!(err(none), ConfigError::Yaml { .. }));
        let two = "version: 1\nharness: opencode\nagents: {}\nsecrets:\n  s:\n    file: /run/secrets/example\n    env: EXAMPLE\n";
        let e = err(two);
        assert!(matches!(e, ConfigError::Yaml { .. }));
        assert!(!e.to_string().contains("/run/secrets/example"));
    }

    #[test]
    fn duplicate_keys_are_refused() {
        let agents = "version: 1\nharness: opencode\nagents:\n  a: {}\n  a: {}\n";
        assert!(matches!(
            err(agents),
            ConfigError::DuplicateKey { key: Some(k) } if k == "a"
        ));
        let secrets = "version: 1\nharness: opencode\nagents: {}\nsecrets:\n  s:\n    env: A\n  s:\n    env: B\n";
        assert!(matches!(err(secrets), ConfigError::DuplicateKey { .. }));
        let harnesses = "version: 1\nharness: opencode\nharnesses:\n  opencode: {}\n  opencode: {}\nagents: {}\n";
        assert!(matches!(err(harnesses), ConfigError::DuplicateKey { .. }));
    }

    #[test]
    fn other_versions_are_refused() {
        assert!(matches!(
            err(&sample_with("version: 1", "version: 2")),
            ConfigError::UnsupportedVersion {
                found: 2,
                expected: 1
            }
        ));
    }

    #[test]
    fn bad_names_are_refused() {
        assert!(matches!(
            err(&sample_with("  coder:", "  \"\":")),
            ConfigError::InvalidAgentName { .. }
        ));
        assert!(matches!(
            err(&sample_with("  coder:", "  \"co der\":")),
            ConfigError::InvalidAgentName { name } if name == "co der"
        ));
        assert!(matches!(
            err(&sample_with("  example-git-token:", "  \"git.token\":")),
            ConfigError::InvalidSecretName { name } if name == "git.token"
        ));
        assert!(matches!(
            err(&sample_with("  example-git-token:", "  \"\":")),
            ConfigError::InvalidSecretName { .. }
        ));
    }

    #[test]
    fn empty_command_is_refused_and_names_the_harness() {
        let e = err(&sample_with("command: claude-agent-acp", "command: \"\""));
        assert!(matches!(&e, ConfigError::EmptyCommand { harness } if harness == "claude-code"));
        let e = err(&sample_with("command: opencode", "command: \"\""));
        assert!(matches!(&e, ConfigError::EmptyCommand { harness } if harness == "opencode"));
        assert!(e.to_string().contains("harness `opencode`"));
    }

    #[test]
    fn bad_env_names_are_refused() {
        for bad in ["1BAD", "A-B", "", "A B"] {
            let yaml = sample_with("env: [EXAMPLE_FLAG]", &format!("env: [\"{bad}\"]"));
            assert!(
                matches!(err(&yaml), ConfigError::InvalidEnvName { harness, .. } if harness == "claude-code"),
                "{bad}"
            );
        }
        assert!(matches!(
            err(&sample_with("env: EXAMPLE_GIT_TOKEN", "env: 1BAD")),
            ConfigError::InvalidSecretEnvName { secret } if secret == "example-git-token"
        ));
    }

    #[test]
    fn a_harness_that_is_not_selected_is_still_validated() {
        let yaml = sample_with("    args: [acp]", "    args: [acp]\n    env: [\"1BAD\"]");
        assert!(matches!(
            err(&yaml),
            ConfigError::InvalidEnvName { harness, env } if harness == "opencode" && env == "1BAD"
        ));
    }

    #[test]
    fn the_reserved_env_is_refused() {
        assert!(matches!(
            err(&sample_with("env: [EXAMPLE_FLAG]", "env: [OPENCODE_CONFIG_CONTENT]")),
            ConfigError::ReservedEnv { harness, env }
                if harness == "claude-code" && env == "OPENCODE_CONFIG_CONTENT"
        ));
    }

    #[test]
    fn the_reserved_env_is_refused_in_any_case() {
        assert!(matches!(
            err(&sample_with("env: [EXAMPLE_FLAG]", "env: [opencode_config_content]")),
            ConfigError::ReservedEnv { harness, .. } if harness == "claude-code"
        ));
    }

    #[test]
    fn passing_a_secrets_variable_through_is_refused_in_any_case() {
        let e = err(&sample_with(
            "env: [EXAMPLE_FLAG]",
            "env: [example_git_token]",
        ));
        assert!(matches!(
            &e,
            ConfigError::SecretEnvPassedThrough { secret, .. } if secret == "example-git-token"
        ));
    }

    /// Each wrong shape for a secret must give an error that never echoes the fake secret.
    #[test]
    fn a_wrongly_shaped_secret_never_echoes_its_text() {
        const MARK: &str = "sk-test-not-a-real-key";
        let forms = [
            format!("  s: {MARK}\n"),
            format!("  s:\n    value: {MARK}\n"),
            format!("  s:\n    file: {MARK}\n    env: {MARK}\n"),
            format!("  s:\n    file: {MARK}\n    extra: {MARK}\n"),
            format!("  s:\n    - {MARK}\n"),
            format!("  s:\n    file:\n      nested: {MARK}\n"),
            format!("  s:\n    env: 12345\n    {MARK}: 1\n"),
            "  s:\n    env: 12345\n".to_string(),
            format!("  s:\n    {MARK}: x\n"),
            format!("  s: [{MARK}, {{a: {MARK}}}]\n"),
            "  s: 12345\n".to_string(),
            "  s: true\n".to_string(),
            "  s: ~\n".to_string(),
        ];
        for form in forms {
            let yaml = format!("version: 1\nharness: opencode\nagents: {{}}\nsecrets:\n{form}");
            let e = err(&yaml);
            let text = format!("{e} {e:?}");
            assert!(matches!(e, ConfigError::Yaml { .. }), "{form}: {text}");
            assert!(!text.contains(MARK), "{form}: {text}");
            assert!(!text.contains("12345"), "{form}: {text}");
            assert!(text.contains("exactly one source"), "{form}: {text}");
        }
    }

    #[test]
    fn passing_a_secrets_variable_through_is_refused() {
        let e = err(&sample_with(
            "env: [EXAMPLE_FLAG]",
            "env: [EXAMPLE_GIT_TOKEN]",
        ));
        assert!(matches!(
            &e,
            ConfigError::SecretEnvPassedThrough { harness, secret }
                if harness == "claude-code" && secret == "example-git-token"
        ));
        assert!(!e.to_string().contains("EXAMPLE_GIT_TOKEN"));
    }

    #[test]
    fn an_empty_secret_file_is_refused() {
        assert!(matches!(
            err(&sample_with("file: /run/secrets/example-model-key", "file: \"\"")),
            ConfigError::EmptySecretFile { secret } if secret == "example-model-key"
        ));
    }

    fn with_tail(tail: &str) -> String {
        format!("{SAMPLE}{tail}")
    }

    #[test]
    fn the_proxy_host_rules_depend_on_the_sandbox_kind() {
        let yaml =
            |sandbox: &str, url: &str| with_tail(&format!("{sandbox}model_proxy:\n  url: {url}\n"));
        let srt = "sandbox:\n  kind: srt\n";
        let none = "sandbox:\n  kind: none\n";
        let single = ModelProxyUrlError::SingleLabelUnderSrt;
        let ipv4 = ModelProxyUrlError::Ipv4UnderSrt;
        for sandbox in [srt, ""] {
            for (url, want) in [
                ("http://localhost:8080", single),
                ("http://modelproxy:8080", single),
                ("http://10.0.0.5:8080", ipv4),
                ("http://192.0.2.10", ipv4),
            ] {
                assert!(
                    matches!(err(&yaml(sandbox, url)), ConfigError::ModelProxyUrl(w) if w == want),
                    "{sandbox:?} {url}"
                );
            }
            assert!(load(&yaml(sandbox, "http://model-proxy.example.com:8080")).is_ok());
            assert!(load(&yaml(sandbox, "http://1.example.com")).is_ok());
        }
        for url in [
            "http://localhost:8080",
            "http://modelproxy:8080",
            "http://10.0.0.5:8080",
            "http://192.0.2.10",
            "http://model-proxy.example.com:8080",
        ] {
            assert!(load(&yaml(none, url)).is_ok(), "{url}");
        }
        for e in [single, ipv4] {
            assert!(!e.to_string().contains("://"));
        }
    }

    #[test]
    fn a_loopback_proxy_host_is_refused_under_srt_only() {
        let yaml =
            |sandbox: &str, url: &str| with_tail(&format!("{sandbox}model_proxy:\n  url: {url}\n"));
        let srt = "sandbox:\n  kind: srt\n";
        let none = "sandbox:\n  kind: none\n";
        let loopback = ModelProxyUrlError::LoopbackUnderSrt;
        // Each has two labels and is not all digits, so only the loopback rule refuses it.
        let urls = [
            "http://proxy.localhost:8080",
            "http://a.b.localhost:8080",
            "http://0x7f.0x1:8080",
        ];
        for url in urls {
            for sandbox in [srt, ""] {
                assert!(
                    matches!(err(&yaml(sandbox, url)), ConfigError::ModelProxyUrl(w) if w == loopback),
                    "{sandbox:?} {url}"
                );
            }
            assert!(load(&yaml(none, url)).is_ok(), "{url}");
        }
        // A trailing dot is refused by the URL parser, before the sandbox kind matters.
        for sandbox in [srt, none, ""] {
            assert!(
                matches!(
                    err(&yaml(sandbox, "http://a.b.localhost.:8080")),
                    ConfigError::ModelProxyUrl(ModelProxyUrlError::TrailingDot)
                ),
                "{sandbox:?}"
            );
        }
        assert!(load(&yaml(srt, "http://model-proxy.workcell.internal:4000")).is_ok());
        assert!(!loopback.to_string().contains("://"));
    }

    #[test]
    fn the_environment_sections_are_optional_and_load() {
        let config = load(SAMPLE).unwrap();
        assert!(config.sessions_root.is_none() && config.sandbox.is_none());
        assert!(config.model_proxy.is_none());
        let yaml = with_tail(
            "sessions_root: /srv/sessions\nsandbox:\n  kind: srt\n  command: srt-x\n  \
             weaker_nested: true\n  allowed_domains: [example.com]\n  deny_read: [/run/secrets]\n\
             model_proxy:\n  url: http://model-proxy.example.com:8080\n",
        );
        let config = load(&yaml).unwrap();
        assert_eq!(config.sessions_root.as_deref(), Some("/srv/sessions"));
        let sandbox = config.sandbox.unwrap();
        assert_eq!(sandbox.kind, SandboxKind::Srt);
        assert_eq!(sandbox.command.as_deref(), Some("srt-x"));
        assert_eq!(sandbox.weaker_nested, Some(true));
        assert_eq!(sandbox.deny_read.unwrap(), ["/run/secrets"]);
        assert_eq!(
            config.model_proxy.unwrap().url,
            "http://model-proxy.example.com:8080"
        );
        assert!(load(&with_tail("sandbox:\n  kind: none\n")).is_ok());
    }

    #[test]
    fn a_relative_sessions_root_is_refused() {
        assert!(matches!(
            err(&with_tail("sessions_root: sessions\n")),
            ConfigError::RelativeSessionsRoot
        ));
    }

    #[test]
    fn workspace_and_command_timeout_load_and_are_validated() {
        let config = load(SAMPLE).unwrap();
        assert!(config.workspace.is_none() && config.command_timeout_seconds.is_none());
        let config = load(&with_tail(
            "workspace: /work\ncommand_timeout_seconds: 90\n",
        ))
        .unwrap();
        assert_eq!(config.workspace.as_deref(), Some("/work"));
        assert_eq!(config.command_timeout_seconds, Some(90));
        assert!(matches!(
            err(&with_tail("workspace: work\n")),
            ConfigError::RelativeWorkspace
        ));
        assert!(matches!(
            err(&with_tail("command_timeout_seconds: 0\n")),
            ConfigError::ZeroCommandTimeout
        ));
        assert!(load(&with_tail("command_timeout_seconds: -1\n")).is_err());
    }

    #[test]
    fn command_allowed_domains_load_and_refuse_an_empty_entry() {
        assert_eq!(
            load(SAMPLE).unwrap().command_allowed_domains,
            Vec::<String>::new()
        );
        let config = load(&with_tail(
            "command_allowed_domains: [git.example.com, '*.example.org']\n",
        ))
        .unwrap();
        assert_eq!(
            config.command_allowed_domains,
            ["git.example.com", "*.example.org"]
        );
        assert!(matches!(
            err(&with_tail(
                "command_allowed_domains: [git.example.com, \"\"]\n"
            )),
            ConfigError::EmptyCommandAllowedDomain
        ));
        assert!(load(&with_tail("command_allowed_domains: git.example.com\n")).is_err());
    }

    #[test]
    fn command_allowed_domains_need_a_sandbox_that_enforces_them() {
        let yaml = |kind: &str, list: &str| {
            with_tail(&format!(
                "sandbox:\n  kind: {kind}\ncommand_allowed_domains: {list}\n"
            ))
        };
        assert!(matches!(
            err(&yaml("none", "[git.example.com]")),
            ConfigError::CommandAllowedDomainsWithoutSandbox
        ));
        assert!(load(&yaml("none", "[]")).is_ok());
        let config = load(&yaml("srt", "[git.example.com]")).unwrap();
        assert_eq!(config.command_allowed_domains, ["git.example.com"]);
    }

    #[test]
    fn harness_user_loads_and_is_validated() {
        assert!(load(SAMPLE).unwrap().harness_user.is_none());
        let config = load(&with_tail("harness_user:\n  uid: 1000\n  gid: 1001\n")).unwrap();
        let user = config.harness_user.unwrap();
        assert_eq!((user.uid, user.gid), (1000, 1001));
        for (uid, gid, want) in [
            (0, 1000, "uid"),
            (1000, 0, "gid"),
            (65536, 1000, "uid"),
            (1000, 65536, "gid"),
        ] {
            let yaml = with_tail(&format!("harness_user:\n  uid: {uid}\n  gid: {gid}\n"));
            assert!(
                matches!(err(&yaml), ConfigError::InvalidHarnessUser { field } if field == want),
                "{uid} {gid}"
            );
        }
        assert!(load(&with_tail("harness_user:\n  uid: 1000\n")).is_err());
        assert!(load(&with_tail("harness_user:\n  gid: 1000\n")).is_err());
        assert!(
            load(&with_tail(
                "harness_user:\n  uid: 1000\n  gid: 1000\n  name: x\n"
            ))
            .is_err()
        );
    }

    #[test]
    fn harness_user_range_bounds_are_inclusive() {
        for (uid, gid) in [(1, 1), (65535, 65535), (1, 65535)] {
            let yaml = with_tail(&format!("harness_user:\n  uid: {uid}\n  gid: {gid}\n"));
            let user = load(&yaml).unwrap().harness_user.unwrap();
            assert_eq!((user.uid, user.gid), (uid, gid));
        }
    }

    #[test]
    fn bad_sandbox_sections_are_refused() {
        assert!(matches!(
            err(&with_tail("sandbox:\n  kind: srt\n  deny_read: [run/secrets]\n")),
            ConfigError::RelativeDenyRead { path } if path == "run/secrets"
        ));
        assert!(matches!(
            err(&with_tail("sandbox:\n  kind: srt\n  command: \"\"\n")),
            ConfigError::EmptySandboxCommand
        ));
        assert!(matches!(
            err(&with_tail(
                "sandbox:\n  kind: srt\n  allowed_domains: [\"\"]\n"
            )),
            ConfigError::EmptyAllowedDomain
        ));
        for (line, key) in [
            ("command: srt", "command"),
            ("weaker_nested: false", "weaker_nested"),
            ("allowed_domains: []", "allowed_domains"),
            ("deny_read: []", "deny_read"),
        ] {
            let e = err(&with_tail(&format!("sandbox:\n  kind: none\n  {line}\n")));
            assert!(
                matches!(e, ConfigError::SandboxNoneWithOption { key: k } if k == key),
                "{line}"
            );
        }
        for yaml in [
            "sandbox: {}\n",
            "sandbox:\n  kind: docker\n",
            "sandbox:\n  kind: srt\n  extra: 1\n",
            "model_proxy: {}\n",
            "model_proxy:\n  url: http://a.example.com\n  extra: 1\n",
        ] {
            assert!(
                matches!(err(&with_tail(yaml)), ConfigError::Yaml { .. }),
                "{yaml}"
            );
        }
    }

    #[test]
    fn host_of_url_extracts_the_host() {
        for (url, host) in [
            (
                "http://model-proxy.example.com:8080",
                "model-proxy.example.com",
            ),
            ("https://example.com", "example.com"),
            ("https://example.com/v1/x", "example.com"),
            ("http://EXAMPLE.com", "example.com"),
            (
                "http://Model-Proxy.Example.COM:80/V1",
                "model-proxy.example.com",
            ),
            ("http://a-b.c1.example.com", "a-b.c1.example.com"),
            ("http://localhost", "localhost"),
            ("http://127.0.0.1:80/", "127.0.0.1"),
        ] {
            assert_eq!(host_of_url(url).as_deref(), Ok(host), "{url}");
        }
    }

    #[test]
    fn host_labels_are_limited_to_63_characters() {
        let ok = format!("http://{}.example.com", "a".repeat(63));
        assert!(host_of_url(&ok).is_ok());
        let long = format!("http://{}.example.com", "a".repeat(64));
        assert_eq!(host_of_url(&long), Err(ModelProxyUrlError::BadHost));
    }

    #[test]
    fn bad_urls_are_refused_without_being_echoed() {
        for (url, want) in [
            ("ftp://example.com", ModelProxyUrlError::Scheme),
            ("example.com", ModelProxyUrlError::Scheme),
            ("HTTP://example.com", ModelProxyUrlError::Scheme),
            ("http://user:pw@example.com", ModelProxyUrlError::UserInfo),
            ("http://user@example.com", ModelProxyUrlError::UserInfo),
            ("http://", ModelProxyUrlError::EmptyHost),
            ("http://:8080", ModelProxyUrlError::EmptyHost),
            ("http:///path", ModelProxyUrlError::EmptyHost),
            ("http://[::1]:8080", ModelProxyUrlError::Ipv6),
            ("http://exa mple.com", ModelProxyUrlError::BadHost),
            ("http://example.com:", ModelProxyUrlError::BadPort),
            ("http://example.com:80a", ModelProxyUrlError::BadPort),
            ("http://..", ModelProxyUrlError::TrailingDot),
            ("http://-", ModelProxyUrlError::BadHost),
            ("http://a..b", ModelProxyUrlError::BadHost),
            ("http://.example.com", ModelProxyUrlError::BadHost),
            ("http://-a.example.com", ModelProxyUrlError::BadHost),
            ("http://a-.example.com", ModelProxyUrlError::BadHost),
            ("http://example.com-", ModelProxyUrlError::BadHost),
            ("http://exa_mple.com", ModelProxyUrlError::BadHost),
            ("http://example.com.", ModelProxyUrlError::TrailingDot),
            ("http://example.com.:80", ModelProxyUrlError::TrailingDot),
            (
                "http://example.com?x=1",
                ModelProxyUrlError::QueryOrFragment,
            ),
            (
                "http://example.com/v1?x=1",
                ModelProxyUrlError::QueryOrFragment,
            ),
            (
                "http://example.com#frag",
                ModelProxyUrlError::QueryOrFragment,
            ),
            (
                "http://example.com/v1#frag",
                ModelProxyUrlError::QueryOrFragment,
            ),
        ] {
            assert_eq!(host_of_url(url), Err(want), "{url}");
            let e = err(&with_tail(&format!("model_proxy:\n  url: \"{url}\"\n")));
            assert!(
                matches!(&e, ConfigError::ModelProxyUrl(w) if *w == want),
                "{url}: {e}"
            );
            assert!(!e.to_string().contains("pw"), "{e}");
        }
    }

    #[test]
    fn secret_errors_do_not_print_the_source() {
        let bad_env = err(&sample_with("env: EXAMPLE_GIT_TOKEN", "env: 1BAD"));
        assert!(!bad_env.to_string().contains("1BAD"));
        let empty = err(&sample_with(
            "file: /run/secrets/example-model-key",
            "file: \"\"",
        ));
        assert!(!empty.to_string().contains("/run/secrets"));
    }

    /// Agent `b`'s `git_identity` with these lines; agent `a` has none.
    fn identity_yaml(lines: &str) -> String {
        format!(
            "version: 1\nharness: claude-code\nagents:\n  a: {{}}\n  b:\n    git_identity:\n{lines}"
        )
    }

    /// `name` and `email` are YAML double-quoted scalars, so their escapes are YAML's.
    fn identity(name: &str, email: &str) -> String {
        identity_yaml(&format!(
            "      name: \"{name}\"\n      email: \"{email}\"\n"
        ))
    }

    #[test]
    fn a_bad_git_identity_is_refused_and_names_the_agent() {
        use GitIdentityError::{ControlChar, EmailShape, Empty, NameAngleBracket};
        const NAME: &str = "Workcell Agent";
        const EMAIL: &str = "agent@example.com";
        assert!(load(&identity(NAME, EMAIL)).is_ok());
        let mut cases = vec![
            ("", EMAIL, Empty { field: "name" }),
            ("   ", EMAIL, Empty { field: "name" }),
            (NAME, "", Empty { field: "email" }),
            (r"Workcell\tAgent", EMAIL, ControlChar { field: "name" }),
            (r"Workcell\nAgent", EMAIL, ControlChar { field: "name" }),
            (r"Workcell\u2028Agent", EMAIL, ControlChar { field: "name" }),
            ("Workcell <Agent", EMAIL, NameAngleBracket),
            ("Workcell> Agent", EMAIL, NameAngleBracket),
        ];
        for email in ["a", "@b", "a@", "a@@b", "a b@c", "<a@b>"] {
            cases.push((NAME, email, EmailShape));
        }
        for (name, email, want) in cases {
            let error = err(&identity(name, email));
            assert!(
                matches!(
                    &error,
                    ConfigError::GitIdentity { agent, problem }
                        if agent == "b" && *problem == want
                ),
                "{name:?} {email:?}: {error:?}"
            );
            assert!(
                error
                    .to_string()
                    .starts_with("agents.b.git_identity is not valid: "),
                "{error}"
            );
        }
    }

    #[test]
    fn a_git_identity_needs_both_fields_and_no_other() {
        for lines in [
            "      email: agent@example.com\n",
            "      name: Workcell Agent\n",
            "      name: Workcell Agent\n      email: agent@example.com\n      extra: 1\n",
        ] {
            let error = err(&identity_yaml(lines));
            assert!(
                matches!(error, ConfigError::Yaml { .. }),
                "{lines}: {error:?}"
            );
        }
    }
}
