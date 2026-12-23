//! The secret settings of a run. They travel on stdin only: never in an argument, an environment
//! variable or a file.
//!
//! The URL of check 8's control host travels with them: it may be a private host.

use std::fmt;

use crate::settings::{DEFAULT_CONTROL_URL, control_host};

const CONTROL_URL: &str = "control-url=";
const UPSTREAM: &str = "upstream=";
const KEY_PATTERN: &str = "key-pattern=";
const KEY: &str = "key=";

/// What was wrong with the secrets on stdin. No variant carries any of the input.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SecretsError {
    #[error("stdin holds a line that is none of upstream=, the API key's and control-url=")]
    UnknownLine,
    #[error("stdin holds upstream= or key= more than once")]
    Repeated,
    #[error("the API key is empty or only white space")]
    EmptyKey,
    #[error("control-url must be https://, a plain host name and no more than a port")]
    BadControlUrl,
    #[error("opencode mode needs upstream=<url> on stdin")]
    MissingUpstream,
    #[error("opencode mode needs key=<API key> on stdin")]
    MissingKey,
    #[error(
        "the upstream URL must be http(s)://host[:port]/v1, with no credentials and only letters, \
         digits and . _ : / % + ~ -"
    )]
    BadUpstream,
    #[error("the key pattern is not one bracketed character after another")]
    BadKeyPattern,
    #[error("the API key holds a character that is not ASCII; only ASCII API keys are supported")]
    NonAsciiKey,
}

/// The upstream URL, the bracketed API key pattern and the control URL, each only where it is
/// needed. `Debug` shows no value.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secrets {
    pub upstream: Option<String>,
    /// The API key as one regex that matches the key but not its own text (`key_pattern` in
    /// `run.sh`).
    pub key_pattern: Option<String>,
    /// The `https` URL check 8 must not reach from a command step, when it is not the default.
    pub control_url: Option<String>,
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets")
            .field("upstream", &self.upstream.is_some())
            .field("key_pattern", &self.key_pattern.is_some())
            .field("control_url", &self.control_url.is_some())
            .finish()
    }
}

impl Secrets {
    /// Reads what the caller of the program passes: as [`Secrets::parse`], but with the raw API
    /// key as `key=`, from which the pattern is built here. A pattern is not accepted, and
    /// [`Secrets::parse`], which a check reads with, accepts no raw key.
    ///
    /// # Errors
    ///
    /// As [`Secrets::parse`], and when the key is empty, not ASCII or given twice.
    pub fn from_caller(text: &str) -> Result<Self, SecretsError> {
        let mut key = None;
        let mut upstreams = 0;
        let mut rest = String::new();
        for line in text.lines() {
            if let Some(value) = line.strip_prefix(KEY) {
                if key.replace(value).is_some() {
                    return Err(SecretsError::Repeated);
                }
            } else if line.starts_with(KEY_PATTERN) {
                return Err(SecretsError::UnknownLine);
            } else {
                upstreams += u32::from(line.starts_with(UPSTREAM));
                rest = rest + line + "\n";
            }
        }
        if upstreams > 1 {
            return Err(SecretsError::Repeated);
        }
        let mut secrets = Self::parse(&rest)?;
        secrets.key_pattern = key.map(bracketed).transpose()?;
        Ok(secrets)
    }

    /// Reads the stdin format of a check, one `name=value` line per secret.
    ///
    /// # Errors
    ///
    /// When a line is not one of the three, or a value does not pass its check.
    pub fn parse(text: &str) -> Result<Self, SecretsError> {
        let mut secrets = Self::default();
        for line in text.lines().filter(|line| !line.is_empty()) {
            if let Some(url) = line.strip_prefix(UPSTREAM) {
                upstream_host(url)?;
                secrets.upstream = Some(url.to_owned());
            } else if let Some(pattern) = line.strip_prefix(KEY_PATTERN) {
                decode_key_pattern(pattern)?;
                secrets.key_pattern = Some(pattern.to_owned());
            } else if let Some(url) = line.strip_prefix(CONTROL_URL) {
                control_host(url).ok_or(SecretsError::BadControlUrl)?;
                secrets.control_url = Some(url.to_owned());
            } else {
                return Err(SecretsError::UnknownLine);
            }
        }
        Ok(secrets)
    }

    /// Both values, as opencode mode needs them.
    ///
    /// # Errors
    ///
    /// When one is missing.
    pub fn require_both(&self) -> Result<(), SecretsError> {
        if self.upstream.is_none() {
            return Err(SecretsError::MissingUpstream);
        }
        if self.key_pattern.is_none() {
            return Err(SecretsError::MissingKey);
        }
        Ok(())
    }

    /// Only what check `n` needs: the upstream for check 1, the key pattern for check 2, and for
    /// check 8 a control URL that is not the default.
    #[must_use]
    pub fn for_check(&self, n: u8) -> Self {
        Self {
            upstream: self.upstream.clone().filter(|_| n == 1),
            key_pattern: self.key_pattern.clone().filter(|_| n == 2),
            control_url: self
                .control_url
                .clone()
                .filter(|url| n == 8 && url != DEFAULT_CONTROL_URL),
        }
    }

    /// The stdin format [`Secrets::parse`] reads.
    #[must_use]
    pub fn to_stdin(&self) -> String {
        let mut text = String::new();
        let lines = [
            (UPSTREAM, &self.upstream),
            (KEY_PATTERN, &self.key_pattern),
            (CONTROL_URL, &self.control_url),
        ];
        for (name, value) in lines {
            if let Some(value) = value {
                text = text + name + value + "\n";
            }
        }
        text
    }
}

/// The host of an upstream URL, with the rules of `mode_setup` in `run.sh`.
///
/// # Errors
///
/// [`SecretsError::BadUpstream`] when a rule is broken.
pub fn upstream_host(url: &str) -> Result<&str, SecretsError> {
    let bad = SecretsError::BadUpstream;
    let plain = |c: char| c.is_ascii_alphanumeric() || "._:/%+~-".contains(c);
    if !url.chars().all(plain) || !url.ends_with("/v1") {
        return Err(bad);
    }
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or(SecretsError::BadUpstream)?;
    let host_port = rest.split('/').next().unwrap_or_default();
    let (host, port) = match host_port.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (host_port, None),
    };
    let host_ok = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    let port_ok = port.is_none_or(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    if host_ok && port_ok {
        Ok(host)
    } else {
        Err(bad)
    }
}

/// The API key as one regex that matches the key but not its own text: every character in a
/// bracket of its own, and `^`, `\` and `]` escaped (`key_pattern` of `run.sh`).
fn bracketed(key: &str) -> Result<String, SecretsError> {
    if key.trim().is_empty() {
        return Err(SecretsError::EmptyKey);
    }
    if !key.is_ascii() {
        return Err(SecretsError::NonAsciiKey);
    }
    Ok(key
        .chars()
        .map(|c| match c {
            '^' | '\\' | ']' => format!("\\{c}"),
            _ => format!("[{c}]"),
        })
        .collect())
}

/// The key a bracketed pattern stands for: `[c]` is `c`, and `\^`, `\\` and `\]` are `^`, `\` and
/// `]`. Only ASCII keys are supported.
///
/// # Errors
///
/// As [`key_pattern_chars`].
pub fn decode_key_pattern(pattern: &str) -> Result<Vec<u8>, SecretsError> {
    key_pattern_chars(pattern)?.collect()
}

/// The characters of a bracketed pattern one at a time, so that a caller inside the sandbox never
/// has the key in one piece.
///
/// # Errors
///
/// [`SecretsError::NonAsciiKey`] when the pattern is not all ASCII, and
/// [`SecretsError::BadKeyPattern`] when it is empty; an item is that error when the pattern has
/// another shape.
pub fn key_pattern_chars(
    pattern: &str,
) -> Result<impl Iterator<Item = Result<u8, SecretsError>>, SecretsError> {
    if !pattern.is_ascii() {
        return Err(SecretsError::NonAsciiKey);
    }
    if pattern.is_empty() {
        return Err(SecretsError::BadKeyPattern);
    }
    let mut rest = pattern.as_bytes();
    Ok(std::iter::from_fn(move || {
        let (c, tail) = match rest {
            [] => return None,
            [b'[', c, b']', tail @ ..] if !matches!(c, b'^' | b'\\' | b']') => (Ok(*c), tail),
            [b'\\', c @ (b'^' | b'\\' | b']'), tail @ ..] => (Ok(*c), tail),
            _ => (Err(SecretsError::BadKeyPattern), &[][..]),
        };
        rest = tail;
        Some(c)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_rules() {
        assert_eq!(
            upstream_host("http://models.example.com:8000/v1"),
            Ok("models.example.com")
        );
        assert_eq!(upstream_host("https://192.0.2.7/v1"), Ok("192.0.2.7"));
        for bad in [
            "models.example.com/v1",
            "http://models.example.com/v1/",
            "http://models.example.com",
            "http://user@models.example.com/v1",
            "http://:80/v1",
            "http://models.example.com:/v1",
            "http://models.example.com:x/v1",
            "http://mo_dels/v1",
            "http://a b/v1",
        ] {
            assert_eq!(upstream_host(bad), Err(SecretsError::BadUpstream), "{bad}");
        }
    }

    #[test]
    fn key_pattern_round_trip() {
        assert_eq!(
            decode_key_pattern(r"[a][[]\^\\\][.][ ]"),
            Ok(b"a[^\\]. ".to_vec())
        );
        for bad in ["", "abc", "[ab]", "[a", "[^]", r"\x"] {
            assert!(decode_key_pattern(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn keys_that_are_not_ascii_are_refused_by_name() {
        // The second is what a pattern built byte by byte looks like once read as text.
        for pattern in ["[k][\u{e9}]", "[k][\u{fffd}][\u{fffd}]"] {
            assert_eq!(
                decode_key_pattern(pattern),
                Err(SecretsError::NonAsciiKey),
                "{pattern}"
            );
        }
        assert!(SecretsError::NonAsciiKey.to_string().contains("ASCII"));
    }

    #[test]
    fn the_raw_key_becomes_the_pattern() {
        let every: String = (0x20..0x7f_u8).map(char::from).collect();
        let secrets = Secrets::from_caller(&format!("key={every}\r\n")).unwrap();
        let pattern = secrets.key_pattern.clone().unwrap();
        assert_eq!(decode_key_pattern(&pattern), Ok(every.clone().into_bytes()));
        assert!(!secrets.to_stdin().contains(&every));
        let small = Secrets::from_caller("key=a[^\\]\n").unwrap();
        assert_eq!(small.key_pattern.as_deref(), Some(r"[a][[]\^\\\]"));
    }

    #[test]
    fn every_refusal_of_the_key() {
        let refused = |text: &str| Secrets::from_caller(text).unwrap_err();
        assert_eq!(refused("key=\n"), SecretsError::EmptyKey);
        assert_eq!(refused("key= \t \n"), SecretsError::EmptyKey);
        assert_eq!(refused("key=k\u{e9}y"), SecretsError::NonAsciiKey);
        assert_eq!(refused("key=a\nkey=b"), SecretsError::Repeated);
        assert_eq!(
            refused("upstream=http://a.test/v1\nupstream=http://b.test/v1"),
            SecretsError::Repeated
        );
        assert_eq!(refused("key-pattern=[k]"), SecretsError::UnknownLine);
        assert_eq!(refused("key=a\nsecond half"), SecretsError::UnknownLine);
        assert_eq!(Secrets::parse("key=abc"), Err(SecretsError::UnknownLine));
    }

    #[test]
    fn stdin_round_trip_and_split_by_check() {
        let text = "upstream=http://models.example.com/v1\nkey-pattern=[k][e][y]\n";
        let secrets = Secrets::parse(text).unwrap();
        assert_eq!(secrets.to_stdin(), text);
        assert!(secrets.require_both().is_ok());
        assert_eq!(
            secrets.for_check(1).to_stdin(),
            "upstream=http://models.example.com/v1\n"
        );
        assert_eq!(secrets.for_check(2).to_stdin(), "key-pattern=[k][e][y]\n");
        for n in [3, 4, 5, 6, 7, 8] {
            assert_eq!(secrets.for_check(n).to_stdin(), "");
        }
        assert!(!format!("{secrets:?}").contains("example"));
        assert_eq!(Secrets::parse("token=x"), Err(SecretsError::UnknownLine));
    }

    #[test]
    fn the_control_url_goes_to_check_8_only_and_is_not_echoed() {
        let text = "control-url=https://control.test:8443\n";
        let secrets = Secrets::parse(text).unwrap();
        assert_eq!(secrets.for_check(8).to_stdin(), text);
        for n in [1, 2, 3, 4, 5, 6, 7] {
            assert_eq!(secrets.for_check(n).to_stdin(), "", "{n}");
        }
        assert!(!format!("{secrets:?}").contains("control.test"));
        let default = Secrets::parse(&format!("control-url={DEFAULT_CONTROL_URL}")).unwrap();
        assert_eq!(default.for_check(8).to_stdin(), "");
        let error = Secrets::parse("control-url=https://u@hidden.test").unwrap_err();
        assert_eq!(error, SecretsError::BadControlUrl);
        assert!(!error.to_string().contains("hidden"));
    }
}
