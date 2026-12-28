//! Named endpoints: the top-level `endpoints:` map, its rules, and what it adds to
//! `engine.json` (docs/adr/0041-ci-over-http.md, section 3).
//!
//! An endpoint is an API route like `forge.api` with a name and a stated environment. It follows
//! the same rules and gets the same kind of gateway listener and routes; that code is in
//! `forge_api`. The generated files hold the path of the credential file, never the value.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use workcell_engine::{EngineConfig, ForgeApiConfig, ForgeOperation};

use crate::error::GenerateError;
use crate::forge_api::{self, ApiPlan, ForgeApiSectionError, RouteError};
use crate::gateway::GatewayPlan;
use crate::model::{ForgeApi, WorkcellConfig};

/// The most characters an endpoint name may have.
const MAX_NAME: usize = 32;

/// Names that already mean something where a workflow names an endpoint.
const RESERVED_NAMES: [&str; 3] = ["forge", "http", "https"];

/// One entry of `endpoints`: the calls a `call: http` step may make under this name. It has the
/// keys and rules of `forge.api`, plus `environment`. It needs `model_proxy.gateway` and a
/// sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    /// The loopback port of the route. It may not be that of any other listener.
    pub port: u16,
    /// The API's base URL, with the rules of `forge.git.upstream`.
    pub upstream: String,
    /// The path every operation path is relative to.
    pub base_path: String,
    /// Name of the entry in `secrets` whose file holds the token. No other section may use it.
    pub secret: String,
    /// Header names a workflow may set besides `accept`; at most four. Empty when absent.
    #[serde(default)]
    pub headers: Vec<String>,
    /// The allowed calls.
    pub operations: Vec<ForgeOperation>,
    /// What the endpoint makes run code. Required.
    pub environment: EndpointEnvironment,
}

impl Endpoint {
    /// The keys shared with `forge.api`.
    fn route(&self) -> ForgeApi {
        ForgeApi {
            port: self.port,
            upstream: self.upstream.clone(),
            base_path: self.base_path.clone(),
            secret: self.secret.clone(),
            headers: self.headers.clone(),
            operations: self.operations.clone(),
        }
    }
}

/// The `environment` of an endpoint: `none`, or `{ trust: disposable | dedicated }`. Workcell
/// cannot tell whether `none` is true. Serialised as the one word `engine.json` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EndpointEnvironment {
    /// The endpoint makes no machine run code.
    None,
    /// The code runs on a machine that is thrown away afterwards.
    Disposable,
    /// The code runs on a machine kept for this work.
    Dedicated,
}

// Neither message quotes the value: it could be a URL or a path.
const ENVIRONMENT_SHAPE: &str =
    "environment must be `none` or a map `{ trust: disposable | dedicated }`";
const PERSONAL: &str = "trust `personal` is not allowed for an endpoint";

struct EnvironmentVisitor;

impl<'de> Visitor<'de> for EnvironmentVisitor {
    type Value = EndpointEnvironment;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("`none` or a map `{ trust: disposable | dedicated }`")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<EndpointEnvironment, E> {
        match v {
            "none" => Ok(EndpointEnvironment::None),
            "personal" => Err(E::custom(PERSONAL)),
            _ => Err(E::custom(ENVIRONMENT_SHAPE)),
        }
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<EndpointEnvironment, A::Error> {
        let mut trust = None;
        while let Some(key) = map.next_key::<String>()? {
            if key != "trust" || trust.is_some() {
                return Err(de::Error::custom(ENVIRONMENT_SHAPE));
            }
            trust = Some(match map.next_value::<String>()?.as_str() {
                "disposable" => EndpointEnvironment::Disposable,
                "dedicated" => EndpointEnvironment::Dedicated,
                "personal" => return Err(de::Error::custom(PERSONAL)),
                _ => return Err(de::Error::custom(ENVIRONMENT_SHAPE)),
            });
        }
        trust.ok_or_else(|| de::Error::custom(ENVIRONMENT_SHAPE))
    }
}

impl<'de> Deserialize<'de> for EndpointEnvironment {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(EnvironmentVisitor)
    }
}

/// Why the `endpoints` map was refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EndpointsError {
    /// A name is not `[a-z][a-z0-9-]{0,31}`, or is reserved.
    #[error(
        "an endpoint name{} is not valid: use a lower-case letter, then at most 31 lower-case \
         letters, digits and `-`, and not `forge`, `http` or `https`",
        .name.as_ref().map_or_else(String::new, |name| format!(" `{name}`"))
    )]
    Name {
        /// The name, unless it could be a URL or a path.
        name: Option<String>,
    },
    /// One endpoint breaks a rule.
    #[error("endpoints.{name} is not valid: {problem}")]
    Endpoint {
        /// The endpoint name.
        name: String,
        /// What is wrong with it.
        problem: EndpointError,
    },
}

/// Why one endpoint was refused. None of these messages quotes a URL or a secret's source.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EndpointError {
    /// A rule it shares with `forge.api`.
    #[error(transparent)]
    Route(ForgeApiSectionError),
    /// `port` is the port of another listener.
    #[error(
        "port must not be the model_proxy.url port, the forge.git port, the forge.api port, the \
         egress port, 15020, 15021 or the port of another endpoint"
    )]
    PortClash,
    /// The secret, or its file, is another section's credential.
    #[error("secret `{secret}` is the credential of {section}: the endpoint needs its own")]
    TakenSecret {
        /// The secret name.
        secret: String,
        /// The section that uses it, such as `forge.api` or `endpoints.build`.
        section: String,
    },
}

/// Everything the generator needs from one valid endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EndpointPlan {
    name: String,
    /// The gateway listener and routes, built as those of `forge.api`.
    pub api: ApiPlan,
    environment: EndpointEnvironment,
}

fn check_name(name: &str) -> Result<(), EndpointsError> {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    if name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.len() <= MAX_NAME
        && name.bytes().all(plain)
        && !RESERVED_NAMES.contains(&name)
    {
        return Ok(());
    }
    let printable = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    Err(EndpointsError::Name {
        name: printable.then(|| name.to_string()),
    })
}

/// The plan of every endpoint, sorted by name; an error when one breaks a rule. `gateway` is the
/// plan of the same config. A clash with `forge.api` or an earlier endpoint is the later one's
/// error.
pub(crate) fn plan(
    config: &WorkcellConfig,
    gateway: Option<&GatewayPlan>,
) -> Result<Vec<EndpointPlan>, EndpointsError> {
    let forge_api = config.forge.as_ref().and_then(|forge| forge.api.as_ref());
    let mut ports: Vec<u16> = forge_api.iter().map(|api| api.port).collect();
    // The secrets of `forge.api` and of the endpoints planned so far.
    let mut taken: Vec<(String, &str)> = forge_api
        .iter()
        .map(|api| ("forge.api".to_string(), api.secret.as_str()))
        .collect();
    let mut plans = Vec::new();
    for (name, endpoint) in &config.endpoints {
        check_name(name)?;
        let mut others: Vec<(&str, &str)> = forge_api::own_secrets(config);
        others.extend(
            taken
                .iter()
                .map(|(section, secret)| (section.as_str(), *secret)),
        );
        let api = forge_api::plan_route(
            config,
            gateway,
            &endpoint.route(),
            format!("endpoint-{name}"),
            &ports,
            &others,
        )
        .map_err(|error| EndpointsError::Endpoint {
            name: name.clone(),
            problem: match error {
                RouteError::Rule(rule) => EndpointError::Route(rule),
                RouteError::PortClash => EndpointError::PortClash,
                RouteError::Taken { secret, section } => EndpointError::TakenSecret {
                    secret,
                    section: section.to_string(),
                },
            },
        })?;
        ports.push(endpoint.port);
        taken.push((format!("endpoints.{name}"), &endpoint.secret));
        plans.push(EndpointPlan {
            name: name.clone(),
            api,
            environment: endpoint.environment,
        });
    }
    Ok(plans)
}

/// `engine.json` with endpoints: the engine config, then `endpoints` as the last key. The engine
/// does not load this key yet, and refuses a file that has it.
#[derive(Serialize)]
struct EngineFile<'a> {
    #[serde(flatten)]
    engine: &'a EngineConfig,
    endpoints: BTreeMap<&'a str, EngineEndpoint<'a>>,
}

/// One endpoint as `engine.json` holds it: no upstream and no secret.
#[derive(Serialize)]
struct EngineEndpoint<'a> {
    #[serde(flatten)]
    route: &'a ForgeApiConfig,
    trust: EndpointEnvironment,
}

/// The text of `engine.json`. Without endpoints it is the engine's own rendering.
pub(crate) fn engine_json(
    engine: &EngineConfig,
    plans: &[EndpointPlan],
) -> Result<String, GenerateError> {
    if plans.is_empty() {
        return Ok(engine.to_json()?);
    }
    let endpoints = plans
        .iter()
        .map(|plan| {
            let entry = EngineEndpoint {
                route: &plan.api.engine,
                trust: plan.environment,
            };
            (plan.name.as_str(), entry)
        })
        .collect();
    let mut text = serde_json::to_string_pretty(&EngineFile { engine, endpoints })?;
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests;
