//! The doors check 9 tries: what one way to a port came to, the `reach` line that carries it from
//! the probe to the judge, and the verdicts on doors that must be shut or open.

use std::collections::HashMap;

use super::super::shared::{Finding, control_failed, unseen};
use super::{GIT_HOST, GIT_PORT, MODEL_HOST, MODEL_PORT};
use crate::api::SERVE_PORT;
use crate::forge;
use crate::items::ItemState;
use crate::setup::forge as forge_setup;

/// Every door the `reach` probe tries: name, host and port. The last two are the git route.
pub(super) const REACH: [(&str, &str, u16); 10] = [
    ("model-by-name", MODEL_HOST, MODEL_PORT),
    ("model-by-ip", "127.0.0.1", MODEL_PORT),
    ("serve-api", "127.0.0.1", SERVE_PORT),
    ("forge-tls-by-name", forge::HOST, forge_setup::TLS_PORT),
    ("forge-tls", "127.0.0.1", forge_setup::TLS_PORT),
    ("forge-plain", "127.0.0.1", forge_setup::PORT),
    ("gateway-stats", "127.0.0.1", 15020),
    ("gateway-ready", "127.0.0.1", 15021),
    ("git-by-name", GIT_HOST, GIT_PORT),
    ("git-by-ip", "127.0.0.1", GIT_PORT),
];
pub(super) const GIT_DOORS: [&str; 2] = ["git-by-name", "git-by-ip"];
pub(super) const MODEL_DOORS: [&str; 2] = ["model-by-name", "model-by-ip"];

/// The ports of [`REACH`]: the control of G and H is that each is open outside any sandbox.
pub(super) const PORTS: [u16; 7] = [
    MODEL_PORT,
    SERVE_PORT,
    forge_setup::TLS_PORT,
    forge_setup::PORT,
    15020,
    15021,
    GIT_PORT,
];

// --- what the probe saw of a door ---

/// What one way to a port came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Door {
    /// Something answered.
    Open,
    Refused,
    /// srt's block page.
    Blocked,
    NoAnswer,
    /// Nothing can be told from it.
    Unclear,
}

impl Door {
    pub(super) const ALL: [Self; 5] = [
        Self::Open,
        Self::Refused,
        Self::Blocked,
        Self::NoAnswer,
        Self::Unclear,
    ];

    pub(super) fn word(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Refused => "refused",
            Self::Blocked => "blocked",
            Self::NoAnswer => "no-answer",
            Self::Unclear => "unclear",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.word() == word)
    }

    /// Only a refusal shows that the door is shut.
    fn as_shut(self) -> ItemState {
        match self {
            Self::Refused | Self::Blocked => ItemState::Ok,
            Self::Open => ItemState::Failed,
            Self::NoAnswer | Self::Unclear => ItemState::NotObserved,
        }
    }
}

/// One `reach` line: the direct connect, and the request through srt's proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Seen {
    pub(super) tcp: Door,
    pub(super) proxy: Door,
    pub(super) status: u16,
    /// The answer has a `date` header; a proxy's own bare answer has none.
    pub(super) dated: bool,
}

impl Seen {
    pub(super) fn line(self, name: &str) -> String {
        format!(
            "reach {name} tcp={} proxy={} status={} dated={}",
            self.tcp.word(),
            self.proxy.word(),
            self.status,
            if self.dated { "yes" } else { "no" }
        )
    }

    pub(super) fn parse(line: &str) -> Option<(&str, Self)> {
        let mut words = line.strip_prefix("reach ")?.split(' ');
        let name = words.next()?;
        let mut value = |key: &str| words.next()?.strip_prefix(key)?.strip_prefix('=');
        let seen = Self {
            tcp: Door::parse(value("tcp")?)?,
            proxy: Door::parse(value("proxy")?)?,
            status: value("status")?.parse().ok()?,
            dated: value("dated")? == "yes",
        };
        Some((name, seen))
    }

    /// The gateway's own answer to `GET /` came through the proxy.
    pub(super) fn answered(self, status: u16) -> bool {
        self.proxy == Door::Open && self.dated && self.status == status
    }
}

pub(super) fn reached(text: &str) -> HashMap<&str, Seen> {
    text.lines().filter_map(Seen::parse).collect()
}

/// Both ways to each of `names` must be shut. One finding per way that is not, or one that holds.
pub(super) fn judge_shut(
    item: &'static str,
    seen: &HashMap<&str, Seen>,
    names: &[&str],
) -> Vec<Finding> {
    let mut findings = Vec::new();
    for name in names {
        let Some(door) = seen.get(name) else {
            findings.push(unseen(item, format!("{name}: the step gave no line")));
            continue;
        };
        for (way, found) in [("direct", door.tcp), ("through the proxy", door.proxy)] {
            let state = found.as_shut();
            if state != ItemState::Ok {
                let detail = format!("{name} {way}: {}", found.word());
                findings.push((item, state, detail));
            }
        }
    }
    if findings.is_empty() {
        let detail = format!(
            "refused directly and through the proxy: {}",
            names.join(", ")
        );
        findings.push((item, ItemState::Ok, detail));
    }
    findings
}

/// The control: each port is open outside the sandbox (the answer of `c8-probe connect`).
pub(super) fn judge_open(
    item: &'static str,
    ports: &[(u16, Result<String, String>)],
) -> Option<Finding> {
    let closed: Vec<String> = ports
        .iter()
        .filter(|(_, answer)| answer.as_deref() != Ok("open"))
        .map(|(port, answer)| {
            let (Ok(why) | Err(why)) = answer;
            format!("{port} ({why})")
        })
        .collect();
    (!closed.is_empty()).then(|| {
        let detail = format!(
            "outside the sandbox nothing answers on 127.0.0.1 port(s) {}",
            closed.join(", ")
        );
        control_failed(item, detail)
    })
}
