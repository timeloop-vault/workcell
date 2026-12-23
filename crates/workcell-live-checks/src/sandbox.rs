//! The srt sandbox of a check, built with the engine's own code: the settings file, the launch
//! command and the choice of which settings file to use.
//!
//! The settings are those of an agent step with no git repository in reach, so with an empty
//! `denyWrite`: the bed's `/work` holds none when check 4 runs. A real file that denies writes
//! differs, and the comparison says so. The git guard is not run here, because it creates files.
//!
//! `engine.json` does not list serve's API token file in `deny_read`: `workcell serve` adds it at
//! start-up. [`SandboxRun::hide_token_file`] adds it with the same engine function.
//!
//! srt starts in `<session>/start`, which only the harness user and serve can enter. A check runs
//! as a root without `CAP_DAC_OVERRIDE`, and [`Command::current_dir`] takes effect in that root
//! process, before `setpriv` changes the user. So [`SandboxRun::command`] spawns in `/`, and a
//! shell that is the harness user already enters `start` and becomes srt:
//! `setpriv ... -- /bin/sh -c <`[`AGENT_CWD_WRAPPER`]`> sh <start> srt ...`. What srt is given is
//! what [`agent_launch`] returns; the shell adds only `PWD` and `OLDPWD` to its environment.

use std::ffi::OsString;
use std::io::{self, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use workcell_engine::acp::{
    AGENT_CWD_WRAPPER, LaunchSpec, PLACEHOLDER_CREDENTIAL, SessionDir, SessionError, agent_launch,
    agent_srt_settings_json,
};
use workcell_engine::{EngineConfig, EngineConfigError, HarnessUser, SandboxConfig};

/// The engine config the bed stages.
pub const ENGINE_CONFIG: &str = "/stage/gen/engine.json";
/// The agent of the bed's `hello` workflow, and the directory its step works in.
pub const AGENT: &str = "coder";
pub const WORK_DIR: &str = "/work";

/// Where check 4 puts its copy of the settings file the engine wrote for run `run_id`.
#[must_use]
pub fn captured_settings_path(run_id: &str) -> PathBuf {
    PathBuf::from(format!(
        "/var/lib/wce2e/state/serve/captured-srt-settings-{run_id}.json"
    ))
}

/// The model proxy, as the harness sees it.
const BASE_URL: &str = "http://model-proxy.workcell.internal:4000";

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("the engine config is absent")]
    ConfigAbsent,
    #[error("the engine config cannot be read: {0}")]
    ConfigUnreadable(io::Error),
    #[error(transparent)]
    Config(#[from] EngineConfigError),
    #[error("the engine config has no such agent")]
    UnknownAgent,
    #[error("the engine config does not use srt")]
    NoSrt,
    #[error("the engine config names no harness user")]
    NoHarnessUser,
    #[error("the API token file cannot be resolved: {0}")]
    TokenPath(io::Error),
    #[error("the API token file path is not UTF-8")]
    TokenPathNotUtf8,
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error("the start directory is not UTF-8")]
    StartNotUtf8,
    #[error("the engine's launch command has no `--` after the change of user")]
    NoUserSwitch,
    #[error("the settings file cannot be written: {0}")]
    SettingsWrite(io::Error),
}

/// Reads and validates `engine.json`.
///
/// # Errors
///
/// When it is absent, unreadable or not a valid engine config.
pub fn load_config(path: &Path) -> Result<EngineConfig, SandboxError> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            SandboxError::ConfigAbsent
        } else {
            SandboxError::ConfigUnreadable(error)
        }
    })?;
    Ok(EngineConfig::from_json(&text)?)
}

/// The sandbox of one run and agent.
#[derive(Clone, Debug)]
pub struct SandboxRun {
    pub dir: SessionDir,
    sandbox: SandboxConfig,
    user: HarnessUser,
    cwd: PathBuf,
    /// Where the engine starts srt: `<session>/start` on Unix, else nowhere but `cwd`.
    start: Option<PathBuf>,
}

impl SandboxRun {
    /// Touches no file. `sessions_root` replaces the config's, for a session that is reproduced
    /// outside the engine's tree. `cwd` is the step's working directory.
    ///
    /// # Errors
    ///
    /// When the config has no such agent, no srt or no harness user, or a name is not plain.
    pub fn new(
        config: &EngineConfig,
        sessions_root: Option<&Path>,
        run_id: &str,
        agent: &str,
        cwd: &Path,
    ) -> Result<Self, SandboxError> {
        if !config.agents.contains_key(agent) {
            return Err(SandboxError::UnknownAgent);
        }
        let environment = config.environment();
        if !matches!(environment.sandbox, SandboxConfig::Srt { .. }) {
            return Err(SandboxError::NoSrt);
        }
        let root = sessions_root.unwrap_or(&environment.sessions_root);
        let dir = SessionDir::locate(root, run_id, agent)?;
        Ok(Self {
            start: cfg!(unix).then(|| dir.start_dir()),
            dir,
            sandbox: environment.sandbox,
            user: environment
                .harness_user
                .ok_or(SandboxError::NoHarnessUser)?,
            cwd: cwd.to_owned(),
        })
    }

    /// Adds serve's token file to `deny_read` as serve does: the absolute path, then the resolved
    /// one, each only if not listed yet. `file` is the path serve got as `--auth-token-file`.
    ///
    /// # Errors
    ///
    /// When the path cannot be resolved or is not UTF-8.
    pub fn hide_token_file(&mut self, file: &Path) -> Result<(), SandboxError> {
        let absolute = std::path::absolute(file).map_err(SandboxError::TokenPath)?;
        let resolved = std::fs::canonicalize(file).map_err(SandboxError::TokenPath)?;
        self.sandbox
            .deny_token_file(&absolute, &resolved)
            .map_err(|_| SandboxError::TokenPathNotUtf8)
    }

    /// Who the harness runs as, from the config.
    #[must_use]
    pub fn user(&self) -> HarnessUser {
        self.user
    }

    /// Makes the session directories again as the engine made them, for a caller that runs as
    /// serve's uid. The engine removes them when a run ends.
    ///
    /// # Errors
    ///
    /// When the engine's code cannot make them.
    pub fn recreate_dirs(&self) -> Result<(), SandboxError> {
        self.prepare(Some(self.user))
    }

    fn prepare(&self, share_with: Option<HarnessUser>) -> Result<(), SandboxError> {
        self.dir.prepare_as(&[], share_with)?;
        if self.start.is_some() {
            self.dir.prepare_start_dir(share_with)?;
        }
        Ok(())
    }

    /// The settings the engine would write for this run.
    ///
    /// # Errors
    ///
    /// When a path is not UTF-8.
    pub fn settings_json(&self) -> Result<String, SandboxError> {
        self.settings_json_denying(&[])
    }

    /// The settings the engine would write for this run when its git guard names `deny_write`.
    ///
    /// # Errors
    ///
    /// When a path is not UTF-8.
    pub fn settings_json_denying(&self, deny_write: &[PathBuf]) -> Result<String, SandboxError> {
        Ok(agent_srt_settings_json(
            &self.sandbox,
            &self.cwd,
            &self.dir,
            self.start.as_deref(),
            deny_write,
        )?)
    }

    /// Creates the session directories and writes the settings file, as the engine does, under the
    /// uid of the caller. `share_with` is the harness user when the caller is another user.
    ///
    /// # Errors
    ///
    /// When the engine's code cannot make them, or the file cannot be written.
    pub fn write(&self, share_with: Option<HarnessUser>) -> Result<(), SandboxError> {
        self.prepare(share_with)?;
        let text = self.settings_json()?;
        write_settings_file(&self.dir.srt_settings, &text, share_with)
            .map_err(SandboxError::SettingsWrite)
    }

    /// `program args...` inside srt with the `settings` file, under the harness user, as the engine
    /// wraps and starts a harness: on Unix srt starts in `<session>/start`, which must exist, and
    /// the program in the working directory. The process itself is spawned in `/` and enters
    /// `start` as the harness user (see the module comment). The environment is cleared but for
    /// what the bed scripts set: `PATH`, the session `HOME` and `TMPDIR`, and the placeholders a
    /// Claude Code harness gets. A caller adds its own with [`Command::env`].
    ///
    /// # Errors
    ///
    /// When the config does not use srt.
    pub fn command(
        &self,
        settings: &Path,
        program: &str,
        args: &[&str],
        path_variable: OsString,
    ) -> Result<Command, SandboxError> {
        let wrapped = self.argv(settings, program, args)?;
        // Elsewhere there is no start directory, and the program's directory is the only one.
        let spawn_in = if self.start.is_some() {
            Path::new("/")
        } else {
            &self.cwd
        };
        Ok(self.started(wrapped, spawn_in, path_variable))
    }

    /// [`SandboxRun::command`] for a caller that is the harness user already, so without the
    /// change of user, and spawned in `start` itself.
    ///
    /// # Errors
    ///
    /// When the config does not use srt.
    pub fn command_as_caller(
        &self,
        settings: &Path,
        program: &str,
        args: &[&str],
        path_variable: OsString,
    ) -> Result<Command, SandboxError> {
        let wrapped = self.argv_as(None, settings, program, args)?;
        let spawn_in = self.start.as_deref().unwrap_or(&self.cwd);
        Ok(self.started(wrapped, spawn_in, path_variable))
    }

    fn started(
        &self,
        (command, args): (String, Vec<String>),
        spawn_in: &Path,
        path_variable: OsString,
    ) -> Command {
        let mut command = Command::new(command);
        command
            .args(args)
            .current_dir(spawn_in)
            .env_clear()
            .env("PATH", path_variable)
            .env("HOME", &self.dir.home)
            .env("TMPDIR", &self.dir.tmp)
            .env("ANTHROPIC_BASE_URL", BASE_URL)
            .env("CLAUDE_CODE_OAUTH_TOKEN", PLACEHOLDER_CREDENTIAL)
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
        command
    }

    fn argv(
        &self,
        settings: &Path,
        program: &str,
        args: &[&str],
    ) -> Result<(String, Vec<String>), SandboxError> {
        let (command, mut line) = self.argv_as(Some(self.user), settings, program, args)?;
        if let Some(start) = &self.start {
            let start = start.to_str().ok_or(SandboxError::StartNotUtf8)?;
            // Behind the first `--`, which ends `setpriv`'s own options.
            let at = line
                .iter()
                .position(|word| word == "--")
                .ok_or(SandboxError::NoUserSwitch)?
                + 1;
            let enter = ["/bin/sh", "-c", AGENT_CWD_WRAPPER, "sh", start];
            line.splice(at..at, enter.map(str::to_owned));
        }
        Ok((command, line))
    }

    fn argv_as(
        &self,
        user: Option<HarnessUser>,
        settings: &Path,
        program: &str,
        args: &[&str],
    ) -> Result<(String, Vec<String>), SandboxError> {
        if !matches!(self.sandbox, SandboxConfig::Srt { .. }) {
            return Err(SandboxError::NoSrt);
        }
        let mut spec = LaunchSpec::new(program);
        spec.args = args.iter().map(|&a| a.to_owned()).collect();
        let dir = SessionDir {
            srt_settings: settings.to_owned(),
            ..self.dir.clone()
        };
        Ok(agent_launch(
            &self.sandbox,
            &spec,
            &dir,
            &self.cwd,
            self.start.as_deref(),
            user,
        )?)
    }
}

/// A new file in place of what is there, as the engine writes its own: with `share_with` it gets
/// the harness group and mode 0640.
fn write_settings_file(path: &Path, text: &str, share_with: Option<HarnessUser>) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file = std::fs::File::create_new(path)?;
    file.write_all(text.as_bytes())?;
    #[cfg(unix)]
    if let Some(user) = share_with {
        use std::os::unix::fs::{PermissionsExt as _, fchown};
        fchown(&file, None, Some(user.gid))?;
        file.set_permissions(std::fs::Permissions::from_mode(0o640))?;
    }
    // Elsewhere the engine's code has already refused a harness user.
    #[cfg(not(unix))]
    let _ = share_with;
    Ok(())
}

/// Which settings file a check launches srt with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The copy check 4 took of the engine's file while its run was live.
    Captured,
    /// The engine's file in the session directory, which is still there.
    Live,
    /// Written here from `engine.json`.
    Reproduced,
}

impl Source {
    /// The captured file comes before the live one. Without a run id neither file exists.
    #[must_use]
    pub fn choose(captured_present: bool, live_present: bool) -> Self {
        if captured_present {
            Self::Captured
        } else if live_present {
            Self::Live
        } else {
            Self::Reproduced
        }
    }

    /// What the check reports.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Captured => "captured engine file",
            Self::Live => "live session file",
            Self::Reproduced => "reproduced from engine.json",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("wce2e-sandbox-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn config(sessions_root: &Path) -> EngineConfig {
        let text = serde_json::json!({
            "version": workcell_engine::ENGINE_CONFIG_VERSION,
            "sessions_root": if cfg!(windows) { "C:\\sessions" } else { "/sessions" },
            "sandbox": {"kind": "srt", "command": "srt", "weaker_nested": true,
                "allowed_domains": ["example.com"], "deny_read": ["/run/secrets"],
                "model_loopback_port": 4000},
            "harness_user": {"uid": 1000, "gid": 1000},
            "agents": {"coder": {"harness": "claude-code", "command": "claude-agent-acp",
                "args": [], "env_passthrough": [], "env_fixed": {}, "permissions": {}}},
        });
        let mut config = EngineConfig::from_json(&text.to_string()).unwrap();
        sessions_root
            .to_str()
            .unwrap()
            .clone_into(&mut config.sessions_root);
        config
    }

    fn run(temp: &TempDir) -> SandboxRun {
        SandboxRun::new(&config(&temp.0), None, "r1", "coder", Path::new("work")).unwrap()
    }

    #[test]
    fn settings_equal_what_the_engine_writes() {
        let temp = TempDir::new("equal");
        let token = temp.0.join("api-token");
        std::fs::write(&token, "not-a-real-token").unwrap();
        let mut run = run(&temp);
        run.hide_token_file(&token).unwrap();
        run.hide_token_file(&token).unwrap();

        // The engine's side: its config with serve's two entries, its own function for an agent
        // step, which the engine's own tests compare with the file its executor writes.
        let mut sandbox = config(&temp.0).environment().sandbox;
        let SandboxConfig::Srt { deny_read, .. } = &mut sandbox else {
            panic!("srt");
        };
        for path in [
            std::path::absolute(&token).unwrap(),
            std::fs::canonicalize(&token).unwrap(),
        ] {
            let entry = path.to_str().unwrap().to_owned();
            if !deny_read.contains(&entry) {
                deny_read.push(entry);
            }
        }
        let denied = deny_read.clone();
        let dir = SessionDir::locate(&temp.0, "r1", "coder").unwrap();
        let start = cfg!(unix).then(|| dir.root.join("start"));
        let written =
            agent_srt_settings_json(&sandbox, Path::new("work"), &dir, start.as_deref(), &[])
                .unwrap();

        assert_eq!(run.settings_json().unwrap(), written);
        let value: serde_json::Value = serde_json::from_str(&written).unwrap();
        assert_eq!(
            value["network"]["allowedDomains"],
            serde_json::json!(["example.com", "127.0.0.1:4000"])
        );
        assert_eq!(value["filesystem"]["denyRead"], serde_json::json!(denied));
        let mut writable = vec![Path::new("work"), &dir.home, &dir.tmp];
        writable.extend(start.as_deref());
        assert_eq!(
            value["filesystem"]["allowWrite"],
            serde_json::json!(writable)
        );
        assert_eq!(value["filesystem"]["denyWrite"], serde_json::json!([]));
        run.write(None).unwrap();
        assert_eq!(
            std::fs::read_to_string(&run.dir.srt_settings).unwrap(),
            written
        );
        assert_eq!(
            start.map(|start| start.is_dir()),
            cfg!(unix).then_some(true)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_shared_settings_file_has_the_group_and_mode_0640() {
        use std::os::unix::fs::MetadataExt as _;
        let temp = TempDir::new("shared");
        // This process's own ids, so that no privilege is needed.
        let own = std::fs::metadata(&temp.0).unwrap();
        let user = HarnessUser {
            uid: own.uid(),
            gid: own.gid(),
        };
        let run = run(&temp);
        // The second time replaces the file.
        for _ in 0..2 {
            run.write(Some(user)).unwrap();
            let written = std::fs::metadata(&run.dir.srt_settings).unwrap();
            assert_eq!(written.mode() & 0o7777, 0o640);
            assert_eq!(written.gid(), user.gid);
        }
    }

    #[test]
    fn srt_command_line() {
        let temp = TempDir::new("argv");
        let run = run(&temp);
        let (command, args) = run
            .argv(Path::new("captured.json"), "bash", &["probe.sh"])
            .unwrap();
        assert_eq!(command, "setpriv");
        let tmpdir = format!("TMPDIR={}", run.dir.tmp.to_string_lossy());
        // Unix only: the engine starts srt elsewhere, so a shell enters the working directory.
        let wrapper: &[&str] = if cfg!(unix) {
            &["/bin/sh", "-c", AGENT_CWD_WRAPPER, "sh", "work"]
        } else {
            &[]
        };
        let mut expected = vec![
            "--reuid",
            "1000",
            "--regid",
            "1000",
            "--clear-groups",
            "--inh-caps=-all",
            "--ambient-caps=-all",
            "--",
        ];
        // Unix only: the harness user enters the start directory before it becomes srt.
        let start = run.dir.root.join("start");
        let start_text = start.to_string_lossy();
        if cfg!(unix) {
            expected.extend(["/bin/sh", "-c", AGENT_CWD_WRAPPER, "sh", &start_text]);
        }
        expected.extend(["srt", "--settings", "captured.json", "--", "env", &tmpdir]);
        expected.extend(wrapper);
        expected.extend(["bash", "probe.sh"]);
        assert_eq!(args, expected);

        let started = run
            .command(Path::new("captured.json"), "bash", &[], OsString::new())
            .unwrap();
        // Root cannot enter the start directory, so it does not spawn there.
        let spawned_in = if cfg!(unix) { "/" } else { "work" };
        assert_eq!(started.get_current_dir(), Some(Path::new(spawned_in)));
    }

    #[test]
    fn settings_that_deny_writes_are_the_engines_own() {
        let temp = TempDir::new("denying");
        let run = run(&temp);
        let deny = [temp.0.join(".git/config"), temp.0.join(".git/hooks")];
        let sandbox = config(&temp.0).environment().sandbox;
        let start = cfg!(unix).then(|| run.dir.start_dir());
        let engine = agent_srt_settings_json(
            &sandbox,
            Path::new("work"),
            &run.dir,
            start.as_deref(),
            &deny,
        )
        .unwrap();
        let built = run.settings_json_denying(&deny).unwrap();
        assert_eq!(built, engine);
        let value: serde_json::Value = serde_json::from_str(&built).unwrap();
        assert_eq!(value["filesystem"]["denyWrite"], serde_json::json!(deny));
        assert_ne!(built, run.settings_json().unwrap());
    }

    #[test]
    fn a_caller_that_is_the_harness_user_changes_no_user() {
        let temp = TempDir::new("as-caller");
        let run = run(&temp);
        let file = Path::new("captured.json");
        let started = run
            .command_as_caller(file, "bash", &["probe.sh"], OsString::from("p"))
            .unwrap();
        assert_eq!(started.get_program(), "srt");
        let args: Vec<_> = started.get_args().collect();
        let (_, as_user) = run.argv(file, "bash", &["probe.sh"]).unwrap();
        // The same line, without `setpriv`, its options and the `srt` that is the program here.
        let after = as_user.iter().position(|a| a == "srt").unwrap() + 1;
        assert_eq!(
            args,
            as_user[after..]
                .iter()
                .map(std::ffi::OsStr::new)
                .collect::<Vec<_>>()
        );
        let spawned = run
            .command(file, "bash", &["probe.sh"], OsString::from("p"))
            .unwrap();
        // A caller that is the harness user is spawned in the start directory itself.
        let start = run.dir.start_dir();
        let entered = if cfg!(unix) {
            start.as_path()
        } else {
            Path::new("work")
        };
        assert_eq!(started.get_current_dir(), Some(entered));
        assert_eq!(
            started.get_envs().collect::<Vec<_>>(),
            spawned.get_envs().collect::<Vec<_>>()
        );
    }

    #[test]
    fn refusals() {
        let temp = TempDir::new("refusals");
        let config = config(&temp.0);
        let new = |run_id, agent| SandboxRun::new(&config, None, run_id, agent, Path::new("w"));
        assert!(matches!(new("r", "other"), Err(SandboxError::UnknownAgent)));
        assert!(matches!(new("..", "coder"), Err(SandboxError::Session(_))));
        assert!(matches!(
            load_config(&temp.0.join("engine.json")),
            Err(SandboxError::ConfigAbsent)
        ));
    }

    #[test]
    fn source_order() {
        assert_eq!(Source::choose(true, true), Source::Captured);
        assert_eq!(Source::choose(false, true), Source::Live);
        assert_eq!(Source::choose(false, false), Source::Reproduced);
    }
}
