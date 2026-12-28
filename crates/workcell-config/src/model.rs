//! The typed Workcell config, as read from `workcell.yaml`.
//!
//! The shape is strict: unknown fields are refused at every level. A secret is a name plus one
//! source (a file path or an environment variable name). No type here can hold a secret value
//! (docs/adr/0003-no-secrets-in-the-sandbox.md).

use std::collections::BTreeMap;
use std::fmt;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use workcell_engine::{ForgeOperation, HarnessKind, HarnessUser, PermissionAction, PermissionKind};

use crate::endpoints::Endpoint;

/// The whole Workcell config: the content of `workcell.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkcellConfig {
    /// The file format version; must be [`crate::CONFIG_VERSION`].
    pub version: u32,
    /// The harness every agent runs on, unless a generation call picks another.
    pub harness: HarnessKind,
    /// Harness name to its settings. Optional; a harness without an entry uses its defaults.
    #[serde(default)]
    pub harnesses: BTreeMap<HarnessKey, HarnessSettings>,
    /// Agent name to its definition.
    pub agents: BTreeMap<String, Agent>,
    /// Secret name to where its value comes from. Optional.
    #[serde(default)]
    pub secrets: BTreeMap<String, SecretSource>,
    /// Where the engine keeps its per-run session directories. Optional; an absolute path.
    #[serde(default)]
    pub sessions_root: Option<String>,
    /// The uid and gid the harness runs as. Optional; both fields are required when present.
    #[serde(default)]
    pub harness_user: Option<HarnessUser>,
    /// The directory the run works in. Optional; an absolute path.
    #[serde(default)]
    pub workspace: Option<String>,
    /// The time limit of a command step that names none, in seconds. Optional; above zero.
    #[serde(default)]
    pub command_timeout_seconds: Option<u64>,
    /// The time limit of an HTTP step that names none, in seconds. Optional; above zero.
    #[serde(default)]
    pub http_timeout_seconds: Option<u64>,
    /// Hosts command steps may reach under the srt sandbox. Optional; empty (no network) when
    /// absent. Agent steps use `sandbox.allowed_domains`.
    #[serde(default)]
    pub command_allowed_domains: Vec<String>,
    /// How harnesses are sandboxed. Optional; the default is strict srt.
    #[serde(default)]
    pub sandbox: Option<SandboxSettings>,
    /// The model proxy the harnesses talk to. Optional.
    #[serde(default)]
    pub model_proxy: Option<ModelProxy>,
    /// The forge the run clones from and pushes to. Optional.
    #[serde(default)]
    pub forge: Option<Forge>,
    /// Endpoint name to the calls `call: http` steps may make there. Optional; empty when
    /// absent.
    #[serde(default)]
    pub endpoints: BTreeMap<String, Endpoint>,
}

/// The `forge` section. It needs `git`, `api` or both.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forge {
    /// The git route of one repository. Optional.
    #[serde(default)]
    pub git: Option<ForgeGit>,
    /// The API route of `call: http` steps. Optional.
    #[serde(default)]
    pub api: Option<ForgeApi>,
}

/// The `forge.api` section: the calls a `call: http` step may make, served by the gateway on a
/// loopback listener of its own, with the credential injected there
/// (docs/adr/0040-http-step.md). It needs `model_proxy.gateway` and a sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgeApi {
    /// The loopback port of the API route. It may not be the model port, the git port, the
    /// egress port, 15020 or 15021.
    pub port: u16,
    /// The API's base URL, with the rules of `forge.git.upstream`.
    pub upstream: String,
    /// The path every operation path is relative to.
    pub base_path: String,
    /// Name of the entry in `secrets` whose file holds the token. Not the one of
    /// `forge.git` or `model_proxy.gateway`.
    pub secret: String,
    /// Header names a workflow may set besides `accept`; at most four. Empty when absent.
    #[serde(default)]
    pub headers: Vec<String>,
    /// The allowed calls.
    pub operations: Vec<ForgeOperation>,
}

/// The `forge.git` section: git smart HTTP to one repository, served by the gateway on a
/// loopback listener of its own, with the credential injected there
/// (docs/adr/0026-forge-token-only-in-agentgateway.md). It needs `model_proxy.gateway`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgeGit {
    /// The loopback port of the git route. It may not be the model port, the egress port, 15020
    /// or 15021.
    pub port: u16,
    /// The forge's base URL: `https`, a host and an optional port; no path, query or user
    /// information.
    pub upstream: String,
    /// The repository's path on the forge, without a leading slash and without `.git`.
    pub repository: String,
    /// Name of the entry in `secrets` that holds the pre-encoded Basic credential.
    pub secret: String,
    /// Whether the route serves `git-receive-pack`; true when absent.
    #[serde(default = "push_by_default")]
    pub push: bool,
}

fn push_by_default() -> bool {
    true
}

/// Which sandbox wraps a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxKind {
    /// The srt sandbox runtime.
    Srt,
    /// No sandbox: an explicit opt-out for development and tests.
    None,
}

/// The `sandbox` section. With `kind: none` no other key is allowed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxSettings {
    /// The sandbox kind.
    pub kind: SandboxKind,
    /// The srt command; `srt` when absent.
    #[serde(default)]
    pub command: Option<String>,
    /// Whether srt runs in its weaker nested mode; false when absent.
    #[serde(default)]
    pub weaker_nested: Option<bool>,
    /// Domains the sandbox may reach; empty when absent.
    #[serde(default)]
    pub allowed_domains: Option<Vec<String>>,
    /// Absolute paths the sandbox may not read; empty when absent.
    #[serde(default)]
    pub deny_read: Option<Vec<String>>,
}

/// The `model_proxy` section.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelProxy {
    /// The proxy's base URL: `http` or `https`, with a host.
    pub url: String,
    /// When present, the model proxy runs in this container as agentgateway and Workcell
    /// generates its config. `url` is then also the gateway's listen address.
    #[serde(default)]
    pub gateway: Option<Gateway>,
}

/// Which provider the gateway talks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum GatewayProvider {
    /// The Anthropic messages API.
    #[serde(rename = "anthropic")]
    Anthropic,
    /// An OpenAI-compatible server (chat completions), such as a self-hosted model server. It
    /// needs `upstream` and `model`, and only the `api-key` auth mode.
    #[serde(rename = "openai-compatible")]
    OpenAiCompatible,
}

/// How the gateway presents the secret to the provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub enum GatewayAuth {
    /// An API key, sent as the `x-api-key` header. The default.
    #[default]
    #[serde(rename = "api-key")]
    ApiKey,
    /// A subscription OAuth token, sent as `Authorization: Bearer <token>` (the proxy-held token
    /// mode of ADR-0011).
    #[serde(rename = "subscription")]
    Subscription,
}

/// The `model_proxy.gateway` section.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gateway {
    /// The upstream provider.
    pub provider: GatewayProvider,
    /// Name of the entry in `secrets` that holds the provider key or token.
    pub secret: String,
    /// How the secret is sent: `api-key` (default) or `subscription`. `subscription` is the
    /// Anthropic subscription token mode, so `openai-compatible` refuses it.
    #[serde(default)]
    pub auth: GatewayAuth,
    /// Base URL of the upstream model API. Optional for `anthropic` (the provider default when
    /// absent); required for `openai-compatible`, which has no default server.
    #[serde(default)]
    pub upstream: Option<String>,
    /// The model id the upstream server serves. Required for `openai-compatible`; refused for
    /// `anthropic`, where nothing uses it.
    #[serde(default)]
    pub model: Option<String>,
    /// When present, `workcell serve` starts the gateway itself. Optional.
    #[serde(default)]
    pub launch: Option<GatewayLaunchSettings>,
    /// When present, the gateway also runs an egress CONNECT listener pinned to port 443 for the
    /// listed hosts. Optional; off by default. It sits next to `launch` because it is more
    /// agentgateway config, generated into the same file.
    ///
    /// agentgateway 1.8.1 binds this listener on all interfaces (`bindAddress` is rejected on
    /// binds), so enable it only together with a network policy that limits who can reach the
    /// port (the later edge-egress work).
    #[serde(default)]
    pub egress: Option<GatewayEgress>,
}

/// The `model_proxy.gateway.egress` section: an egress proxy for non-model traffic.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayEgress {
    /// The port of the CONNECT listener. It may not be the model port, 15020 or 15021.
    pub port: u16,
    /// The hostnames a client may CONNECT to, on port 443 only. Plain hostnames: no scheme, port,
    /// path or wildcard.
    pub hosts: Vec<String>,
}

/// The `model_proxy.gateway.launch` section: how `workcell serve` starts agentgateway.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayLaunchSettings {
    /// Absolute path of the agentgateway binary.
    pub command: String,
    /// Absolute path where the deployment stages the generated `agentgateway/config.yaml`.
    pub config: String,
    /// The uid and gid the gateway runs as (docs/adr/0022). Optional; both fields are required
    /// when present.
    #[serde(default)]
    pub user: Option<HarnessUser>,
}

impl WorkcellConfig {
    /// The settings written for `harness`, if the file has an entry for it.
    #[must_use]
    pub fn harness_settings(&self, harness: HarnessKind) -> Option<&HarnessSettings> {
        self.harnesses.get(&HarnessKey(harness))
    }
}

/// A [`HarnessKind`] usable as a map key.
///
/// The engine's `HarnessKind` has no `Ord`, and the engine is not changed for this, so the
/// `harnesses` map is keyed by this wrapper. It reads the same names (`claude-code`,
/// `opencode`); an unknown name is a parse error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct HarnessKey(pub HarnessKind);

impl HarnessKey {
    fn rank(self) -> u8 {
        match self.0 {
            HarnessKind::ClaudeCode => 0,
            HarnessKind::Opencode => 1,
        }
    }
}

impl PartialOrd for HarnessKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HarnessKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.rank().cmp(&other.rank())
    }
}

/// The name of a harness as written in `workcell.yaml` and on the command line.
#[must_use]
pub fn harness_name(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::ClaudeCode => "claude-code",
        HarnessKind::Opencode => "opencode",
    }
}

/// The harness called `name` (`claude-code` or `opencode`), or `None` for any other text.
#[must_use]
pub fn parse_harness(name: &str) -> Option<HarnessKind> {
    [HarnessKind::ClaudeCode, HarnessKind::Opencode]
        .into_iter()
        .find(|h| harness_name(*h) == name)
}

/// The launch settings of one harness. Every field is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessSettings {
    /// The command to run; the harness default when absent.
    #[serde(default)]
    pub command: Option<String>,
    /// The command's arguments; the harness default when absent.
    #[serde(default)]
    pub args: Option<Vec<String>>,
    /// Names of variables passed through from the engine's environment.
    #[serde(default)]
    pub env: Vec<String>,
}

/// One agent. It names no harness; it holds only harness-neutral content.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// The permission ceiling (docs/adr/0013-harness-permission-policy.md). A kind not listed
    /// is denied.
    #[serde(default)]
    pub permissions: BTreeMap<PermissionKind, PermissionAction>,
    /// Who the agent's commits are by. Optional. The generator writes it as the agent's
    /// `GIT_AUTHOR_*` and `GIT_COMMITTER_*` variables, because an agent step cannot write
    /// `.git/config` (docs/adr/0037-per-step-sandbox-profiles-and-git-protection.md).
    #[serde(default)]
    pub git_identity: Option<GitIdentity>,
}

/// The `agents.<name>.git_identity` section: one identity, used as author and committer. Both
/// fields are required.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitIdentity {
    /// The name git records.
    pub name: String,
    /// The email address git records.
    pub email: String,
}

/// Where a secret comes from. Written as `file: <path>` or `env: <NAME>`; exactly one.
///
/// This holds a reference, never the value.
///
/// The `Deserialize` impl is hand-written so that a wrong shape (for example a secret value
/// written inline by mistake) yields a fixed message that echoes nothing from the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretSource {
    /// A file that holds the secret.
    File(String),
    /// An environment variable that holds the secret.
    Env(String),
}

const SECRET_SHAPE: &str = "a secret needs exactly one source: `file: <path>` or `env: <NAME>`";

/// A scalar or anything else, without ever formatting the input.
enum Lenient {
    Str(String),
    Other,
}

struct LenientVisitor;

impl<'de> Visitor<'de> for LenientVisitor {
    type Value = Lenient;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a scalar")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Lenient, E> {
        Ok(Lenient::Str(v.to_owned()))
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Lenient, E> {
        Ok(Lenient::Other)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Lenient, E> {
        Ok(Lenient::Other)
    }

    fn visit_i128<E: de::Error>(self, _: i128) -> Result<Lenient, E> {
        Ok(Lenient::Other)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Lenient, E> {
        Ok(Lenient::Other)
    }

    fn visit_u128<E: de::Error>(self, _: u128) -> Result<Lenient, E> {
        Ok(Lenient::Other)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Lenient, E> {
        Ok(Lenient::Other)
    }

    fn visit_bytes<E: de::Error>(self, _: &[u8]) -> Result<Lenient, E> {
        Ok(Lenient::Other)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Lenient, E> {
        Ok(Lenient::Other)
    }

    fn visit_none<E: de::Error>(self) -> Result<Lenient, E> {
        Ok(Lenient::Other)
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Lenient, D::Error> {
        d.deserialize_any(LenientVisitor)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Lenient, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Lenient::Other)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Lenient, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Lenient::Other)
    }
}

impl<'de> Deserialize<'de> for Lenient {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(LenientVisitor)
    }
}

struct SecretSourceVisitor;

impl<'de> Visitor<'de> for SecretSourceVisitor {
    type Value = SecretSource;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(SECRET_SHAPE)
    }

    // Every scalar form gets the fixed message; the defaults would quote the value.
    fn visit_str<E: de::Error>(self, _: &str) -> Result<SecretSource, E> {
        Err(E::custom(SECRET_SHAPE))
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<SecretSource, E> {
        Err(E::custom(SECRET_SHAPE))
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<SecretSource, E> {
        Err(E::custom(SECRET_SHAPE))
    }

    fn visit_i128<E: de::Error>(self, _: i128) -> Result<SecretSource, E> {
        Err(E::custom(SECRET_SHAPE))
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<SecretSource, E> {
        Err(E::custom(SECRET_SHAPE))
    }

    fn visit_u128<E: de::Error>(self, _: u128) -> Result<SecretSource, E> {
        Err(E::custom(SECRET_SHAPE))
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<SecretSource, E> {
        Err(E::custom(SECRET_SHAPE))
    }

    fn visit_bytes<E: de::Error>(self, _: &[u8]) -> Result<SecretSource, E> {
        Err(E::custom(SECRET_SHAPE))
    }

    fn visit_unit<E: de::Error>(self) -> Result<SecretSource, E> {
        Err(E::custom(SECRET_SHAPE))
    }

    fn visit_none<E: de::Error>(self) -> Result<SecretSource, E> {
        Err(E::custom(SECRET_SHAPE))
    }

    fn visit_some<D: Deserializer<'de>>(self, _: D) -> Result<SecretSource, D::Error> {
        Err(de::Error::custom(SECRET_SHAPE))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<SecretSource, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Err(de::Error::custom(SECRET_SHAPE))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<SecretSource, A::Error> {
        let mut found = None;
        let mut entries = 0usize;
        while let Some((key, value)) = map.next_entry::<Lenient, Lenient>()? {
            entries += 1;
            found = match (key, value) {
                (Lenient::Str(k), Lenient::Str(v)) if k == "file" => Some(SecretSource::File(v)),
                (Lenient::Str(k), Lenient::Str(v)) if k == "env" => Some(SecretSource::Env(v)),
                _ => None,
            };
        }
        match found {
            Some(source) if entries == 1 => Ok(source),
            _ => Err(de::Error::custom(SECRET_SHAPE)),
        }
    }
}

impl<'de> Deserialize<'de> for SecretSource {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(SecretSourceVisitor)
    }
}
