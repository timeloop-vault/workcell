//! Typed errors for loading, generating and writing config.
//!
//! No message prints a secret's source (its file path or environment variable name). Errors about
//! a secret name only the secret.

use std::path::PathBuf;

use thiserror::Error;
use workcell_engine::EngineConfigError;

use crate::endpoints::EndpointsError;
use crate::forge_api::ForgeApiSectionError;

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

    /// An agent's `git_identity` is not usable.
    #[error("agents.{agent}.git_identity is not valid: {problem}")]
    GitIdentity {
        /// The agent name.
        agent: String,
        /// What is wrong with it.
        problem: GitIdentityError,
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

    /// `sessions_root` is not an absolute path.
    #[error("sessions_root must be an absolute path")]
    RelativeSessionsRoot,

    /// `workspace` is not an absolute path.
    #[error("workspace must be an absolute path")]
    RelativeWorkspace,

    /// `command_timeout_seconds` is 0.
    #[error("command_timeout_seconds must be greater than zero")]
    ZeroCommandTimeout,

    /// `http_timeout_seconds` is 0.
    #[error("http_timeout_seconds must be greater than zero")]
    ZeroHttpTimeout,

    /// The `forge` section has neither `git` nor `api`.
    #[error("forge needs git, api or both")]
    EmptyForge,

    /// `harness_user.uid` or `harness_user.gid` is outside `1..=65535` (0 would be root).
    #[error("harness_user.{field} must be between 1 and 65535 (the harness is never root)")]
    InvalidHarnessUser {
        /// `uid` or `gid`.
        field: &'static str,
    },

    /// An engine-side check of the `harness_user` section failed with a rule this crate has no
    /// message of its own for. Not expected: the engine's check only reports the range.
    #[error("harness_user is not valid: {0}")]
    EngineRule(EngineConfigError),

    /// A `command` is a relative path with a separator, which the engine refuses.
    #[error(
        "{field} `{value}` must be a bare program name or an absolute path: a relative path is \
         resolved in a directory that sandboxed code can write"
    )]
    RelativeCommand {
        /// `sandbox.command` or `harnesses.<harness>.command`.
        field: String,
        /// The configured command.
        value: String,
    },

    /// `sandbox.command` is empty.
    #[error("sandbox.command is empty")]
    EmptySandboxCommand,

    /// A `sandbox.deny_read` entry is not an absolute path.
    #[error("sandbox.deny_read entry `{path}` is not an absolute path")]
    RelativeDenyRead {
        /// The offending entry.
        path: String,
    },

    /// A `command_allowed_domains` entry is empty.
    #[error("command_allowed_domains has an empty entry")]
    EmptyCommandAllowedDomain,

    /// `command_allowed_domains` is not empty although `sandbox.kind` is `none`: only srt
    /// restricts the network.
    #[error("command_allowed_domains is not allowed with sandbox kind none")]
    CommandAllowedDomainsWithoutSandbox,

    /// A `sandbox.allowed_domains` entry is empty.
    #[error("sandbox.allowed_domains has an empty entry")]
    EmptyAllowedDomain,

    /// An allow-list entry is refused by [`workcell_engine::is_loopback_entry`].
    #[error(
        "{list} entry `{entry}` is not allowed: it names this host itself, or is not a plain host \
         name or address (a numeric address is a full dotted quad without leading zeros; no `%`, \
         spaces, control or non-ASCII characters); loopback listeners are configured through the \
         gateway and forge sections, not by hand"
    )]
    LoopbackDomain {
        /// `sandbox.allowed_domains` or `command_allowed_domains`.
        list: &'static str,
        /// The offending entry.
        entry: String,
    },

    /// `sandbox` has `kind: none` together with a key that only applies to srt.
    #[error("sandbox.{key} is not allowed with kind none")]
    SandboxNoneWithOption {
        /// The key.
        key: &'static str,
    },

    /// `model_proxy.url` is not usable. The URL is not printed, as it could carry credentials.
    #[error("model_proxy.url is not valid: {0}")]
    ModelProxyUrl(#[from] ModelProxyUrlError),

    /// `model_proxy.gateway` is not usable.
    #[error("model_proxy.gateway is not valid: {0}")]
    Gateway(#[from] GatewayError),

    /// `forge.git` is not usable.
    #[error("forge.git is not valid: {0}")]
    Forge(#[from] ForgeError),

    /// `forge.api` is not usable.
    #[error("forge.api is not valid: {0}")]
    ForgeApi(#[from] ForgeApiSectionError),

    /// The `endpoints` map is not usable. The message names the endpoint.
    #[error(transparent)]
    Endpoints(#[from] EndpointsError),
}

/// Why a `git_identity` section was refused. None of these messages quotes the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum GitIdentityError {
    /// `name` or `email` is empty or only spaces.
    #[error("{field} must not be empty")]
    Empty {
        /// `name` or `email`.
        field: &'static str,
    },
    /// `name` or `email` has a control character or a line break (also U+2028/U+2029).
    #[error("{field} may not contain control characters or line breaks")]
    ControlChar {
        /// `name` or `email`.
        field: &'static str,
    },
    /// `name` has `<` or `>`.
    #[error("name may not contain `<` or `>`")]
    NameAngleBracket,
    /// `email` is not `local@domain`, or has whitespace, `<` or `>`.
    #[error(
        "email must have exactly one `@` with text on both sides, and no whitespace, `<` or `>`"
    )]
    EmailShape,
}

/// Why a `forge.git` section was refused. None of these messages quotes a URL or a secret's
/// source.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ForgeError {
    /// There is no `model_proxy.gateway`, so no agentgateway config is generated.
    #[error("forge.git needs model_proxy.gateway: the route is served by the generated gateway")]
    NeedsGateway,
    /// `port` is 0.
    #[error("port must be between 1 and 65535")]
    PortRange,
    /// `port` is the model port, the egress port or a port the gateway keeps for itself.
    #[error(
        "port must not be the model_proxy.url port, the egress port, 15020 or 15021; the gateway \
         keeps the last two for stats and readiness"
    )]
    PortClash,
    /// `upstream` does not start with `https://`.
    #[error("upstream must use https")]
    UpstreamNotHttps,
    /// `upstream` is not a usable URL.
    #[error("upstream is not valid: {0}")]
    Upstream(ModelProxyUrlError),
    /// `upstream` has a path.
    #[error("upstream must have no path")]
    UpstreamHasPath,
    /// `upstream` has a port outside 1-65535.
    #[error("upstream port must be between 1 and 65535")]
    UpstreamPortRange,
    /// `repository` is not a plain repository path. The value is not printed.
    #[error(
        "repository must be a path such as owner/name: segments of letters, digits, `.`, `_` and \
         `-`, no leading or trailing slash, no empty, `.` or `..` segment, and no `.git` suffix"
    )]
    RepositoryInvalid,
    /// `secret` names no entry in `secrets`.
    #[error("secret `{secret}` is not defined in secrets")]
    UnknownSecret {
        /// The secret name.
        secret: String,
    },
    /// The secret has a `file` source that is not an absolute path. The path is not printed.
    #[error(
        "secret `{secret}` is used by the gateway, so its file source must be an absolute path"
    )]
    RelativeSecretFile {
        /// The secret name.
        secret: String,
    },
    /// The secret has a `file` source with a control character (or U+2028/U+2029) in the path.
    #[error(
        "secret `{secret}` is used by the gateway, so its file path may not contain control characters"
    )]
    SecretFileControlChar {
        /// The secret name.
        secret: String,
    },
    /// `launch` with a secret from an environment variable: serve starts the gateway with a
    /// cleared environment, so it would never see the variable.
    #[error(
        "with `launch`, the forge secret must be a file: serve starts the gateway with a clean \
         environment, so an `env` source would never reach it"
    )]
    LaunchNeedsFileSecret,
}

/// Why a `model_proxy.gateway` section was refused. None of these messages quotes a URL or a
/// secret's source.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GatewayError {
    /// `model_proxy.url` is not `http`; the hop to the gateway is loopback inside the container.
    #[error("model_proxy.url must use http when a gateway is configured")]
    UrlNotHttp,
    /// `model_proxy.url` has no port; it is the gateway's listen port.
    #[error("model_proxy.url needs an explicit port when a gateway is configured")]
    UrlPortMissing,
    /// `model_proxy.url` has a port outside 1-65535.
    #[error("model_proxy.url port must be between 1 and 65535")]
    UrlPortRange,
    /// `model_proxy.url` uses a port the gateway keeps for its own stats or readiness listener.
    #[error(
        "model_proxy.url port must not be 15020 or 15021; the gateway keeps them for stats and \
         readiness"
    )]
    UrlPortReserved,
    /// `model_proxy.url` has a path.
    #[error("model_proxy.url must have no path when a gateway is configured")]
    UrlHasPath,
    /// `secret` names no entry in `secrets`.
    #[error("secret `{secret}` is not defined in secrets")]
    UnknownSecret {
        /// The secret name.
        secret: String,
    },
    /// The gateway's secret has a `file` source that is not an absolute path. The path is not
    /// printed.
    #[error(
        "secret `{secret}` is used by the gateway, so its file source must be an absolute path"
    )]
    RelativeSecretFile {
        /// The secret name.
        secret: String,
    },
    /// `upstream` is not a usable URL.
    #[error("upstream is not valid: {0}")]
    Upstream(ModelProxyUrlError),
    /// The gateway's secret has a `file` source with a control character (or U+2028/U+2029) in
    /// the path. The path is not printed.
    #[error(
        "secret `{secret}` is used by the gateway, so its file path may not contain control characters"
    )]
    SecretFileControlChar {
        /// The secret name.
        secret: String,
    },
    /// `upstream` contains a control character (or U+2028/U+2029). The value is not printed.
    #[error("upstream may not contain control characters")]
    UpstreamControlChar,
    /// `auth: subscription` with the `openai-compatible` provider.
    #[error(
        "auth: subscription is the Anthropic subscription token mode and cannot be used with \
         provider openai-compatible"
    )]
    SubscriptionNeedsAnthropic,
    /// The `openai-compatible` provider without `upstream`.
    #[error("provider openai-compatible needs an upstream; it has no default server")]
    OpenAiCompatibleNeedsUpstream,
    /// The `openai-compatible` provider without `model`.
    #[error("provider openai-compatible needs a model")]
    OpenAiCompatibleNeedsModel,
    /// `model` is empty, or has whitespace or control characters. The value is not printed.
    #[error("model must not be empty or contain whitespace or control characters")]
    ModelInvalid,
    /// `launch.command` or `launch.config` is not an absolute path. The path is not printed.
    #[error("launch.{field} must be an absolute path")]
    LaunchPathNotAbsolute {
        /// `command` or `config`.
        field: &'static str,
    },
    /// `launch.command` or `launch.config` has a control character (or U+2028/U+2029).
    #[error("launch.{field} may not contain control characters")]
    LaunchControlChar {
        /// `command` or `config`.
        field: &'static str,
    },
    /// `launch.user.uid` or `launch.user.gid` is outside `1..=65535` (0 would be root).
    #[error("launch.user.{field} must be between 1 and 65535 (the gateway is never root)")]
    LaunchUserRange {
        /// `uid` or `gid`.
        field: &'static str,
    },
    /// `model` with the `anthropic` provider, where nothing uses it.
    #[error("model is only used with provider openai-compatible")]
    ModelNeedsOpenAiCompatible,
    /// `launch` with a secret from an environment variable: serve starts the gateway with a
    /// cleared environment, so it would never see the variable.
    #[error(
        "with `launch`, the gateway secret must be a file: serve starts the gateway with a clean \
         environment, so an `env` source would never reach it"
    )]
    LaunchNeedsFileSecret,
    /// `egress.port` is 0.
    #[error("egress.port must be between 1 and 65535")]
    EgressPortRange,
    /// `egress.port` is the model port or a port the gateway keeps for itself.
    #[error(
        "egress.port must not be the model_proxy.url port, 15020 or 15021; the gateway keeps the \
         last two for stats and readiness"
    )]
    EgressPortClash,
    /// `egress.hosts` is empty.
    #[error("egress.hosts must list at least one host")]
    EgressHostsEmpty,
    /// An `egress.hosts` entry is not a plain hostname. The value is not printed.
    #[error(
        "egress.hosts entry {index} is not a plain hostname (no scheme, port, path, wildcard or \
         trailing dot)"
    )]
    EgressHostInvalid {
        /// The position of the entry, from 0.
        index: usize,
    },
}

/// Why a model proxy URL was refused. None of these messages quotes the URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ModelProxyUrlError {
    /// The URL does not start with `http://` or `https://`.
    #[error("the scheme must be http or https")]
    Scheme,
    /// The authority holds user information (`user@host`).
    #[error("user information is not allowed")]
    UserInfo,
    /// The host is empty.
    #[error("the host is empty")]
    EmptyHost,
    /// The host is in bracket (IPv6) form.
    #[error("bracketed IPv6 hosts are not supported")]
    Ipv6,
    /// The host has a character other than letters, digits, `.` and `-`, or a label that is
    /// empty, longer than 63 characters, or starts or ends with `-`.
    #[error("the host is not a valid domain name")]
    BadHost,
    /// The host ends with a dot.
    #[error("a trailing dot on the host is not allowed")]
    TrailingDot,
    /// The URL has a query (`?`) or a fragment (`#`).
    #[error("a query or fragment is not allowed")]
    QueryOrFragment,
    /// The port is empty or not all digits.
    #[error("the port is not a number")]
    BadPort,
    /// Under srt the host has a single label (such as `localhost`).
    #[error(
        "with the srt sandbox the host must be a domain name with at least two labels, \
         such as model-proxy.example.com"
    )]
    SingleLabelUnderSrt,
    /// Under srt the host is an IPv4 address literal.
    #[error(
        "with the srt sandbox the host must be a domain name, not an IPv4 address, \
         because srt's proxy bypass would skip the proxy"
    )]
    Ipv4UnderSrt,
    /// Under srt the host is a loopback name or address
    /// (see [`workcell_engine::is_loopback_entry`]).
    #[error(
        "with the srt sandbox the host must not be a loopback name or address: it must be a name \
         that the container maps to 127.0.0.1"
    )]
    LoopbackUnderSrt,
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

    /// Claude Code was selected with a gateway provider it cannot use.
    #[error(
        "Claude Code speaks the Anthropic API and cannot use gateway provider openai-compatible"
    )]
    ClaudeCodeNeedsAnthropic,

    /// The model proxy URL is not usable (a config built without [`crate::load`]).
    #[error("model_proxy.url is not valid: {0}")]
    ModelProxyUrl(#[from] ModelProxyUrlError),

    /// The gateway section is not usable (a config built without [`crate::load`]).
    #[error("model_proxy.gateway is not valid: {0}")]
    Gateway(#[from] GatewayError),

    /// The forge section is not usable (a config built without [`crate::load`]).
    #[error("forge.git is not valid: {0}")]
    Forge(#[from] ForgeError),

    /// The forge API section is not usable (a config built without [`crate::load`]).
    #[error("forge.api is not valid: {0}")]
    ForgeApi(#[from] ForgeApiSectionError),

    /// The `endpoints` map is not usable (a config built without [`crate::load`]).
    #[error(transparent)]
    Endpoints(#[from] EndpointsError),

    /// The agentgateway config could not be serialised.
    #[error("could not build the agentgateway config: {0}")]
    GatewayYaml(#[from] serde_saphyr::ser::Error),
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
