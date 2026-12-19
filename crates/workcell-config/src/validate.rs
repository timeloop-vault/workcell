//! Parsing `workcell.yaml` and checking the rules the shape cannot express.

use serde_saphyr::options::DuplicateKeyPolicy;
use workcell_engine::acp::OPENCODE_CONFIG_ENV;

use crate::error::ConfigError;
use crate::model::{SecretSource, WorkcellConfig, harness_name};

/// The only config version this crate reads.
pub const CONFIG_VERSION: u32 = 1;

/// Parse and validate a `workcell.yaml` text.
///
/// Unknown fields, repeated keys and every rule in [`ConfigError`] are refused; nothing is
/// ignored and no later value replaces an earlier one.
pub fn load(yaml: &str) -> Result<WorkcellConfig, ConfigError> {
    let mut options = serde_saphyr::Options::default();
    // YAML 1.2 booleans, and a repeated mapping key is an error, never "last one wins".
    options.strict_booleans = true;
    options.duplicate_keys = DuplicateKeyPolicy::Error;
    let config: WorkcellConfig =
        serde_saphyr::from_str_with_options(yaml, options).map_err(yaml_error)?;
    validate(&config)?;
    Ok(config)
}

fn yaml_error(err: serde_saphyr::Error) -> ConfigError {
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

    for name in config.agents.keys() {
        if !is_name(name) {
            return Err(ConfigError::InvalidAgentName { name: name.clone() });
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
    Ok(())
}

#[cfg(test)]
pub(crate) const SAMPLE: &str = r#"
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
"#;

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
}
