//! The API routes: the rules for `forge.api`, the gateway's `api` listener and one route per
//! operation (docs/adr/0040-http-step.md, sections 3 and 4). Each named endpoint follows the same
//! rules and gets a listener and routes of the same kind (docs/adr/0041-ci-over-http.md, section
//! 3). The rules for the base path and the operations are the engine's.
//!
//! The generated routes hold the path of the credential file, never the value.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use thiserror::Error;
use workcell_engine::{
    ForgeApiConfig, ForgeApiError, ForgeOperation, PathSegment, check_base_path, check_operations,
};

use crate::endpoints::EndpointPlan;
use crate::error::ForgeError;
use crate::forge::{
    Backend, BackendTls, GitRoutePlan, Match, PathMatch, RequestReplace, Route, RoutePolicies,
    RouteTransformations,
};
use crate::gateway::{
    Auth, AuthKey, GatewayPlan, HeaderLocation, Location, READINESS_PORT, STATS_PORT, SecretRef,
    has_unsafe_char,
};
use crate::model::{ForgeApi, SandboxKind, SecretSource, WorkcellConfig};
use crate::validate::is_absolute;

/// The name of the gateway listener the API routes are on.
const LISTENER: &str = "api";

/// The most header names the operator may list.
const MAX_HEADERS: usize = 4;

/// The headers every route passes on: the four the engine sets itself, and `accept`.
const BASE_HEADERS: [&str; 5] = [
    "content-type",
    "content-length",
    "host",
    "user-agent",
    "accept",
];

/// Why a `forge.api` section was refused. None of these messages quotes a URL or a secret's
/// source.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ForgeApiSectionError {
    /// There is no `model_proxy.gateway`, so no agentgateway config is generated.
    #[error("it needs model_proxy.gateway: the route is served by the generated gateway")]
    NeedsGateway,
    /// The sandbox kind is `none`.
    #[error("it is not allowed with sandbox kind `none`: every step could reach the route")]
    NoSandbox,
    /// `port` is 0.
    #[error("port must be between 1 and 65535")]
    PortRange,
    /// `port` is the port of another listener.
    #[error(
        "port must not be the model_proxy.url port, the forge.git port, the egress port, 15020 \
         or 15021"
    )]
    PortClash,
    /// `base_path` breaks the engine's rule. The value is not printed.
    #[error(
        "base_path must be one or more `/`-led segments of letters, digits, `.`, `_` and `-`, \
         none of them `.` or `..`, with no trailing `/`"
    )]
    BasePath,
    /// The operation list breaks one of the engine's rules: its message.
    #[error("{0}")]
    Operations(String),
    /// An operation path is a URL. It is not printed.
    #[error("an operation path is a URL: write it relative to base_path")]
    OperationUrl,
    /// `upstream` breaks a rule of `forge.git.upstream`.
    #[error(transparent)]
    Upstream(ForgeError),
    /// `secret` names no entry in `secrets`.
    #[error("secret `{secret}` is not defined in secrets")]
    UnknownSecret {
        /// The secret name.
        secret: String,
    },
    /// The secret is not a `file` source.
    #[error("secret `{secret}` must have a file source")]
    SecretNotFile {
        /// The secret name.
        secret: String,
    },
    /// The secret's file path is not absolute. The path is not printed.
    #[error("secret `{secret}`: its file source must be an absolute path")]
    RelativeSecretFile {
        /// The secret name.
        secret: String,
    },
    /// The secret's file path has a control character (or U+2028/U+2029).
    #[error("secret `{secret}`: its file path may not contain control characters")]
    SecretFileControlChar {
        /// The secret name.
        secret: String,
    },
    /// The secret, or its file, is another section's credential.
    #[error("secret `{secret}` is the credential of {section}: the API route needs its own")]
    TakenSecret {
        /// The secret name.
        secret: String,
        /// The section that uses it.
        section: &'static str,
    },
    /// More than four header names.
    #[error("headers may list at most {MAX_HEADERS} names")]
    TooManyHeaders,
    /// A header name is not lower-case letters, digits and `-`. It is not printed.
    #[error("headers[{index}] must be lower-case letters, digits and `-`")]
    HeaderName {
        /// The position in the list, from 0.
        index: usize,
    },
    /// A header that may never be listed.
    #[error("headers may not list `{name}`")]
    ReservedHeader {
        /// The header name.
        name: String,
    },
    /// A header listed twice, or `accept`.
    #[error("headers lists `{name}` again (`accept` is always allowed)")]
    RepeatedHeader {
        /// The header name.
        name: String,
    },
}

/// The engine's refusal of an operation, its message without the `forge_api` prefix that the
/// section's own prefix replaces.
fn operation_error(error: &ForgeApiError) -> ForgeApiSectionError {
    if matches!(error, ForgeApiError::OperationPath { path, .. } if path.contains("://")) {
        return ForgeApiSectionError::OperationUrl;
    }
    let text = error.to_string();
    let rest = text
        .strip_prefix("forge_api.")
        .or_else(|| text.strip_prefix("forge_api "));
    ForgeApiSectionError::Operations(rest.unwrap_or(&text).to_string())
}

/// Why [`plan_route`] refused a route. A clash is apart, so each caller words its own.
pub(crate) enum RouteError<S> {
    /// A rule of the route alone.
    Rule(ForgeApiSectionError),
    /// The port of another listener.
    PortClash,
    /// The secret, or its file, is the credential of `section`.
    Taken { secret: String, section: S },
}

impl<S> From<ForgeApiSectionError> for RouteError<S> {
    fn from(error: ForgeApiSectionError) -> Self {
        Self::Rule(error)
    }
}

/// Everything the generator needs from a valid `forge.api` section or endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApiPlan {
    /// What `engine.json` gets.
    pub engine: ForgeApiConfig,
    /// The name of its gateway listener, which also starts each route name.
    listener: String,
    /// The path match of each operation, in the order of `engine.operations`.
    paths: Vec<PathMatch>,
    /// The upstream host, in lower case.
    host: String,
    upstream_port: u16,
    secret_file: String,
}

/// The API route plan for `config`: `None` without a `forge.api` section, an error when the
/// section breaks a rule. `gateway` is the plan of the same config.
pub(crate) fn plan(
    config: &WorkcellConfig,
    gateway: Option<&GatewayPlan>,
) -> Result<Option<ApiPlan>, ForgeApiSectionError> {
    let Some(api) = config.forge.as_ref().and_then(|forge| forge.api.as_ref()) else {
        return Ok(None);
    };
    let taken = own_secrets(config);
    plan_route(config, gateway, api, LISTENER.to_string(), &[], &taken)
        .map(Some)
        .map_err(|error| match error {
            RouteError::Rule(rule) => rule,
            RouteError::PortClash => ForgeApiSectionError::PortClash,
            RouteError::Taken { secret, section } => {
                ForgeApiSectionError::TakenSecret { secret, section }
            }
        })
}

/// The sections that hold a credential before any API route does, each with its secret name.
pub(crate) fn own_secrets(config: &WorkcellConfig) -> Vec<(&'static str, &str)> {
    let git = config.forge.as_ref().and_then(|forge| forge.git.as_ref());
    // The model key too, although ADR-0040 names only the git secret: the project owner decided
    // that it must never go to the forge.
    let proxy = config.model_proxy.as_ref();
    let model = proxy.and_then(|proxy| proxy.gateway.as_ref());
    [
        ("forge.git", git.map(|git| git.secret.as_str())),
        (
            "model_proxy.gateway",
            model.map(|model| model.secret.as_str()),
        ),
    ]
    .into_iter()
    .filter_map(|(section, secret)| Some((section, secret?)))
    .collect()
}

/// The plan of one API route on the listener `listener`. Its port may not be that of the model,
/// git or egress listener or in `ports`. Its secret may not be one in `taken` (a section and its
/// secret name each).
pub(crate) fn plan_route<S: Copy>(
    config: &WorkcellConfig,
    gateway: Option<&GatewayPlan>,
    api: &ForgeApi,
    listener: String,
    ports: &[u16],
    taken: &[(S, &str)],
) -> Result<ApiPlan, RouteError<S>> {
    let Some(gateway) = gateway else {
        return Err(ForgeApiSectionError::NeedsGateway.into());
    };
    if config
        .sandbox
        .as_ref()
        .is_some_and(|sandbox| sandbox.kind == SandboxKind::None)
    {
        return Err(ForgeApiSectionError::NoSandbox.into());
    }
    if api.port == 0 {
        return Err(ForgeApiSectionError::PortRange.into());
    }
    let egress_port = config
        .model_proxy
        .as_ref()
        .and_then(|proxy| proxy.gateway.as_ref())
        .and_then(|gateway| gateway.egress.as_ref())
        .map(|egress| egress.port);
    let git = config.forge.as_ref().and_then(|forge| forge.git.as_ref());
    if [gateway.port, READINESS_PORT, STATS_PORT].contains(&api.port)
        || [git.map(|git| git.port), egress_port].contains(&Some(api.port))
        || ports.contains(&api.port)
    {
        return Err(RouteError::PortClash);
    }
    let (host, upstream_port) =
        crate::forge::upstream(&api.upstream).map_err(ForgeApiSectionError::Upstream)?;
    check_base_path(&api.base_path).map_err(|_| ForgeApiSectionError::BasePath)?;
    check_operations(&api.operations).map_err(|error| operation_error(&error))?;
    let paths = api
        .operations
        .iter()
        .map(|operation| path_match(&api.base_path, operation))
        .collect::<Result<_, _>>()
        .map_err(|error| operation_error(&error))?;
    check_headers(&api.headers)?;
    Ok(ApiPlan {
        engine: ForgeApiConfig {
            port: api.port,
            base_path: api.base_path.clone(),
            operations: api.operations.clone(),
            headers: api.headers.clone(),
        },
        listener,
        paths,
        host,
        upstream_port,
        secret_file: secret_file(config, &api.secret, taken)?,
    })
}

/// The path of the credential file of the secret `name`, which no section in `taken` may use.
fn secret_file<S: Copy>(
    config: &WorkcellConfig,
    name: &str,
    taken: &[(S, &str)],
) -> Result<String, RouteError<S>> {
    let secret = name.to_string();
    let path = match config.secrets.get(name) {
        None => return Err(ForgeApiSectionError::UnknownSecret { secret }.into()),
        Some(SecretSource::Env(_)) => {
            return Err(ForgeApiSectionError::SecretNotFile { secret }.into());
        }
        Some(SecretSource::File(path)) => path,
    };
    if !is_absolute(path) {
        return Err(ForgeApiSectionError::RelativeSecretFile { secret }.into());
    }
    if has_unsafe_char(path) {
        return Err(ForgeApiSectionError::SecretFileControlChar { secret }.into());
    }
    for &(section, other) in taken {
        let same_file = matches!(
            config.secrets.get(other),
            Some(SecretSource::File(file)) if folded(file) == folded(path)
        );
        if other == name || same_file {
            return Err(RouteError::Taken { secret, section });
        }
    }
    Ok(path.clone())
}

/// `path` with `//`, `.` and `..` folded, so that another spelling does not hide the same file.
/// Only the text is read: symlinks are not followed, which is out of scope here.
fn folded(path: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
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

fn check_headers(headers: &[String]) -> Result<(), ForgeApiSectionError> {
    if headers.len() > MAX_HEADERS {
        return Err(ForgeApiSectionError::TooManyHeaders);
    }
    for (index, name) in headers.iter().enumerate() {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if name.is_empty() || !name.bytes().all(plain) {
            return Err(ForgeApiSectionError::HeaderName { index });
        }
        let name = name.clone();
        // `accept` is in `BASE_HEADERS` too, but it counts as a repeat.
        let reserved = matches!(
            name.as_str(),
            "authorization" | "cookie" | "connection" | "transfer-encoding" | "forwarded"
        ) || (BASE_HEADERS.contains(&name.as_str()) && name != "accept")
            || name.starts_with("proxy-")
            || name.starts_with("x-forwarded-");
        if reserved {
            return Err(ForgeApiSectionError::ReservedHeader { name });
        }
        if name == "accept" || headers[..index].contains(&name) {
            return Err(ForgeApiSectionError::RepeatedHeader { name });
        }
    }
    Ok(())
}

/// The path match of one operation: exact without a placeholder, else a regex over the whole
/// path. agentgateway 1.8.1 matches a path regex against the whole path, so it has no anchors.
fn path_match(base_path: &str, operation: &ForgeOperation) -> Result<PathMatch, ForgeApiError> {
    let segments = operation.segments()?;
    let is_literal = |segment: &PathSegment<'_>| matches!(segment, PathSegment::Literal(_));
    if segments.iter().all(is_literal) {
        return Ok(PathMatch::exact(format!("{base_path}{}", operation.path)));
    }
    let mut regex = escape_regex(base_path);
    for segment in segments {
        regex.push('/');
        match segment {
            PathSegment::Literal(text) => regex.push_str(&escape_regex(text)),
            PathSegment::Placeholder { kind, .. } => regex.push_str(kind.pattern()),
        }
    }
    Ok(PathMatch::regex(regex))
}

/// `text` with every regex metacharacter escaped.
fn escape_regex(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if r"\.+*?()|[]{}^$".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

impl ApiPlan {
    /// The path of the credential file.
    pub fn secret_file(&self) -> &str {
        &self.secret_file
    }

    /// One route per operation. No retry or buffer policy.
    fn routes(&self) -> Vec<Route<'_>> {
        let allowed: Vec<String> = BASE_HEADERS
            .into_iter()
            .chain(self.engine.headers.iter().map(String::as_str))
            .map(|name| format!("\"{name}\""))
            .collect();
        // A CEL error here fails open (every client header goes upstream) and `--validate-only`
        // does not catch it. The test `every_api_route_passes_on_only_the_allowed_headers` in
        // `tests/forge_api_gateway.rs` guards this expression against a real gateway.
        let replace = format!(
            "request.headers.filterKeys(k, k in [{}])",
            allowed.join(", ")
        );
        let operations = self.engine.operations.iter().zip(&self.paths);
        operations
            .enumerate()
            .map(|(index, (operation, path))| {
                let method = operation.method.wire_name();
                Route {
                    name: format!("{}-{index}-{}", self.listener, method.to_ascii_lowercase())
                        .into(),
                    gateways: &self.listener,
                    matches: [Match {
                        path: path.clone(),
                        method,
                        query: None,
                    }],
                    backends: [Backend {
                        host: format!("{}:{}", self.host, self.upstream_port),
                    }],
                    policies: RoutePolicies {
                        backend_tls: BackendTls {
                            hostname: &self.host,
                        },
                        backend_auth: Auth {
                            key: AuthKey {
                                value: SecretRef::File {
                                    file: &self.secret_file,
                                },
                                location: Location {
                                    header: HeaderLocation {
                                        name: "authorization",
                                        prefix: "Bearer ",
                                    },
                                },
                            },
                        },
                        transformations: Some(RouteTransformations {
                            request: RequestReplace {
                                replace: replace.clone(),
                            },
                        }),
                    },
                }
            })
            .collect()
    }
}

/// The API plans in output order: `forge.api`, then the endpoints by name.
pub(crate) fn all<'a>(api: Option<&'a ApiPlan>, endpoints: &'a [EndpointPlan]) -> Vec<&'a ApiPlan> {
    api.into_iter()
        .chain(endpoints.iter().map(|endpoint| &endpoint.api))
        .collect()
}

/// The git routes, then the API routes; `None` when there are none.
pub(crate) fn routes<'a>(
    git: Option<&'a GitRoutePlan>,
    apis: &[&'a ApiPlan],
) -> Option<Vec<Route<'a>>> {
    let routes: Vec<Route<'a>> = git
        .into_iter()
        .flat_map(GitRoutePlan::routes)
        .chain(apis.iter().flat_map(|api| api.routes()))
        .collect();
    (!routes.is_empty()).then_some(routes)
}

/// The `gateways:` map: one loopback listener each.
#[derive(Serialize)]
pub(crate) struct Gateways<'a> {
    models: Listener<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    git: Option<Listener<'a>>,
    /// `api`, then `endpoint-<name>`: the order of the keys.
    #[serde(flatten)]
    apis: BTreeMap<&'a str, Listener<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Listener<'a> {
    port: u16,
    bind_address: &'a str,
}

impl<'a> Gateways<'a> {
    pub(crate) fn loopback(models: u16, git: Option<u16>, apis: &[&'a ApiPlan]) -> Self {
        let listener = |port| Listener {
            port,
            bind_address: "127.0.0.1",
        };
        Self {
            models: listener(models),
            git: git.map(listener),
            apis: apis
                .iter()
                .map(|api| (api.listener.as_str(), listener(api.engine.port)))
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests;
