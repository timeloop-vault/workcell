//! The secret file and the stdin lines of the unit's program (S1, S2, S3, S6 of
//! `docs/live-bed-host-program.md`).

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode as FileMode, OFlags, open};
use rustix::io::Errno;
use rustix::process::geteuid;

use crate::paths::Host;
use crate::runner::Stdin;
use crate::settings::{Mode, SettingError, Settings};

/// What claude mode uses without a token file (S6).
const PLACEHOLDER: &[u8] = b"workcell-placeholder-not-a-secret";

/// The forge credential of the git route: base64 of the fake
/// `x-access-token:sk-test-not-a-real-key` that the bed's own forge takes (ADR-0026 wants it
/// pre-encoded). Not a secret.
pub const FORGE_BASIC: &str = "eC1hY2Nlc3MtdG9rZW46c2stdGVzdC1ub3QtYS1yZWFsLWtleQ==";

/// The credential of the forge API route: a fake raw token. It is base64 of
/// `forge-api-token:sk-test-not-a-real-key`, so that the program inside the unit can compute it
/// rather than hold it as text. Not a secret.
pub const FORGE_API: &str = "Zm9yZ2UtYXBpLXRva2VuOnNrLXRlc3Qtbm90LWEtcmVhbC1rZXk=";

/// The start credential of the CI endpoint: a fake raw token. It is base64 of
/// `ci-start-token:sk-test-not-a-real-key`, as [`FORGE_API`] is of its own text. Not a secret.
pub const CI_START: &str = "Y2ktc3RhcnQtdG9rZW46c2stdGVzdC1ub3QtYS1yZWFsLWtleQ==";

/// The content of the secret file without CR and LF. It has no `Debug`, `Display`, `Clone`, `Deref`
/// or `AsRef`, so it cannot get into output or be copied by accident (S2).
///
/// ```
/// fn named<T>() {}
/// named::<workcell_live_host::secrets::Secret>();
/// ```
///
/// ```compile_fail
/// fn shown<T: std::fmt::Debug>() {}
/// shown::<workcell_live_host::secrets::Secret>();
/// ```
///
/// ```compile_fail
/// fn shown<T: std::fmt::Display>() {}
/// shown::<workcell_live_host::secrets::Secret>();
/// ```
pub struct Secret(Vec<u8>);

impl Secret {
    /// The bytes. Only for the stdin lines, the token copy and the Kubernetes Secret.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

/// The two users that may own the secret file: root and the invoking user (S1).
#[derive(Debug, Clone)]
pub struct Owners {
    root: u32,
    invoking: u32,
}

impl Owners {
    /// The invoking user is `SUDO_UID` of `get`, and without it this process's user.
    ///
    /// # Errors
    ///
    /// `SUDO_UID` is set and is no number.
    pub fn new(host: &Host, get: impl Fn(&str) -> Option<OsString>) -> Result<Self, SecretError> {
        let invoking = match get("SUDO_UID").filter(|v| !v.is_empty()) {
            // `parse` alone would take a leading `+`.
            Some(value) => value
                .to_str()
                .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|v| v.parse().ok())
                .ok_or(SecretError::SudoUid)?,
            None => geteuid().as_raw(),
        };
        Ok(Self {
            root: host.root_uid,
            invoking,
        })
    }

    fn has(&self, uid: u32) -> bool {
        uid == self.root || uid == self.invoking
    }
}

/// Whether a [`Token`] is the user's or the placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenState {
    Real,
    Placeholder,
}

impl TokenState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Real => "real",
            Self::Placeholder => "placeholder",
        }
    }
}

/// The OAuth token of claude mode, or the API key of opencode mode.
pub struct Token {
    pub secret: Secret,
    pub state: TokenState,
}

impl Token {
    /// Reads the token file of `settings`. Without one, claude mode gets the placeholder (S6).
    ///
    /// # Errors
    ///
    /// Opencode mode has no file, or the file cannot be read or is refused (S1).
    pub fn read(settings: &Settings, owners: &Owners) -> Result<Self, SecretError> {
        let path = &settings.token_file;
        let (bytes, state) = match read_file(path, owners)? {
            Some(bytes) => (bytes, TokenState::Real),
            None if settings.mode == Mode::Claude => {
                (PLACEHOLDER.to_vec(), TokenState::Placeholder)
            }
            None => return Err(SecretError::NoKeyFile { path: path.clone() }),
        };
        Ok(Self {
            secret: Secret(bytes),
            state,
        })
    }
}

/// The checked content of the file without CR and LF, or `None` if there is no file. The file is
/// opened once, and what is checked is the open file, so it is the one that is read.
fn read_file(path: &Path, owners: &Owners) -> Result<Option<Vec<u8>>, SecretError> {
    let refused = |reason| SecretError::Refused {
        path: path.to_path_buf(),
        reason,
    };
    let unreadable = |source| SecretError::Unreadable {
        path: path.to_path_buf(),
        source,
    };
    // NONBLOCK: a FIFO must not block the open.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let mut file = match open(path, flags, FileMode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => return Err(refused("is a symlink")),
        Err(e) => return Err(unreadable(e.into())),
    };
    let meta = file.metadata().map_err(unreadable)?;
    if !meta.is_file() {
        return Err(refused("is not a regular file"));
    }
    if meta.mode() & 0o7777 != 0o600 {
        return Err(refused("must be mode 600"));
    }
    if !owners.has(meta.uid()) {
        return Err(refused("must be owned by root or the invoking user"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(unreadable)?;
    if bytes.is_empty() {
        return Err(refused("is empty"));
    }
    // The white space of the C locale.
    if bytes.iter().all(|b| b" \t\n\x0b\x0c\r".contains(b)) {
        return Err(refused("holds only whitespace"));
    }
    bytes.retain(|b| !b"\r\n".contains(b));
    Ok(Some(bytes))
}

/// A step of the unit's program that reads `name=value` lines on stdin (S3).
#[derive(Debug, Clone, Copy)]
pub enum Step<'a> {
    /// The lines, a line `---` and then the template.
    RenderConfig {
        template: &'a str,
    },
    Egress,
    Start,
    Run,
}

impl Step<'_> {
    /// The stdin of this step. Claude mode never opens the token file and may have nothing to say.
    ///
    /// | step         | `upstream=` | `key=`   | `control-url=` |
    /// |--------------|-------------|----------|----------------|
    /// | render-config | opencode   | never    | never          |
    /// | egress       | opencode    | never    | never          |
    /// | start        | opencode    | opencode | never          |
    /// | run          | opencode    | opencode | when set       |
    ///
    /// # Errors
    ///
    /// The settings are refused for a run, or a step that sends the key cannot read it.
    pub fn stdin(self, settings: &Settings, owners: &Owners) -> Result<Stdin, SecretError> {
        settings.check_run_settings()?;
        let (sends_key, sends_control_url) = match self {
            Self::RenderConfig { .. } | Self::Egress => (false, false),
            Self::Start => (true, false),
            Self::Run => (true, true),
        };
        let mut lines = Vec::new();
        let mut line = |name: &str, value: &[u8]| {
            lines.extend([name.as_bytes(), b"=", value, b"\n"].concat());
        };
        if settings.mode == Mode::Opencode {
            if let Some(upstream) = &settings.upstream {
                line("upstream", upstream.as_bytes());
            }
            if sends_key {
                line("key", Token::read(settings, owners)?.secret.expose());
            }
        }
        if sends_control_url && let Some(url) = &settings.control_url {
            line("control-url", url.as_bytes());
        }
        if let Self::RenderConfig { template } = self {
            lines.extend_from_slice(b"---\n");
            lines.extend_from_slice(template.as_bytes());
        }
        Ok(Stdin::new(lines))
    }
}

/// Why there is no secret or no stdin. No variant holds the file's content, the upstream or the
/// control URL.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error(transparent)]
    Setting(#[from] SettingError),
    #[error("SUDO_UID is not a number")]
    SudoUid,
    #[error(
        "opencode mode needs the API key file {} (WORKCELL_E2E_TOKEN_FILE)",
        .path.display()
    )]
    NoKeyFile { path: PathBuf },
    #[error("token file {} {reason}", .path.display())]
    Refused { path: PathBuf, reason: &'static str },
    #[error("cannot read token file {}: {source}", .path.display())]
    Unreadable { path: PathBuf, source: io::Error },
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use workcell_testkit::TempDir;

    use super::*;
    use crate::settings::Bed;

    const KEY: &str = "sk-test-not-a-real-key";
    const URL: &str = "http://models.example.com/v1";
    const CONTROL: &str = "https://control.example.com";
    const MODES: [&str; 2] = ["claude", "opencode"];

    fn settings(mode: &str, token_file: &Path, env: &[(&str, &str)]) -> Settings {
        let base = [
            ("HOME", "/home/user"),
            ("WORKCELL_E2E_MODE", mode),
            ("WORKCELL_E2E_UPSTREAM", URL),
            ("WORKCELL_E2E_MODEL", "m"),
            ("WORKCELL_E2E_TOKEN_FILE", token_file.to_str().unwrap()),
        ];
        let got = Settings::read(Bed::Pod, &Host::real(), |name| {
            let set = env.iter().chain(&base).find(|(n, _)| *n == name);
            set.map(|(_, v)| OsString::from(v))
        });
        got.ok().unwrap()
    }

    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn file(tmp: &TempDir, name: &str, content: &[u8], mode: u32) -> PathBuf {
        let path = tmp.path().join(name);
        fs::write(&path, content).unwrap();
        chmod(&path, mode);
        path
    }

    fn owners_of(root: u32, sudo_uid: Option<u32>) -> Owners {
        let host = Host {
            root_uid: root,
            ..Host::real()
        };
        Owners::new(&host, |_| sudo_uid.map(|uid| uid.to_string().into())).unwrap()
    }

    /// Owners that take the files that this process makes.
    fn mine() -> Owners {
        owners_of(geteuid().as_raw(), None)
    }

    /// The error's text, which must show no secret.
    fn shown(error: &SecretError) -> String {
        let text = format!("{error} {error:?}");
        for secret in [KEY, "models.example.com/", "control.example.com"] {
            assert!(!text.contains(secret), "{text}");
        }
        error.to_string()
    }

    fn refusal(mode: &str, path: &Path, owners: &Owners) -> String {
        let got = Token::read(&settings(mode, path, &[]), owners);
        shown(&got.err().expect("must be refused"))
    }

    fn lines(step: Step, settings: &Settings, owners: &Owners) -> String {
        let stdin = step.stdin(settings, owners).ok().unwrap();
        String::from_utf8(stdin.expose().to_vec()).unwrap()
    }

    #[test]
    fn refused_files_in_both_modes() {
        let tmp = TempDir::new("live-host-secrets");
        let key = KEY.as_bytes();
        let good = file(&tmp, "good", key, 0o600);
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        chmod(&dir, 0o600);
        let link = tmp.path().join("link");
        symlink(&good, &link).unwrap();
        let dangling = tmp.path().join("dangling");
        symlink(tmp.path().join("no-such"), &dangling).unwrap();
        let mut cases = vec![
            (file(&tmp, "empty", b"", 0o600), "is empty"),
            (
                file(&tmp, "blank", b" \t\r\n\x0c", 0o600),
                "only whitespace",
            ),
            (file(&tmp, "vtab", b"\x0b\n", 0o600), "only whitespace"),
            (file(&tmp, "0644", key, 0o644), "must be mode 600"),
            (file(&tmp, "0400", key, 0o400), "must be mode 600"),
            (file(&tmp, "4600", key, 0o4600), "must be mode 600"),
            (dir, "is not a regular file"),
            (link, "is a symlink"),
            (dangling, "is a symlink"),
            // Not a missing file: claude mode gets no placeholder.
            (good.join("below"), "cannot read token file"),
        ];
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{CWD, FileType, mknodat};
            let fifo = tmp.path().join("fifo");
            let mode = FileMode::RUSR | FileMode::WUSR;
            mknodat(CWD, &fifo, FileType::Fifo, mode, 0).unwrap();
            chmod(&fifo, 0o600);
            cases.push((fifo, "is not a regular file"));
        }
        for mode in MODES {
            for (path, part) in &cases {
                let message = refusal(mode, path, &mine());
                assert!(message.contains(part), "{path:?}: {message}");
            }
        }
    }

    #[test]
    fn the_owner_is_root_or_the_invoking_user() {
        let tmp = TempDir::new("live-host-secrets");
        let path = file(&tmp, "key", KEY.as_bytes(), 0o600);
        let uid = path.metadata().unwrap().uid();
        let (other, third) = (uid.wrapping_add(1), uid.wrapping_add(2));
        for owners in [owners_of(uid, Some(other)), owners_of(other, Some(uid))] {
            assert!(Token::read(&settings("claude", &path, &[]), &owners).is_ok());
        }
        for mode in MODES {
            let message = refusal(mode, &path, &owners_of(other, Some(third)));
            assert!(message.contains("owned by root or the invoking user"));
        }
    }

    #[test]
    fn sudo_uid_names_the_invoking_user() {
        let get = |value: Option<OsString>| {
            Owners::new(&Host::real(), |name| {
                value.clone().filter(|_| name == "SUDO_UID")
            })
        };
        for unset in [None, Some(OsString::new())] {
            assert_eq!(get(unset).unwrap().invoking, geteuid().as_raw());
        }
        assert_eq!(get(Some("1234".into())).unwrap().invoking, 1234);
        let not_utf8 = OsString::from_vec(vec![0xff]);
        let bad = ["x", "+1", "-1", " 1", "99999999999"].map(OsString::from);
        for value in bad.into_iter().chain([not_utf8]) {
            let got = get(Some(value.clone()));
            assert!(matches!(got, Err(SecretError::SudoUid)), "{value:?}");
        }
    }

    #[test]
    fn a_missing_file_is_the_placeholder_in_claude_mode_only() {
        let tmp = TempDir::new("live-host-secrets");
        let path = tmp.path().join("no-such");
        let got = Token::read(&settings("claude", &path, &[]), &mine())
            .ok()
            .unwrap();
        assert_eq!(got.secret.expose(), b"workcell-placeholder-not-a-secret");
        assert_eq!(got.state.as_str(), "placeholder");
        let message = refusal("opencode", &path, &mine());
        for part in ["API key file", "WORKCELL_E2E_TOKEN_FILE", "no-such"] {
            assert!(message.contains(part), "{message}");
        }
    }

    #[test]
    fn cr_and_lf_are_dropped_and_nothing_else() {
        let tmp = TempDir::new("live-host-secrets");
        let path = file(&tmp, "key", b"\r\n a\tb\r\nc \x0b\n\r", 0o600);
        for mode in MODES {
            let got = Token::read(&settings(mode, &path, &[]), &mine())
                .ok()
                .unwrap();
            assert_eq!(got.secret.expose(), b" a\tbc \x0b");
            assert_eq!(got.state.as_str(), "real");
        }
    }

    #[test]
    fn the_lines_of_each_step() {
        let tmp = TempDir::new("live-host-secrets");
        let key = file(&tmp, "key", format!("{KEY}\n").as_bytes(), 0o600);
        let template = "a: 1\n---\nb: 2";
        let render = Step::RenderConfig { template };
        let upstream = format!("upstream={URL}\n");
        let with_key = format!("{upstream}key={KEY}\n");
        for control in ["", CONTROL] {
            let env = [("WORKCELL_E2E_CONTROL_URL", control)];
            let control_line = match control {
                "" => String::new(),
                url => format!("control-url={url}\n"),
            };
            let opencode = settings("opencode", &key, &env);
            let claude = settings("claude", &key, &env);
            for (step, open, closed) in [
                (
                    render,
                    format!("{upstream}---\n{template}"),
                    format!("---\n{template}"),
                ),
                (Step::Egress, upstream.clone(), String::new()),
                (Step::Start, with_key.clone(), String::new()),
                (
                    Step::Run,
                    format!("{with_key}{control_line}"),
                    control_line.clone(),
                ),
            ] {
                assert_eq!(lines(step, &opencode, &mine()), open, "{step:?}");
                assert_eq!(lines(step, &claude, &mine()), closed, "{step:?}");
            }
        }
    }

    #[test]
    fn a_step_without_the_key_does_not_open_its_file() {
        let tmp = TempDir::new("live-host-secrets");
        let bad = file(&tmp, "bad", KEY.as_bytes(), 0o644);
        let render = Step::RenderConfig { template: "t" };
        // Claude mode: no step opens it.
        for path in [bad.as_path(), tmp.path()] {
            let claude = settings("claude", path, &[]);
            for step in [render, Step::Egress, Step::Start, Step::Run] {
                assert!(step.stdin(&claude, &mine()).is_ok(), "{step:?}");
            }
        }
        let opencode = settings("opencode", &bad, &[]);
        for step in [render, Step::Egress] {
            assert!(step.stdin(&opencode, &mine()).is_ok(), "{step:?}");
        }
        for step in [Step::Start, Step::Run] {
            let error = step.stdin(&opencode, &mine()).err().unwrap();
            assert!(shown(&error).contains("mode 600"), "{step:?}");
        }
    }

    #[test]
    fn refused_settings_give_no_lines() {
        let tmp = TempDir::new("live-host-secrets");
        let key = file(&tmp, "key", KEY.as_bytes(), 0o600);
        let two = format!("{URL}\nkey={KEY}");
        for (upstream, part) in [(two.as_str(), "one line"), ("", "WORKCELL_E2E_UPSTREAM")] {
            let env = [("WORKCELL_E2E_UPSTREAM", upstream)];
            let got = Step::Egress.stdin(&settings("opencode", &key, &env), &mine());
            let message = shown(&got.err().expect("must be refused"));
            assert!(message.contains(part), "{message}");
        }
    }
}
