//! The command lines that start a harness: the srt wrapping and the privilege drop.

use std::path::Path;

use crate::config::{HarnessUser, SandboxConfig};
use crate::launch::error::{SessionError, utf8};
use crate::launch::session::SessionDir;
use crate::launch::spec::LaunchSpec;

/// The command and arguments to start the harness. With srt:
/// `<srt> --settings <settings> -- env TMPDIR=<tmp> <command> <args...>` (srt sets its own
/// `TMPDIR`, so the wrapped command sets ours again). Without a sandbox: the harness command and
/// arguments unchanged. A path that is not valid UTF-8 is written lossily here;
/// [`agent_srt_settings_json`] and [`owned_env`] refuse such paths first.
///
/// [`agent_srt_settings_json`]: crate::launch::srt::agent_srt_settings_json
/// [`owned_env`]: crate::acp::owned_env
#[must_use]
pub fn wrap_command(
    sandbox: &SandboxConfig,
    spec: &LaunchSpec,
    dir: &SessionDir,
) -> (String, Vec<String>) {
    match sandbox {
        SandboxConfig::None {} => (spec.command.clone(), spec.args.clone()),
        SandboxConfig::Srt { command, .. } => {
            let mut args = vec![
                "--settings".to_owned(),
                dir.srt_settings.to_string_lossy().into_owned(),
                "--".to_owned(),
                "env".to_owned(),
                format!("TMPDIR={}", dir.tmp.to_string_lossy()),
                spec.command.clone(),
            ];
            args.extend(spec.args.iter().cloned());
            (command.clone(), args)
        }
    }
}

/// The script of the shell that changes into an agent step's working directory and then becomes
/// the harness; `$1` is the directory and the rest is the command. It is run as
/// `/bin/sh -c <script> sh <directory> <command> <args...>`, so a harness's own argv starts two
/// arguments after the script (`sh`, then the directory). Unlike the wrapper of command steps it
/// writes no start marker: the harness speaks ACP on its stdio, and nothing may be written before
/// it.
pub const AGENT_CWD_WRAPPER: &str = "cd -P -- \"$1\" || exit 125; shift; exec \"$@\"";

/// `spec` started through [`AGENT_CWD_WRAPPER`] in `cwd`, for a harness whose sandbox is started
/// somewhere else: `/bin/sh -c <script> sh <cwd> <command> <args...>`.
fn in_directory(spec: &LaunchSpec, cwd: &Path) -> Result<LaunchSpec, SessionError> {
    let mut args = vec![
        "-c".to_owned(),
        AGENT_CWD_WRAPPER.to_owned(),
        "sh".to_owned(),
        utf8(cwd)?.to_owned(),
        spec.command.clone(),
    ];
    args.extend(spec.args.iter().cloned());
    Ok(LaunchSpec {
        command: "/bin/sh".to_owned(),
        args,
        ..spec.clone()
    })
}

/// The complete program and arguments of an agent step: exactly what the executor itself spawns
/// (docs/adr/0037-per-step-sandbox-profiles-and-git-protection.md, D4). From the inside out:
///
/// 1. With a `start` directory, the harness is entered in `cwd` through [`AGENT_CWD_WRAPPER`],
///    because the caller spawns the command in `start`. Only whether `start` is given matters
///    here; its path is not part of the command.
/// 2. [`wrap_command`].
/// 3. With a `user`, the `setpriv` prefix that runs all of it as that user.
///
/// # Errors
///
/// [`SessionError::NonUtf8Path`] when `start` is given and `cwd` is not valid UTF-8.
pub fn agent_launch(
    sandbox: &SandboxConfig,
    spec: &LaunchSpec,
    dir: &SessionDir,
    cwd: &Path,
    start: Option<&Path>,
    user: Option<HarnessUser>,
) -> Result<(String, Vec<String>), SessionError> {
    let (command, args) = match start {
        Some(_) => wrap_command(sandbox, &in_directory(spec, cwd)?, dir),
        None => wrap_command(sandbox, spec, dir),
    };
    Ok(match user {
        Some(user) => harness_user_command(user, &command, &args),
        None => (command, args),
    })
}

/// The program and arguments that run `program args...` as `user` with no supplementary groups
/// and no capabilities: `setpriv --reuid U --regid G --clear-groups --inh-caps=-all
/// --ambient-caps=-all -- <program> <args...>`. `setpriv` is found through `PATH`. The caller
/// must hold `CAP_SETUID` and `CAP_SETGID`.
///
/// This is the product's one privilege drop: harnesses, command steps and the gateway of
/// `workcell serve` all use it.
#[must_use]
pub fn harness_user_command(
    user: HarnessUser,
    program: &str,
    args: &[String],
) -> (String, Vec<String>) {
    let mut out = vec![
        "--reuid".to_owned(),
        user.uid.to_string(),
        "--regid".to_owned(),
        user.gid.to_string(),
        "--clear-groups".to_owned(),
        "--inh-caps=-all".to_owned(),
        "--ambient-caps=-all".to_owned(),
        "--".to_owned(),
        program.to_owned(),
    ];
    out.extend(args.iter().cloned());
    ("setpriv".to_owned(), out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::testing::{USER, drop_flags, srt};

    #[test]
    fn wrap_command_for_both_sandbox_kinds() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp").args(["--a", "b"]);
        let (command, args) = wrap_command(&SandboxConfig::None {}, &spec, &dir);
        assert_eq!(command, "claude-agent-acp");
        assert_eq!(args, ["--a", "b"]);
        let (command, args) = wrap_command(&srt(&[], &[]), &spec, &dir);
        assert_eq!(command, "srt");
        assert_eq!(
            args,
            [
                "--settings".to_owned(),
                dir.srt_settings.to_str().unwrap().to_owned(),
                "--".to_owned(),
                "env".to_owned(),
                format!("TMPDIR={}", dir.tmp.to_str().unwrap()),
                "claude-agent-acp".to_owned(),
                "--a".to_owned(),
                "b".to_owned(),
            ]
        );
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn agent_launch_without_a_start_directory_is_the_wrapped_command() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp").args(["--a", "b"]);
        let cwd = Path::new("work");
        let none = SandboxConfig::None {};
        let (command, args) = agent_launch(&none, &spec, &dir, cwd, None, None).unwrap();
        assert_eq!(command, "claude-agent-acp");
        assert_eq!(args, ["--a", "b"]);
        let (command, args) = agent_launch(&srt(&[], &[]), &spec, &dir, cwd, None, None).unwrap();
        assert_eq!(command, "srt");
        assert_eq!(
            args,
            [
                "--settings",
                dir.srt_settings.to_str().unwrap(),
                "--",
                "env",
                &format!("TMPDIR={}", dir.tmp.to_str().unwrap()),
                "claude-agent-acp",
                "--a",
                "b",
            ]
        );
        assert!(!args.iter().any(|arg| arg == AGENT_CWD_WRAPPER));
    }

    #[test]
    fn agent_launch_with_a_start_directory_enters_the_working_directory_first() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp").args(["--a", "b"]);
        let cwd = Path::new("work");
        let start = Some(Path::new("start-directory"));
        let (command, args) = agent_launch(&srt(&[], &[]), &spec, &dir, cwd, start, None).unwrap();
        assert_eq!(command, "srt");
        assert_eq!(
            args,
            [
                "--settings",
                dir.srt_settings.to_str().unwrap(),
                "--",
                "env",
                &format!("TMPDIR={}", dir.tmp.to_str().unwrap()),
                "/bin/sh",
                "-c",
                AGENT_CWD_WRAPPER,
                "sh",
                "work",
                "claude-agent-acp",
                "--a",
                "b",
            ]
        );
        let script = args
            .iter()
            .position(|arg| arg == AGENT_CWD_WRAPPER)
            .unwrap();
        assert_eq!(args[script + 3..], ["claude-agent-acp", "--a", "b"]);
        // The start directory is where the caller spawns; it is not in the command.
        assert!(!args.iter().any(|arg| arg.contains("start-directory")));
        // Without a sandbox the start directory still means the wrapper.
        let none = SandboxConfig::None {};
        let (command, args) = agent_launch(&none, &spec, &dir, cwd, start, None).unwrap();
        assert_eq!(command, "/bin/sh");
        assert_eq!(
            args,
            strings(&[
                "-c",
                AGENT_CWD_WRAPPER,
                "sh",
                "work",
                "claude-agent-acp",
                "--a",
                "b"
            ])
        );
    }

    #[test]
    fn agent_launch_with_a_user_puts_setpriv_first() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp").args(["--a", "b"]);
        let cwd = Path::new("work");
        for sandbox in [SandboxConfig::None {}, srt(&[], &[])] {
            for start in [None, Some(Path::new("start-directory"))] {
                let (inner, inner_args) =
                    agent_launch(&sandbox, &spec, &dir, cwd, start, None).unwrap();
                let (command, args) =
                    agent_launch(&sandbox, &spec, &dir, cwd, start, Some(USER)).unwrap();
                assert_eq!(command, "setpriv");
                let mut want = drop_flags();
                want.push(inner);
                want.extend(inner_args);
                assert_eq!(args, want, "{} {start:?}", sandbox.kind_name());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn agent_launch_refuses_a_working_directory_that_is_not_utf8_only_when_it_is_an_argument() {
        use std::os::unix::ffi::OsStrExt;
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp");
        let cwd = Path::new(std::ffi::OsStr::from_bytes(b"/work/\xff"));
        let none = SandboxConfig::None {};
        assert!(matches!(
            agent_launch(&none, &spec, &dir, cwd, Some(Path::new("start")), None),
            Err(SessionError::NonUtf8Path { .. })
        ));
        assert!(agent_launch(&none, &spec, &dir, cwd, None, None).is_ok());
    }

    #[test]
    fn harness_user_command_has_the_exact_argv() {
        let extra = ["--a".to_owned(), "b c".to_owned()];
        let (program, argv) = harness_user_command(USER, "prog", &extra);
        assert_eq!(program, "setpriv");
        let mut want = drop_flags();
        want.extend(["prog", "--a", "b c"].map(str::to_owned));
        assert_eq!(argv, want);
        let (_, argv) = harness_user_command(USER, "prog", &[]);
        assert_eq!(argv.last().map(String::as_str), Some("prog"));
        assert_eq!(argv.len(), drop_flags().len() + 1);
    }

    #[test]
    fn the_planned_launch_command_wraps_the_inner_command_after_the_double_dash() {
        // The executor composes these two calls in `AcpExecutor::run`; the plan itself is only
        // built inside `run`, so this is the reachable level without spawning.
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let spec = LaunchSpec::new("claude-agent-acp").args(["--a", "b"]);
        for sandbox in [SandboxConfig::None {}, srt(&["example.com"], &[])] {
            let (inner, inner_args) = wrap_command(&sandbox, &spec, &dir);
            let (command, args) = harness_user_command(USER, &inner, &inner_args);
            assert_eq!(command, "setpriv", "{}", sandbox.kind_name());
            let split = args.iter().position(|a| a == "--").unwrap();
            assert_eq!(args[..=split], drop_flags()[..], "{}", sandbox.kind_name());
            assert_eq!(args[split + 1], inner);
            assert_eq!(args[split + 2..], inner_args[..]);
        }
        // Without a user the command is the wrapped one, unchanged.
        let (command, args) = wrap_command(&SandboxConfig::None {}, &spec, &dir);
        assert_eq!(
            (command.as_str(), args.as_slice()),
            ("claude-agent-acp", &["--a".to_owned(), "b".to_owned()][..])
        );
    }
}
