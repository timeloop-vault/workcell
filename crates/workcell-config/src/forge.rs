//! The forge git route: the rules for `forge.git` and the agentgateway routes generated from it
//! (docs/adr/0026-forge-token-only-in-agentgateway.md, docs/adr/0037, D3).
//!
//! The generated routes hold a reference to the forge credential (a file path or a variable
//! name), never the value.

use std::borrow::Cow;

use serde::Serialize;

use crate::error::ForgeError;
use crate::gateway::{
    Auth, AuthKey, GatewayPlan, HeaderLocation, Location, READINESS_PORT, STATS_PORT,
    has_unsafe_char, secret_ref,
};
use crate::model::{SecretSource, WorkcellConfig};
use crate::validate::{host_of_url, is_absolute};

/// The name of the gateway listener the git routes are on.
const LISTENER: &str = "git";

/// The port the upstream is reached on when `upstream` names none.
const HTTPS_PORT: u16 = 443;

/// Everything the generator needs from a valid `forge.git` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitRoutePlan {
    /// The loopback port of the git listener.
    pub port: u16,
    /// The upstream host, in lower case.
    host: String,
    upstream_port: u16,
    repository: String,
    secret: SecretSource,
    push: bool,
}

/// The git route plan for `config`: `None` without a `forge.git` section, an error when the section
/// breaks a rule. `gateway` is the plan of the same config. Messages never quote a URL or a
/// secret source.
pub(crate) fn plan(
    config: &WorkcellConfig,
    gateway: Option<&GatewayPlan>,
) -> Result<Option<GitRoutePlan>, ForgeError> {
    let Some(git) = config.forge.as_ref().and_then(|forge| forge.git.as_ref()) else {
        return Ok(None);
    };
    let Some(gateway) = gateway else {
        return Err(ForgeError::NeedsGateway);
    };
    if git.port == 0 {
        return Err(ForgeError::PortRange);
    }
    let egress_port = config
        .model_proxy
        .as_ref()
        .and_then(|proxy| proxy.gateway.as_ref())
        .and_then(|gateway| gateway.egress.as_ref())
        .map(|egress| egress.port);
    if [gateway.port, READINESS_PORT, STATS_PORT].contains(&git.port)
        || egress_port == Some(git.port)
    {
        return Err(ForgeError::PortClash);
    }
    let (host, upstream_port) = upstream(&git.upstream)?;
    if !is_repository(&git.repository) {
        return Err(ForgeError::RepositoryInvalid);
    }
    let secret = config
        .secrets
        .get(&git.secret)
        .ok_or_else(|| ForgeError::UnknownSecret {
            secret: git.secret.clone(),
        })?
        .clone();
    // The same rules as the model secret: the path goes into srt's `deny_read` and into the
    // agentgateway config.
    if let SecretSource::File(path) = &secret {
        if !is_absolute(path) {
            return Err(ForgeError::RelativeSecretFile {
                secret: git.secret.clone(),
            });
        }
        if has_unsafe_char(path) {
            return Err(ForgeError::SecretFileControlChar {
                secret: git.secret.clone(),
            });
        }
    }
    // serve clears the gateway's environment, so only a file secret can reach it.
    if gateway.launch().is_some() && matches!(secret, SecretSource::Env(_)) {
        return Err(ForgeError::LaunchNeedsFileSecret);
    }
    Ok(Some(GitRoutePlan {
        port: git.port,
        host,
        upstream_port,
        repository: git.repository.clone(),
        secret,
        push: git.push,
    }))
}

/// The host and port of an `https` URL with no path, query or user information. One trailing
/// slash is accepted, as for `model_proxy.url`.
pub(crate) fn upstream(url: &str) -> Result<(String, u16), ForgeError> {
    let rest = url
        .strip_prefix("https://")
        .ok_or(ForgeError::UpstreamNotHttps)?;
    let host = host_of_url(url).map_err(ForgeError::Upstream)?;
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    if !(path.is_empty() || path == "/") {
        return Err(ForgeError::UpstreamHasPath);
    }
    let port = match authority.split_once(':') {
        // Digits only was checked by `host_of_url`; a huge value fails the parse.
        Some((_, port)) => port
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or(ForgeError::UpstreamPortRange)?,
        None => HTTPS_PORT,
    };
    Ok((host, port))
}

/// `segment(/segment)*` of `[A-Za-z0-9._-]`, no `.` or `..` segment, not ending in `.git`.
fn is_repository(repository: &str) -> bool {
    // Compared without case: a forge may treat `.GIT` as `.git`.
    !repository.to_ascii_lowercase().ends_with(".git")
        && repository.split('/').all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        })
}

impl GitRoutePlan {
    /// The path of the credential file, when the secret has a `file` source.
    pub fn secret_file(&self) -> Option<&str> {
        match &self.secret {
            SecretSource::File(path) => Some(path),
            SecretSource::Env(_) => None,
        }
    }

    /// One route per endpoint, exact path and method (ADR-0026, rule 1). No retry or buffer
    /// policy, so pushes stream (rule 4).
    pub(crate) fn routes(&self) -> Vec<Route<'_>> {
        let service = if self.push {
            "^git-(upload|receive)-pack$"
        } else {
            "^git-upload-pack$"
        };
        let mut routes = vec![
            self.route(
                "git-info-refs",
                "info/refs",
                "GET",
                Some([QueryMatch {
                    name: "service",
                    value: RegexMatch { regex: service },
                }]),
            ),
            self.route("git-upload-pack", "git-upload-pack", "POST", None),
        ];
        if self.push {
            routes.push(self.route("git-receive-pack", "git-receive-pack", "POST", None));
        }
        routes
    }

    fn route<'a>(
        &'a self,
        name: &'a str,
        endpoint: &str,
        method: &'a str,
        query: Option<[QueryMatch<'a>; 1]>,
    ) -> Route<'a> {
        Route {
            name: name.into(),
            gateways: LISTENER,
            matches: [Match {
                path: PathMatch::exact(format!("/{}.git/{endpoint}", self.repository)),
                method,
                query,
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
                        value: secret_ref(&self.secret),
                        location: Location {
                            header: HeaderLocation {
                                name: "authorization",
                                prefix: "Basic ",
                            },
                        },
                    },
                },
                transformations: None,
            },
        }
    }
}

// The shape of one agentgateway route. Field order is the output order.

#[derive(Serialize)]
pub(crate) struct Route<'a> {
    pub(crate) name: Cow<'a, str>,
    pub(crate) gateways: &'a str,
    pub(crate) matches: [Match<'a>; 1],
    pub(crate) backends: [Backend; 1],
    pub(crate) policies: RoutePolicies<'a>,
}

#[derive(Serialize)]
pub(crate) struct Match<'a> {
    pub(crate) path: PathMatch,
    pub(crate) method: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) query: Option<[QueryMatch<'a>; 1]>,
}

/// Exactly one of the two fields is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PathMatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    exact: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    regex: Option<String>,
}

impl PathMatch {
    pub(crate) fn exact(path: String) -> Self {
        Self {
            exact: Some(path),
            regex: None,
        }
    }

    pub(crate) fn regex(regex: String) -> Self {
        Self {
            exact: None,
            regex: Some(regex),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct QueryMatch<'a> {
    name: &'a str,
    value: RegexMatch<'a>,
}

#[derive(Serialize)]
struct RegexMatch<'a> {
    regex: &'a str,
}

#[derive(Serialize)]
pub(crate) struct Backend {
    pub(crate) host: String,
}

#[derive(Serialize)]
pub(crate) struct RoutePolicies<'a> {
    #[serde(rename = "backendTLS")]
    pub(crate) backend_tls: BackendTls<'a>,
    #[serde(rename = "backendAuth")]
    pub(crate) backend_auth: Auth<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) transformations: Option<RouteTransformations>,
}

#[derive(Serialize)]
pub(crate) struct BackendTls<'a> {
    pub(crate) hostname: &'a str,
}

#[derive(Serialize)]
pub(crate) struct RouteTransformations {
    pub(crate) request: RequestReplace,
}

#[derive(Serialize)]
pub(crate) struct RequestReplace {
    pub(crate) replace: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ConfigError, ModelProxyUrlError};
    use crate::generate::{AGENTGATEWAY_CONFIG_PATH, generate_for};
    use crate::validate::{SAMPLE, load};
    use serde_json::{Value, json};

    /// Appended to the sample, which ends inside its `secrets` map.
    const SECRET: &str = "  example-forge-basic:\n    file: /run/secrets/example-forge-basic\n";

    const PROXY: &str = "model_proxy:\n  url: http://model-proxy.workcell.internal:4000\n  \
                         gateway:\n    provider: anthropic\n    secret: example-model-key\n";

    const GIT: &str = "    port: 4101\n    upstream: https://forge.example.com\n    \
                       repository: acme/allowed\n    secret: example-forge-basic\n";

    /// The sample with the forge secret, a gateway and `git_lines` under `forge.git`.
    fn yaml(git_lines: &str) -> String {
        format!("{SAMPLE}{SECRET}{PROXY}forge:\n  git:\n{git_lines}")
    }

    /// `GIT` with one line replaced.
    fn with(from: &str, to: &str) -> String {
        assert!(GIT.contains(from), "{from}");
        yaml(&GIT.replacen(from, to, 1))
    }

    fn forge_err(yaml: &str) -> ForgeError {
        match load(yaml).unwrap_err() {
            ConfigError::Forge(e) => e,
            other => panic!("expected a forge error, got {other:?}"),
        }
    }

    /// The rendered agentgateway file parsed back with the loader's YAML crate.
    fn parsed(yaml: &str) -> Value {
        let config = load(yaml).unwrap();
        let files = generate_for(&config, workcell_engine::HarnessKind::Opencode).unwrap();
        let file = files
            .into_iter()
            .find(|f| f.path == AGENTGATEWAY_CONFIG_PATH)
            .unwrap();
        serde_saphyr::from_str(&file.contents).unwrap()
    }

    fn route(name: &str, endpoint: &str, method: &str, authority: &str) -> Value {
        json!({
            "name": name,
            "gateways": "git",
            "matches": [{
                "path": {"exact": format!("/acme/allowed.git/{endpoint}")},
                "method": method
            }],
            "backends": [{"host": authority}],
            "policies": {
                "backendTLS": {"hostname": "forge.example.com"},
                "backendAuth": {"key": {
                    "value": {"file": "/run/secrets/example-forge-basic"},
                    "location": {"header": {"name": "authorization", "prefix": "Basic "}}
                }}
            }
        })
    }

    fn routes(service: &str, push: bool, authority: &str) -> Value {
        let mut info = route("git-info-refs", "info/refs", "GET", authority);
        info["matches"][0]["query"] = json!([{"name": "service", "value": {"regex": service}}]);
        let mut routes = vec![
            info,
            route("git-upload-pack", "git-upload-pack", "POST", authority),
        ];
        if push {
            routes.push(route(
                "git-receive-pack",
                "git-receive-pack",
                "POST",
                authority,
            ));
        }
        Value::Array(routes)
    }

    #[test]
    fn by_default_there_are_three_exact_routes_on_the_git_listener() {
        let value = parsed(&yaml(GIT));
        assert_eq!(
            value["gateways"]["git"],
            json!({"port": 4101, "bindAddress": "127.0.0.1"})
        );
        // Whole-value equality: the paths have `exact` only, no prefix or regex match.
        assert_eq!(
            value["routes"],
            routes("^git-(upload|receive)-pack$", true, "forge.example.com:443")
        );
    }

    #[test]
    fn without_push_there_is_no_receive_pack_route() {
        let value = parsed(&yaml(&format!("{GIT}    push: false\n")));
        assert_eq!(
            value["routes"],
            routes("^git-upload-pack$", false, "forge.example.com:443")
        );
    }

    #[test]
    fn an_upstream_port_goes_to_the_backend_and_not_to_the_tls_name() {
        for upstream in [
            "https://forge.example.com:8443",
            "https://Forge.Example.COM:8443/",
        ] {
            let value = parsed(&with("https://forge.example.com", upstream));
            assert_eq!(
                value["routes"],
                routes(
                    "^git-(upload|receive)-pack$",
                    true,
                    "forge.example.com:8443"
                ),
                "{upstream}"
            );
        }
    }

    #[test]
    fn without_forge_there_are_no_routes_and_no_git_listener() {
        let value = parsed(&format!("{SAMPLE}{PROXY}"));
        assert!(value.get("routes").is_none(), "{value}");
        assert!(value["gateways"].get("git").is_none(), "{value}");
    }

    #[test]
    fn forge_needs_a_gateway() {
        let no_proxy = format!("{SAMPLE}{SECRET}forge:\n  git:\n{GIT}");
        assert_eq!(forge_err(&no_proxy), ForgeError::NeedsGateway);
        let no_gateway = format!(
            "{SAMPLE}{SECRET}model_proxy:\n  url: http://model-proxy.workcell.internal:4000\n\
             forge:\n  git:\n{GIT}"
        );
        assert_eq!(forge_err(&no_gateway), ForgeError::NeedsGateway);
    }

    #[test]
    fn the_port_may_not_be_zero_or_another_listeners() {
        let port = |port: &str| with("port: 4101", &format!("port: {port}"));
        assert_eq!(forge_err(&port("0")), ForgeError::PortRange);
        for taken in ["4000", "15020", "15021"] {
            assert_eq!(forge_err(&port(taken)), ForgeError::PortClash, "{taken}");
        }
        let egress = format!("{PROXY}    egress:\n      port: 4443\n      hosts: [example.com]\n");
        let clash = port("4443").replacen(PROXY, &egress, 1);
        assert_eq!(forge_err(&clash), ForgeError::PortClash);
        assert!(load(&yaml(GIT).replacen(PROXY, &egress, 1)).is_ok());
    }

    #[test]
    fn a_bad_upstream_is_refused_without_being_echoed() {
        for (upstream, want) in [
            ("", ForgeError::UpstreamNotHttps),
            ("http://forge.example.com", ForgeError::UpstreamNotHttps),
            ("forge.example.com", ForgeError::UpstreamNotHttps),
            (
                "https://forge.example.com/acme",
                ForgeError::UpstreamHasPath,
            ),
            ("https://forge.example.com//", ForgeError::UpstreamHasPath),
            (
                "https://forge.example.com?x=1",
                ForgeError::Upstream(ModelProxyUrlError::QueryOrFragment),
            ),
            (
                "https://user@forge.example.com",
                ForgeError::Upstream(ModelProxyUrlError::UserInfo),
            ),
            (
                "https://",
                ForgeError::Upstream(ModelProxyUrlError::EmptyHost),
            ),
            ("https://forge.example.com:0", ForgeError::UpstreamPortRange),
            (
                "https://forge.example.com:65536",
                ForgeError::UpstreamPortRange,
            ),
        ] {
            let error = forge_err(&with(
                "https://forge.example.com",
                &format!("\"{upstream}\""),
            ));
            assert_eq!(error, want, "{upstream}");
            assert!(!error.to_string().contains("forge.example.com"), "{error}");
        }
    }

    #[test]
    fn a_bad_repository_is_refused() {
        for repository in [
            "",
            "/acme/allowed",
            "acme/allowed/",
            "acme/allowed.git",
            "acme/allowed.GIT",
            "acme/../allowed",
            "..",
            "acme/./allowed",
            ".",
            "acme//allowed",
            "acme/al lowed",
            "acme/al%2flowed",
        ] {
            let yaml = with("acme/allowed", &format!("\"{repository}\""));
            assert_eq!(
                forge_err(&yaml),
                ForgeError::RepositoryInvalid,
                "{repository}"
            );
        }
    }

    #[test]
    fn a_bad_secret_is_refused() {
        let unknown = with("secret: example-forge-basic", "secret: not-there");
        assert_eq!(
            forge_err(&unknown),
            ForgeError::UnknownSecret {
                secret: "not-there".into()
            }
        );
        let secret = || "example-forge-basic".to_string();
        let file =
            |path: &str| yaml(GIT).replacen("file: /run/secrets/example-forge-basic", path, 1);
        assert_eq!(
            forge_err(&file("file: run/secrets/example-forge-basic")),
            ForgeError::RelativeSecretFile { secret: secret() }
        );
        assert_eq!(
            forge_err(&file("file: \"/run/secrets/a\\nb\"")),
            ForgeError::SecretFileControlChar { secret: secret() }
        );
    }

    #[test]
    fn an_env_secret_is_refused_only_with_launch() {
        let env = with("secret: example-forge-basic", "secret: example-git-token");
        assert!(load(&env).is_ok());
        let launch = "    launch:\n      command: /usr/local/bin/agentgateway\n      \
                      config: /etc/workcell/agentgateway/config.yaml\n";
        let env = env.replacen(PROXY, &format!("{PROXY}{launch}"), 1);
        assert_eq!(forge_err(&env), ForgeError::LaunchNeedsFileSecret);
    }

    #[test]
    fn unknown_and_missing_keys_are_refused() {
        for forge in [
            format!("forge:\n  git:\n{GIT}    extra: 1\n"),
            format!("forge:\n  git:\n{GIT}  extra: 1\n"),
        ] {
            let yaml = format!("{SAMPLE}{SECRET}{PROXY}{forge}");
            assert!(
                matches!(load(&yaml).unwrap_err(), ConfigError::Yaml { .. }),
                "{forge}"
            );
        }
        let empty = format!("{SAMPLE}{SECRET}{PROXY}forge: {{}}\n");
        assert!(matches!(load(&empty).unwrap_err(), ConfigError::EmptyForge));
    }
}
