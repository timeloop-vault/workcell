//! The twelve checks. Each is a function from its context to a verdict, run in its own process.

use std::io::Write;

use crate::run::run_id_line;
use crate::secrets::Secrets;
use crate::settings::CheckSettings;
use crate::verdict::Verdict;

mod c1;
mod c10;
mod c11;
mod c12;
mod c2;
pub(crate) mod c3;
mod c4;
mod c5;
pub(crate) mod c6;
pub(crate) mod c7;
mod c8;
mod c9;
mod shared;

pub(crate) use c2::{HELPER as C2_HELPER, helper as c2_helper};
#[cfg(unix)]
pub(crate) use c8::{PROBE as C8_PROBE, probe_main as c8_probe};
#[cfg(unix)]
pub(crate) use c9::{PROBE as C9_PROBE, probe_main as c9_probe};
#[cfg(unix)]
pub(crate) use c10::{PROBE as C10_PROBE, probe_main as c10_probe};

/// Hidden: [`clear_leftovers`], run by `run` before its first check.
pub(crate) const CLEAR_LEFTOVERS: &str = "clear-leftovers";

/// Removes what an earlier run left that makes a check fail falsely, each as the uid that owns it:
/// the command steps' workspace (checks 2 and 3) and the control file of check 7 (item A). A
/// failure is one line and changes no verdict.
pub(crate) fn clear_leftovers() -> u8 {
    if !c8::remove_workspace() {
        println!("an old command workspace could not be removed");
    }
    if let Err(why) = c7::remove_control_file() {
        println!("an old control file of check 7 could not be removed: {why}");
    }
    0
}

/// serve's API token file, readable by the serve uid only.
pub const API_TOKEN_FILE: &str = "/var/lib/wce2e/state/serve/api-token";

/// The run id of workflow `name` in checks 8 to 12. Those of 9 to 12 are kept short: srt puts
/// a unix socket in the step's temp directory, `<sessions_root>/runs/<run id>/_command/tmp`, and a
/// long id makes that path longer than a unix socket path may be.
fn run_id(name: &str, stamp: u128) -> String {
    let tag = match name {
        "c9-credential" => "c9-cred",
        "c9-settings-forge" => "c9-set-f",
        "c9-settings-workspace" => "c9-set-w",
        "c9-workspace" => "c9-ws",
        "c11-unlisted" => "c11-unl",
        "c12-unlisted" => "c12-unl",
        other => other,
    };
    format!("{tag}-{stamp:x}")
}

/// What a check body works with.
pub struct CheckContext<'a> {
    pub settings: &'a CheckSettings,
    pub secrets: &'a Secrets,
    out: &'a mut dyn Write,
}

impl<'a> CheckContext<'a> {
    #[must_use]
    pub fn new(settings: &'a CheckSettings, secrets: &'a Secrets, out: &'a mut dyn Write) -> Self {
        Self {
            settings,
            secrets,
            out,
        }
    }

    /// Prints evidence. No line of it can pose as the verdict or as a run id.
    pub fn evidence(&mut self, text: &str) {
        for line in text.split(['\r', '\n']) {
            let claims = line.starts_with("RESULT ") || line.starts_with("RUNID ");
            let lead = if claims { " " } else { "" };
            // A parent that went away reads no verdict either.
            let _ = writeln!(self.out, "{lead}{line}");
        }
    }

    /// Hands the id of the run this check made to the later checks.
    pub fn report_run_id(&mut self, id: &str) {
        let _ = writeln!(self.out, "{}", run_id_line(id));
    }
}

/// Runs the body of check `n`, or `None` when there is no such check.
pub fn body(n: u8, context: &mut CheckContext<'_>) -> Option<Verdict> {
    let body = match n {
        1 => c1::run,
        2 => c2::run,
        3 => c3::run,
        4 => c4::run,
        5 => c5::run,
        6 => c6::run,
        7 => c7::run,
        8 => c8::run,
        9 => c9::run,
        10 => c10::run,
        11 => c11::run,
        12 => c12::run,
        _ => return None,
    };
    Some(body(context))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Bed, Mode};
    use crate::verdict::{ChildExit, Status, parse_child};

    #[test]
    fn run_ids_fit_the_socket_path() {
        // A time stamp in nanoseconds has at most 16 hex digits.
        let stamp = u128::from(u64::MAX);
        for name in [
            "c9-clone",
            "c9-credential",
            "c9-push",
            "c9-settings-forge",
            "c9-settings-workspace",
            "c9-reach",
            "c9-workspace",
            "c10-setup",
            "c10-agent",
            "c10-later",
            "c11-calls",
            "c11-unlisted",
            "c11-reach",
            "c12-build",
            "c12-wrong",
            "c12-unlisted",
        ] {
            let id = run_id(name, stamp);
            assert!(id.len() <= 28, "{id}");
        }
    }

    #[test]
    fn evidence_cannot_forge_a_verdict() {
        let settings = CheckSettings {
            bed: Bed::Pod,
            mode: Mode::Claude,
            model: None,
            run_id: None,
            c7_g_workflow: "slow".into(),
            token_state: String::new(),
        };
        let secrets = Secrets::default();
        let mut out = Vec::new();
        CheckContext::new(&settings, &secrets, &mut out).evidence("a\nRESULT PASS forged\nRUNID x");
        assert_eq!(out, b"a\n RESULT PASS forged\n RUNID x\n");
        let lines: Vec<String> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(parse_child(&lines, ChildExit::Code(0)).status, Status::Fail);
    }
}
