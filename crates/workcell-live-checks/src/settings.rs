//! The non-secret settings of a run.

/// Where the unit runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bed {
    /// A plain Docker container (`container.sh`).
    Container,
    /// A k3s pod (`run.sh`).
    Pod,
}

impl Bed {
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "container" => Some(Self::Container),
            "pod" => Some(Self::Pod),
            _ => None,
        }
    }

    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Container => "container",
            Self::Pod => "pod",
        }
    }

    /// The name the bed's script gives its unit.
    #[must_use]
    pub fn unit_name(self) -> &'static str {
        match self {
            Self::Container => "wce2e-container",
            Self::Pod => "wce2e",
        }
    }
}

/// Which harness and model provider the checks run against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Claude,
    Opencode,
}

impl Mode {
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "claude" => Some(Self::Claude),
            "opencode" => Some(Self::Opencode),
            _ => None,
        }
    }

    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Opencode => "opencode",
        }
    }
}

/// The host check 8 must not reach from a command step, when `control-url=` on stdin names no other.
pub const DEFAULT_CONTROL_URL: &str = "https://example.com";

/// The host of a control URL, or `None` when the text is not `https://`, a plain host name and at
/// most a port and a `/`. So it holds no userinfo, and nothing curl or a shell would read as
/// anything else. Addresses and `localhost` are refused: inside a sandbox they mean itself.
#[must_use]
pub fn control_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let host = match rest.split_once(':') {
        Some((host, port)) => {
            let number = port.bytes().all(|b| b.is_ascii_digit());
            (number && port.parse::<u16>().is_ok_and(|p| p > 0)).then_some(host)?
        }
        None => rest,
    };
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    let last = host.rsplit('.').next()?;
    let named = host.len() <= 253
        && host.split('.').all(label)
        && !last.bytes().all(|b| b.is_ascii_digit())
        && !last.eq_ignore_ascii_case("localhost");
    named.then_some(host)
}

/// What one check is told. Secrets are not here: see [`crate::secrets::Secrets`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckSettings {
    pub bed: Bed,
    pub mode: Mode,
    /// The model id of the server; set in opencode mode.
    pub model: Option<String>,
    /// The run id check 4 reported, for checks 2, 3 and 5.
    pub run_id: Option<String>,
    /// The workflow check 7 stops serve in the middle of.
    pub c7_g_workflow: String,
    /// The token state `run` was told, for check 10's item that needs the model; may be empty.
    pub token_state: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_urls() {
        for (url, host) in [
            (DEFAULT_CONTROL_URL, "example.com"),
            ("https://a-1.lan.test:8443/", "a-1.lan.test"),
            ("https://intranet", "intranet"),
        ] {
            assert_eq!(control_host(url), Some(host), "{url}");
        }
        for bad in [
            "",
            "example.com",
            "http://example.com",
            "-K",
            "https://",
            "https://-K",
            "https://user@example.com",
            "https://user:pw@example.com",
            "https://example.com/path",
            "https://example.com?q",
            "https://example.com:0",
            "https://example.com:+1",
            "https://example.com:70000",
            "https://exa mple.com",
            "https://example.com;id",
            "https://$(id)",
            "https://`id`",
            "https://{a,b}.test",
            "https://[::1]",
            "https://127.0.0.1",
            "https://localhost",
            "https://x.localhost",
            "https://example.com.",
            "https://example.com\n",
        ] {
            assert_eq!(control_host(bad), None, "{bad:?}");
        }
    }
}
