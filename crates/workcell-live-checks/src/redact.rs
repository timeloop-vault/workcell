//! Redaction of every line that leaves `run`.
//!
//! The shapes are those of `redact` in `run.sh`: `sk-ant-[A-Za-z0-9_-]*` and `[0-9A-Fa-f]{64}`
//! become `[REDACTED]`; in opencode mode the API key does too and the upstream host becomes
//! `<upstream>`. The key is replaced first (the scripts replace it after the shapes), so a shape
//! inside a key cannot leave the rest of the key behind.

use crate::secrets::{Secrets, SecretsError, decode_key_pattern, upstream_host};

const HIDDEN: &[u8] = b"[REDACTED]";
const SK_ANT: &[u8] = b"sk-ant-";
const HEX_RUN: usize = 64;

/// Redacts single lines. The default hides the two shapes only.
#[derive(Default)]
pub struct Redactor {
    key: Option<Vec<u8>>,
    host: Option<Vec<u8>>,
}

impl Redactor {
    /// The redactor for a run with these secrets.
    ///
    /// # Errors
    ///
    /// When a secret is not well formed.
    pub fn new(secrets: &Secrets) -> Result<Self, SecretsError> {
        let key = secrets.key_pattern.as_deref().map(decode_key_pattern);
        let host = secrets.upstream.as_deref().map(upstream_host);
        Ok(Self {
            key: key.transpose()?,
            host: host.transpose()?.map(|h| h.as_bytes().to_vec()),
        })
    }

    #[must_use]
    pub fn line(&self, line: &[u8]) -> Vec<u8> {
        let mut out = line.to_vec();
        if let Some(key) = &self.key {
            out = replace(&out, key, HIDDEN);
        }
        out = hex_runs(&sk_ant(&out));
        if let Some(host) = &self.host {
            out = replace(&out, host, b"<upstream>");
        }
        out
    }
}

fn replace(text: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if !needle.is_empty() && text[i..].starts_with(needle) {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(text[i]);
            i += 1;
        }
    }
    out
}

fn sk_ant(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i..].starts_with(SK_ANT) {
            i += SK_ANT.len();
            while i < text.len() && (text[i].is_ascii_alphanumeric() || b"_-".contains(&text[i])) {
                i += 1;
            }
            out.extend_from_slice(HIDDEN);
        } else {
            out.push(text[i]);
            i += 1;
        }
    }
    out
}

fn hex_runs(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let run = text[i..]
            .iter()
            .take(HEX_RUN)
            .take_while(|b| b.is_ascii_hexdigit())
            .count();
        if run == HEX_RUN {
            out.extend_from_slice(HIDDEN);
            i += HEX_RUN;
        } else {
            // A shorter run cannot hold a match at any of its later positions either.
            let step = run.max(1);
            out.extend_from_slice(&text[i..i + step]);
            i += step;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redact(redactor: &Redactor, line: &str) -> String {
        String::from_utf8(redactor.line(line.as_bytes())).unwrap()
    }

    #[test]
    fn shapes() {
        let plain = Redactor::default();
        assert_eq!(
            redact(&plain, "t=sk-ant-oat01-a_b-C9. and sk-ant-"),
            "t=[REDACTED]. and [REDACTED]"
        );
        let hex = "0123456789abcdefABCDEF".repeat(3);
        assert_eq!(redact(&plain, &hex[..63]), hex[..63]);
        assert_eq!(redact(&plain, &hex[..64]), "[REDACTED]");
        assert_eq!(
            redact(&plain, &format!("x{}y", &hex[..66])),
            format!("x[REDACTED]{}y", &hex[64..66])
        );
        assert_eq!(redact(&plain, &"a".repeat(128)), "[REDACTED][REDACTED]");
        assert_eq!(
            redact(&plain, "workcell-placeholder-not-a-secret"),
            "workcell-placeholder-not-a-secret"
        );
    }

    #[test]
    fn opencode_key_and_host() {
        let secrets = Secrets {
            upstream: Some("http://models.example.com:8000/v1".into()),
            key_pattern: Some("[f][a][k][e][.][*]".into()),
            ..Secrets::default()
        };
        let redactor = Redactor::new(&secrets).unwrap();
        assert_eq!(
            redact(
                &redactor,
                "fake.* at models.example.com:8000 fakeXX modelsXexample.com"
            ),
            "[REDACTED] at <upstream>:8000 fakeXX modelsXexample.com"
        );
    }

    #[test]
    fn a_key_holding_a_shape_is_hidden_whole() {
        let key = "a".repeat(64) + "tail";
        let secrets = Secrets {
            key_pattern: Some("[a]".repeat(64) + "[t][a][i][l]"),
            ..Secrets::default()
        };
        let redactor = Redactor::new(&secrets).unwrap();
        assert_eq!(redact(&redactor, &key), "[REDACTED]");
    }
}
