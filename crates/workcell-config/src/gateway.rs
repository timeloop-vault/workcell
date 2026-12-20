//! The in-container model proxy (agentgateway): the rules for `model_proxy.gateway` and the
//! config file generated from it.
//!
//! The generated file holds a reference to the provider key (a file path or a variable name),
//! never the key itself.

use crate::error::{GatewayError, GenerateError};
use crate::model::{GatewayAuth, GatewayProvider, SecretSource, WorkcellConfig};
use crate::validate::{host_of_url, is_absolute};
use serde::Serialize;

/// A CEL expression for the `anthropic-beta` request header in subscription mode. Anthropic
/// accepts an OAuth bearer token only when the header lists `oauth-2025-04-20`. The expression
/// keeps whatever the client already sent and leaves `oauth-2025-04-20` in the header exactly
/// once: it appends the flag when the header is present without it, sets the header to the flag
/// alone when the header is absent, and changes nothing when the flag is already there.
pub(crate) const OAUTH_BETA_CEL: &str = r#""anthropic-beta" in request.headers ? (request.headers["anthropic-beta"].contains("oauth-2025-04-20") ? request.headers["anthropic-beta"] : request.headers["anthropic-beta"] + ",oauth-2025-04-20") : "oauth-2025-04-20""#;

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
}

impl GatewayPlan {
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

    /// The srt allow-list literal that lets a sandboxed harness reach the gateway port.
    pub fn allowed_literal(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// The agentgateway config: LF line endings, one trailing newline.
    pub fn render(&self) -> Result<String, GenerateError> {
        let provider = match self.provider {
            GatewayProvider::Anthropic => "anthropic",
            GatewayProvider::OpenAiCompatible => "openAI",
        };
        let secret = match &self.secret {
            SecretSource::File(path) => SecretRef::File { file: path },
            SecretSource::Env(var) => SecretRef::Env(format!("${var}")),
        };
        let base_url = self.upstream.as_deref();
        let (policies, params, auth) = match self.auth {
            // The key goes upstream as `Authorization: Bearer <key>`; no policies, no auth block.
            GatewayAuth::ApiKey => (
                None,
                Some(Params {
                    base_url,
                    api_key: Some(secret),
                }),
                None,
            ),
            GatewayAuth::Subscription => (
                Some(Policies {
                    transformations: Transformations {
                        request: RequestTransform {
                            set: SetHeaders {
                                anthropic_beta: OAUTH_BETA_CEL,
                            },
                        },
                    },
                }),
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
        let readiness_addr = format!("127.0.0.1:{READINESS_PORT}");
        let stats_addr = format!("127.0.0.1:{STATS_PORT}");
        let file = File {
            config: Management {
                // A quoted string: a bare `off` is a YAML boolean.
                admin_addr: "off",
                readiness_addr: &readiness_addr,
                stats_addr: &stats_addr,
            },
            gateways: Gateways {
                models: Listener {
                    port: self.port,
                    bind_address: "127.0.0.1",
                },
            },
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
        };
        Ok(serde_saphyr::to_string(&file)?)
    }
}

// The shape of the agentgateway config. Field order is the output order.

#[derive(Serialize)]
struct File<'a> {
    config: Management<'a>,
    gateways: Gateways<'a>,
    llm: Llm<'a>,
}

/// The management endpoints (ADR-0009 hardening): no admin interface, loopback-only stats and
/// readiness listeners.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Management<'a> {
    admin_addr: &'a str,
    readiness_addr: &'a str,
    stats_addr: &'a str,
}

#[derive(Serialize)]
struct Gateways<'a> {
    models: Listener<'a>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    policies: Option<Policies<'a>>,
    models: [Model<'a>; 1],
}

#[derive(Serialize)]
struct Policies<'a> {
    transformations: Transformations<'a>,
}

#[derive(Serialize)]
struct Transformations<'a> {
    request: RequestTransform<'a>,
}

#[derive(Serialize)]
struct RequestTransform<'a> {
    set: SetHeaders<'a>,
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

/// A reference to the secret: a file path or a variable name, never the value.
#[derive(Serialize)]
#[serde(untagged)]
enum SecretRef<'a> {
    File { file: &'a str },
    Env(String),
}

#[derive(Serialize)]
struct Auth<'a> {
    key: AuthKey<'a>,
}

#[derive(Serialize)]
struct AuthKey<'a> {
    value: SecretRef<'a>,
    location: Location<'a>,
}

#[derive(Serialize)]
struct Location<'a> {
    header: HeaderLocation<'a>,
}

#[derive(Serialize)]
struct HeaderLocation<'a> {
    name: &'a str,
    prefix: &'a str,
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
    Ok(Some(GatewayPlan {
        port,
        provider: gateway.provider,
        auth: gateway.auth,
        upstream: gateway.upstream.clone(),
        model: gateway.model.clone(),
        secret,
    }))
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
fn has_unsafe_char(value: &str) -> bool {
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
        let value = parsed(&yaml(URL, &upstream));
        assert_eq!(
            value,
            json!({
                "config": {
                    "adminAddr": "off",
                    "readinessAddr": "127.0.0.1:15021",
                    "statsAddr": "127.0.0.1:15020"
                },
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
        assert!(value["llm"].get("policies").is_none());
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
        assert_eq!(
            value,
            json!({
                "config": {
                    "adminAddr": "off",
                    "readinessAddr": "127.0.0.1:15021",
                    "statsAddr": "127.0.0.1:15020"
                },
                "gateways": {"models": {"port": 4000, "bindAddress": "127.0.0.1"}},
                "llm": {
                    "gateways": "models",
                    "policies": {"transformations": {"request": {"set": {
                        "anthropic-beta": OAUTH_BETA_CEL
                    }}}},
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
            value["llm"]["policies"]["transformations"]["request"]["set"]["anthropic-beta"],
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
        for needle in ["auth:", "policies", "Authorization", "anthropic-beta"] {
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
        let value = parsed(&yaml(URL, OAI));
        assert_eq!(
            value,
            json!({
                "config": {
                    "adminAddr": "off",
                    "readinessAddr": "127.0.0.1:15021",
                    "statsAddr": "127.0.0.1:15020"
                },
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
        for needle in ["example-model\n", "policies", "auth:"] {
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
}
