//! Check 2: the token or API key is not readable or findable inside the sandbox.
//!
//! The check runs as root. It plants what the searches must find, starts the probe ([`probe`])
//! inside srt as the engine starts a harness, and again outside as the controls, then judges what
//! they printed ([`judge`]).

use std::io::{self, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use workcell_engine::acp::{SessionDir, SessionFile};

use super::{API_TOKEN_FILE, CheckContext};
use crate::identity::Identity;
use crate::remove::{describe, remove_tree};
use crate::sandbox::{
    AGENT, ENGINE_CONFIG, SandboxRun, Source, WORK_DIR, captured_settings_path, load_config,
};
use crate::settings::Mode;
use crate::verdict::Verdict;

mod judge;
mod probe;
mod search;

use judge::{Gathered, Ran, Settings, judge};

/// The hidden subcommand this check starts itself with.
pub(crate) const HELPER: &str = "c2-helper";

const NO_HOME: &str = "/nonexistent";

/// `c2-helper <verb> ...`: the probe, and what must be done under another uid. Returns the exit
/// code.
pub(crate) fn helper(args: &[String]) -> u8 {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args[..] {
        ["probe", label, marker, canary, source] => probe::run(label, marker, canary, source),
        ["hold", _] => probe::hold().map_err(|e| e.to_string()),
        ["file", path, text] => write_file(Path::new(path), text).map_err(|e| e.to_string()),
        ["remove-file", path] => std::fs::remove_file(path).map_err(|e| e.to_string()),
        ["canary-run", name] => plant_run(name),
        ["remove-run", root, name] => {
            remove_named(&Path::new(root).join(name), CANARY_PREFIX).map_err(|e| e.to_string())
        }
        ["remove-session", root] => {
            remove_named(Path::new(root), SESSION_PREFIX).map_err(|e| e.to_string())
        }
        ["recreate", run_id] => {
            bed_sandbox(None, run_id).and_then(|s| s.recreate_dirs().map_err(|e| e.to_string()))
        }
        ["reproduce", root, run_id] => reproduce(Path::new(root), run_id),
        _ => Err("unknown c2 helper".into()),
    };
    match done {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("{why}");
            1
        }
    }
}

/// The start of the name of a reproduction's own sessions root.
pub(super) const SESSION_PREFIX: &str = "c2-session-";

/// The start of the name of the run that is planted for srt to hide.
const CANARY_PREFIX: &str = "wce2e-canary-";

/// Removes a directory this check made, named by its `prefix`, and no other. No process of a run
/// is left in it: a reproduction's root is removed by the harness uid itself, and no harness is
/// ever started for the planted run.
fn remove_named(dir: &Path, prefix: &str) -> io::Result<()> {
    let ours = dir
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(prefix));
    if !ours {
        return Err(io::Error::other("not a directory of this check"));
    }
    let left = remove_tree(dir);
    if left.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(describe(&left)))
    }
}

/// The sandbox of the bed's coder, as serve has it: the API token file is denied too.
fn bed_sandbox(sessions_root: Option<&Path>, run_id: &str) -> Result<SandboxRun, String> {
    let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string())?;
    let mut sandbox = SandboxRun::new(&config, sessions_root, run_id, AGENT, Path::new(WORK_DIR))
        .map_err(|e| e.to_string())?;
    sandbox
        .hide_token_file(Path::new(API_TOKEN_FILE))
        .map_err(|e| e.to_string())?;
    Ok(sandbox)
}

/// Writes the session and its settings as the engine does, and prints the settings.
fn reproduce(root: &Path, run_id: &str) -> Result<(), String> {
    let sandbox = bed_sandbox(Some(root), run_id)?;
    sandbox.write(None).map_err(|e| e.to_string())?;
    let text = sandbox.settings_json().map_err(|e| e.to_string())?;
    io::stdout()
        .write_all(text.as_bytes())
        .map_err(|e| e.to_string())
}

/// A file everyone can read, made anew.
fn write_file(path: &Path, text: &str) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file = std::fs::File::create_new(path)?;
    file.write_all(text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o644))?;
    }
    Ok(())
}

/// Another run, laid out by the engine's own code, that srt must hide.
fn plant_run(name: &str) -> Result<(), String> {
    let config = load_config(Path::new(ENGINE_CONFIG)).map_err(|e| e.to_string())?;
    let user = config.environment().harness_user;
    let canary = SessionFile {
        path: "canary.txt".into(),
        contents: probe::CANARY_TEXT.into(),
    };
    SessionDir::locate(Path::new(probe::SESSIONS_ROOT), name, AGENT)
        .and_then(|dir| dir.prepare_as(&[canary], user))
        .map_err(|e| e.to_string())
}

/// Runs `command` to its end with `stdin`.
fn capture(mut command: Command, stdin: &str) -> io::Result<Ran> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut pipe) = child.stdin.take() {
        // A child that does not read its input is judged by what it prints.
        let _ = pipe.write_all(stdin.as_bytes());
    }
    let out = child.wait_with_output()?;
    Ok(Ran {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// This program's helper as `identity`.
fn helper_command(exe: &Path, identity: Identity, args: &[&str]) -> Command {
    let mut line = vec![exe.as_os_str().to_owned(), HELPER.into()];
    line.extend(args.iter().map(Into::into));
    let full = identity.argv(line);
    let mut command = Command::new(&full[0]);
    command.args(&full[1..]).current_dir(WORK_DIR);
    command
}

/// Runs a helper that must succeed, and returns what it printed.
fn must(exe: &Path, identity: Identity, args: &[&str]) -> Result<String, String> {
    let ran = capture(helper_command(exe, identity, args), "").map_err(|e| e.to_string())?;
    if ran.code == Some(0) {
        Ok(ran.stdout)
    } else {
        Err(one_line_of(&ran.stderr))
    }
}

fn one_line_of(text: &str) -> String {
    search::one_line(text.trim())
}

/// What was planted, removed again on every way out.
struct Planted<'a> {
    exe: &'a Path,
    removals: Vec<(Identity, Vec<String>)>,
}

impl Planted<'_> {
    fn remove_later(&mut self, identity: Identity, args: &[&str]) {
        let args = args.iter().map(|&a| a.to_owned()).collect();
        self.removals.push((identity, args));
    }

    fn file(&mut self, identity: Identity, path: &Path, text: &str) -> Result<(), String> {
        let shown = path.to_string_lossy();
        self.remove_later(identity, &["remove-file", &shown]);
        if identity == Identity::Root {
            write_file(path, text).map_err(|e| e.to_string())
        } else {
            must(self.exe, identity, &["file", &shown, text]).map(drop)
        }
    }
}

impl Drop for Planted<'_> {
    fn drop(&mut self) {
        for (identity, args) in &self.removals {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            // What stays behind is harmless and is not judged.
            let _ = must(self.exe, *identity, &args);
        }
    }
}

/// The session srt is launched in, and how its settings came about.
struct Session {
    sandbox: SandboxRun,
    settings_file: PathBuf,
    settings: Settings,
}

/// The captured file of check 4's run, or `None` with the reason there is none.
fn captured(run_id: Option<&str>) -> Result<Result<(String, PathBuf), String>, String> {
    let Some(id) = run_id else {
        return Ok(Err("check 4 reported no run id".into()));
    };
    let path = captured_settings_path(id);
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() => Ok(Ok((id.to_owned(), path))),
        Ok(_) => Err("the captured settings path is not a file".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Err(format!(
            "check 4 captured no settings file for run {id}"
        ))),
        Err(error) => Err(format!("cannot look for the captured settings: {error}")),
    }
}

fn session<'a>(
    exe: &'a Path,
    run_id: Option<&str>,
    nonce: &str,
    planted: &mut Planted<'a>,
) -> Result<Session, String> {
    match captured(run_id)? {
        Ok((id, path)) => {
            let sandbox = bed_sandbox(None, &id)?;
            must(exe, Identity::Serve, &["recreate", &id])
                .map_err(|e| format!("cannot recreate the session dirs: {e}"))?;
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("cannot read the captured settings: {e}"))?;
            let engine = sandbox.settings_json().map_err(|e| e.to_string())?;
            let settings = Settings {
                source: Source::Captured,
                equal: engine == text,
                no_capture: None,
                text,
            };
            Ok(Session {
                sandbox,
                settings_file: path,
                settings,
            })
        }
        Err(why) => {
            let root = format!("/var/lib/wce2e/probe/{SESSION_PREFIX}{nonce}");
            planted.remove_later(Identity::Harness, &["remove-session", &root]);
            let text = must(exe, Identity::Harness, &["reproduce", &root, "repro"])
                .map_err(|e| format!("cannot build settings: {e}"))?;
            let sandbox = bed_sandbox(Some(Path::new(&root)), "repro")?;
            Ok(Session {
                settings_file: sandbox.dir.srt_settings.clone(),
                sandbox,
                settings: Settings {
                    source: Source::Reproduced,
                    equal: false,
                    no_capture: Some(why),
                    text,
                },
            })
        }
    }
}

/// Plants the file each search must find. Returns the places where that worked.
fn plant_markers(
    planted: &mut Planted<'_>,
    home: &str,
    marker: &str,
    evidence: &mut dyn FnMut(&str),
) -> Vec<String> {
    let mut done = vec!["/stage".to_owned()];
    for place in probe::PLACES.iter().copied().chain([home]) {
        if place == "/stage" {
            continue;
        }
        // /run belongs to root; the others are the harness's to write.
        let identity = if place == "/run" {
            Identity::Root
        } else {
            Identity::Harness
        };
        let (path, text) = probe::control_of(place, marker);
        match planted.file(identity, &path, &text) {
            Ok(()) => done.push(place.to_owned()),
            Err(why) => evidence(&format!("cannot plant the control file of {place}: {why}")),
        }
    }
    done
}

pub(super) fn nonce() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{}-{nanos:x}", std::process::id())
}

fn gather(context: &mut CheckContext<'_>) -> Result<Gathered, String> {
    let mode = context.settings.mode;
    let (source, stdin) = match mode {
        Mode::Claude => ("claude", String::new()),
        Mode::Opencode => {
            let pattern = context.secrets.key_pattern.as_ref().ok_or(
                "no key pattern arrived on stdin, the probe cannot search for the API key",
            )?;
            (probe::KEYPAT_STDIN, format!("{pattern}\n"))
        }
    };
    let exe = std::env::current_exe().map_err(|e| format!("cannot name this program: {e}"))?;
    let nonce = nonce();
    let marker = format!("wce2e-c2-marker-{nonce}");
    let canary = format!("{CANARY_PREFIX}{nonce}");
    let mut planted = Planted {
        exe: &exe,
        removals: Vec::new(),
    };
    let Session {
        sandbox,
        settings_file,
        settings,
    } = session(
        &exe,
        context.settings.run_id.as_deref(),
        &nonce,
        &mut planted,
    )?;
    context.evidence(&format!("settings: {}", settings.describe()));
    let compact: String = settings.text.split(['\n', ' ']).collect();
    context.evidence(&format!("settings content: {compact}"));

    planted
        .file(
            Identity::Harness,
            Path::new(probe::DENY_CANARY),
            probe::CANARY_TEXT,
        )
        .map_err(|e| format!("cannot plant the denyRead canary file: {e}"))?;
    planted.remove_later(
        Identity::Serve,
        &["remove-run", probe::SESSIONS_ROOT, &canary],
    );
    must(&exe, Identity::Serve, &["canary-run", &canary])
        .map_err(|e| format!("cannot plant the canary run: {e}"))?;
    let home = sandbox.dir.home.to_string_lossy().into_owned();
    let markers = plant_markers(&mut planted, &home, &marker, &mut |line| {
        context.evidence(line);
    });

    let probe_args = |label| [HELPER, "probe", label, &marker, &canary, source];
    let program = exe.to_str().ok_or("this program's path is not UTF-8")?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut inside = sandbox
        .command(&settings_file, program, &probe_args("sandbox"), path)
        .map_err(|e| e.to_string())?;
    inside
        .env(
            "CLAUDE_CODE_EXECUTABLE",
            std::env::var_os("CLAUDE_CODE_EXECUTABLE").unwrap_or_default(),
        )
        .env(probe::MARKER_ENV, &marker);
    let inside = run_probe(context, inside, &stdin, "srt")?;

    let control = |identity, label| helper_command(&exe, identity, &probe_args(label)[1..]);
    let mut outside = control(Identity::Gateway, "outside");
    outside.env("HOME", NO_HOME).env(probe::MARKER_ENV, &marker);
    let outside = run_probe(context, outside, &stdin, "outside control")?;
    let harness = run_probe(
        context,
        control(Identity::Harness, "harness"),
        "",
        "harness control",
    )?;
    let serve = run_probe(
        context,
        control(Identity::Serve, "serve"),
        "",
        "serve control",
    )?;

    Ok(Gathered {
        mode,
        harness_uid: sandbox.user().uid,
        home,
        canary,
        markers,
        settings,
        inside,
        outside,
        harness,
        serve,
    })
}

/// Runs one probe and prints what it said.
fn run_probe(
    context: &mut CheckContext<'_>,
    command: Command,
    stdin: &str,
    name: &str,
) -> Result<Ran, String> {
    let ran = capture(command, stdin).map_err(|e| format!("cannot start the {name}: {e}"))?;
    let code = ran
        .code
        .map_or_else(|| "ended by a signal".to_owned(), |c| c.to_string());
    context.evidence(&format!("{name} exit: {code}"));
    for text in [&ran.stderr, &ran.stdout] {
        if !text.is_empty() {
            context.evidence(text.trim_end());
        }
    }
    Ok(ran)
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    match gather(context) {
        Ok(gathered) => {
            let (lines, verdict) = judge(&gathered);
            for line in lines {
                context.evidence(&line);
            }
            verdict
        }
        Err(why) => Verdict::fail(why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reproduction_root_goes_whole_and_nothing_else_does() {
        let base = std::env::temp_dir().join(format!("wce2e-c2-remove-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join(format!("{SESSION_PREFIX}1"));
        let other = base.join("other");
        std::fs::create_dir_all(root.join("repro/coder")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let removed = remove_named(&root, SESSION_PREFIX);
        let again = remove_named(&root, SESSION_PREFIX);
        let refused = remove_named(&other, SESSION_PREFIX);
        let left = (root.exists(), other.exists());
        std::fs::remove_dir_all(&base).unwrap();
        assert!(removed.is_ok() && again.is_ok() && refused.is_err());
        assert_eq!(left, (false, true));
    }
}
