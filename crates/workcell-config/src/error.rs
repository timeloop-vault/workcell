//! Typed errors for loading, generating and writing config.
//!
//! No message prints a secret's source (its file path or environment variable name). Errors about
//! a secret name only the secret.

use std::path::PathBuf;

use thiserror::Error;
use workcell_engine::EngineConfigError;

/// Why a Workcell config was refused.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// The text is not valid YAML of the right shape. This covers unknown fields, unknown
    /// harnesses, permission kinds and actions, and a secret with no source or two sources.
    #[error("workcell.yaml is not valid: {message}")]
    Yaml {
        /// The parser's message, without a source snippet.
        message: String,
        /// Line of the problem, when known.
        line: Option<u64>,
        /// Column of the problem, when known.
        column: Option<u64>,
    },

    /// A mapping key appears twice. The last one never wins.
    #[error("duplicate key {}", .key.as_deref().unwrap_or("(unnamed)"))]
    DuplicateKey {
        /// The repeated key, when it can be shown as text.
        key: Option<String>,
    },

    /// `version` is not the one this crate reads.
    #[error("config version {found} is not supported (expected {expected})")]
    UnsupportedVersion {
        /// The version found.
        found: u32,
        /// The version this crate reads.
        expected: u32,
    },

    /// An agent name is empty or has characters outside `[A-Za-z0-9_-]`.
    #[error("agent name `{name}` is not valid: use letters, digits, `-` and `_`")]
    InvalidAgentName {
        /// The name.
        name: String,
    },

    /// A secret name is empty or has characters outside `[A-Za-z0-9_-]`.
    #[error("secret name `{name}` is not valid: use letters, digits, `-` and `_`")]
    InvalidSecretName {
        /// The name.
        name: String,
    },

    /// A harness entry's `command` is empty.
    #[error("harness `{harness}` has an empty command")]
    EmptyCommand {
        /// The harness name.
        harness: String,
    },

    /// A harness entry's `env` entry is not a valid environment variable name.
    #[error("harness `{harness}` lists `{env}` in env, which is not a valid variable name")]
    InvalidEnvName {
        /// The harness name.
        harness: String,
        /// The offending entry.
        env: String,
    },

    /// A harness entry's `env` lists a variable the generator sets itself.
    #[error("harness `{harness}` lists `{env}` in env, which is reserved")]
    ReservedEnv {
        /// The harness name.
        harness: String,
        /// The reserved name.
        env: String,
    },

    /// A harness entry's `env` lists the variable a secret reads from, which would carry the secret
    /// into the sandbox (docs/adr/0003-no-secrets-in-the-sandbox.md).
    #[error("harness `{harness}` passes through the variable that secret `{secret}` reads from")]
    SecretEnvPassedThrough {
        /// The harness name.
        harness: String,
        /// The secret name.
        secret: String,
    },

    /// A secret's `env:` source is not a valid variable name.
    #[error("secret `{secret}` has an env source that is not a valid variable name")]
    InvalidSecretEnvName {
        /// The secret name.
        secret: String,
    },

    /// A secret's `file:` source is empty.
    #[error("secret `{secret}` has an empty file source")]
    EmptySecretFile {
        /// The secret name.
        secret: String,
    },
}

/// Why the output files could not be generated.
#[derive(Debug, Error)]
pub enum GenerateError {
    /// A JSON document could not be built or parsed.
    #[error("could not build generated JSON: {0}")]
    Json(#[from] serde_json::Error),

    /// The engine config could not be rendered.
    #[error("could not render the engine config: {0}")]
    Engine(#[from] EngineConfigError),
}

/// Why the output tree could not be written.
#[derive(Debug, Error)]
pub enum WriteError {
    /// A generated path is absolute, empty or climbs out of the output directory.
    #[error("refusing to write outside the output directory: `{path}`")]
    UnsafePath {
        /// The offending relative path.
        path: String,
    },

    /// A directory or file could not be written.
    #[error("could not write `{}`: {source}", .path.display())]
    Io {
        /// The path being written.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
}
