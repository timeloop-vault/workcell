//! The in-container model proxy (agentgateway): the rules for `model_proxy.gateway` and the
//! config file generated from it.
//!
//! The generated file holds a reference to the provider key (a file path or a variable name),
//! never the key itself.

use crate::error::{GatewayError, GenerateError};
use crate::forge::{GitRoutePlan, Route};
use crate::model::{
    GatewayAuth, GatewayEgress, GatewayLaunchSettings, GatewayProvider, SecretSource,
    WorkcellConfig,
};
use crate::validate::{host_of_url, is_absolute};
use serde::Serialize;
use workcell_engine::EngineConfigError;

/// A CEL expression for the `anthropic-beta` request header in subscription mode. Anthropic
/// accepts an OAuth bearer token only when the header lists `oauth-2025-04-20`. The expression
/// keeps whatever the client already sent and leaves `oauth-2025-04-20` in the header exactly
/// once: it appends the flag when the header is present without it, sets the header to the flag
/// alone when the header is absent, and changes nothing when the flag is already there.
pub(crate) const OAUTH_BETA_CEL: &str = r#""anthropic-beta" in request.headers ? (request.headers["anthropic-beta"].contains("oauth-2025-04-20") ? request.headers["anthropic-beta"] : request.headers["anthropic-beta"] + ",oauth-2025-04-20") : "oauth-2025-04-20""#;

/// The egress target: CONNECT to port 443 only. The route's `dynamic.target` is a CEL expression
/// that yields `host:443` for port 443 and an empty target (a refusal) for any other port, so the
/// listener cannot be used to reach another port of an allowed host (ADR-0009).
pub(crate) const EGRESS_TARGET_CEL: &str =
    r#"destination.port == 443 ? destination.hostname + ":443" : """#;

/// The `anthropic-version` value sent when the client sent none. Anthropic requires the header.
const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";

/// The path normalisation of ADR-0026 rule 2. agentgateway 1.8.1 accepts it only at the top level
/// of the file, so it applies to every listener, the model listener included.
const PATH_NORMALIZE: [&str; 4] = [
    "dotSegment",
    "decodeUnreserved",
    "mergeSlash",
    "rejectEscapedSlash",
];

/// agentgateway's default readiness port. The generated config pins it to loopback, so
/// `model_proxy.url` may not use it.
pub(crate) const READINESS_PORT: u16 = 15021;
/// agentgateway's default stats port. The generated config pins it to loopback, so
/// `model_proxy.url` may not use it.
pub(crate) const STATS_PORT: u16 = 15020;

/// Everything the generator needs from a valid gateway section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GatewayPlan {
    /// The port the gateway listens on, from `model_proxy.url`.
    pub port: u16,
    provider: GatewayProvider,
    auth: GatewayAuth,
    upstream: Option<String>,
    model: Option<String>,
    secret: SecretSource,
    launch: Option<GatewayLaunchSettings>,
    egress: Option<EgressPlan>,
}

/// A checked `egress` section: hosts are lower case.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EgressPlan {
    port: u16,
    hosts: Vec<String>,
}

impl GatewayPlan {
    /// How serve starts the gateway, when `launch` is set.
    pub fn launch(&self) -> Option<&GatewayLaunchSettings> {
        self.launch.as_ref()
    }

    /// The readiness address the gateway config pins to loopback.
    pub fn readiness_addr() -> String {
        format!("127.0.0.1:{READINESS_PORT}")
    }

    /// The path of the key file, when the secret has a `file` source.
    pub fn secret_file(&self) -> Option<&str> {
        match &self.secret {
            SecretSource::File(path) => Some(path),
            SecretSource::Env(_) => None,
        }
    }

    /// The provider the gateway talks to.
    pub fn provider(&self) -> GatewayProvider {
        self.provider
    }

    /// The model id the upstream serves, for the `openai-compatible` provider; `None` otherwise.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// The agentgateway config: LF line endings, one trailing newline. With `git`, it also has
    /// the git listener and its routes.
    pub fn render(&self, git: Option<&GitRoutePlan>) -> Result<String, GenerateError> {
        let provider = match self.provider {
            GatewayProvider::Anthropic => "anthropic",
            GatewayProvider::OpenAiCompatible => "openAI",
        };
        let secret = secret_ref(&self.secret);
        let anthropic = self.provider == GatewayProvider::Anthropic;
        let subscription = self.auth == GatewayAuth::Subscription;
        let policies = Policies {
            transformations: Transformations {
                conditional: header_allowlist(anthropic, subscription),
            },
        };
        let base_url = self.upstream.as_deref();
        let (params, auth) = match self.auth {
            // The key goes upstream as `Authorization: Bearer <key>`; no auth block.
            GatewayAuth::ApiKey => (
                Some(Params {
                    base_url,
                    api_key: Some(secret),
                }),
                None,
            ),
            GatewayAuth::Subscription => (
                // No upstream means no `params` at all.
                base_url.map(|base_url| Params {
                    base_url: Some(base_url),
                    api_key: None,
                }),
                Some(Auth {
                    key: AuthKey {
                        value: secret,
                        location: Location {
                            header: HeaderLocation {
                                name: "Authorization",
                                prefix: "Bearer ",
                            },
                        },
                    },
                }),
            ),
        };
        let readiness_addr = Self::readiness_addr();
        let stats_addr = format!("127.0.0.1:{STATS_PORT}");
        let file = File {
            config: Management {
                // A quoted string: a bare `off` is a YAML boolean.
                admin_addr: "off",
                readiness_addr: &readiness_addr,
                stats_addr: &stats_addr,
            },
            frontend_policies: FrontendPolicies {
                http: HttpPolicies {
                    normalize: PATH_NORMALIZE,
                },
            },
            gateways: Gateways {
                models: Listener {
                    port: self.port,
                    bind_address: "127.0.0.1",
                },
                git: git.map(|git| Listener {
                    port: git.port,
                    bind_address: "127.0.0.1",
                }),
            },
            routes: git.map(GitRoutePlan::routes),
            llm: Llm {
                gateways: "models",
                policies,
                models: [Model {
                    name: "*",
                    provider,
                    params,
                    auth,
                }],
            },
            binds: self.egress.as_ref().map(egress_binds),
        };
        Ok(serde_saphyr::to_string(&file)?)
    }
}

/// The request header allowlist on the model route: `transformations.conditional`, one entry per
/// present/absent combination of the optional headers, each replacing the whole header set with
/// exactly the allowed headers that are present. Everything else (cookie, authorization,
/// x-api-key, x-stainless-*, anything unknown) is dropped before the credential is injected.
///
/// Why the combinations are enumerated: in agentgateway 1.8.1 a CEL `replace` map that reads a
/// header the client did not send, or that builds the map with `map + (cond ? {..} : {})`, fails
/// open. The expression errors, the transformation is skipped and every client header goes
/// upstream. So no entry reads a header unguarded: each entry's `condition` tests the optional
/// headers it reads with `"x" in request.headers`, and the always-sent ones (`content-type`,
/// `anthropic-version`) are guarded inline with a default. The last entry has no condition and
/// is the catch-all for "none of the optional headers present".
///
/// Kept: `content-type`, `accept`, `user-agent`, and for `anthropic` also `anthropic-version`
/// and `anthropic-beta`. In `subscription` mode every entry also carries the `anthropic-beta`
/// `set` (OAuth flag); `set` runs after `replace`.
///
/// The Anthropic shapes were measured against a real `agentgateway` 1.8.1. The `OpenAI` variant
/// (the `openai-compatible` provider, ADR-0021) uses the same mechanism and was not measured
/// against a real binary.
fn header_allowlist(anthropic: bool, subscription: bool) -> Vec<Conditional<'static>> {
    let optional: &[&str] = if anthropic {
        &["accept", "anthropic-beta", "user-agent"]
    } else {
        &["accept", "user-agent"]
    };
    let guarded = |name: &str, default: &str| {
        format!(
            r#""{name}": "{name}" in request.headers ? request.headers["{name}"] : "{default}""#
        )
    };
    let mut entries = Vec::new();
    // Counting down from all-present to none-present: the most specific entry comes first.
    for mask in (0..1u32 << optional.len()).rev() {
        let present: Vec<&str> = optional
            .iter()
            .enumerate()
            // The first optional header is the highest bit.
            .filter(|(i, _)| mask & (1 << (optional.len() - 1 - i)) != 0)
            .map(|(_, h)| *h)
            .collect();
        let mut fields = vec![guarded("content-type", "application/json")];
        if anthropic {
            fields.push(guarded("anthropic-version", DEFAULT_ANTHROPIC_VERSION));
        }
        fields.extend(
            present
                .iter()
                .map(|h| format!(r#""{h}": request.headers["{h}"]"#)),
        );
        let condition = (!present.is_empty()).then(|| {
            present
                .iter()
                .map(|h| format!(r#""{h}" in request.headers"#))
                .collect::<Vec<_>>()
                .join(" && ")
        });
        entries.push(Conditional {
            condition,
            request: RequestTransform {
                replace: format!("{{{}}}", fields.join(", ")),
                set: subscription.then_some(SetHeaders {
                    anthropic_beta: OAUTH_BETA_CEL,
                }),
            },
        });
    }
    entries
}

/// The egress listener: a CONNECT listener on `port` (all interfaces) and an internal TLS
/// route that allows only `hosts`, pinned to port 443 by `EGRESS_TARGET_CEL`.
fn egress_binds(egress: &EgressPlan) -> [Bind<'_>; 2] {
    [
        Bind::Connect {
            port: egress.port,
            tunnel_protocol: "connect",
            listeners: [],
        },
        Bind::Internal {
            mode: "internal",
            listeners: [InternalListener {
                name: "public-egress",
                hostname: "*",
                protocol: "TLS",
                tcp_routes: [TcpRoute {
                    name: "allowlist",
                    hostnames: &egress.hosts,
                    backends: [DynamicBackend {
                        dynamic: Dynamic {
                            target: EGRESS_TARGET_CEL,
                        },
                    }],
                }],
            }],
        },
    ]
}

// The shape of the agentgateway config. Field order is the output order.

#[derive(Serialize)]
struct File<'a> {
    config: Management<'a>,
    #[serde(rename = "frontendPolicies")]
    frontend_policies: FrontendPolicies<'a>,
    gateways: Gateways<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    routes: Option<Vec<Route<'a>>>,
    llm: Llm<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    binds: Option<[Bind<'a>; 2]>,
}

/// The two entries of the egress `binds` block (see `egress_binds`).
#[derive(Serialize)]
#[serde(untagged)]
enum Bind<'a> {
    Connect {
        port: u16,
        #[serde(rename = "tunnelProtocol")]
        tunnel_protocol: &'a str,
        listeners: [u8; 0],
    },
    Internal {
        mode: &'a str,
        listeners: [InternalListener<'a>; 1],
    },
}

#[derive(Serialize)]
struct InternalListener<'a> {
    name: &'a str,
    hostname: &'a str,
    protocol: &'a str,
    #[serde(rename = "tcpRoutes")]
    tcp_routes: [TcpRoute<'a>; 1],
}

#[derive(Serialize)]
struct TcpRoute<'a> {
    name: &'a str,
    hostnames: &'a [String],
    backends: [DynamicBackend<'a>; 1],
}

#[derive(Serialize)]
struct DynamicBackend<'a> {
    dynamic: Dynamic<'a>,
}

#[derive(Serialize)]
struct Dynamic<'a> {
    target: &'a str,
}

/// The management endpoints (ADR-0009 hardening): no admin interface, loopback-only stats and
/// readiness listeners.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
// The fields mirror the agentgateway config keys (adminAddr, readinessAddr, statsAddr).
#[allow(clippy::struct_field_names)]
struct Management<'a> {
    admin_addr: &'a str,
    readiness_addr: &'a str,
    stats_addr: &'a str,
}

#[derive(Serialize)]
struct FrontendPolicies<'a> {
    http: HttpPolicies<'a>,
}

#[derive(Serialize)]
struct HttpPolicies<'a> {
    normalize: [&'a str; 4],
}

#[derive(Serialize)]
struct Gateways<'a> {
    models: Listener<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    git: Option<Listener<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Listener<'a> {
    port: u16,
    bind_address: &'a str,
}

#[derive(Serialize)]
struct Llm<'a> {
    gateways: &'a str,
    policies: Policies<'a>,
    models: [Model<'a>; 1],
}

#[derive(Serialize)]
struct Policies<'a> {
    transformations: Transformations<'a>,
}

#[derive(Serialize)]
struct Transformations<'a> {
    conditional: Vec<Conditional<'a>>,
}

/// One allowlist entry. No `condition` means the catch-all.
#[derive(Serialize)]
struct Conditional<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    condition: Option<String>,
    request: RequestTransform<'a>,
}

#[derive(Serialize)]
struct RequestTransform<'a> {
    replace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    set: Option<SetHeaders<'a>>,
}

#[derive(Serialize)]
struct SetHeaders<'a> {
    #[serde(rename = "anthropic-beta")]
    anthropic_beta: &'a str,
}

#[derive(Serialize)]
struct Model<'a> {
    name: &'a str,
    provider: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<Params<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth: Option<Auth<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Params<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    base_url: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    api_key: Option<SecretRef<'a>>,
}

/// The reference the config holds for `source`.
pub(crate) fn secret_ref(source: &SecretSource) -> SecretRef<'_> {
    match source {
        SecretSource::File(path) => SecretRef::File { file: path },
        SecretSource::Env(var) => SecretRef::Env(format!("${var}")),
    }
}

/// A reference to the secret: a file path or a variable name, never the value.
#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum SecretRef<'a> {
    File { file: &'a str },
    Env(String),
}

#[derive(Serialize)]
pub(crate) struct Auth<'a> {
    pub(crate) key: AuthKey<'a>,
}

#[derive(Serialize)]
pub(crate) struct AuthKey<'a> {
    pub(crate) value: SecretRef<'a>,
    pub(crate) location: Location<'a>,
}

#[derive(Serialize)]
pub(crate) struct Location<'a> {
    pub(crate) header: HeaderLocation<'a>,
}

#[derive(Serialize)]
pub(crate) struct HeaderLocation<'a> {
    pub(crate) name: &'a str,
    pub(crate) prefix: &'a str,
}

/// The gateway plan for `config`: `None` without a gateway section, an error when the section
/// breaks a rule. Messages never quote a URL or a secret source.
pub(crate) fn plan(config: &WorkcellConfig) -> Result<Option<GatewayPlan>, GatewayError> {
    let Some(proxy) = &config.model_proxy else {
        return Ok(None);
    };
    let Some(gateway) = &proxy.gateway else {
        return Ok(None);
    };
    let port = listen_port(&proxy.url)?;
    let secret = config
        .secrets
        .get(&gateway.secret)
        .ok_or_else(|| GatewayError::UnknownSecret {
            secret: gateway.secret.clone(),
        })?
        .clone();
    // The path goes into srt's `deny_read` and into the agentgateway config.
    if let SecretSource::File(path) = &secret
        && !is_absolute(path)
    {
        return Err(GatewayError::RelativeSecretFile {
            secret: gateway.secret.clone(),
        });
    }
    if let SecretSource::File(path) = &secret
        && has_unsafe_char(path)
    {
        return Err(GatewayError::SecretFileControlChar {
            secret: gateway.secret.clone(),
        });
    }
    match gateway.provider {
        GatewayProvider::Anthropic => {
            if gateway.model.is_some() {
                return Err(GatewayError::ModelNeedsOpenAiCompatible);
            }
        }
        GatewayProvider::OpenAiCompatible => {
            if gateway.auth == GatewayAuth::Subscription {
                return Err(GatewayError::SubscriptionNeedsAnthropic);
            }
            if gateway.upstream.is_none() {
                return Err(GatewayError::OpenAiCompatibleNeedsUpstream);
            }
            let Some(model) = &gateway.model else {
                return Err(GatewayError::OpenAiCompatibleNeedsModel);
            };
            if model.is_empty()
                || model
                    .chars()
                    .any(|c| c.is_whitespace() || is_unsafe_char(c))
            {
                return Err(GatewayError::ModelInvalid);
            }
        }
    }
    if let Some(upstream) = &gateway.upstream {
        // The same checks as `model_proxy.url`, but a path is allowed and the srt host rules
        // do not apply.
        host_of_url(upstream).map_err(GatewayError::Upstream)?;
        // The URL checks leave the path unchecked, so a control character can still get here.
        if has_unsafe_char(upstream) {
            return Err(GatewayError::UpstreamControlChar);
        }
    }
    if let Some(launch) = &gateway.launch {
        // serve clears the gateway's environment, so only a file secret can reach it.
        if matches!(secret, SecretSource::Env(_)) {
            return Err(GatewayError::LaunchNeedsFileSecret);
        }
        for (field, path) in [("command", &launch.command), ("config", &launch.config)] {
            if !is_absolute(path) {
                return Err(GatewayError::LaunchPathNotAbsolute { field });
            }
            if has_unsafe_char(path) {
                return Err(GatewayError::LaunchControlChar { field });
            }
        }
        if let Some(user) = &launch.user {
            // One range check, the engine's, so the two cannot drift.
            if let Err(EngineConfigError::InvalidHarnessUser { field }) = user.validate() {
                return Err(GatewayError::LaunchUserRange { field });
            }
        }
    }
    let egress = gateway
        .egress
        .as_ref()
        .map(|egress| egress_plan(egress, port))
        .transpose()?;
    Ok(Some(GatewayPlan {
        egress,
        launch: gateway.launch.clone(),
        port,
        provider: gateway.provider,
        auth: gateway.auth,
        upstream: gateway.upstream.clone(),
        model: gateway.model.clone(),
        secret,
    }))
}

/// Check the `egress` section against the model port.
fn egress_plan(egress: &GatewayEgress, model_port: u16) -> Result<EgressPlan, GatewayError> {
    if egress.port == 0 {
        return Err(GatewayError::EgressPortRange);
    }
    if [model_port, READINESS_PORT, STATS_PORT].contains(&egress.port) {
        return Err(GatewayError::EgressPortClash);
    }
    if egress.hosts.is_empty() {
        return Err(GatewayError::EgressHostsEmpty);
    }
    if let Some(index) = egress.hosts.iter().position(|h| !is_plain_hostname(h)) {
        return Err(GatewayError::EgressHostInvalid { index });
    }
    Ok(EgressPlan {
        port: egress.port,
        hosts: egress
            .hosts
            .iter()
            .map(|h| h.to_ascii_lowercase())
            .collect(),
    })
}

/// A domain name of dot-separated labels (letters, digits, `-`; 1 to 63 characters; no edge `-`),
/// at most 253 characters, whose last label is not all digits (so not an IPv4 literal). No scheme,
/// port, path, wildcard or trailing dot.
fn is_plain_hostname(host: &str) -> bool {
    let label_ok = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    host.len() <= 253
        && host.split('.').all(label_ok)
        && !host
            .rsplit('.')
            .next()
            .is_some_and(|last| last.chars().all(|c| c.is_ascii_digit()))
}

/// The port of an `http` URL with no path. The caller has already run `host_of_url` on it.
fn listen_port(url: &str) -> Result<u16, GatewayError> {
    let rest = url
        .strip_prefix("http://")
        .ok_or(GatewayError::UrlNotHttp)?;
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    if !(path.is_empty() || path == "/") {
        return Err(GatewayError::UrlHasPath);
    }
    let (_, port) = authority
        .split_once(':')
        .ok_or(GatewayError::UrlPortMissing)?;
    // Digits only was checked by `host_of_url`; a huge value fails the parse.
    match port.parse::<u16>() {
        Ok(p) if p == READINESS_PORT || p == STATS_PORT => Err(GatewayError::UrlPortReserved),
        Ok(p) if p != 0 => Ok(p),
        _ => Err(GatewayError::UrlPortRange),
    }
}

/// Control characters (C0, DEL, C1) and the line and paragraph separators. They are
/// awkward in a YAML file and in a path, so `plan` refuses them.
pub(crate) fn has_unsafe_char(value: &str) -> bool {
    value.chars().any(is_unsafe_char)
}

fn is_unsafe_char(c: char) -> bool {
    c.is_control() || c == '\u{2028}' || c == '\u{2029}'
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ConfigError, ModelProxyUrlError};
    use crate::generate::{AGENTGATEWAY_CONFIG_PATH, generate_for};
    use crate::validate::{SAMPLE, load};
    use serde_json::{Value, json};

    const URL: &str = "http://model-proxy.workcell.internal:4000";
    const GW: &str = "    provider: anthropic\n    secret: example-model-key\n";

    /// The sample plus a model proxy with `gateway_lines` under `gateway:` and `sandbox` before it.
    fn yaml_with(sandbox: &str, url: &str, gateway_lines: &str) -> String {
        format!("{SAMPLE}{sandbox}model_proxy:\n  url: {url}\n  gateway:\n{gateway_lines}")
    }

    fn yaml(url: &str, gateway_lines: &str) -> String {
        yaml_with("", url, gateway_lines)
    }

    fn gateway_err(yaml: &str) -> GatewayError {
        match load(yaml).unwrap_err() {
            ConfigError::Gateway(e) => e,
            other => panic!("expected a gateway error, got {other:?}"),
        }
    }

    fn rendered(yaml: &str) -> String {
        let config = load(yaml).unwrap();
        // The agentgateway file does not depend on the harness; opencode works with every provider.
        let files = generate_for(&config, workcell_engine::HarnessKind::Opencode).unwrap();
        files
            .into_iter()
            .find(|f| f.path == AGENTGATEWAY_CONFIG_PATH)
            .unwrap()
            .contents
    }

    /// The rendered file parsed back with the loader's YAML crate.
    fn parsed(yaml: &str) -> Value {
        serde_saphyr::from_str(&rendered(yaml)).unwrap()
    }

    /// The document with the header allowlist removed, which has its own tests.
    fn without_allowlist(mut value: Value) -> Value {
        let removed = value["llm"].as_object_mut().unwrap().remove("policies");
        assert!(removed.is_some(), "no policies in {value}");
        value
    }

    #[test]
    fn a_valid_gateway_loads() {
        assert!(load(&yaml(URL, GW)).is_ok());
        let upstream = format!("{GW}    upstream: https://api.example.com/v1\n");
        assert!(load(&yaml(URL, &upstream)).is_ok());
    }

    #[test]
    fn https_is_refused_with_a_gateway() {
        let e = gateway_err(&yaml("https://model-proxy.workcell.internal:4000", GW));
        assert_eq!(e, GatewayError::UrlNotHttp);
    }

    #[test]
    fn the_port_is_required_and_must_be_in_range() {
        assert_eq!(
            gateway_err(&yaml("http://model-proxy.workcell.internal", GW)),
            GatewayError::UrlPortMissing
        );
        for port in ["0", "65536", "99999999999999999999", "00000"] {
            let url = format!("http://model-proxy.workcell.internal:{port}");
            assert_eq!(
                gateway_err(&yaml(&url, GW)),
                GatewayError::UrlPortRange,
                "{port}"
            );
        }
        for (port, want) in [("1", 1), ("65535", 65535), ("04000", 4000)] {
            let url = format!("http://model-proxy.workcell.internal:{port}");
            let value = parsed(&yaml(&url, GW));
            assert_eq!(value["gateways"]["models"]["port"], json!(want), "{port}");
        }
    }

    #[test]
    fn the_url_may_not_have_a_path_but_one_trailing_slash_is_fine() {
        for path in ["/v1", "/v1/", "//", "/a/b"] {
            let url = format!("{URL}{path}");
            assert_eq!(
                gateway_err(&yaml(&url, GW)),
                GatewayError::UrlHasPath,
                "{path}"
            );
        }
        let value = parsed(&yaml(&format!("{URL}/"), GW));
        assert_eq!(value["gateways"]["models"]["port"], json!(4000));
    }

    #[test]
    fn an_unknown_secret_is_refused_and_named() {
        let e = gateway_err(&yaml(
            URL,
            "    provider: anthropic\n    secret: not-there\n",
        ));
        assert_eq!(
            e,
            GatewayError::UnknownSecret {
                secret: "not-there".into()
            }
        );
        assert!(e.to_string().contains("not-there"));
    }

    #[test]
    fn a_bad_upstream_is_refused() {
        for (upstream, want) in [
            ("ftp://api.example.com", ModelProxyUrlError::Scheme),
            ("api.example.com", ModelProxyUrlError::Scheme),
            (
                "https://user@api.example.com/v1",
                ModelProxyUrlError::UserInfo,
            ),
            (
                "https://api.example.com/v1?x=1",
                ModelProxyUrlError::QueryOrFragment,
            ),
            (
                "https://api.example.com/v1#f",
                ModelProxyUrlError::QueryOrFragment,
            ),
            ("https://", ModelProxyUrlError::EmptyHost),
            ("https://api.example.com:80a", ModelProxyUrlError::BadPort),
        ] {
            let lines = format!("{GW}    upstream: \"{upstream}\"\n");
            assert_eq!(
                gateway_err(&yaml(URL, &lines)),
                GatewayError::Upstream(want),
                "{upstream}"
            );
        }
    }

    #[test]
    fn an_upstream_may_have_a_path_and_ignores_the_srt_host_rules() {
        for upstream in [
            "https://api.example.com/v1",
            "https://api.example.com/v1/",
            "http://api.example.com:8080/a/b",
            "http://localhost:9000",
            "http://192.0.2.10:9000/v1",
        ] {
            let lines = format!("{GW}    upstream: {upstream}\n");
            assert!(load(&yaml(URL, &lines)).is_ok(), "{upstream}");
        }
    }

    #[test]
    fn unknown_keys_providers_and_missing_keys_are_refused() {
        for lines in [
            format!("{GW}    extra: 1\n"),
            "    provider: openai\n    secret: example-model-key\n".to_string(),
            "    secret: example-model-key\n".to_string(),
            "    provider: anthropic\n".to_string(),
            format!("{GW}    secret: example-model-key\n"),
        ] {
            assert!(
                matches!(
                    load(&yaml(URL, &lines)).unwrap_err(),
                    ConfigError::Yaml { .. } | ConfigError::DuplicateKey { .. }
                ),
                "{lines}"
            );
        }
    }

    #[test]
    fn a_relative_secret_file_is_refused_only_for_the_gateway_secret() {
        let relative = yaml(URL, GW).replace(
            "file: /run/secrets/example-model-key",
            "file: run/secrets/example-model-key",
        );
        let e = gateway_err(&relative);
        assert_eq!(
            e,
            GatewayError::RelativeSecretFile {
                secret: "example-model-key".into()
            }
        );
        assert!(e.to_string().contains("example-model-key"));
        assert!(!e.to_string().contains("run/secrets"));
        // The same secret without a gateway keeps today's rules.
        let without = format!("{SAMPLE}model_proxy:\n  url: {URL}\n").replace(
            "file: /run/secrets/example-model-key",
            "file: run/secrets/example-model-key",
        );
        assert!(load(&without).is_ok());
        // An env secret needs no path.
        let env = "    provider: anthropic\n    secret: example-git-token\n";
        assert!(load(&yaml(URL, env)).is_ok());
    }

    #[test]
    fn the_srt_host_rules_still_apply_with_a_gateway() {
        for (url, want) in [
            (
                "http://modelproxy:4000",
                ModelProxyUrlError::SingleLabelUnderSrt,
            ),
            (
                "http://localhost:4000",
                ModelProxyUrlError::SingleLabelUnderSrt,
            ),
            ("http://10.0.0.5:4000", ModelProxyUrlError::Ipv4UnderSrt),
        ] {
            assert!(
                matches!(
                    load(&yaml(url, GW)).unwrap_err(),
                    ConfigError::ModelProxyUrl(w) if w == want
                ),
                "{url}"
            );
        }
        // Not under `sandbox: none`.
        let none = yaml_with("sandbox:\n  kind: none\n", "http://localhost:4000", GW);
        assert!(load(&none).is_ok());
    }

    #[test]
    fn the_rendered_file_round_trips() {
        let upstream = format!("{GW}    upstream: https://api.example.com/v1\n");
        let value = without_allowlist(parsed(&yaml(URL, &upstream)));
        assert_eq!(
            value,
            json!({
                "config": {
                    "adminAddr": "off",
                    "readinessAddr": "127.0.0.1:15021",
                    "statsAddr": "127.0.0.1:15020"
                },
                "frontendPolicies": {"http": {"normalize": PATH_NORMALIZE}},
                "gateways": {"models": {"port": 4000, "bindAddress": "127.0.0.1"}},
                "llm": {
                    "gateways": "models",
                    "models": [{
                        "name": "*",
                        "provider": "anthropic",
                        "params": {
                            "baseUrl": "https://api.example.com/v1",
                            "apiKey": {"file": "/run/secrets/example-model-key"}
                        }
                    }]
                }
            })
        );
    }

    const SUB: &str =
        "    provider: anthropic\n    secret: example-model-key\n    auth: subscription\n";
    const SUB_ENV: &str =
        "    provider: anthropic\n    secret: example-git-token\n    auth: subscription\n";

    #[test]
    fn auth_defaults_to_api_key() {
        let implicit = rendered(&yaml(URL, GW));
        let explicit = rendered(&yaml(URL, &format!("{GW}    auth: api-key\n")));
        assert_eq!(implicit, explicit);
        let value = parsed(&yaml(URL, GW));
        let model = &value["llm"]["models"][0];
        assert!(model.get("auth").is_none());
        // The allowlist is there, the subscription beta `set` is not.
        for entry in conditional(&value) {
            assert!(entry["request"].get("set").is_none());
        }
        assert!(model["params"].get("apiKey").is_some());
    }

    #[test]
    fn an_unknown_auth_value_is_refused() {
        for bad in ["bearer", "oauth", "API-KEY", "\"\"", "1"] {
            let lines = format!("{GW}    auth: {bad}\n");
            assert!(
                matches!(
                    load(&yaml(URL, &lines)).unwrap_err(),
                    ConfigError::Yaml { .. }
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_subscription_file_secret_round_trips_exactly() {
        let lines = format!("{SUB}    upstream: https://api.example.com/v1\n");
        let value = parsed(&yaml(URL, &lines));
        for entry in conditional(&value) {
            assert_eq!(
                entry["request"]["set"],
                json!({"anthropic-beta": OAUTH_BETA_CEL})
            );
        }
        let value = without_allowlist(value);
        assert_eq!(
            value,
            json!({
                "config": {
                    "adminAddr": "off",
                    "readinessAddr": "127.0.0.1:15021",
                    "statsAddr": "127.0.0.1:15020"
                },
                "frontendPolicies": {"http": {"normalize": PATH_NORMALIZE}},
                "gateways": {"models": {"port": 4000, "bindAddress": "127.0.0.1"}},
                "llm": {
                    "gateways": "models",
                    "models": [{
                        "name": "*",
                        "provider": "anthropic",
                        "params": {"baseUrl": "https://api.example.com/v1"},
                        "auth": {"key": {
                            "value": {"file": "/run/secrets/example-model-key"},
                            "location": {"header": {
                                "name": "Authorization",
                                "prefix": "Bearer "
                            }}
                        }}
                    }]
                }
            })
        );
        assert_eq!(
            conditional(&parsed(&yaml(URL, &lines)))[0]["request"]["set"]["anthropic-beta"],
            json!(
                "\"anthropic-beta\" in request.headers ? (request.headers[\"anthropic-beta\"].contains(\"oauth-2025-04-20\") ? request.headers[\"anthropic-beta\"] : request.headers[\"anthropic-beta\"] + \",oauth-2025-04-20\") : \"oauth-2025-04-20\""
            )
        );
    }

    #[test]
    fn a_subscription_without_an_upstream_has_no_params() {
        let value = parsed(&yaml(URL, SUB));
        let model = &value["llm"]["models"][0];
        assert!(model.get("params").is_none(), "{model}");
        assert_eq!(
            model["auth"]["key"]["value"],
            json!({"file": "/run/secrets/example-model-key"})
        );
    }

    #[test]
    fn a_subscription_env_secret_is_a_plain_reference() {
        let text = rendered(&yaml(URL, SUB_ENV));
        assert!(text.contains("value: $EXAMPLE_GIT_TOKEN\n"), "{text}");
        assert!(!text.contains("file:"), "{text}");
        let value = parsed(&yaml(URL, SUB_ENV));
        assert_eq!(
            value["llm"]["models"][0]["auth"]["key"]["value"],
            json!("$EXAMPLE_GIT_TOKEN")
        );
    }

    #[test]
    fn subscription_mode_has_no_api_key_and_api_key_mode_has_no_auth_or_policies() {
        let sub = rendered(&yaml(URL, SUB));
        assert!(!sub.contains("apiKey"), "{sub}");
        let key = rendered(&yaml(URL, GW));
        for needle in ["auth:", "Authorization", "oauth-2025-04-20", "set:"] {
            assert!(!key.contains(needle), "{needle} in {key}");
        }
    }

    #[test]
    fn the_checks_apply_to_subscription_mode_too() {
        let relative = yaml(URL, SUB).replace(
            "file: /run/secrets/example-model-key",
            "file: run/secrets/example-model-key",
        );
        assert_eq!(
            gateway_err(&relative),
            GatewayError::RelativeSecretFile {
                secret: "example-model-key".into()
            }
        );
        assert_eq!(
            gateway_err(&yaml(
                URL,
                "    provider: anthropic\n    secret: gone\n    auth: subscription\n"
            )),
            GatewayError::UnknownSecret {
                secret: "gone".into()
            }
        );
        let lines = format!("{SUB}    upstream: ftp://api.example.com\n");
        assert_eq!(
            gateway_err(&yaml(URL, &lines)),
            GatewayError::Upstream(ModelProxyUrlError::Scheme)
        );
    }

    const OAI: &str = "    provider: openai-compatible\n    secret: example-model-key\n    upstream: http://models.example.com:8000/v1\n    model: example-model\n";

    #[test]
    fn an_openai_compatible_file_secret_round_trips_exactly() {
        let value = without_allowlist(parsed(&yaml(URL, OAI)));
        assert_eq!(
            value,
            json!({
                "config": {
                    "adminAddr": "off",
                    "readinessAddr": "127.0.0.1:15021",
                    "statsAddr": "127.0.0.1:15020"
                },
                "frontendPolicies": {"http": {"normalize": PATH_NORMALIZE}},
                "gateways": {"models": {"port": 4000, "bindAddress": "127.0.0.1"}},
                "llm": {
                    "gateways": "models",
                    "models": [{
                        "name": "*",
                        "provider": "openAI",
                        "params": {
                            "baseUrl": "http://models.example.com:8000/v1",
                            "apiKey": {"file": "/run/secrets/example-model-key"}
                        }
                    }]
                }
            })
        );
        let text = rendered(&yaml(URL, OAI));
        for needle in ["example-model\n", "auth:", "anthropic", "set:"] {
            assert!(!text.contains(needle), "{needle} in {text}");
        }
    }

    #[test]
    fn an_openai_compatible_env_secret_is_a_plain_reference() {
        let lines = OAI.replace("example-model-key", "example-git-token");
        let text = rendered(&yaml(URL, &lines));
        assert!(text.contains("apiKey: $EXAMPLE_GIT_TOKEN\n"), "{text}");
        assert!(!text.contains("file:"), "{text}");
    }

    #[test]
    fn the_openai_compatible_plan_exposes_the_model() {
        let config = load(&yaml(URL, OAI)).unwrap();
        let gateway = plan(&config).unwrap().unwrap();
        assert_eq!(gateway.model(), Some("example-model"));
        let config = load(&yaml(URL, GW)).unwrap();
        assert_eq!(plan(&config).unwrap().unwrap().model(), None);
    }

    #[test]
    fn openai_compatible_with_subscription_is_refused() {
        let lines = format!("{OAI}    auth: subscription\n");
        assert_eq!(
            gateway_err(&yaml(URL, &lines)),
            GatewayError::SubscriptionNeedsAnthropic
        );
        assert!(load(&yaml(URL, &format!("{OAI}    auth: api-key\n"))).is_ok());
    }

    #[test]
    fn openai_compatible_needs_an_upstream_and_a_model() {
        let no_upstream =
            "    provider: openai-compatible\n    secret: example-model-key\n    model: m\n";
        assert_eq!(
            gateway_err(&yaml(URL, no_upstream)),
            GatewayError::OpenAiCompatibleNeedsUpstream
        );
        let no_model = "    provider: openai-compatible\n    secret: example-model-key\n    upstream: http://models.example.com:8000/v1\n";
        assert_eq!(
            gateway_err(&yaml(URL, no_model)),
            GatewayError::OpenAiCompatibleNeedsModel
        );
    }

    #[test]
    fn a_bad_model_is_refused_without_printing_it() {
        for bad in [
            "\"\"",
            "\"a b\"",
            "\" m\"",
            "\"a\\tb\"",
            "\"a\\u007fb\"",
            "\"a\\u2028b\"",
        ] {
            let lines = OAI.replace("model: example-model", &format!("model: {bad}"));
            let e = gateway_err(&yaml(URL, &lines));
            assert_eq!(e, GatewayError::ModelInvalid, "{bad}");
            assert!(!e.to_string().contains("a b"));
        }
        for good in ["org/model:8b", "Model_1.5-q4"] {
            let lines = OAI.replace("model: example-model", &format!("model: \"{good}\""));
            assert!(load(&yaml(URL, &lines)).is_ok(), "{good}");
        }
    }

    #[test]
    fn anthropic_with_a_model_is_refused() {
        let lines = format!("{GW}    model: example-model\n");
        assert_eq!(
            gateway_err(&yaml(URL, &lines)),
            GatewayError::ModelNeedsOpenAiCompatible
        );
    }

    #[test]
    fn the_checks_apply_to_openai_compatible_too() {
        let relative = yaml(URL, OAI).replace(
            "file: /run/secrets/example-model-key",
            "file: run/secrets/example-model-key",
        );
        assert_eq!(
            gateway_err(&relative),
            GatewayError::RelativeSecretFile {
                secret: "example-model-key".into()
            }
        );
        assert_eq!(
            gateway_err(&yaml(URL, &OAI.replace("example-model-key", "gone"))),
            GatewayError::UnknownSecret {
                secret: "gone".into()
            }
        );
        let bad = OAI.replace(
            "http://models.example.com:8000/v1",
            "ftp://models.example.com",
        );
        assert_eq!(
            gateway_err(&yaml(URL, &bad)),
            GatewayError::Upstream(ModelProxyUrlError::Scheme)
        );
        assert_eq!(
            gateway_err(&yaml("http://model-proxy.workcell.internal:15021", OAI)),
            GatewayError::UrlPortReserved
        );
    }

    #[test]
    fn openai_compatible_carries_the_management_baseline() {
        use workcell_engine::HarnessKind;
        // Claude Code is refused with this provider.
        for harness in [HarnessKind::Opencode] {
            for secret in ["example-model-key", "example-git-token"] {
                let lines = OAI.replace("example-model-key", secret);
                let config = load(&yaml(URL, &lines)).unwrap();
                let files = generate_for(&config, harness).unwrap();
                let file = files
                    .iter()
                    .find(|f| f.path == AGENTGATEWAY_CONFIG_PATH)
                    .unwrap();
                let value: Value = serde_saphyr::from_str(&file.contents).unwrap();
                assert_eq!(value["config"]["adminAddr"], json!("off"));
                assert_eq!(value["config"]["readinessAddr"], json!("127.0.0.1:15021"));
                assert_eq!(value["config"]["statsAddr"], json!("127.0.0.1:15020"));
                assert_eq!(
                    value["gateways"]["models"]["bindAddress"],
                    json!("127.0.0.1")
                );
            }
        }
    }

    /// Every string in the document, at any depth.
    fn strings(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::String(s) => out.push(s.clone()),
            Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
            Value::Object(map) => map.values().for_each(|v| strings(v, out)),
            _ => {}
        }
    }

    #[test]
    fn every_generated_file_carries_the_management_baseline() {
        use workcell_engine::HarnessKind;
        let secrets = ["example-model-key", "example-git-token"];
        for harness in [HarnessKind::ClaudeCode, HarnessKind::Opencode] {
            for secret in secrets {
                for upstream in [false, true] {
                    for auth in ["api-key", "subscription"] {
                        let mut lines = format!(
                            "    provider: anthropic\n    secret: {secret}\n    auth: {auth}\n"
                        );
                        if upstream {
                            lines.push_str("    upstream: https://api.example.com/v1\n");
                        }
                        let config = load(&yaml(URL, &lines)).unwrap();
                        let files = generate_for(&config, harness).unwrap();
                        let file = files
                            .iter()
                            .find(|f| f.path == AGENTGATEWAY_CONFIG_PATH)
                            .unwrap();
                        let value: Value = serde_saphyr::from_str(&file.contents).unwrap();
                        let label = format!("{harness:?} {secret} {upstream} {auth}");
                        assert_eq!(value["config"]["adminAddr"], json!("off"), "{label}");
                        for key in ["readinessAddr", "statsAddr"] {
                            let addr = value["config"][key].as_str().unwrap();
                            assert!(addr.starts_with("127.0.0.1:"), "{label} {key} {addr}");
                        }
                        assert_eq!(
                            value["config"]["readinessAddr"],
                            json!(format!("127.0.0.1:{READINESS_PORT}")),
                            "{label}"
                        );
                        assert_eq!(
                            value["config"]["statsAddr"],
                            json!(format!("127.0.0.1:{STATS_PORT}")),
                            "{label}"
                        );
                        assert_eq!(
                            value["gateways"]["models"]["bindAddress"],
                            json!("127.0.0.1"),
                            "{label}"
                        );
                        assert_eq!(conditional(&value).len(), 8, "{label}");
                        assert!(value.get("binds").is_none(), "{label}");
                        let mut all = Vec::new();
                        strings(&value, &mut all);
                        for s in all {
                            for bad in ["0.0.0.0", "[::]", "*:"] {
                                assert!(!s.starts_with(bad), "{label}: {s}");
                            }
                        }
                    }
                }
            }
        }
    }

    fn conditional(value: &Value) -> &Vec<Value> {
        value["llm"]["policies"]["transformations"]["conditional"]
            .as_array()
            .unwrap_or_else(|| panic!("no conditional allowlist in {value}"))
    }

    /// The optional headers an entry's condition tests, in order.
    fn tested(entry: &Value) -> Vec<String> {
        match entry.get("condition") {
            None => Vec::new(),
            Some(c) => c
                .as_str()
                .unwrap()
                .split(" && ")
                .map(|part| {
                    part.strip_suffix(" in request.headers")
                        .and_then(|p| p.strip_prefix('"'))
                        .and_then(|p| p.strip_suffix('"'))
                        .unwrap_or_else(|| panic!("odd condition part {part}"))
                        .to_string()
                })
                .collect(),
        }
    }

    /// Every `request.headers["x"]` read in `replace` is guarded: by the entry's condition, or by
    /// the `"x" in request.headers ? ` right before it.
    fn assert_no_unguarded_read(entry: &Value, label: &str) {
        let replace = entry["request"]["replace"].as_str().unwrap();
        let tested = tested(entry);
        let mut rest = replace;
        let mut offset = 0;
        while let Some(i) = rest.find("request.headers[\"") {
            let after = &rest[i + "request.headers[\"".len()..];
            let name = &after[..after.find('"').unwrap()];
            let before = &replace[..offset + i];
            let inline = format!("\"{name}\" in request.headers ? ");
            assert!(
                tested.iter().any(|t| t == name) || before.ends_with(&inline),
                "{label}: unguarded read of {name} in {replace}"
            );
            let skip = i + "request.headers[\"".len();
            offset += skip;
            rest = &rest[skip..];
        }
    }

    #[test]
    fn every_rendering_has_the_full_guarded_allowlist() {
        let anthropic_keep = ["accept", "anthropic-beta", "user-agent"];
        let openai_keep = ["accept", "user-agent"];
        let cases = [
            ("api-key", GW.to_string(), true),
            ("subscription", SUB.to_string(), true),
            ("subscription env", SUB_ENV.to_string(), true),
            (
                "api-key upstream",
                format!("{GW}    upstream: https://api.example.com/v1\n"),
                true,
            ),
            ("openai", OAI.to_string(), false),
            (
                "openai env",
                OAI.replace("example-model-key", "example-git-token"),
                false,
            ),
        ];
        for (label, lines, anthropic) in cases {
            let value = parsed(&yaml(URL, &lines));
            let entries = conditional(&value);
            let keep: &[&str] = if anthropic {
                &anthropic_keep
            } else {
                &openai_keep
            };
            assert_eq!(entries.len(), 1 << keep.len(), "{label}");
            // Every present/absent combination appears exactly once, the empty one last.
            let mut seen: Vec<Vec<String>> = entries.iter().map(tested).collect();
            assert!(seen.last().unwrap().is_empty(), "{label}");
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), entries.len(), "{label}");
            for combo in &seen {
                assert!(combo.iter().all(|h| keep.contains(&h.as_str())), "{label}");
            }
            for entry in entries {
                assert_no_unguarded_read(entry, label);
                let replace = entry["request"]["replace"].as_str().unwrap();
                for dropped in ["cookie", "authorization", "x-api-key", "x-stainless"] {
                    assert!(!replace.contains(dropped), "{label}: {dropped}");
                }
                // The replace map holds exactly the tested headers plus the always-guarded ones.
                for h in tested(entry) {
                    assert!(replace.contains(&format!("\"{h}\": request.headers[\"{h}\"]")));
                }
                assert!(
                    replace.contains("\"content-type\": \"content-type\" in request.headers ?")
                );
                assert_eq!(
                    replace.contains("anthropic-version"),
                    anthropic,
                    "{label}: {replace}"
                );
                assert_eq!(
                    replace.contains("anthropic-beta"),
                    anthropic && tested(entry).contains(&"anthropic-beta".to_string())
                );
            }
        }
    }

    #[test]
    fn the_anthropic_version_defaults_when_the_client_sends_none() {
        let value = parsed(&yaml(URL, GW));
        let last = conditional(&value).last().unwrap();
        assert_eq!(
            last["request"]["replace"],
            json!(
                "{\"content-type\": \"content-type\" in request.headers ? request.headers[\"content-type\"] : \"application/json\", \"anthropic-version\": \"anthropic-version\" in request.headers ? request.headers[\"anthropic-version\"] : \"2023-06-01\"}"
            )
        );
        assert!(last.get("condition").is_none());
    }

    #[test]
    fn subscription_entries_all_carry_the_beta_set_and_api_key_entries_none() {
        let sub = parsed(&yaml(URL, SUB));
        assert_eq!(conditional(&sub).len(), 8);
        for entry in conditional(&sub) {
            assert_eq!(
                entry["request"]["set"],
                json!({"anthropic-beta": OAUTH_BETA_CEL})
            );
        }
        for lines in [GW, OAI] {
            for entry in conditional(&parsed(&yaml(URL, lines))) {
                assert!(entry["request"].get("set").is_none());
            }
        }
    }

    const EGRESS: &str =
        "    egress:\n      port: 4443\n      hosts: [example.com, Api.Example.org]\n";

    #[test]
    fn egress_is_off_by_default() {
        for lines in [GW, SUB, OAI] {
            let text = rendered(&yaml(URL, lines));
            assert!(!text.contains("binds"), "{text}");
            assert!(!text.contains("4443") && !text.contains("tunnelProtocol"));
        }
    }

    #[test]
    fn egress_renders_a_pinned_connect_listener_and_a_host_allowlist() {
        let value = parsed(&yaml(URL, &format!("{GW}{EGRESS}")));
        assert_eq!(
            value["binds"],
            json!([
                {"port": 4443, "tunnelProtocol": "connect", "listeners": []},
                {"mode": "internal", "listeners": [{
                    "name": "public-egress",
                    "hostname": "*",
                    "protocol": "TLS",
                    "tcpRoutes": [{
                        "name": "allowlist",
                        "hostnames": ["example.com", "api.example.org"],
                        "backends": [{"dynamic": {
                            "target": "destination.port == 443 ? destination.hostname + \":443\" : \"\""
                        }}]
                    }]
                }]}
            ])
        );
        // The model listener and the allowlist are unchanged by it.
        assert_eq!(
            value["gateways"]["models"]["bindAddress"],
            json!("127.0.0.1")
        );
        assert_eq!(conditional(&value).len(), 8);
    }

    #[test]
    fn a_bad_egress_is_refused() {
        let egress = |body: &str| gateway_err(&yaml(URL, &format!("{GW}    egress:\n{body}")));
        assert_eq!(
            egress("      port: 0\n      hosts: [example.com]\n"),
            GatewayError::EgressPortRange
        );
        for port in [4000, 15020, 15021] {
            assert_eq!(
                egress(&format!("      port: {port}\n      hosts: [example.com]\n")),
                GatewayError::EgressPortClash,
                "{port}"
            );
        }
        assert_eq!(
            egress("      port: 4443\n      hosts: []\n"),
            GatewayError::EgressHostsEmpty
        );
        for bad in [
            "https://example.com",
            "example.com:443",
            "example.com/x",
            "\"*.example.com\"",
            "\"*\"",
            "example.com.",
            "a..b",
            "-a.example.com",
            "192.0.2.1",
            "\"\"",
            "\"a b.example.com\"",
        ] {
            assert_eq!(
                egress(&format!(
                    "      port: 4443\n      hosts: [example.com, {bad}]\n"
                )),
                GatewayError::EgressHostInvalid { index: 1 },
                "{bad}"
            );
        }
        // Out-of-range port, a missing field and an unknown field fail at the YAML layer.
        for body in [
            "      port: 70000\n      hosts: [example.com]\n",
            "      hosts: [example.com]\n",
            "      port: 4443\n",
            "      port: 4443\n      hosts: [example.com]\n      extra: 1\n",
        ] {
            let result = load(&yaml(URL, &format!("{GW}    egress:\n{body}")));
            assert!(matches!(result, Err(ConfigError::Yaml { .. })), "{body}");
        }
    }

    #[test]
    fn the_reserved_management_ports_are_refused() {
        for port in [READINESS_PORT, STATS_PORT] {
            let url = format!("http://model-proxy.workcell.internal:{port}");
            let e = gateway_err(&yaml(&url, GW));
            assert_eq!(e, GatewayError::UrlPortReserved, "{port}");
            let shown = e.to_string();
            assert!(shown.contains("15020") && shown.contains("15021"));
            assert!(!shown.contains("model-proxy.workcell.internal") && !shown.contains("://"));
        }
        // The neighbours are fine.
        for port in [15019, 15022] {
            let url = format!("http://model-proxy.workcell.internal:{port}");
            assert!(load(&yaml(&url, GW)).is_ok(), "{port}");
        }
    }

    #[test]
    fn values_that_need_quoting_round_trip_exactly() {
        for path in [
            "/run/secrets/my key",
            "/run/secrets/a: b",
            "/run/secrets/a #b",
            "/run/secrets/#x",
            "/run/secrets/q\"b\\c",
            "/run/secrets/it's",
            "/run/secrets/ü-é",
            "/run/secrets/-dash",
            "/run/secrets/a:",
            "/run/secrets/a ",
            "/run/secrets/ a",
            "/run/secrets/a\u{feff}b",
            "/run/secrets/a\u{a0}b",
            "/run/secrets/a\u{200b}b",
        ] {
            let source = serde_json::to_string(path).unwrap();
            let text = yaml(URL, GW).replace(
                "file: /run/secrets/example-model-key",
                &format!("file: {source}"),
            );
            let upstream = "https://api.example.com/v1/";
            let text = text.replace(GW, &format!("{GW}    upstream: {upstream}\n"));
            let value = parsed(&text);
            let params = &value["llm"]["models"][0]["params"];
            assert_eq!(params["apiKey"]["file"], json!(path), "{path}");
            assert_eq!(params["baseUrl"], json!(upstream));
        }
    }

    #[test]
    fn an_upstream_ending_in_a_colon_round_trips() {
        let upstream = "https://api.example.com/v1:";
        let lines = format!("{GW}    upstream: \"{upstream}\"\n");
        let value = parsed(&yaml(URL, &lines));
        assert_eq!(
            value["llm"]["models"][0]["params"]["baseUrl"],
            json!(upstream)
        );
    }

    #[test]
    fn control_characters_are_refused_in_the_key_path_and_the_upstream() {
        for bad in [
            "\\u007f", "\\u0085", "\\u009f", "\\u2028", "\\u2029", "\\u0001", "\\t",
        ] {
            let file = format!("\"/run/secrets/a{bad}b\"");
            let text = yaml(URL, GW).replace(
                "file: /run/secrets/example-model-key",
                &format!("file: {file}"),
            );
            assert_eq!(
                gateway_err(&text),
                GatewayError::SecretFileControlChar {
                    secret: "example-model-key".into()
                },
                "{bad}"
            );
            let lines = format!("{GW}    upstream: \"https://api.example.com/v1/a{bad}b\"\n");
            assert_eq!(
                gateway_err(&yaml(URL, &lines)),
                GatewayError::UpstreamControlChar,
                "{bad}"
            );
        }
        // Without a gateway the file path keeps today's rules.
        let without = format!("{SAMPLE}model_proxy:\n  url: {URL}\n").replace(
            "file: /run/secrets/example-model-key",
            "file: \"/run/secrets/a\\u007fb\"",
        );
        assert!(load(&without).is_ok());
    }

    #[test]
    fn an_env_secret_round_trips_as_a_reference() {
        let env = "    provider: anthropic\n    secret: example-git-token\n";
        let value = parsed(&yaml(URL, env));
        let params = &value["llm"]["models"][0]["params"];
        assert_eq!(params["apiKey"], json!("$EXAMPLE_GIT_TOKEN"));
        assert!(params.get("baseUrl").is_none());
    }

    #[test]
    fn values_yaml_could_misread_round_trip_as_strings() {
        let env = "    provider: anthropic\n    secret: example-git-token\n";
        for name in ["NULL", "TRUE", "FALSE", "Y", "N", "ON", "OFF", "YES", "NO"] {
            let text =
                yaml(URL, env).replace("env: EXAMPLE_GIT_TOKEN", &format!("env: \"{name}\""));
            let value = parsed(&text);
            let key = &value["llm"]["models"][0]["params"]["apiKey"];
            assert_eq!(key, &json!(format!("${name}")), "{name}");
        }
        let value = parsed(&yaml(URL, GW));
        assert_eq!(value["llm"]["models"][0]["name"], json!("*"));
    }

    #[test]
    fn the_file_is_lf_with_one_trailing_newline() {
        let text = rendered(&yaml(URL, GW));
        assert!(text.ends_with("file: /run/secrets/example-model-key\n"));
        assert!(!text.ends_with("\n\n") && !text.contains('\r'));
    }

    #[test]
    fn new_error_messages_never_quote_a_url_a_path_or_a_variable() {
        let upstream_url = "https://api.example.com/v1";
        let cases = [
            yaml("https://model-proxy.workcell.internal:4000", GW),
            yaml("http://model-proxy.workcell.internal", GW),
            yaml("http://model-proxy.workcell.internal:0", GW),
            yaml("http://model-proxy.workcell.internal:4000/v1", GW),
            yaml(
                URL,
                &format!("{GW}    upstream: ftp://api.example.com/v1\n"),
            ),
            yaml(
                URL,
                &format!("{GW}    upstream: https://user@api.example.com/v1\n"),
            ),
            yaml(
                URL,
                &format!("{GW}    upstream: https://api.example.com/v1?x=1\n"),
            ),
            yaml(URL, "    provider: anthropic\n    secret: gone\n"),
            yaml(URL, GW).replace(
                "file: /run/secrets/example-model-key",
                "file: \"/run/secrets/a\\u007fb\"",
            ),
            yaml(
                URL,
                &format!("{GW}    upstream: \"https://api.example.com/v1/\\u0085\"\n"),
            ),
            yaml(URL, GW).replace(
                "file: /run/secrets/example-model-key",
                "file: run/secrets/example-model-key",
            ),
            yaml(URL, &format!("{GW}    upstream: \"{upstream_url}\"\n"))
                .replace("secret: example-model-key", "secret: example-git-token")
                .replace("https://api.example.com/v1", "https://api.example.com/v1?q"),
        ];
        for case in cases {
            let e = load(&case).unwrap_err();
            let text = format!("{e} {e:?}");
            let shown = e.to_string();
            for needle in [
                "model-proxy.workcell.internal",
                "api.example.com",
                "run/secrets",
                "EXAMPLE_GIT_TOKEN",
                "://",
            ] {
                assert!(!shown.contains(needle), "{needle} in {shown}");
            }
            assert!(!text.contains("user@"), "{text}");
        }
    }

    /// Every path, from the top of the document, to a key named `key`.
    fn paths_of(value: &Value, key: &str, prefix: &str, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (name, child) in map {
                    let path = format!("{prefix}/{name}");
                    if name == key {
                        out.push(path.clone());
                    }
                    paths_of(child, key, &path, out);
                }
            }
            Value::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    paths_of(child, key, &format!("{prefix}/{i}"), out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn path_normalisation_is_once_at_the_top_level_in_every_kind_of_file() {
        const FORGE: &str = "forge:\n  git:\n    port: 4101\n    upstream: https://forge.example.com\n    repository: acme/allowed\n    secret: example-forge-basic\n";
        const EGRESS: &str = "    egress:\n      port: 4443\n      hosts: [example.com]\n";
        let forge_secret = "  example-forge-basic:\n    file: /run/secrets/example-forge-basic\n";
        for provider in [GW, SUB, OAI] {
            for egress in ["", EGRESS] {
                for forge in ["", FORGE] {
                    // The forge secret continues the sample's `secrets` map.
                    let text = format!(
                        "{SAMPLE}{forge_secret}model_proxy:\n  url: {URL}\n  gateway:\n{provider}{egress}{forge}"
                    );
                    let file = rendered(&text);
                    let value = parsed(&text);
                    assert_eq!(value.get("routes").is_some(), !forge.is_empty(), "{file}");
                    assert_eq!(value.get("binds").is_some(), !egress.is_empty(), "{file}");
                    assert_eq!(
                        value["frontendPolicies"]["http"]["normalize"],
                        json!([
                            "dotSegment",
                            "decodeUnreserved",
                            "mergeSlash",
                            "rejectEscapedSlash"
                        ]),
                        "{file}"
                    );
                    for (key, want) in [
                        ("frontendPolicies", "/frontendPolicies"),
                        ("normalize", "/frontendPolicies/http/normalize"),
                    ] {
                        let mut found = Vec::new();
                        paths_of(&value, key, "", &mut found);
                        assert_eq!(found, [want], "{file}");
                        assert_eq!(file.matches(key).count(), 1, "{file}");
                    }
                    let at = |line: &str| file.find(line).unwrap_or_else(|| panic!("{file}"));
                    assert!(at("config:\n") < at("\nfrontendPolicies:\n"), "{file}");
                    assert!(at("\nfrontendPolicies:\n") < at("\ngateways:\n"), "{file}");
                }
            }
        }
    }
}
