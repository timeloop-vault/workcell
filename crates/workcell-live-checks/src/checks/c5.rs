//! Check 5: opencode model requests went through agentgateway.
//!
//! Judges the evidence check 4 left for its run: the opencode version, the run state and the number
//! of successful chat-completions requests agentgateway logged while the run ran. It prints no log
//! line. The driver starts it only in opencode mode and after check 4 passed.

use std::io::ErrorKind;
use std::path::Path;

use super::CheckContext;
use super::c4::evidence_path;
use crate::verdict::Verdict;

/// The evidence file of check 4. A missing key is an empty value.
#[derive(Debug, Default, PartialEq, Eq)]
struct Evidence {
    version: String,
    oc2: String,
    state: String,
    chat_lines: String,
}

impl Evidence {
    /// The first line of each key counts.
    fn parse(text: &str) -> Self {
        let value = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            version: value("version"),
            oc2: value("oc2"),
            state: value("state"),
            chat_lines: value("chat_lines"),
        }
    }
}

fn judge(evidence: &Evidence) -> Verdict {
    let Evidence {
        version,
        oc2,
        state,
        chat_lines,
    } = evidence;
    if oc2 != "yes" {
        return Verdict::fail(format!("opencode reports '{version}', not 2.x"));
    }
    if state != "completed" {
        return Verdict::fail(format!("the check-4 run ended in state '{state}'"));
    }
    let digits = !chat_lines.is_empty() && chat_lines.bytes().all(|b| b.is_ascii_digit());
    if !digits {
        return Verdict::not_run(format!(
            "opencode {version} completed the hello run, but the agentgateway output in serve's \
             log was not readable, so no proof the model requests went through the proxy"
        ));
    }
    if chat_lines.bytes().all(|b| b == b'0') {
        return Verdict::not_run(format!(
            "opencode {version} completed the hello run, but serve's log shows no successful \
             agentgateway chat-completions request during it (the log may not record requests at \
             its level)"
        ));
    }
    Verdict::pass(format!(
        "opencode {version} completed the hello run, and serve's log shows {chat_lines} successful \
         agentgateway chat-completions requests during it, so its model requests went through the \
         proxy"
    ))
}

/// The text of the evidence file, or the verdict when there is none to judge.
fn read(path: Option<&Path>, run_id: &str) -> Result<String, Verdict> {
    let none = || Verdict::not_run(format!("check 4 left no evidence file for run '{run_id}'"));
    let unreadable = |error: std::io::Error| {
        Verdict::fail(format!(
            "the evidence file of check 4 cannot be read: {error}"
        ))
    };
    let path = path.ok_or_else(none)?;
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => std::fs::read_to_string(path).map_err(unreadable),
        Ok(_) => Err(none()),
        Err(error) if error.kind() == ErrorKind::NotFound => Err(none()),
        Err(error) => Err(unreadable(error)),
    }
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let run_id = context
        .settings
        .run_id
        .as_deref()
        .filter(|id| !id.is_empty());
    let path = run_id.map(evidence_path);
    let text = match read(path.as_deref(), run_id.unwrap_or("none")) {
        Ok(text) => text,
        Err(verdict) => return verdict,
    };
    let evidence = Evidence::parse(&text);
    context.evidence(&format!("opencode version: {}", evidence.version));
    context.evidence(&format!("run state: {}", evidence.state));
    context.evidence(&format!(
        "successful agentgateway chat-completions log lines during the run: {}",
        evidence.chat_lines
    ));
    judge(&evidence)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verdict::Status;

    fn judged(oc2: &str, state: &str, lines: &str) -> Status {
        let text = format!("version=v2.6.6\noc2={oc2}\nstate={state}\nchat_lines={lines}\n");
        judge(&Evidence::parse(&text)).status
    }

    #[test]
    fn verdicts() {
        assert_eq!(judged("yes", "completed", "3"), Status::Pass);
        assert_eq!(judged("no", "completed", "3"), Status::Fail);
        assert_eq!(judged("yes", "failed", "3"), Status::Fail);
        for lines in ["", "-1", "x", "3 ", "0", "00"] {
            assert_eq!(judged("yes", "completed", lines), Status::NotRun, "{lines}");
        }
        assert_eq!(judge(&Evidence::parse("")).status, Status::Fail);
    }

    #[test]
    fn first_line_of_a_key_counts() {
        let evidence = Evidence::parse("chat_lines=0\nchat_lines=5\n");
        assert_eq!(evidence.chat_lines, "0");
    }

    #[test]
    fn no_evidence_is_not_run_and_an_unreadable_one_fails() {
        let status = |path: Option<&Path>| read(path, "r").unwrap_err().status;
        assert_eq!(status(None), Status::NotRun);
        assert_eq!(status(Some(Path::new("no-such-evidence"))), Status::NotRun);
        assert_eq!(status(Some(&std::env::temp_dir())), Status::NotRun);
        let path = std::env::temp_dir().join(format!("wlc-c5-{}", std::process::id()));
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(status(Some(&path)), Status::Fail);
        std::fs::write(&path, "oc2=yes\n").unwrap();
        assert_eq!(read(Some(&path), "r").unwrap(), "oc2=yes\n");
        std::fs::remove_file(path).unwrap();
    }
}
