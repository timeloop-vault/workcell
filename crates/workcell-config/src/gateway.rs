//! The in-container model proxy (agentgateway): the rules for `model_proxy.gateway` and the
//! config file generated from it.
//!
//! The generated file holds a reference to the provider key (a file path or a variable name),
//! never the key itself.

use crate::error::{GatewayError, GenerateError};
use crate::model::{GatewayProvider, SecretSource, WorkcellConfig};
use crate::validate::{host_of_url, is_absolute};
use serde::Serialize;

/// Everything the generator needs from a valid gateway section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GatewayPlan {
    /// The port the gateway listens on, from `model_proxy.url`.
    pub port: u16,
    provider: GatewayProvider,
    upstream: Option<String>,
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

    /// The srt allow-list literal that lets a sandboxed harness reach the gateway port.
    pub fn allowed_literal(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// The agentgateway config: LF line endings, one trailing newline.
    pub fn render(&self) -> Result<String, GenerateError> {
        let provider = match self.provider {
            GatewayProvider::Anthropic => "anthropic",
        };
        let api_key = match &self.secret {
            SecretSource::File(path) => ApiKey::File { file: path },
            SecretSource::Env(var) => ApiKey::Env(format!("${var}")),
        };
        let file = File {
            gateways: Gateways {
                models: Listener {
                    port: self.port,
                    bind_address: "127.0.0.1",
                },
            },
            llm: Llm {
                gateways: "models",
                models: [Model {
                    name: "*",
                    provider,
                    params: Params {
                        base_url: self.upstream.as_deref(),
                        api_key,
                    },
                }],
            },
        };
        Ok(serde_saphyr::to_string(&file)?)
    }
}

// The shape of the agentgateway config. Field order is the output order.

#[derive(Serialize)]
struct File<'a> {
    gateways: Gateways<'a>,
    llm: Llm<'a>,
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
    models: [Model<'a>; 1],
}

#[derive(Serialize)]
struct Model<'a> {
    name: &'a str,
    provider: &'a str,
    params: Params<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Params<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    base_url: Option<&'a str>,
    api_key: ApiKey<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ApiKey<'a> {
    File { file: &'a str },
    Env(String),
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
        upstream: gateway.upstream.clone(),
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
        Ok(p) if p != 0 => Ok(p),
        _ => Err(GatewayError::UrlPortRange),
    }
}

/// Control characters (C0, DEL, C1) and the line and paragraph separators. They are
/// awkward in a YAML file and in a path, so `plan` refuses them.
fn has_unsafe_char(value: &str) -> bool {
    value
        .chars()
        .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ConfigError, ModelProxyUrlError};
    use crate::generate::{AGENTGATEWAY_CONFIG_PATH, generate};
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
        let files = generate(&config).unwrap();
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
