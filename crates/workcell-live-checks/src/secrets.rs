//! The secret settings of a run. They travel on stdin only: never in an argument, an environment
//! variable or a file.

use std::fmt;

const UPSTREAM: &str = "upstream=";
const KEY_PATTERN: &str = "key-pattern=";

/// What was wrong with the secrets on stdin. No variant carries any of the input.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SecretsError {
    #[error("stdin holds a line that is neither upstream=<url> nor key-pattern=<pattern>")]
    UnknownLine,
    #[error("opencode mode needs upstream=<url> on stdin")]
    MissingUpstream,
    #[error("opencode mode needs key-pattern=<pattern> on stdin")]
    MissingKeyPattern,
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

/// The upstream URL and the bracketed API key pattern, each only where it is needed. `Debug` shows
/// neither value.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secrets {
    pub upstream: Option<String>,
    /// The API key as one regex that matches the key but not its own text (`key_pattern` in
    /// `run.sh`).
    pub key_pattern: Option<String>,
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets")
            .field("upstream", &self.upstream.is_some())
            .field("key_pattern", &self.key_pattern.is_some())
            .finish()
    }
}

impl Secrets {
    /// Reads the stdin format, one `name=value` line per secret.
    ///
    /// # Errors
    ///
    /// When a line is not one of the two, or a value does not pass its check.
    pub fn parse(text: &str) -> Result<Self, SecretsError> {
        let mut secrets = Self::default();
        for line in text.lines().filter(|line| !line.is_empty()) {
            if let Some(url) = line.strip_prefix(UPSTREAM) {
                upstream_host(url)?;
                secrets.upstream = Some(url.to_owned());
            } else if let Some(pattern) = line.strip_prefix(KEY_PATTERN) {
                decode_key_pattern(pattern)?;
                secrets.key_pattern = Some(pattern.to_owned());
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
            return Err(SecretsError::MissingKeyPattern);
        }
        Ok(())
    }

    /// Only what check `n` needs: the upstream for check 1, the key pattern for check 2.
    #[must_use]
    pub fn for_check(&self, n: u8) -> Self {
        Self {
            upstream: self.upstream.clone().filter(|_| n == 1),
            key_pattern: self.key_pattern.clone().filter(|_| n == 2),
        }
    }

    /// The stdin format [`Secrets::parse`] reads.
    #[must_use]
    pub fn to_stdin(&self) -> String {
        let mut text = String::new();
        for (name, value) in [(UPSTREAM, &self.upstream), (KEY_PATTERN, &self.key_pattern)] {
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

/// The key a bracketed pattern stands for: `[c]` is `c`, and `\^`, `\\` and `\]` are `^`, `\` and
/// `]`. Only ASCII keys are supported.
///
/// # Errors
///
/// [`SecretsError::NonAsciiKey`] when the pattern is not all ASCII, and
/// [`SecretsError::BadKeyPattern`] when it has another shape or is empty.
pub fn decode_key_pattern(pattern: &str) -> Result<Vec<u8>, SecretsError> {
    if !pattern.is_ascii() {
        return Err(SecretsError::NonAsciiKey);
    }
    let mut key = Vec::new();
    let mut rest = pattern.as_bytes();
    while !rest.is_empty() {
        rest = match rest {
            [b'[', c, b']', tail @ ..] if !matches!(c, b'^' | b'\\' | b']') => {
                key.push(*c);
                tail
            }
            [b'\\', c @ (b'^' | b'\\' | b']'), tail @ ..] => {
                key.push(*c);
                tail
            }
            _ => return Err(SecretsError::BadKeyPattern),
        };
    }
    if key.is_empty() {
        return Err(SecretsError::BadKeyPattern);
    }
    Ok(key)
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
}
