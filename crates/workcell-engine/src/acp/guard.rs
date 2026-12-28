//! Running the `.git` guard before an agent step under srt (docs/adr/0037, D4): in-process when
//! the harness has the engine's uid, and otherwise in a helper process that runs as the harness
//! uid, outside srt.

use std::path::Path;

use async_process::{Command, Stdio};
use futures_lite::{AsyncRead, AsyncReadExt};

use super::error::AcpError;
use crate::config::HarnessUser;
use crate::launch::command::harness_user_command;
use crate::launch::error::SessionError;
use crate::launch::git_guard::{
    self, GuardPlan, GuardReply, HELPER_REFUSED_EXIT, HELPER_SUBCOMMAND,
};

/// The most that is read from each of the helper's output streams. More is a helper failure.
const OUTPUT_LIMIT_BYTES: usize = 1024 * 1024;

/// How much of the helper's stderr an error carries: the first bytes.
const ERROR_STDERR_BYTES: usize = 2000;

/// The plan for a step in `cwd`. With a `user`, `helper` (the `workcell` binary) is run as that
/// user with `start` as its current directory. Its environment is `path` as `PATH` and nothing
/// else: `path` is the `PATH` of the step, so that `setpriv` is found as the step's launch finds
/// it. There is no time limit.
/// Without one, the guard runs on a blocking thread, which is not cancelled when this future is
/// dropped.
///
/// # Errors
///
/// [`AcpError::GitGuard`] when the guard refuses the step, [`AcpError::GitGuardHelperMissing`]
/// with a user and no helper, [`AcpError::GitGuardHelper`] when the helper does not answer as
/// agreed, [`AcpError::GitGuardTask`] when the in-process guard did not finish.
pub(super) async fn plan(
    user: Option<HarnessUser>,
    helper: Option<&Path>,
    workspace: Option<&Path>,
    cwd: &Path,
    start: &Path,
    path: Option<&str>,
) -> Result<GuardPlan, AcpError> {
    // Without another uid the engine owns the repository itself.
    let Some(user) = user else {
        // The scan walks the workspace: keep it off the async worker.
        let workspace = workspace.map(Path::to_path_buf);
        let cwd = cwd.to_path_buf();
        return tokio::task::spawn_blocking(move || git_guard::prepare(workspace.as_deref(), &cwd))
            .await
            .map_err(AcpError::GitGuardTask)?
            .map_err(AcpError::GitGuard);
    };
    let helper = helper.ok_or(AcpError::GitGuardHelperMissing)?;
    let mut helper_args = vec![HELPER_SUBCOMMAND.to_owned(), "--cwd".to_owned(), utf8(cwd)?];
    if let Some(workspace) = workspace {
        helper_args.extend(["--workspace".to_owned(), utf8(workspace)?]);
    }
    let (program, args) = harness_user_command(user, &utf8(helper)?, &helper_args);
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .envs(path.map(|path| ("PATH", path)))
        .current_dir(start)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| failure(format!("cannot start it: {e}"), &[]))?;
    let (stdout, stderr) = tokio::join!(
        read_capped(child.stdout.take()),
        read_capped(child.stderr.take())
    );
    let status = child
        .status()
        .await
        .map_err(|e| failure(format!("its exit status is unknown: {e}"), &[]))?;
    let stderr = stderr.map_err(|reason| failure(format!("stderr: {reason} ({status})"), &[]))?;
    let stdout =
        stdout.map_err(|reason| failure(format!("stdout: {reason} ({status})"), &stderr))?;
    let reply = serde_json::from_slice::<GuardReply>(&stdout);
    match (status.code(), reply) {
        (Some(0), Ok(GuardReply::Plan(plan))) => Ok(plan),
        (Some(code), Ok(GuardReply::Error(error))) if code == i32::from(HELPER_REFUSED_EXIT) => {
            Err(AcpError::GitGuard(error))
        }
        (_, Ok(_)) => Err(failure(
            format!("its answer does not match its exit status ({status})"),
            &stderr,
        )),
        (_, Err(e)) => Err(failure(
            format!("its answer is unreadable: {e} ({status})"),
            &stderr,
        )),
    }
}

fn utf8(path: &Path) -> Result<String, AcpError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        AcpError::Session(SessionError::NonUtf8Path {
            path: path.to_path_buf(),
        })
    })
}

fn failure(reason: String, stderr: &[u8]) -> AcpError {
    let head = &stderr[..stderr.len().min(ERROR_STDERR_BYTES)];
    AcpError::GitGuardHelper {
        reason,
        stderr: String::from_utf8_lossy(head).into_owned(),
    }
}

/// Read a stream to its end, up to [`OUTPUT_LIMIT_BYTES`]. The pipe is closed on return, so a
/// helper that writes more does not stay blocked on it.
async fn read_capped(pipe: Option<impl AsyncRead + Unpin>) -> Result<Vec<u8>, String> {
    let Some(pipe) = pipe else {
        return Err("the pipe is missing".to_owned());
    };
    let mut bytes = Vec::new();
    // One byte over the limit tells a full stream from one that is too long.
    pipe.take(OUTPUT_LIMIT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| format!("cannot be read: {e}"))?;
    if bytes.len() > OUTPUT_LIMIT_BYTES {
        return Err(format!("more than {OUTPUT_LIMIT_BYTES} bytes"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_helper_stream_is_read_up_to_the_limit_and_no_further() {
        let most = vec![b'x'; OUTPUT_LIMIT_BYTES];
        assert_eq!(read_capped(Some(most.as_slice())).await, Ok(most.clone()));
        let more = vec![b'x'; OUTPUT_LIMIT_BYTES + 1];
        let reason = read_capped(Some(more.as_slice())).await.unwrap_err();
        assert!(reason.starts_with("more than"), "{reason}");
        assert!(read_capped(None::<&[u8]>).await.is_err());
    }

    #[test]
    fn a_helper_failure_carries_the_first_bytes_of_stderr() {
        let mut stderr = vec![b'a'; ERROR_STDERR_BYTES];
        stderr.extend_from_slice(b"tail");
        let error = failure("why".to_owned(), &stderr);
        assert!(
            matches!(
                &error,
                AcpError::GitGuardHelper { reason, stderr }
                    if reason == "why" && *stderr == "a".repeat(ERROR_STDERR_BYTES)
            ),
            "{error:?}"
        );
    }
}
