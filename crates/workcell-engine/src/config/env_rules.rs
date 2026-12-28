//! Name rules for the harness environment (docs/adr/0003-no-secrets-in-the-sandbox.md,
//! docs/adr/0011-claude-subscription-auth.md). The engine config loader applies them
//! to `env_passthrough` and `env_fixed`. Only names are ever compared or printed here, never
//! values. All comparisons ignore ASCII case.
//!
//! The credential list can miss a name it does not know; the sandbox and the proxies remain the
//! boundary.

/// The only value a credential-named fixed variable may have. It is clearly fake: the harness
/// holds a placeholder and the proxy holds the real token.
pub const PLACEHOLDER_CREDENTIAL: &str = "workcell-placeholder-not-a-secret";

/// The environment variable opencode reads its config from.
pub const OPENCODE_CONFIG_ENV: &str = "OPENCODE_CONFIG_CONTENT";

/// Names that always hold a credential.
pub const CREDENTIAL_NAMES: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_CUSTOM_HEADERS",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
];

/// A name ending in one of these is treated as a credential name.
pub const CREDENTIAL_SUFFIXES: &[&str] = &[
    "_KEY",
    "_TOKEN",
    "_SECRET",
    "_PASSWORD",
    "_PASSWD",
    "_PAT",
    "_AUTH",
    "_CREDENTIALS",
];

/// Variables the engine sets to session paths. Config can never set them. The list covers every
/// platform's names on every platform.
pub const ENGINE_OWNED_NAMES: &[&str] = &[
    "HOME",
    "TMPDIR",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
    "CLAUDE_CONFIG_DIR",
];

/// Proxy variables that srt sets inside the sandbox.
pub const PROXY_NAMES: &[&str] = &["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"];

fn listed(list: &[&str], name: &str) -> bool {
    list.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// Whether `name` is a credential name: listed, or ending in a credential suffix.
#[must_use]
pub fn is_credential_name(name: &str) -> bool {
    if listed(CREDENTIAL_NAMES, name) {
        return true;
    }
    let upper = name.to_ascii_uppercase();
    CREDENTIAL_SUFFIXES.iter().any(|s| upper.ends_with(s))
}

/// Whether the engine owns `name` (it sets it to a session path).
#[must_use]
pub fn is_engine_owned_name(name: &str) -> bool {
    listed(ENGINE_OWNED_NAMES, name)
}

/// Whether `name` is a proxy variable that srt sets.
#[must_use]
pub fn is_proxy_name(name: &str) -> bool {
    listed(PROXY_NAMES, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_credential_name_matches_in_any_case() {
        for name in CREDENTIAL_NAMES {
            assert!(is_credential_name(name), "{name}");
            assert!(is_credential_name(&name.to_ascii_lowercase()), "{name}");
        }
    }

    #[test]
    fn suffixes_match_in_any_case() {
        for name in [
            "EXAMPLE_API_KEY",
            "example_token",
            "X_SECRET",
            "Db_Password",
            "SVC_CREDENTIALS",
            "SECRET_KEY",
            "PRIVATE_KEY",
            "AZURE_OPENAI_KEY",
            "DB_PASSWD",
            "DEPLOY_PAT",
            "REGISTRY_AUTH",
        ] {
            assert!(is_credential_name(name), "{name}");
        }
    }

    #[test]
    fn ordinary_names_are_not_credentials() {
        for name in [
            "PATH",
            "CLAUDE_CODE_EXECUTABLE",
            "EXAMPLE_FLAG",
            "TOKEN",
            "TOKENS",
            "KEY",
            "PAT",
            "PATH_AUTH_X",
            "AUTHOR",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
            "",
        ] {
            assert!(!is_credential_name(name), "{name}");
        }
    }

    #[test]
    fn engine_owned_names_match_in_any_case() {
        for name in ENGINE_OWNED_NAMES {
            assert!(is_engine_owned_name(name), "{name}");
            assert!(is_engine_owned_name(&name.to_ascii_lowercase()), "{name}");
        }
        assert!(!is_engine_owned_name("SystemRoot"));
        assert!(!is_engine_owned_name("PATH"));
    }

    #[test]
    fn proxy_names_match_in_any_case() {
        for name in ["HTTP_PROXY", "https_proxy", "All_Proxy", "no_proxy"] {
            assert!(is_proxy_name(name), "{name}");
        }
        assert!(!is_proxy_name("PROXY"));
        assert!(!is_proxy_name("HTTP_PROXY_X"));
    }

    #[test]
    fn the_placeholder_is_not_itself_secret_looking() {
        assert!(PLACEHOLDER_CREDENTIAL.contains("not-a-secret"));
    }
}
