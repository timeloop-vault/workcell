//! `egress`: waits until the unit can reach the model host, outside the sandbox, with no
//! credential. Right after a VM boot the outbound route can be unusable for minutes.
//!
//! The `--limit` is a setup setting and not a time limit of a check: at it this only warns and
//! goes on, and no verdict depends on it. A real egress problem still shows in checks 1 and 4.

use std::io::{self, Write as _};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::http::config_line;
use crate::redact::Redactor;
use crate::run::Output;
use crate::secrets::{Secrets, SecretsError, upstream_host};
use crate::settings::Mode;

const CLAUDE_HOST: &str = "api.anthropic.com";
/// The pause between two tries, as in `run.sh`.
const PAUSE: Duration = Duration::from_secs(3);
/// One try to a host that may be silent, as `curl -m 5` of `run.sh`.
const TRY_SECONDS: &str = "5";

/// What is asked and what it is called in the output.
///
/// # Errors
///
/// In opencode mode, when there is no usable upstream.
pub fn target(mode: Mode, secrets: &Secrets) -> Result<(String, String), SecretsError> {
    if mode == Mode::Claude {
        return Ok((format!("https://{CLAUDE_HOST}/"), CLAUDE_HOST.into()));
    }
    let url = secrets
        .upstream
        .as_deref()
        .ok_or(SecretsError::MissingUpstream)?;
    let host = upstream_host(url)?;
    let (scheme, rest) = url.split_once("://").ok_or(SecretsError::BadUpstream)?;
    let default = if scheme == "https" { "443" } else { "80" };
    let port = rest
        .split('/')
        .next()
        .and_then(|host_port| host_port.split_once(':'))
        .map_or(default, |(_, port)| port);
    Ok((format!("{scheme}://{host}:{port}/"), "<upstream>".into()))
}

/// The HTTP status of curl's `%{http_code}`, or `None` when nothing answered.
#[must_use]
pub fn answered(code: &str) -> Option<&str> {
    let code = code.trim();
    (!code.is_empty() && !code.starts_with("000")).then_some(code)
}

/// Tries until one is answered, or warns once `elapsed` reaches `limit` seconds.
///
/// # Errors
///
/// When a try could not be made at all: that says nothing about egress.
pub fn wait(
    limit: u64,
    label: &str,
    mut attempt: impl FnMut() -> Result<String, String>,
    mut elapsed: impl FnMut() -> u64,
    mut pause: impl FnMut(),
    say: &mut dyn FnMut(&str),
) -> Result<(), String> {
    if limit == 0 {
        say("skipped (limit 0)");
        return Ok(());
    }
    for n in 1u64.. {
        let code = attempt()?;
        if let Some(code) = answered(&code) {
            let t = elapsed();
            say(&format!("try {n} at {t}s: connected (HTTP {code})"));
            say(&format!("egress ready after {t}s"));
            break;
        }
        let t = elapsed();
        say(&format!(
            "try {n} at {t}s: no connect within {TRY_SECONDS}s"
        ));
        if t >= limit {
            say(&format!(
                "WARNING: egress to {label} is not ready after {t}s; checks 1 and 4 will probably \
                 fail"
            ));
            break;
        }
        pause();
    }
    Ok(())
}

/// The status curl got for `url`, `000` without an answer. The URL goes on stdin, so that a
/// private host is in no argument.
fn curl(url: &str) -> Result<String, String> {
    let mut config = String::from("silent\noutput = \"/dev/null\"\nwrite-out = \"%{http_code}\"\n");
    for (name, value) in [("url", url), ("max-time", TRY_SECONDS)] {
        config_line(&mut config, name, value).map_err(|e| e.to_string())?;
    }
    let spawn = |e: io::Error| format!("cannot run curl: {e}");
    let mut child = Command::new("curl")
        .args(["-q", "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(spawn)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(config.as_bytes()).map_err(spawn)?;
    }
    let out = child.wait_with_output().map_err(spawn)?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `egress`. Exit 0 also when it only warns.
pub(crate) fn run(
    limit: u64,
    url: &str,
    label: &str,
    redactor: &Redactor,
    out: &mut dyn io::Write,
) -> u8 {
    let mut output = Output::new(redactor, out);
    let started = Instant::now();
    let done = wait(
        limit,
        label,
        || curl(url),
        || started.elapsed().as_secs(),
        || thread::sleep(PAUSE),
        &mut |line| output.text(line),
    );
    match done {
        Ok(()) => 0,
        Err(why) => {
            output.text(&format!("egress: {why}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upstream(url: &str) -> Secrets {
        Secrets {
            upstream: Some(url.into()),
            ..Secrets::default()
        }
    }

    #[test]
    fn targets() {
        let none = Secrets::default();
        assert_eq!(
            target(Mode::Claude, &none).unwrap().0,
            "https://api.anthropic.com/"
        );
        for (url, asked) in [
            ("http://m.example.com/v1", "http://m.example.com:80/"),
            ("https://m.example.com/v1", "https://m.example.com:443/"),
            ("http://m.example.com:8000/v1", "http://m.example.com:8000/"),
        ] {
            assert_eq!(
                target(Mode::Opencode, &upstream(url)).unwrap(),
                (asked.into(), "<upstream>".into())
            );
        }
        assert_eq!(
            target(Mode::Opencode, &none),
            Err(SecretsError::MissingUpstream)
        );
        assert!(target(Mode::Opencode, &upstream("ftp://x/v1")).is_err());
    }

    /// The output and the number of tries, with a clock of 10 s a try.
    fn drive(limit: u64, codes: &[&str]) -> (Vec<String>, usize) {
        let tries = std::cell::Cell::new(0);
        let mut said = Vec::new();
        wait(
            limit,
            "<upstream>",
            || {
                let code = codes.get(tries.get()).copied().unwrap_or("000");
                tries.set(tries.get() + 1);
                Ok(code.to_owned())
            },
            || tries.get() as u64 * 10,
            || {},
            &mut |line| said.push(line.to_owned()),
        )
        .unwrap();
        (said, tries.get())
    }

    #[test]
    fn ready_on_any_status_and_a_warning_at_the_limit() {
        let (said, tries) = drive(60, &["000", "", "401"]);
        assert_eq!(tries, 3);
        assert_eq!(said.last().unwrap(), "egress ready after 30s");
        let (said, tries) = drive(25, &[]);
        assert_eq!(tries, 3);
        assert!(said.last().unwrap().starts_with("WARNING: egress"));
        assert_eq!(drive(0, &[]), (vec!["skipped (limit 0)".to_owned()], 0));
    }

    #[test]
    fn a_try_that_cannot_be_made_is_an_error() {
        let done = wait(
            60,
            "x",
            || Err("cannot run curl".into()),
            || 0,
            || {},
            &mut |_| {},
        );
        assert!(done.is_err());
    }
}
