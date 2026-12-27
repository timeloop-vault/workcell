//! What checks 8, 9 and 10 share.

use std::ffi::OsString;
use std::fmt::Display;
use std::process::{Command, Stdio};

use serde_json::Value;

use super::c8::PROBE as C8_PROBE;
use crate::api::RunState;
use crate::identity::Identity;
use crate::items::ItemState;
use crate::procs::ProcessId;

/// What one assertion or control found.
pub(super) type Finding = (&'static str, ItemState, String);

pub(super) fn judged(item: &'static str, holds: bool, detail: String) -> Finding {
    let state = if holds {
        ItemState::Ok
    } else {
        ItemState::Failed
    };
    (item, state, detail)
}

pub(super) fn control_failed(item: &'static str, detail: String) -> Finding {
    (item, ItemState::ControlFailed, detail)
}

pub(super) fn unseen(item: &'static str, detail: String) -> Finding {
    (item, ItemState::NotObserved, detail)
}

pub(super) fn short(text: &str) -> String {
    text.chars().take(300).collect()
}

/// One run of a workflow of checks 8, 9 or 10 that ended.
pub(super) struct RunView {
    pub(super) state: RunState,
    pub(super) error: String,
    pub(super) output: Value,
}

impl RunView {
    pub(super) fn stdout(&self) -> &str {
        self.output["stdout"].as_str().unwrap_or_default()
    }

    pub(super) fn lines(&self) -> Vec<&str> {
        self.stdout()
            .split('\n')
            .filter(|l| !l.is_empty())
            .collect()
    }

    pub(super) fn completed_with(&self, lines: &[&str]) -> bool {
        self.state == RunState::Completed && self.lines() == lines
    }

    pub(super) fn word(&self) -> &'static str {
        match self.state {
            RunState::Running => "running",
            RunState::Completed => "completed",
            RunState::Failed => "failed",
            RunState::Interrupted => "interrupted",
        }
    }
}

/// A command's end and trimmed stdout.
pub(super) struct Ran {
    pub(super) code: Option<i32>,
    pub(super) out: String,
}

pub(super) fn ran(argv: &[OsString]) -> Result<Ran, String> {
    let name = argv[0].to_string_lossy();
    let output = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {name}: {e}"))?;
    Ok(Ran {
        code: output.status.code(),
        out: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
    })
}

/// The stdout of a command that must succeed. Its arguments and messages are not repeated.
pub(super) fn output_of(argv: &[OsString]) -> Result<String, String> {
    let ran = ran(argv)?;
    match ran.code {
        Some(0) => Ok(ran.out),
        code => Err(format!(
            "{} failed (exit {})",
            argv[0].to_string_lossy(),
            code.map_or_else(|| "by a signal".into(), |c| c.to_string())
        )),
    }
}

/// This binary's probe, as `drop` (a `setpriv` line that ends in `--`, or nothing) says.
pub(super) fn probe_as(
    mut drop: Vec<OsString>,
    what: &str,
    argument: &str,
) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    drop.push(exe.into_os_string());
    drop.extend([C8_PROBE, what, argument].map(OsString::from));
    output_of(&drop)
}

pub(super) fn probe(identity: Identity, what: &str, argument: &str) -> Result<String, String> {
    probe_as(identity.argv(Vec::<OsString>::new()), what, argument)
}

/// Serve's process. Without it no run can be followed, and a failed lookup is not "gone".
pub(super) fn found_serve<E: Display>(
    found: Result<Option<ProcessId>, E>,
) -> Result<ProcessId, String> {
    match found {
        Ok(Some(serve)) => Ok(serve),
        Ok(None) => Err("serve's process was not found".into()),
        Err(error) => Err(error.to_string()),
    }
}
