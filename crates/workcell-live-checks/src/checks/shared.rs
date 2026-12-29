//! What checks 8, 9, 10 and 11 share.

use std::ffi::OsString;
use std::fmt::Display;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::c8::PROBE as C8_PROBE;
use super::{API_TOKEN_FILE, CheckContext};
use crate::api::{Api, RunState, SERVE_PORT};
use crate::identity::Identity;
use crate::items::{ItemState, Items};
use crate::procs::{ProcessId, Procs};
use crate::verdict::Verdict;

/// serve's state directory, by which its process is found.
pub(super) const STATE: &str = "/var/lib/wce2e/state";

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

/// One run of a workflow of checks 8, 9, 10 or 11 that ended.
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

/// Says why a check could not start, as evidence and as its verdict.
pub(super) fn fail(context: &mut CheckContext<'_>, why: String) -> Verdict {
    context.evidence(&why);
    Verdict::fail(why)
}

/// serve as a check reaches it: its API and its process.
pub(super) struct Serve {
    /// Why there is no API is told by the first run that needs it.
    pub(super) api: Result<Api, String>,
    pub(super) procs: Procs,
    pub(super) process: ProcessId,
    /// What makes the run ids of this check its own.
    pub(super) stamp: u128,
}

impl Serve {
    pub(super) fn find() -> Result<Self, String> {
        let procs = Procs::default();
        let process = found_serve(procs.serve(Path::new(STATE)))?;
        let api = probe(Identity::Serve, "token", API_TOKEN_FILE)
            .and_then(|token| Api::new(SERVE_PORT, &token).map_err(|e| e.to_string()));
        Ok(Self {
            api,
            procs,
            process,
            stamp: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        })
    }

    /// Starts run `id` of workflow `name` and follows it to its end. `on_read` is called after
    /// every read of the run. The errors do not name the workflow, and nothing is printed.
    pub(super) fn run_to_end(
        &self,
        api: &Api,
        name: &str,
        id: &str,
        input: Option<&Value>,
        on_read: impl FnMut(),
    ) -> Result<RunView, String> {
        api.start_run(name, id, input).map_err(|e| e.to_string())?;
        // What cannot be told counts as alive: the hang guard ends a real hang.
        let alive = || !matches!(self.procs.is_alive(self.process), Ok(false));
        let run = api
            .wait_for_end(id, alive, on_read)
            .map_err(|e| e.to_string())?;
        Ok(RunView {
            state: run.state,
            error: run.body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            output: run.body["output"].clone(),
        })
    }
}

/// What checks 9, 10 and 11 run their workflows and record their items with.
pub(super) struct Runner<'a, 'c> {
    pub(super) context: &'a mut CheckContext<'c>,
    pub(super) items: Items,
    pub(super) serve: Serve,
    /// This program's path: the probe of the steps and of srt.
    pub(super) exe: String,
}

impl<'a, 'c> Runner<'a, 'c> {
    pub(super) fn find(context: &'a mut CheckContext<'c>) -> Result<Self, String> {
        let serve = Serve::find()?;
        let Ok(Ok(exe)) = std::env::current_exe().map(|exe| exe.into_os_string().into_string())
        else {
            return Err("this program's path cannot be told".into());
        };
        Ok(Self {
            context,
            items: Items::new(),
            serve,
            exe,
        })
    }

    pub(super) fn record(&mut self, findings: impl IntoIterator<Item = Finding>) {
        for (item, state, detail) in findings {
            let line = self.items.record(item, state, &detail);
            self.context.evidence(&line);
        }
    }

    /// The run id of workflow `name` in this check, and also the start of what the step makes.
    pub(super) fn id(&self, name: &str) -> String {
        super::run_id(name, self.serve.stamp)
    }

    /// Runs one workflow to its end. `on_read` is called after every read of the run.
    pub(super) fn workflow(
        &mut self,
        name: &str,
        input: &Value,
        on_read: impl FnMut(),
    ) -> Result<RunView, String> {
        let api = self.serve.api.as_ref().map_err(Clone::clone)?;
        let id = self.id(name);
        let view = self
            .serve
            .run_to_end(api, name, &id, Some(input), on_read)
            .map_err(|e| format!("{name}: {e}"))?;
        self.context.evidence(&format!(
            "  run {id}: {} {}",
            view.word(),
            short(&view.error)
        ));
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::secrets::Secrets;
    use crate::settings::{Bed, CheckSettings, Mode};

    /// What `body` prints with a runner that has `api` and no process to look at.
    fn printed(api: Result<Api, String>, body: impl FnOnce(&mut Runner<'_, '_>)) -> String {
        let settings = CheckSettings {
            bed: Bed::Container,
            mode: Mode::Claude,
            model: None,
            run_id: None,
            c7_g_workflow: "slow".into(),
            token_state: String::new(),
        };
        let secrets = Secrets::default();
        let mut out = Vec::new();
        let mut context = CheckContext::new(&settings, &secrets, &mut out);
        body(&mut Runner {
            context: &mut context,
            items: Items::new(),
            serve: Serve {
                api,
                procs: Procs::new("no-such-proc"),
                process: ProcessId { pid: 1, start: 0 },
                stamp: 1,
            },
            exe: "exe".into(),
        });
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_recorded_finding_is_evidence_and_an_item() {
        let said = printed(Err("no api".into()), |runner| {
            runner.record([judged("A", false, "why".into())]);
            let sentence = runner.items.verdict("all hold").sentence;
            assert_eq!(sentence, "failed items: A");
        });
        let line = Items::new().record("A", ItemState::Failed, "why");
        assert_eq!(said, format!("{line}\n"));
    }

    #[test]
    fn a_workflow_without_an_api_gives_its_error_and_prints_nothing() {
        let said = printed(Err("no api".into()), |runner| {
            let run = runner.workflow("c9-clone", &json!({}), || {});
            assert_eq!(run.err(), Some("no api".to_owned()));
        });
        assert_eq!(said, "");
    }

    #[test]
    fn a_workflow_that_cannot_start_is_named_in_its_error_and_prints_nothing() {
        // The name makes no run id, so the start is refused before any request.
        let api = Api::new(1, "t").unwrap();
        let said = printed(Ok(api), |runner| {
            let run = runner.workflow("bad name", &json!({}), || {});
            assert_eq!(run.err(), Some("bad name: not a run id".to_owned()));
        });
        assert_eq!(said, "");
    }

    /// curl itself, against a server made here that answers the start and one read of the run.
    #[cfg(unix)]
    #[test]
    fn a_run_that_ends_as_failed_is_evidence_and_is_returned() {
        use std::io::{BufRead as _, BufReader, ErrorKind, Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use workcell_testkit::claim_port;

        /// Set once curl is gone, also by a panic, so the server never waits for a client that
        /// will not come.
        struct Gone<'a>(&'a AtomicBool);

        impl Drop for Gone<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        const RUN: &str =
            r#"{"state":"failed","error":{"message":"why"},"output":{"stdout":"a\nb"}}"#;

        let claim = claim_port();
        let listener = TcpListener::bind(claim.addr()).unwrap();
        let port = claim.port();
        listener.set_nonblocking(true).unwrap();
        let flag = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let gone = Gone(&flag);
            let flag = &flag;
            // The listener ends with the server, so that curl is refused and does not wait.
            let server = scope.spawn(move || {
                ["202 Accepted", "200 OK"].map(|status| {
                    let stream = loop {
                        let last_look = flag.load(Ordering::SeqCst);
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(e) if e.kind() == ErrorKind::WouldBlock && !last_look => {
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                            Err(e) => panic!("no request came: {e}"),
                        }
                    };
                    stream.set_nonblocking(false).unwrap();
                    let mut reader = BufReader::new(stream);
                    let head: Vec<String> = reader
                        .by_ref()
                        .lines()
                        .map(Result::unwrap)
                        .take_while(|l| !l.is_empty())
                        .collect();
                    let length = head
                        .iter()
                        .filter_map(|l| l.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .map_or(0, |(_, value)| value.trim().parse().unwrap());
                    // Closing with unread data can reset the connection.
                    reader.read_exact(&mut vec![0; length]).unwrap();
                    // No length: the answer ends at the close, so the server closes first and
                    // TIME_WAIT stays off curl's ephemeral port.
                    write!(
                        reader.get_mut(),
                        "HTTP/1.1 {status}\r\nConnection: close\r\n\r\n{RUN}"
                    )
                    .unwrap();
                    head[0].clone()
                })
            });
            let api = Api::new(port, "t").unwrap();
            let mut view = None;
            let said = printed(Ok(api), |runner| {
                view = Some(runner.workflow("c9-clone", &json!({}), || {}));
            });
            drop(gone);
            assert_eq!(
                server.join().unwrap(),
                ["POST /v1/runs HTTP/1.1", "GET /v1/runs/c9-clone-1 HTTP/1.1"]
            );
            let view = view.unwrap().unwrap();
            assert_eq!(view.state, RunState::Failed);
            assert_eq!(view.error, "why");
            assert_eq!(view.stdout(), "a\nb");
            assert_eq!(said, "  run c9-clone-1: failed why\n");
        });
    }
}
