//! The engine config file: which agents exist, how each harness is launched and each agent's
//! permission ceiling (docs/adr/0004-generic-config-and-generator.md leaves the format open;
//! docs/adr/0013-harness-permission-policy.md defines the ceiling;
//! docs/adr/0016-workcell-config-and-generator.md records this file).
//!
//! The file is JSON. The generator in `workcell-config` writes it and the engine loads it with
//! [`EngineConfig::from_json`]. Every field is required and unknown fields are refused. Secrets
//! never appear here; `env_fixed` values must not be secret.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::acp::{
    AgentDefinition, AgentTable, ClaudeCode, LaunchSpec, OPENCODE_CONFIG_ENV, Opencode,
    PLACEHOLDER_CREDENTIAL, is_credential_name, is_engine_owned_name, is_proxy_name,
};
use crate::command::COMMAND_SESSION_NAME;
use crate::model::{PermissionAction, PermissionKind};

/// The only engine config version this engine reads.
pub const ENGINE_CONFIG_VERSION: u32 = 1;

/// The time limit of a command step that names none, when `command_timeout_seconds` is not set.
pub const DEFAULT_COMMAND_TIMEOUT_SECONDS: u64 = 600;

/// The harness an agent runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessKind {
    /// Claude Code through the `claude-agent-acp` adapter.
    ClaudeCode,
    /// opencode in `acp` mode.
    Opencode,
}

/// One agent: its launch and its permission ceiling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    /// The harness that runs this agent.
    pub harness: HarnessKind,
    /// The command to run.
    pub command: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Names of variables copied from the engine's own environment.
    pub env_passthrough: Vec<String>,
    /// Fixed, non-secret environment pairs.
    pub env_fixed: BTreeMap<String, String>,
    /// The permission ceiling. A kind not listed is denied.
    pub permissions: BTreeMap<PermissionKind, PermissionAction>,
}

/// How the engine wraps a harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SandboxConfig {
    /// No sandbox. An explicit opt-out for Windows development and tests only. A struct variant
    /// so that `deny_unknown_fields` refuses extra keys next to `"kind":"none"`.
    None {},
    /// Wrap the harness in srt (`@anthropic-ai/sandbox-runtime`).
    Srt {
        /// The srt command to run.
        command: String,
        /// Whether srt runs with its weaker nested sandbox.
        weaker_nested: bool,
        /// Domains the sandbox may reach through srt's proxy. No loopback entries
        /// (see [`is_loopback_entry`]).
        allowed_domains: Vec<String>,
        /// Paths the sandbox may not read, such as where the proxies' secret files are mounted.
        deny_read: Vec<String>,
        /// The model listener is on 127.0.0.1 at this port, and agent steps may reach it.
        /// Optional; the key is absent when not set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_loopback_port: Option<u16>,
    },
}

/// A path that cannot be listed in `deny_read`, because it is not valid UTF-8.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("{} is not valid UTF-8, so it cannot be hidden from the sandbox", .0.display())]
pub struct NonUtf8DenyPath(pub PathBuf);

impl SandboxConfig {
    /// Under srt, adds the API token file to the paths a harness may not read, so that it cannot
    /// read the token even as the same user as `serve`. `absolute` and `canonical` are the two
    /// forms of its path. Both are listed when they differ, because the file may be a symlink and
    /// whether srt follows one in a denied path is not verified. Without a sandbox there is
    /// nothing to add to.
    ///
    /// # Errors
    ///
    /// [`NonUtf8DenyPath`] for a path that is not UTF-8: it cannot be listed and is never
    /// skipped.
    pub fn deny_token_file(
        &mut self,
        absolute: &Path,
        canonical: &Path,
    ) -> Result<(), NonUtf8DenyPath> {
        let Self::Srt { deny_read, .. } = self else {
            return Ok(());
        };
        for path in [absolute, canonical] {
            let Some(entry) = path.to_str() else {
                return Err(NonUtf8DenyPath(path.to_owned()));
            };
            if !deny_read.iter().any(|listed| listed == entry) {
                deny_read.push(entry.to_owned());
            }
        }
        Ok(())
    }

    /// The kind name as it appears in config and events: `none` or `srt`.
    #[must_use]
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::None {} => "none",
            Self::Srt { .. } => "srt",
        }
    }
}

/// What the ACP executor needs to launch a harness: where session directories live and how the
/// harness is wrapped. There is no default; a caller states the sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessEnvironment {
    /// Absolute path under which one session directory per run and agent is created.
    pub sessions_root: PathBuf,
    /// How harnesses are wrapped.
    pub sandbox: SandboxConfig,
    /// The identity harnesses run as, when it differs from the engine's. `None`: the engine's own.
    pub harness_user: Option<HarnessUser>,
}

/// The uid and gid the harness runs as, when it runs under a different identity from the
/// engine. Both are in `1..=65535`: the harness is never root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessUser {
    /// The numeric user id.
    pub uid: u32,
    /// The numeric group id.
    pub gid: u32,
}

impl HarnessUser {
    /// Check that `uid` and `gid` are each in `1..=65535`.
    ///
    /// # Errors
    ///
    /// Returns [`EngineConfigError::InvalidHarnessUser`] when `uid` or `gid` is outside the range.
    pub fn validate(&self) -> Result<(), EngineConfigError> {
        for (field, value) in [("uid", self.uid), ("gid", self.gid)] {
            if !(1..=65535).contains(&value) {
                return Err(EngineConfigError::InvalidHarnessUser { field });
            }
        }
        Ok(())
    }
}

/// How `workcell serve` starts agentgateway, the in-container model proxy. Present only when the
/// deployment wants serve to run the gateway itself. The gateway's provider key is not here:
/// the staged `config` file references it, and serve gives the gateway its session key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayConfig {
    /// Absolute path of the agentgateway binary.
    pub command: String,
    /// Absolute path of the generated agentgateway config, staged by the deployment.
    pub config: String,
    /// The identity the gateway runs as. Optional; the key is absent when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<HarnessUser>,
    /// The model proxy host name harnesses use; serve checks it resolves to loopback only.
    pub proxy_host: String,
    /// The port the gateway listens on.
    pub proxy_port: u16,
    /// The gateway's readiness endpoint, a `127.0.0.1:port` address.
    pub readiness: String,
}

impl GatewayConfig {
    /// The readiness address as a socket address. Always loopback once the config is validated.
    ///
    /// # Errors
    ///
    /// Returns [`EngineConfigError::GatewayReadiness`] when `readiness` is not a loopback IPv4
    /// socket address with a non-zero port.
    pub fn readiness_addr(&self) -> Result<SocketAddr, EngineConfigError> {
        match self.readiness.parse::<SocketAddr>() {
            Ok(addr) if addr.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST) && addr.port() != 0 => {
                Ok(addr)
            }
            _ => Err(EngineConfigError::GatewayReadiness),
        }
    }

    fn validate(&self) -> Result<(), EngineConfigError> {
        for (field, path) in [("command", &self.command), ("config", &self.config)] {
            if !is_absolute(path) {
                return Err(EngineConfigError::GatewayPathNotAbsolute { field });
            }
        }
        if let Some(user) = &self.user {
            user.validate().map_err(|err| match err {
                EngineConfigError::InvalidHarnessUser { field } => {
                    EngineConfigError::InvalidGatewayUser { field }
                }
                other => other,
            })?;
        }
        if self.proxy_host.is_empty() {
            return Err(EngineConfigError::GatewayProxyHostEmpty);
        }
        if self.proxy_port == 0 {
            return Err(EngineConfigError::GatewayProxyPortZero);
        }
        self.readiness_addr()?;
        Ok(())
    }
}

/// The forge git route: the gateway's loopback listener for git smart HTTP
/// (docs/adr/0037, D3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitRouteConfig {
    /// The name steps use for the route; it resolves to loopback in the container. A domain name
    /// with at least two labels, and not itself a loopback entry (see [`is_loopback_entry`]).
    pub host: String,
    /// The port the route listens on.
    pub port: u16,
}

impl GitRouteConfig {
    fn validate(&self) -> Result<(), EngineConfigError> {
        if self.port == 0 {
            return Err(EngineConfigError::GitRoutePortZero);
        }
        if !is_multi_label_name(&self.host) || is_loopback_entry(&self.host) {
            return Err(EngineConfigError::GitRouteHost);
        }
        Ok(())
    }
}

/// Two or more dot-separated labels of letters, digits and `-` (1 to 63 characters, no edge
/// `-`), at most 253 characters, whose last label is not all digits (so not an IPv4 literal).
fn is_multi_label_name(host: &str) -> bool {
    let label_ok = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    host.len() <= 253
        && host.contains('.')
        && host.split('.').all(label_ok)
        && !host
            .rsplit('.')
            .next()
            .is_some_and(|last| last.chars().all(|c| c.is_ascii_digit()))
}

/// The whole engine config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineConfig {
    /// The file format version; must be [`ENGINE_CONFIG_VERSION`].
    pub version: u32,
    /// Absolute path under which the engine creates one session directory per run and agent.
    pub sessions_root: String,
    /// How harnesses are wrapped.
    pub sandbox: SandboxConfig,
    /// The identity the harness runs as. Optional; the key is absent when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_user: Option<HarnessUser>,
    /// How serve starts agentgateway. Optional; the key is absent when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<GatewayConfig>,
    /// The forge git route. Optional; the key is absent when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_route: Option<GitRouteConfig>,
    /// Absolute path of the directory the run works in. Optional; the key is absent when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The time limit of a command step that names none, in seconds, above zero. Optional; the
    /// key is absent when not set, and the limit is then [`DEFAULT_COMMAND_TIMEOUT_SECONDS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_timeout_seconds: Option<u64>,
    /// Hosts command steps may reach under srt. Optional; the key is absent when empty, and
    /// command steps then have no network. Agent steps use `sandbox.allowed_domains`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command_allowed_domains: Vec<String>,
    /// Agent name to its config.
    pub agents: BTreeMap<String, AgentConfig>,
}

/// Why an engine config could not be loaded or written.
#[derive(Debug, Error)]
pub enum EngineConfigError {
    /// The text is not valid JSON of the right shape (includes unknown fields and values).
    #[error("engine config is not valid: {0}")]
    Json(#[from] serde_json::Error),

    /// The file declares a version this engine does not read.
    #[error("engine config version {found} is not supported (expected {ENGINE_CONFIG_VERSION})")]
    UnsupportedVersion {
        /// The version found in the file.
        found: u32,
    },

    /// An opencode agent has no ask-everything config (missing, or not a JSON object), so it
    /// would not ask. The value is never printed.
    #[error(
        "agent `{agent}` runs opencode but `{OPENCODE_CONFIG_ENV}` in env_fixed is missing or not a JSON object"
    )]
    OpencodeWithoutAskConfig {
        /// The agent name.
        agent: String,
    },

    /// `sessions_root` is not an absolute path.
    #[error("sessions_root must be an absolute path")]
    RelativeSessionsRoot,

    /// `workspace` is not an absolute path.
    #[error("workspace must be an absolute path")]
    RelativeWorkspace,

    /// `workspace` is `sessions_root`, inside it or around it, so steps could write session
    /// files.
    #[error("workspace and sessions_root must be separate: neither may be or contain the other")]
    WorkspaceOverlapsSessionsRoot,

    /// `command_timeout_seconds` is 0.
    #[error("command_timeout_seconds must be greater than zero")]
    ZeroCommandTimeout,

    /// `sandbox.model_loopback_port` is 0.
    #[error("sandbox.model_loopback_port must not be 0")]
    ZeroModelLoopbackPort,

    /// `git_route.port` is 0.
    #[error("git_route.port must not be 0")]
    GitRoutePortZero,

    /// `git_route.host` is not a domain name with two or more labels, or is a loopback entry.
    #[error(
        "git_route.host must be a domain name with at least two labels that is not itself a \
         loopback address"
    )]
    GitRouteHost,

    /// `git_route.port` is also the port of another loopback listener.
    #[error("git_route.port must differ from {field}")]
    GitRoutePortClash {
        /// `sandbox.model_loopback_port`, `gateway.proxy_port` or `gateway.readiness`.
        field: &'static str,
    },

    /// An allow-list entry is refused by [`is_loopback_entry`].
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

    /// An agent has the name of the command steps' session directory.
    #[error("the agent name `{agent}` is reserved for command steps")]
    ReservedAgentName {
        /// The agent name.
        agent: String,
    },

    /// `harness_user.uid` or `harness_user.gid` is outside `1..=65535` (0 would be root).
    #[error("harness_user.{field} must be between 1 and 65535 (the harness is never root)")]
    InvalidHarnessUser {
        /// `uid` or `gid`.
        field: &'static str,
    },

    /// `harness_user` is set but this host is not Unix, so the harness cannot run under another
    /// uid. Only [`EngineConfig::validate_for_host`] reports it; `validate` does not, so a Linux
    /// config can still be generated and read elsewhere.
    #[error("harness_user is set, but running the harness as another user needs a Unix host")]
    HarnessUserNeedsUnix,

    /// `gateway.command` or `gateway.config` is not an absolute path.
    #[error("gateway.{field} must be an absolute path")]
    GatewayPathNotAbsolute {
        /// `command` or `config`.
        field: &'static str,
    },

    /// `sandbox.command` or an agent's `command` is empty.
    #[error("{field} is empty")]
    EmptyCommand {
        /// `sandbox.command` or `agents.<name>.command`.
        field: String,
    },

    /// `sandbox.command` or an agent's `command` is a relative path with a separator
    /// ([`is_bare_or_absolute_command`]).
    #[error(
        "{field} `{value}` must be a bare program name or an absolute path: a relative path is \
         resolved in a directory that sandboxed code can write"
    )]
    RelativeCommand {
        /// `sandbox.command` or `agents.<name>.command`.
        field: String,
        /// The configured command.
        value: String,
    },

    /// `gateway.user.uid` or `gateway.user.gid` is outside `1..=65535` (0 would be root).
    #[error("gateway.user.{field} must be between 1 and 65535 (the gateway is never root)")]
    InvalidGatewayUser {
        /// `uid` or `gid`.
        field: &'static str,
    },

    /// `gateway.proxy_host` is empty.
    #[error("gateway.proxy_host must not be empty")]
    GatewayProxyHostEmpty,

    /// `gateway.proxy_port` is 0.
    #[error("gateway.proxy_port must not be 0")]
    GatewayProxyPortZero,

    /// `gateway.readiness` is not a `127.0.0.1:port` address.
    #[error("gateway.readiness must be an address on 127.0.0.1 with a non-zero port")]
    GatewayReadiness,

    /// `gateway.user` is set but this host is not Unix. Only
    /// [`EngineConfig::validate_for_host`] reports it.
    #[error("gateway.user is set, but running the gateway as another user needs a Unix host")]
    GatewayUserNeedsUnix,

    /// An agent passes a credential-named variable through from the engine's environment.
    #[error("agent `{agent}` passes through `{name}`, which is a credential name")]
    CredentialPassthrough {
        /// The agent name.
        agent: String,
        /// The variable name (never its value).
        name: String,
    },

    /// An agent sets a credential-named variable to something other than the placeholder.
    #[error(
        "agent `{agent}` sets `{name}`, a credential name, to a value other than the placeholder"
    )]
    CredentialNotPlaceholder {
        /// The agent name.
        agent: String,
        /// The variable name (never its value).
        name: String,
    },

    /// An agent uses a variable the engine owns (it sets it to a session path).
    #[error("agent `{agent}` uses `{name}`, which the engine owns")]
    EngineOwnedEnv {
        /// The agent name.
        agent: String,
        /// The variable name.
        name: String,
    },

    /// An agent uses a proxy variable that srt sets.
    #[error("agent `{agent}` uses `{name}`, a proxy variable that srt sets")]
    ProxyEnv {
        /// The agent name.
        agent: String,
        /// The variable name.
        name: String,
    },
}

fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || std::path::Path::new(path).is_absolute()
}

/// Whether `command` is a bare program name (not empty, no path separator and no drive prefix) or
/// an absolute path. The other forms are refused: the engine starts srt, and srt its harness, in a
/// directory that sandboxed code can write, so a relative path could name a planted file.
#[must_use]
pub fn is_bare_or_absolute_command(command: &str) -> bool {
    is_absolute(command)
        || !(command.is_empty()
            || command.chars().any(std::path::is_separator)
            || Path::new(command)
                .components()
                .any(|part| matches!(part, Component::Prefix(_))))
}

/// Refuse a `command` that [`is_bare_or_absolute_command`] does not accept.
fn check_command(field: String, command: &str) -> Result<(), EngineConfigError> {
    if command.is_empty() {
        return Err(EngineConfigError::EmptyCommand { field });
    }
    if is_bare_or_absolute_command(command) {
        return Ok(());
    }
    Err(EngineConfigError::RelativeCommand {
        field,
        value: command.to_owned(),
    })
}

/// Whether an allow-list entry, `host` or `host:port` with optional `[...]` brackets, is refused
/// because it names this host itself or could be read so. These are refused:
///
/// - `localhost` or a name under it, with any number of trailing dots;
/// - an address in 127.0.0.0/8, 0.0.0.0, `::1`, `::`, or an IPv4-mapped form of those;
/// - a host made only of numbers (decimal or `0x` hex) that is not a full dotted quad without
///   leading zeros: URL host parsing reads `127.1`, `0x7f000001` and `0x7f.1` as IPv4
///   addresses, and srt's proxy may take them as loopback;
/// - a `*.` wildcard whose other labels are all such numbers, such as `*.0.0.1`;
/// - an entry with `%`, whitespace, a control character or a non-ASCII character, which some
///   resolvers or URL parsers map to loopback.
#[must_use]
pub fn is_loopback_entry(entry: &str) -> bool {
    // `is_ascii_graphic` leaves out whitespace, control and non-ASCII characters.
    if entry.chars().any(|c| c == '%' || !c.is_ascii_graphic()) {
        return true;
    }
    let host = match entry.strip_prefix('[') {
        Some(rest) => rest.split_once(']').map_or(rest, |(host, _)| host),
        // More than one colon without brackets is an IPv6 address, not `host:port`.
        None => match entry.split_once(':') {
            Some((host, port)) if !port.contains(':') => host,
            _ => entry,
        },
    };
    let refused_v4 = |ip: Ipv4Addr| ip.is_loopback() || ip.is_unspecified();
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(ip) => refused_v4(ip),
            IpAddr::V6(ip) => {
                ip.is_loopback()
                    || ip.is_unspecified()
                    || ip.to_ipv4_mapped().is_some_and(refused_v4)
            }
        };
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    // A number as URL host parsing reads it: decimal digits, or `0x` and hex digits (none is
    // zero). An empty label counts, so that a run of digits and dots stays refused.
    let numeric = |label: &str| match label.strip_prefix("0x") {
        Some(hex) => hex.chars().all(|c| c.is_ascii_hexdigit()),
        None => label.chars().all(|c| c.is_ascii_digit()),
    };
    let labels = name.strip_prefix("*.").unwrap_or(&name);
    if !host.is_empty() && labels.split('.').all(numeric) {
        return true;
    }
    name == "localhost" || name.ends_with(".localhost")
}

/// Refuse the first loopback entry of the allow-list `list`.
fn check_no_loopback(list: &'static str, entries: &[String]) -> Result<(), EngineConfigError> {
    match entries.iter().find(|entry| is_loopback_entry(entry)) {
        Some(entry) => Err(EngineConfigError::LoopbackDomain {
            list,
            entry: entry.clone(),
        }),
        None => Ok(()),
    }
}

/// Whether one absolute path is the other or lies inside it. Compared as text: `.` and `..` are
/// resolved, the file system is not looked at, so symlinks are not followed. A caller that must
/// see through a symlink passes canonicalised paths as well.
#[must_use]
pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    let (a, b) = (normalised(a), normalised(b));
    a.starts_with(&b) || b.starts_with(&a)
}

pub(crate) fn normalised(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            // At the root there is nothing to remove, as in the file system.
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

impl EngineConfig {
    /// Parse and validate an engine config.
    ///
    /// # Errors
    ///
    /// Returns an [`EngineConfigError`] when the text is not valid JSON for an engine config or
    /// fails [`validate`](Self::validate).
    pub fn from_json(text: &str) -> Result<Self, EngineConfigError> {
        let config: Self = serde_json::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    /// Check the rules `from_json` applies. Errors name the agent and the variable name, never an
    /// environment value.
    ///
    /// # Errors
    ///
    /// Returns an [`EngineConfigError`] naming the first rule the config breaks.
    pub fn validate(&self) -> Result<(), EngineConfigError> {
        let config = self;
        if config.version != ENGINE_CONFIG_VERSION {
            return Err(EngineConfigError::UnsupportedVersion {
                found: config.version,
            });
        }
        if !is_absolute(&config.sessions_root) {
            return Err(EngineConfigError::RelativeSessionsRoot);
        }
        if let Some(user) = &config.harness_user {
            user.validate()?;
        }
        if let Some(gateway) = &config.gateway {
            gateway.validate()?;
        }
        if let Some(workspace) = config.workspace.as_deref() {
            if !is_absolute(workspace) {
                return Err(EngineConfigError::RelativeWorkspace);
            }
            if paths_overlap(Path::new(workspace), Path::new(&config.sessions_root)) {
                return Err(EngineConfigError::WorkspaceOverlapsSessionsRoot);
            }
        }
        if config.command_timeout_seconds == Some(0) {
            return Err(EngineConfigError::ZeroCommandTimeout);
        }
        if let SandboxConfig::Srt {
            command,
            allowed_domains,
            model_loopback_port,
            ..
        } = &config.sandbox
        {
            check_command("sandbox.command".to_owned(), command)?;
            if *model_loopback_port == Some(0) {
                return Err(EngineConfigError::ZeroModelLoopbackPort);
            }
            check_no_loopback("sandbox.allowed_domains", allowed_domains)?;
        }
        check_no_loopback("command_allowed_domains", &config.command_allowed_domains)?;
        config.check_git_route()?;
        for (name, agent) in &config.agents {
            // Ignoring case: on some file systems the two names are one directory.
            if name.eq_ignore_ascii_case(COMMAND_SESSION_NAME) {
                return Err(EngineConfigError::ReservedAgentName {
                    agent: name.clone(),
                });
            }
            check_command(format!("agents.{name}.command"), &agent.command)?;
            check_env(name, agent)?;
            let has_ask_config = agent.env_fixed.get(OPENCODE_CONFIG_ENV).is_some_and(|v| {
                matches!(
                    serde_json::from_str::<serde_json::Value>(v),
                    Ok(serde_json::Value::Object(_))
                )
            });
            if agent.harness == HarnessKind::Opencode && !has_ask_config {
                return Err(EngineConfigError::OpencodeWithoutAskConfig {
                    agent: name.clone(),
                });
            }
        }
        Ok(())
    }

    /// The rules of `git_route`, alone and against the other loopback ports.
    fn check_git_route(&self) -> Result<(), EngineConfigError> {
        let Some(route) = &self.git_route else {
            return Ok(());
        };
        route.validate()?;
        let model_port = match &self.sandbox {
            SandboxConfig::Srt {
                model_loopback_port,
                ..
            } => *model_loopback_port,
            SandboxConfig::None {} => None,
        };
        let others = [
            ("sandbox.model_loopback_port", model_port),
            (
                "gateway.proxy_port",
                self.gateway.as_ref().map(|gateway| gateway.proxy_port),
            ),
            (
                "gateway.readiness",
                // `validate` has already refused an address that does not parse.
                self.gateway
                    .as_ref()
                    .and_then(|gateway| gateway.readiness_addr().ok())
                    .map(|addr| addr.port()),
            ),
        ];
        match others
            .into_iter()
            .find(|(_, port)| *port == Some(route.port))
        {
            Some((field, _)) => Err(EngineConfigError::GitRoutePortClash { field }),
            None => Ok(()),
        }
    }

    /// Check that this host can run the config: [`validate`](Self::validate)'s rules do not depend
    /// on the host, this one does. `workcell serve` calls it after loading; `workcell generate`
    /// does not, because generating a Linux config on another OS is normal.
    ///
    /// # Errors
    ///
    /// Returns an [`EngineConfigError`] on a non-Unix host when the config sets a harness user or
    /// a gateway user.
    pub fn validate_for_host(&self) -> Result<(), EngineConfigError> {
        #[cfg(not(unix))]
        if self.harness_user.is_some() {
            return Err(EngineConfigError::HarnessUserNeedsUnix);
        }
        #[cfg(not(unix))]
        if self.gateway.as_ref().is_some_and(|g| g.user.is_some()) {
            return Err(EngineConfigError::GatewayUserNeedsUnix);
        }
        Ok(())
    }

    /// How serve starts agentgateway, or `None` when the deployment runs it elsewhere.
    #[must_use]
    pub fn gateway(&self) -> Option<&GatewayConfig> {
        self.gateway.as_ref()
    }

    /// The time limit of a command step that names none.
    #[must_use]
    pub fn command_timeout(&self) -> Duration {
        Duration::from_secs(
            self.command_timeout_seconds
                .unwrap_or(DEFAULT_COMMAND_TIMEOUT_SECONDS),
        )
    }

    /// Pretty JSON with one trailing newline. The output is deterministic.
    ///
    /// # Errors
    ///
    /// Returns [`EngineConfigError`] when the config cannot be serialized.
    pub fn to_json(&self) -> Result<String, EngineConfigError> {
        let mut text = serde_json::to_string_pretty(self)?;
        text.push('\n');
        Ok(text)
    }

    /// The session root and sandbox the ACP executor launches harnesses with.
    #[must_use]
    pub fn environment(&self) -> HarnessEnvironment {
        HarnessEnvironment {
            sessions_root: PathBuf::from(&self.sessions_root),
            sandbox: self.sandbox.clone(),
            harness_user: self.harness_user,
        }
    }

    /// Build the agent table the ACP executor runs: each agent's launch spec wrapped in its
    /// harness, with the permissions as the ceiling.
    #[must_use]
    pub fn agent_table(&self) -> AgentTable {
        self.agents
            .iter()
            .map(|(name, agent)| {
                let launch = LaunchSpec {
                    command: agent.command.clone(),
                    args: agent.args.clone(),
                    env_passthrough: agent.env_passthrough.clone(),
                    env_fixed: agent.env_fixed.clone(),
                };
                let definition = match agent.harness {
                    HarnessKind::ClaudeCode => {
                        AgentDefinition::new(Arc::new(ClaudeCode::with_launch(launch)))
                    }
                    HarnessKind::Opencode => {
                        AgentDefinition::new(Arc::new(Opencode::with_launch(launch)))
                    }
                };
                let definition = AgentDefinition {
                    permissions: agent.permissions.clone(),
                    ..definition
                };
                (name.clone(), definition)
            })
            .collect()
    }
}

/// The environment rules of one agent (docs/adr/0003-no-secrets-in-the-sandbox.md).
fn check_env(agent_name: &str, agent: &AgentConfig) -> Result<(), EngineConfigError> {
    let agent_s = || agent_name.to_owned();
    let names = agent
        .env_passthrough
        .iter()
        .chain(agent.env_fixed.keys())
        .map(String::as_str);
    for name in names {
        if is_engine_owned_name(name) {
            return Err(EngineConfigError::EngineOwnedEnv {
                agent: agent_s(),
                name: name.to_owned(),
            });
        }
        if is_proxy_name(name) {
            return Err(EngineConfigError::ProxyEnv {
                agent: agent_s(),
                name: name.to_owned(),
            });
        }
    }
    for name in &agent.env_passthrough {
        if is_credential_name(name) {
            return Err(EngineConfigError::CredentialPassthrough {
                agent: agent_s(),
                name: name.clone(),
            });
        }
    }
    for (name, value) in &agent.env_fixed {
        if is_credential_name(name) && value != PLACEHOLDER_CREDENTIAL {
            return Err(EngineConfigError::CredentialNotPlaceholder {
                agent: agent_s(),
                name: name.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_file_is_denied_in_both_forms_once() {
        let mut sandbox = SandboxConfig::Srt {
            command: "srt".to_owned(),
            weaker_nested: false,
            allowed_domains: Vec::new(),
            deny_read: vec!["/run/token".to_owned()],
            model_loopback_port: None,
        };
        for _ in 0..2 {
            sandbox
                .deny_token_file(Path::new("/run/token"), Path::new("/run/data/token"))
                .unwrap();
        }
        let SandboxConfig::Srt { deny_read, .. } = sandbox else {
            panic!("srt");
        };
        assert_eq!(deny_read, ["/run/token", "/run/data/token"]);
        let mut none = SandboxConfig::None {};
        none.deny_token_file(Path::new("/a"), Path::new("/b"))
            .unwrap();
        assert_eq!(none, SandboxConfig::None {});
    }

    const SAMPLE: &str = r#"{
  "version": 1,
  "sessions_root": "/var/lib/workcell/sessions",
  "sandbox": {"kind": "srt", "command": "srt", "weaker_nested": false, "allowed_domains": ["example.com"], "deny_read": ["/run/secrets"]},
  "agents": {
    "coder": {
      "harness": "claude-code",
      "command": "claude-agent-acp",
      "args": [],
      "env_passthrough": ["CLAUDE_CODE_EXECUTABLE", "EXAMPLE_FLAG"],
      "env_fixed": {},
      "permissions": {"edit": "ask", "execute": "ask", "read": "allow", "search": "allow"}
    },
    "reviewer": {
      "harness": "opencode",
      "command": "opencode",
      "args": ["acp"],
      "env_passthrough": [],
      "env_fixed": {
        "OPENCODE_CONFIG_CONTENT": "{\"permissions\":[{\"action\":\"*\",\"resource\":\"*\",\"effect\":\"ask\"}]}"
      },
      "permissions": {"read": "allow", "search": "allow"}
    }
  }
}"#;

    fn sample_value() -> serde_json::Value {
        serde_json::from_str(SAMPLE).unwrap()
    }

    fn load(value: &serde_json::Value) -> Result<EngineConfig, EngineConfigError> {
        EngineConfig::from_json(&value.to_string())
    }

    #[test]
    fn round_trips() {
        let config = EngineConfig::from_json(SAMPLE).unwrap();
        let text = config.to_json().unwrap();
        assert!(text.ends_with("}\n") && !text.ends_with("\n\n"));
        assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
        assert_eq!(config.to_json().unwrap(), text);
    }

    #[test]
    fn harness_user_defaults_to_none_and_parses() {
        let config = EngineConfig::from_json(SAMPLE).unwrap();
        assert_eq!(config.harness_user, None);
        assert!(!config.to_json().unwrap().contains("harness_user"));
        let mut v = sample_value();
        v["harness_user"] = serde_json::json!({"uid": 1000, "gid": 1001});
        let config = load(&v).unwrap();
        assert_eq!(
            config.harness_user,
            Some(HarnessUser {
                uid: 1000,
                gid: 1001
            })
        );
        let text = config.to_json().unwrap();
        assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
    }

    #[test]
    fn harness_user_out_of_range_or_malformed_is_rejected() {
        for (uid, gid, field) in [
            (0, 1000, "uid"),
            (1000, 0, "gid"),
            (65536, 1000, "uid"),
            (1000, 65536, "gid"),
        ] {
            let mut v = sample_value();
            v["harness_user"] = serde_json::json!({"uid": uid, "gid": gid});
            assert!(matches!(
                load(&v),
                Err(EngineConfigError::InvalidHarnessUser { field: f }) if f == field
            ));
        }
        let mut v = sample_value();
        v["harness_user"] = serde_json::json!({"uid": 1000});
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        v["harness_user"] = serde_json::json!({"uid": 1000, "gid": 1000, "extra": 1});
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    }

    #[test]
    fn validate_for_host_accepts_a_config_without_a_harness_user() {
        let config = EngineConfig::from_json(SAMPLE).unwrap();
        assert!(config.validate_for_host().is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn validate_for_host_accepts_a_harness_user_on_unix() {
        let mut v = sample_value();
        v["harness_user"] = serde_json::json!({"uid": 1000, "gid": 1001});
        assert!(load(&v).unwrap().validate_for_host().is_ok());
    }

    #[cfg(not(unix))]
    #[test]
    fn validate_for_host_rejects_a_harness_user_off_unix() {
        let mut v = sample_value();
        v["harness_user"] = serde_json::json!({"uid": 1000, "gid": 1001});
        // Loading and the host-independent validation still accept it.
        let config = load(&v).unwrap();
        assert!(config.validate().is_ok());
        assert!(matches!(
            config.validate_for_host(),
            Err(EngineConfigError::HarnessUserNeedsUnix)
        ));
        assert!(
            EngineConfigError::HarnessUserNeedsUnix
                .to_string()
                .contains("Unix")
        );
    }

    fn gateway_json() -> serde_json::Value {
        serde_json::json!({
            "command": "/usr/local/bin/agentgateway",
            "config": "/etc/workcell/agentgateway/config.yaml",
            "user": {"uid": 1002, "gid": 1002},
            "proxy_host": "model-proxy.example.com",
            "proxy_port": 8080,
            "readiness": "127.0.0.1:15021"
        })
    }

    #[test]
    fn gateway_defaults_to_none_and_round_trips() {
        let config = EngineConfig::from_json(SAMPLE).unwrap();
        assert!(config.gateway().is_none());
        assert!(!config.to_json().unwrap().contains("gateway"));
        let mut v = sample_value();
        v["gateway"] = gateway_json();
        let config = load(&v).unwrap();
        let gateway = config.gateway().unwrap();
        assert_eq!(gateway.proxy_port, 8080);
        assert_eq!(
            gateway.user,
            Some(HarnessUser {
                uid: 1002,
                gid: 1002
            })
        );
        assert_eq!(
            gateway.readiness_addr().unwrap().to_string(),
            "127.0.0.1:15021"
        );
        let text = config.to_json().unwrap();
        assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
        // The user is optional and its key is then absent.
        v["gateway"].as_object_mut().unwrap().remove("user");
        let config = load(&v).unwrap();
        assert_eq!(config.gateway().unwrap().user, None);
        assert!(!config.to_json().unwrap().contains("\"user\""));
    }

    #[test]
    fn gateway_rules_are_enforced() {
        let broken = |key: &str, value: serde_json::Value| {
            let mut v = sample_value();
            v["gateway"] = gateway_json();
            v["gateway"][key] = value;
            load(&v)
        };
        assert!(matches!(
            broken("command", "agentgateway".into()),
            Err(EngineConfigError::GatewayPathNotAbsolute { field: "command" })
        ));
        assert!(matches!(
            broken("config", "config.yaml".into()),
            Err(EngineConfigError::GatewayPathNotAbsolute { field: "config" })
        ));
        assert!(matches!(
            broken("proxy_host", "".into()),
            Err(EngineConfigError::GatewayProxyHostEmpty)
        ));
        assert!(matches!(
            broken("proxy_port", 0.into()),
            Err(EngineConfigError::GatewayProxyPortZero)
        ));
        assert!(matches!(
            broken("proxy_port", 70000.into()),
            Err(EngineConfigError::Json(_))
        ));
        for readiness in [
            "0.0.0.0:15021",
            "10.0.0.1:15021",
            "127.0.0.1:0",
            "localhost:1",
            "x",
        ] {
            assert!(
                matches!(
                    broken("readiness", readiness.into()),
                    Err(EngineConfigError::GatewayReadiness)
                ),
                "{readiness}"
            );
        }
        for (uid, gid, field) in [(0, 1002, "uid"), (1002, 0, "gid"), (65536, 1, "uid")] {
            assert!(matches!(
                broken("user", serde_json::json!({"uid": uid, "gid": gid})),
                Err(EngineConfigError::InvalidGatewayUser { field: f }) if f == field
            ));
        }
        assert!(matches!(
            broken("extra", 1.into()),
            Err(EngineConfigError::Json(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn validate_for_host_accepts_a_gateway_user_on_unix() {
        let mut v = sample_value();
        v["gateway"] = gateway_json();
        assert!(load(&v).unwrap().validate_for_host().is_ok());
    }

    #[cfg(not(unix))]
    #[test]
    fn validate_for_host_rejects_a_gateway_user_off_unix() {
        let mut v = sample_value();
        v["gateway"] = gateway_json();
        let config = load(&v).unwrap();
        assert!(matches!(
            config.validate_for_host(),
            Err(EngineConfigError::GatewayUserNeedsUnix)
        ));
        v["gateway"].as_object_mut().unwrap().remove("user");
        assert!(load(&v).unwrap().validate_for_host().is_ok());
    }

    #[test]
    fn workspace_and_command_timeout_are_optional_and_round_trip() {
        let config = EngineConfig::from_json(SAMPLE).unwrap();
        assert_eq!(config.workspace, None);
        assert_eq!(config.command_timeout(), Duration::from_secs(600));
        let text = config.to_json().unwrap();
        assert!(!text.contains("workspace") && !text.contains("command_timeout"));
        let mut v = sample_value();
        v["workspace"] = "/work".into();
        v["command_timeout_seconds"] = 90.into();
        let config = load(&v).unwrap();
        assert_eq!(config.workspace.as_deref(), Some("/work"));
        assert_eq!(config.command_timeout(), Duration::from_secs(90));
        let text = config.to_json().unwrap();
        assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
    }

    #[test]
    fn command_allowed_domains_are_optional_and_round_trip() {
        let config = EngineConfig::from_json(SAMPLE).unwrap();
        assert_eq!(config.command_allowed_domains, Vec::<String>::new());
        assert!(
            !config
                .to_json()
                .unwrap()
                .contains("command_allowed_domains")
        );
        let mut v = sample_value();
        v["command_allowed_domains"] = serde_json::json!(["git.example.com"]);
        let config = load(&v).unwrap();
        assert_eq!(config.command_allowed_domains, ["git.example.com"]);
        // The agents' list is another one.
        assert_eq!(
            config.sandbox,
            EngineConfig::from_json(SAMPLE).unwrap().sandbox
        );
        let text = config.to_json().unwrap();
        assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
        for bad in [serde_json::json!("git.example.com"), serde_json::json!([1])] {
            v["command_allowed_domains"] = bad;
            assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        }
    }

    #[test]
    fn a_workspace_that_overlaps_the_sessions_root_is_rejected() {
        let config = |workspace: &str| {
            let mut v: serde_json::Value = serde_json::from_str(SAMPLE).unwrap();
            v["sessions_root"] = "/srv/sessions".into();
            v["workspace"] = workspace.into();
            EngineConfig::from_json(&v.to_string())
        };
        for workspace in [
            // Equal.
            "/srv/sessions",
            "/srv/./sessions/",
            "/srv/work/../sessions",
            // Inside.
            "/srv/sessions/work",
            // Containing.
            "/srv",
            "/",
        ] {
            let err = config(workspace).unwrap_err();
            assert!(
                matches!(err, EngineConfigError::WorkspaceOverlapsSessionsRoot),
                "{workspace}: {err}"
            );
            let message = err.to_string();
            assert!(message.contains("workspace") && message.contains("sessions_root"));
        }
        for workspace in ["/work", "/srv/sessions-work", "/srv/sessions/../work"] {
            assert!(config(workspace).is_ok(), "{workspace}");
        }
    }

    #[test]
    fn a_relative_workspace_and_a_bad_command_timeout_are_rejected() {
        for bad in ["", "work", "./work"] {
            let mut v = sample_value();
            v["workspace"] = bad.into();
            assert!(
                matches!(load(&v), Err(EngineConfigError::RelativeWorkspace)),
                "{bad}"
            );
        }
        let mut v = sample_value();
        v["command_timeout_seconds"] = 0.into();
        assert!(matches!(
            load(&v),
            Err(EngineConfigError::ZeroCommandTimeout)
        ));
        for bad in [serde_json::json!(-1), serde_json::json!("60")] {
            v["command_timeout_seconds"] = bad;
            assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        }
    }

    #[test]
    fn an_agent_named_like_the_command_session_is_rejected() {
        for name in ["_command", "_Command"] {
            let mut v = sample_value();
            let agent = v["agents"]["coder"].clone();
            v["agents"][name] = agent;
            assert!(matches!(
                load(&v),
                Err(EngineConfigError::ReservedAgentName { agent }) if agent == name
            ));
        }
    }

    #[test]
    fn agent_table_has_launch_specs_and_ceilings() {
        let table = EngineConfig::from_json(SAMPLE).unwrap().agent_table();
        let coder = &table["coder"];
        assert_eq!(coder.harness.name(), "claude-code");
        let spec = coder.harness.launch();
        assert_eq!(spec.command, "claude-agent-acp");
        assert_eq!(spec.args, Vec::<String>::new());
        assert_eq!(
            spec.env_passthrough,
            ["CLAUDE_CODE_EXECUTABLE", "EXAMPLE_FLAG"]
        );
        assert!(spec.env_fixed.is_empty());
        assert_eq!(coder.permissions.len(), 4);
        assert_eq!(
            coder.permissions[&PermissionKind::Edit],
            PermissionAction::Ask
        );
        assert_eq!(
            coder.permissions[&PermissionKind::Read],
            PermissionAction::Allow
        );

        let reviewer = &table["reviewer"];
        assert_eq!(reviewer.harness.name(), "opencode");
        let spec = reviewer.harness.launch();
        assert_eq!(spec.command, "opencode");
        assert_eq!(spec.args, ["acp"]);
        assert_eq!(spec.env_passthrough, Vec::<String>::new());
        assert!(spec.env_fixed[OPENCODE_CONFIG_ENV].contains("\"effect\":\"ask\""));
        assert_eq!(reviewer.permissions.len(), 2);
        assert!(!reviewer.permissions.contains_key(&PermissionKind::Edit));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let mut v = sample_value();
        v["extra"] = 1.into();
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        let mut v = sample_value();
        v["agents"]["coder"]["extra"] = 1.into();
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    }

    #[test]
    fn unknown_harness_kind_and_action_are_rejected() {
        let mut v = sample_value();
        v["agents"]["coder"]["harness"] = "other".into();
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        let mut v = sample_value();
        v["agents"]["coder"]["permissions"]["bogus"] = "allow".into();
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        let mut v = sample_value();
        v["agents"]["coder"]["permissions"]["read"] = "maybe".into();
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    }

    #[test]
    fn other_versions_are_rejected() {
        let mut v = sample_value();
        v["version"] = 2.into();
        assert!(matches!(
            load(&v),
            Err(EngineConfigError::UnsupportedVersion { found: 2 })
        ));
    }

    #[test]
    fn opencode_without_the_ask_config_is_rejected() {
        let mut v = sample_value();
        v["agents"]["reviewer"]["env_fixed"] = serde_json::json!({});
        let err = load(&v).unwrap_err();
        assert!(matches!(
            &err,
            EngineConfigError::OpencodeWithoutAskConfig { agent } if agent == "reviewer"
        ));
        assert!(!err.to_string().contains("effect"));
    }

    #[test]
    fn opencode_with_a_bad_ask_config_is_rejected_without_printing_it() {
        for bad in ["", "not json sk-test-not-a-real-key", "[]", "\"x\"", "null"] {
            let mut v = sample_value();
            v["agents"]["reviewer"]["env_fixed"][OPENCODE_CONFIG_ENV] = bad.into();
            let err = load(&v).unwrap_err();
            assert!(
                matches!(
                    &err,
                    EngineConfigError::OpencodeWithoutAskConfig { agent } if agent == "reviewer"
                ),
                "{bad}"
            );
            assert!(!err.to_string().contains("sk-test"), "{bad}");
        }
    }

    #[test]
    fn sandbox_round_trips_for_both_kinds() {
        let srt = SandboxConfig::Srt {
            command: "srt".into(),
            weaker_nested: true,
            allowed_domains: vec!["example.com".into()],
            deny_read: vec!["/run/secrets".into()],
            model_loopback_port: None,
        };
        let text = serde_json::to_string(&srt).unwrap();
        assert_eq!(
            text,
            r#"{"kind":"srt","command":"srt","weaker_nested":true,"allowed_domains":["example.com"],"deny_read":["/run/secrets"]}"#
        );
        assert_eq!(serde_json::from_str::<SandboxConfig>(&text).unwrap(), srt);
        let none = serde_json::to_string(&SandboxConfig::None {}).unwrap();
        assert_eq!(none, r#"{"kind":"none"}"#);
        assert_eq!(
            serde_json::from_str::<SandboxConfig>(&none).unwrap(),
            SandboxConfig::None {}
        );
        let mut v = sample_value();
        v["sandbox"] = serde_json::json!({"kind": "none"});
        assert_eq!(load(&v).unwrap().sandbox, SandboxConfig::None {});
    }

    #[test]
    fn loopback_entries_are_told_from_other_hosts() {
        for entry in [
            "localhost",
            "LocalHost.",
            "a.localhost",
            "a.localhost:1",
            "localhost:8080",
            "127.0.0.1",
            "127.0.0.1:4000",
            "127.255.255.254",
            "0.0.0.0",
            "0.0.0.0:80",
            "::1",
            "[::1]",
            "[::1]:80",
            "::",
            "[::]:80",
            "::ffff:127.0.0.1",
            "[::ffff:127.0.0.1]:80",
            "127.1",
            "127.1:80",
            "2130706433",
            "0",
            "0x7f000001",
            "0x7f.1",
            "0x7f.0.0.1:80",
            "017700000001",
            "127.1.",
            "0x",
            "localhost..",
            "LOCALHOST...",
            "*.0.0.1",
            "*.127.0.0.1",
            "*.0x7f.1",
            "a%62c",
            "%6cocalhost",
            "::1%lo",
            "[::1%lo]:80",
            " example.com",
            "example.com ",
            "exa mple.com",
            "example\t.com",
            "example\0.com",
            "example.com\n",
            // A fullwidth `l`, ideographic full stops and a non-ASCII letter.
            "\u{ff4c}ocalhost",
            "127\u{3002}0\u{3002}0\u{3002}1",
            "ex\u{e4}mple.com",
            // Leading zeros: some parsers read them as octal.
            "192.0.2.010",
            "192.000.002.001",
        ] {
            assert!(is_loopback_entry(entry), "{entry}");
        }
        for entry in [
            "example.com",
            "*.example.com",
            "registry.example.com:443",
            "192.0.2.10",
            "192.0.2.10:8443",
            "localhost.example.com",
            "model-proxy.workcell.internal",
            "[2001:db8::1]:443",
            "1.example.com",
            "0x.example.com",
            "10.example",
            "*.1.example.com",
            "example.com.",
            "a-b.example.com:8443",
            "xn--exmple-cua.com",
        ] {
            assert!(!is_loopback_entry(entry), "{entry}");
        }
    }

    #[test]
    fn a_loopback_entry_is_refused_in_both_domain_lists() {
        let mut sandbox = sample_value();
        sandbox["sandbox"]["allowed_domains"] =
            serde_json::json!(["example.com", "localhost:8080"]);
        let mut commands = sample_value();
        commands["command_allowed_domains"] = serde_json::json!(["git.example.com", "[::1]:80"]);
        // The shape written before `model_loopback_port`.
        let mut literal = sample_value();
        literal["sandbox"]["allowed_domains"] =
            serde_json::json!(["model-proxy.workcell.internal", "127.0.0.1:4000"]);
        // Refused by the same rule, and not loopback names or addresses themselves.
        let mut zeros = sample_value();
        zeros["sandbox"]["allowed_domains"] = serde_json::json!(["192.0.2.010"]);
        let mut non_ascii = sample_value();
        non_ascii["command_allowed_domains"] = serde_json::json!(["ex\u{e4}mple.com"]);
        for (value, want_list, want_entry) in [
            (sandbox, "sandbox.allowed_domains", "localhost:8080"),
            (commands, "command_allowed_domains", "[::1]:80"),
            (literal, "sandbox.allowed_domains", "127.0.0.1:4000"),
            (zeros, "sandbox.allowed_domains", "192.0.2.010"),
            (non_ascii, "command_allowed_domains", "ex\u{e4}mple.com"),
        ] {
            let err = load(&value).unwrap_err();
            assert!(
                matches!(
                    &err,
                    EngineConfigError::LoopbackDomain { list, entry }
                        if *list == want_list && entry == want_entry
                ),
                "{want_entry}: {err}"
            );
            let message = err.to_string();
            assert!(
                message.contains(
                    "loopback listeners are configured through the gateway and forge sections"
                ),
                "{message}"
            );
            assert!(
                message.contains(
                    "is not allowed: it names this host itself, or is not a plain host name or \
                     address"
                ),
                "{message}"
            );
        }
    }

    #[test]
    fn model_loopback_port_is_optional_round_trips_and_is_not_zero() {
        let config = EngineConfig::from_json(SAMPLE).unwrap();
        assert!(!config.to_json().unwrap().contains("model_loopback_port"));
        let mut v = sample_value();
        v["sandbox"]["model_loopback_port"] = 4000.into();
        let config = load(&v).unwrap();
        assert!(matches!(
            config.sandbox,
            SandboxConfig::Srt {
                model_loopback_port: Some(4000),
                ..
            }
        ));
        let text = config.to_json().unwrap();
        assert!(text.contains("\"model_loopback_port\": 4000"), "{text}");
        assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
        v["sandbox"]["model_loopback_port"] = 0.into();
        assert!(matches!(
            load(&v),
            Err(EngineConfigError::ZeroModelLoopbackPort)
        ));
    }

    fn with_git_route(host: &str, port: u16) -> serde_json::Value {
        let mut v = sample_value();
        v["git_route"] = serde_json::json!({"host": host, "port": port});
        v
    }

    #[test]
    fn git_route_is_optional_and_round_trips() {
        let config = EngineConfig::from_json(SAMPLE).unwrap();
        assert_eq!(config.git_route, None);
        assert!(!config.to_json().unwrap().contains("git_route"));
        let mut v = with_git_route("git-route.workcell.internal", 4101);
        v["sandbox"]["model_loopback_port"] = 4000.into();
        v["gateway"] = gateway_json();
        let config = load(&v).unwrap();
        assert_eq!(
            config.git_route,
            Some(GitRouteConfig {
                host: "git-route.workcell.internal".into(),
                port: 4101
            })
        );
        let text = config.to_json().unwrap();
        assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
    }

    #[test]
    fn git_route_rules_are_enforced() {
        assert!(matches!(
            load(&with_git_route("git-route.workcell.internal", 0)),
            Err(EngineConfigError::GitRoutePortZero)
        ));
        for host in ["", "git-route", "127.0.0.1", "localhost", "git.localhost"] {
            assert!(
                matches!(
                    load(&with_git_route(host, 4101)),
                    Err(EngineConfigError::GitRouteHost)
                ),
                "{host}"
            );
        }
        let mut model = with_git_route("git-route.workcell.internal", 4000);
        model["sandbox"]["model_loopback_port"] = 4000.into();
        let mut proxy = with_git_route("git-route.workcell.internal", 8080);
        proxy["gateway"] = gateway_json();
        let mut readiness = with_git_route("git-route.workcell.internal", 15021);
        readiness["gateway"] = gateway_json();
        for (value, want) in [
            (model, "sandbox.model_loopback_port"),
            (proxy, "gateway.proxy_port"),
            (readiness, "gateway.readiness"),
        ] {
            let err = load(&value).unwrap_err();
            assert!(
                matches!(&err, EngineConfigError::GitRoutePortClash { field } if *field == want),
                "{want}: {err}"
            );
        }
        // The gateway's stats port is not in the engine config, so only the generator reserves it.
        let mut stats = with_git_route("git-route.workcell.internal", 15020);
        stats["gateway"] = gateway_json();
        assert!(load(&stats).is_ok());
        let mut extra = with_git_route("git-route.workcell.internal", 4101);
        extra["git_route"]["extra"] = 1.into();
        assert!(matches!(load(&extra), Err(EngineConfigError::Json(_))));
    }

    #[test]
    fn sandbox_shape_is_strict() {
        for bad in [
            serde_json::json!({"kind": "other"}),
            serde_json::json!({"kind": "none", "extra": 1}),
            serde_json::json!({"kind": "srt", "command": "srt"}),
            serde_json::json!({"kind": "srt", "command": "srt", "weaker_nested": false,
                "allowed_domains": [], "deny_read": [], "extra": 1}),
        ] {
            let mut v = sample_value();
            v["sandbox"] = bad;
            assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        }
        let mut v = sample_value();
        v.as_object_mut().unwrap().remove("sandbox");
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        let mut v = sample_value();
        v.as_object_mut().unwrap().remove("sessions_root");
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    }

    #[test]
    fn a_relative_sessions_root_is_rejected() {
        for bad in ["", "sessions", "./sessions", "../x"] {
            let mut v = sample_value();
            v["sessions_root"] = bad.into();
            assert!(
                matches!(load(&v), Err(EngineConfigError::RelativeSessionsRoot)),
                "{bad}"
            );
        }
        let mut v = sample_value();
        v["sessions_root"] = "/srv/sessions".into();
        assert!(load(&v).is_ok());
    }

    fn with_env(passthrough: &[&str], fixed: &[(&str, &str)]) -> serde_json::Value {
        let mut v = sample_value();
        v["agents"]["coder"]["env_passthrough"] = serde_json::json!(passthrough);
        let fixed: serde_json::Map<String, serde_json::Value> = fixed
            .iter()
            .map(|(k, val)| ((*k).to_owned(), (*val).into()))
            .collect();
        v["agents"]["coder"]["env_fixed"] = fixed.into();
        v
    }

    #[test]
    fn credential_names_are_refused_as_pass_through() {
        for name in ["ANTHROPIC_API_KEY", "github_token", "EXAMPLE_PASSWORD"] {
            let err = load(&with_env(&[name], &[])).unwrap_err();
            assert!(
                matches!(
                    &err,
                    EngineConfigError::CredentialPassthrough { agent, name: n }
                        if agent == "coder" && n == name
                ),
                "{name}"
            );
            let text = err.to_string();
            assert!(text.contains("coder") && text.contains(name));
        }
        assert!(load(&with_env(&["EXAMPLE_FLAG", "CLAUDE_CODE_EXECUTABLE"], &[])).is_ok());
    }

    #[test]
    fn a_credential_name_in_fixed_must_be_the_placeholder() {
        let ok = with_env(
            &[],
            &[
                ("CLAUDE_CODE_OAUTH_TOKEN", PLACEHOLDER_CREDENTIAL),
                ("EXAMPLE_FLAG", "anything"),
            ],
        );
        assert!(load(&ok).is_ok());
        let fake = "sk-test-not-a-real-key";
        let err = load(&with_env(&[], &[("CLAUDE_CODE_OAUTH_TOKEN", fake)])).unwrap_err();
        assert!(matches!(
            &err,
            EngineConfigError::CredentialNotPlaceholder { agent, name }
                if agent == "coder" && name == "CLAUDE_CODE_OAUTH_TOKEN"
        ));
        let text = err.to_string();
        assert!(text.contains("CLAUDE_CODE_OAUTH_TOKEN") && !text.contains(fake));
        // An unlisted name with a credential suffix is covered too.
        assert!(load(&with_env(&[], &[("EXAMPLE_API_KEY", fake)])).is_err());
    }

    #[test]
    fn engine_owned_and_proxy_names_are_refused_in_both_places() {
        for name in ["HOME", "tmpdir", "CLAUDE_CONFIG_DIR", "USERPROFILE", "TEMP"] {
            for v in [with_env(&[name], &[]), with_env(&[], &[(name, "x-value")])] {
                let err = load(&v).unwrap_err();
                assert!(
                    matches!(
                        &err,
                        EngineConfigError::EngineOwnedEnv { agent, name: n }
                            if agent == "coder" && n == name
                    ),
                    "{name}"
                );
                assert!(!err.to_string().contains("x-value"));
            }
        }
        for name in ["HTTP_PROXY", "https_proxy", "ALL_PROXY", "No_Proxy"] {
            for v in [with_env(&[name], &[]), with_env(&[], &[(name, "x-value")])] {
                let err = load(&v).unwrap_err();
                assert!(
                    matches!(
                        &err,
                        EngineConfigError::ProxyEnv { agent, name: n }
                            if agent == "coder" && n == name
                    ),
                    "{name}"
                );
                assert!(!err.to_string().contains("x-value"));
            }
        }
    }

    #[test]
    fn a_command_is_a_bare_name_or_an_absolute_path() {
        for command in ["srt", "claude-agent-acp", "/usr/bin/srt"] {
            assert!(is_bare_or_absolute_command(command), "{command:?}");
        }
        for command in ["", "tools/srt", "./srt", "../srt", "bin/agent"] {
            assert!(!is_bare_or_absolute_command(command), "{command:?}");
        }
        for (pointer, want_field) in [
            ("/sandbox/command", "sandbox.command"),
            ("/agents/coder/command", "agents.coder.command"),
        ] {
            let mut v = sample_value();
            *v.pointer_mut(pointer).unwrap() = "".into();
            let err = load(&v).unwrap_err();
            assert!(
                matches!(&err, EngineConfigError::EmptyCommand { field } if field == want_field),
                "{want_field}: {err:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_command_rooted_or_drive_relative_on_windows_is_refused() {
        for command in [r"\x", "C:x", r"tools\srt", r".\srt"] {
            assert!(!is_bare_or_absolute_command(command), "{command}");
        }
        for command in [r"C:\tools\srt.exe", r"\\server\share\srt.exe"] {
            assert!(is_bare_or_absolute_command(command), "{command}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_backslash_or_a_drive_letter_is_part_of_a_bare_name_on_unix() {
        for command in [r"tools\srt", r"\x", "C:x"] {
            assert!(is_bare_or_absolute_command(command), "{command}");
        }
    }

    #[test]
    fn a_relative_command_is_refused_for_the_sandbox_and_for_an_agent() {
        let cases = [
            ("/sandbox/command", "sandbox.command", "tools/srt"),
            ("/sandbox/command", "sandbox.command", "./srt"),
            ("/agents/coder/command", "agents.coder.command", "bin/agent"),
            (
                "/agents/reviewer/command",
                "agents.reviewer.command",
                "../opencode",
            ),
        ];
        for (pointer, want_field, command) in cases {
            let mut v = sample_value();
            *v.pointer_mut(pointer).unwrap() = command.into();
            let err = load(&v).unwrap_err();
            assert!(
                matches!(
                    &err,
                    EngineConfigError::RelativeCommand { field, value }
                        if field == want_field && value == command
                ),
                "{want_field} {command}: {err:?}"
            );
            let message = err.to_string();
            assert!(
                message.contains(&format!(
                    "{want_field} `{command}` must be a bare program name or an absolute path"
                )),
                "{message}"
            );
        }
        let mut v = sample_value();
        v["sandbox"]["command"] = "/usr/bin/srt".into();
        v["agents"]["coder"]["command"] = "/usr/bin/claude-agent-acp".into();
        assert!(load(&v).is_ok());
    }

    #[test]
    fn a_missing_field_is_rejected() {
        let mut v = sample_value();
        v["agents"]["coder"].as_object_mut().unwrap().remove("args");
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
        let mut v = sample_value();
        v.as_object_mut().unwrap().remove("agents");
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    }
}
