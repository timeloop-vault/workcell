//! Named endpoints: the API routes besides `forge_api` that a `call: http` step may name
//! (docs/adr/0041-ci-over-http.md, section 3). Each follows the rules of `forge_api`
//! (docs/adr/0040-http-step.md, section 4). The header names are checked by the generator, not
//! here.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::forge_api::{ForgeApiConfig, ForgeApiError, ForgeOperation};
use super::{EngineConfig, SandboxConfig};

/// The most characters an endpoint name may have.
const MAX_NAME: usize = 32;

/// The endpoint name of the `forge_api` route.
pub(crate) const FORGE: &str = "forge";

/// Names that already mean something where a workflow names an endpoint.
const RESERVED_NAMES: [&str; 3] = [FORGE, "http", "https"];

/// What an endpoint makes run code, as the operator states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndpointTrust {
    /// The code runs on a machine that is thrown away afterwards.
    Disposable,
    /// The code runs on a machine kept for this work.
    Dedicated,
    /// The endpoint makes no machine run code.
    None,
}

/// One named endpoint as the engine sees it: a route and its trust class. In JSON it is one flat
/// object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "EndpointEntry")]
pub struct EndpointConfig {
    /// The route, with the keys of `forge_api`.
    #[serde(flatten)]
    pub route: ForgeApiConfig,
    /// What the endpoint makes run code.
    pub trust: EndpointTrust,
}

/// The JSON object of an [`EndpointConfig`]. It is apart because serde's `flatten` cannot refuse
/// unknown fields.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointEntry {
    port: u16,
    base_path: String,
    operations: Vec<ForgeOperation>,
    #[serde(default)]
    headers: Vec<String>,
    trust: EndpointTrust,
}

impl From<EndpointEntry> for EndpointConfig {
    fn from(entry: EndpointEntry) -> Self {
        Self {
            route: ForgeApiConfig {
                port: entry.port,
                base_path: entry.base_path,
                operations: entry.operations,
                headers: entry.headers,
            },
            trust: entry.trust,
        }
    }
}

/// The routes a `call: http` step may use, by endpoint name.
#[derive(Debug, Clone, Default)]
pub struct HttpRoutes {
    /// The route of the endpoint `forge`.
    pub forge: Option<ForgeApiConfig>,
    /// The named endpoints.
    pub endpoints: BTreeMap<String, EndpointConfig>,
}

impl HttpRoutes {
    /// The route of the endpoint `name`: `forge`, or a named endpoint.
    #[must_use]
    pub fn route(&self, name: &str) -> Option<&ForgeApiConfig> {
        if name == FORGE {
            self.forge.as_ref()
        } else {
            self.endpoints.get(name).map(|endpoint| &endpoint.route)
        }
    }

    /// The trust class of the named endpoint `name`. `forge` has none.
    #[must_use]
    pub fn trust(&self, name: &str) -> Option<EndpointTrust> {
        if name == FORGE {
            None
        } else {
            self.endpoints.get(name).map(|endpoint| endpoint.trust)
        }
    }
}

impl EngineConfig {
    /// The routes of `forge_api` and `endpoints`.
    #[must_use]
    pub fn http_routes(&self) -> HttpRoutes {
        HttpRoutes {
            forge: self.forge_api.clone(),
            endpoints: self.endpoints.clone(),
        }
    }
}

/// Why the `endpoints` map is refused.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum EndpointConfigError {
    /// A name is not `[a-z][a-z0-9-]{0,31}`, or is reserved.
    #[error(
        "endpoints name `{}` is not valid: use a lower-case letter, then at most 31 lower-case \
         letters, digits and `-`, and not `forge`, `http` or `https`",
        .name.escape_debug()
    )]
    Name {
        /// The endpoint name.
        name: String,
    },

    /// An endpoint breaks a rule it shares with `forge_api`.
    #[error("endpoints.{name}{}", without_prefix(.error))]
    Route {
        /// The endpoint name.
        name: String,
        /// The broken rule.
        error: ForgeApiError,
    },

    /// Two endpoints have the same port.
    #[error("endpoints.{name}.port must differ from endpoints.{other}.port")]
    PortClash {
        /// The endpoint name.
        name: String,
        /// The endpoint that has the same port.
        other: String,
    },
}

/// The message of a route error without its leading `forge_api`.
fn without_prefix(error: &ForgeApiError) -> String {
    let text = error.to_string();
    text.strip_prefix("forge_api").unwrap_or(&text).to_owned()
}

fn check_name(name: &str) -> Result<(), EndpointConfigError> {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    if name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.len() <= MAX_NAME
        && name.bytes().all(plain)
        && !RESERVED_NAMES.contains(&name)
    {
        return Ok(());
    }
    Err(EndpointConfigError::Name {
        name: name.to_owned(),
    })
}

/// The rules of `endpoints`: each name and route, against the sandbox, the other loopback ports
/// and the other endpoints.
pub(super) fn check(
    endpoints: &BTreeMap<String, EndpointConfig>,
    sandbox: &SandboxConfig,
    other_ports: &[(&'static str, Option<u16>)],
) -> Result<(), EndpointConfigError> {
    let mut seen: BTreeMap<u16, &str> = BTreeMap::new();
    for (name, endpoint) in endpoints {
        check_name(name)?;
        let route = &endpoint.route;
        route
            .validate(sandbox, other_ports.iter().copied())
            .map_err(|error| EndpointConfigError::Route {
                name: name.clone(),
                error,
            })?;
        if let Some(other) = seen.insert(route.port, name) {
            return Err(EndpointConfigError::PortClash {
                name: name.clone(),
                other: other.to_owned(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
