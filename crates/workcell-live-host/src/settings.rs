//! The settings of the bed, with the names and defaults of the shell drivers.
//!
//! Refusals come in stages, as in the shell. [`Settings::read`] refuses all that every command
//! must refuse before anything changes. [`Settings::check_run_settings`] is for `check` and `up`,
//! and [`Settings::egress_wait`] for `up` alone. `down` needs neither, and `up` reaches both only
//! after it has cleared its completed-`up` record (R1, E2).

use std::ffi::OsString;
use std::path::PathBuf;

use crate::paths::{Host, check_plain};

/// Where the unit runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bed {
    Pod,
    Container,
}

impl Bed {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pod => "pod",
            Self::Container => "container",
        }
    }
}

/// The harness that the checks drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Claude,
    Opencode,
}

impl Mode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Opencode => "opencode",
        }
    }
}

/// Docker's `systempaths` option of the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemPaths {
    Unconfined,
    Masked,
}

/// A refused setting: a message that names it, as the shell's does. No message holds the upstream
/// or the control URL: they name private hosts.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SettingError(String);

fn refused<T>(message: impl Into<String>) -> Result<T, SettingError> {
    Err(SettingError(message.into()))
}

/// The settings of one command. No `Debug`: `upstream` and `control_url` name private hosts.
pub struct Settings {
    pub bed: Bed,
    pub mode: Mode,
    pub work: PathBuf,
    pub stage: PathBuf,
    pub image: String,
    pub rust_image: String,
    pub node_image: String,
    pub aa_name: String,
    pub aa_replace: bool,
    pub token_file: PathBuf,
    pub control_url: Option<String>,
    /// The workflow of check C7 part g. The unit's program checks its form.
    pub c7_g_workflow: String,
    /// Container mode only; the pod keeps the default.
    pub systempaths: SystemPaths,
    /// Read in opencode mode only, as is `model`.
    pub upstream: Option<String>,
    pub model: Option<String>,
    egress_wait: String,
}

impl Settings {
    /// Reads the settings of `bed` through `get`. An empty value counts as unset.
    ///
    /// # Errors
    ///
    /// Refuses a setting that must be refused before anything changes.
    pub fn read(
        bed: Bed,
        host: &Host,
        get: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, SettingError> {
        let var = |name: &str| match get(name).filter(|v| !v.is_empty()) {
            Some(v) => match v.into_string() {
                Ok(value) => Ok(Some(value)),
                Err(_) => refused(format!("{name} is not valid UTF-8")),
            },
            None => Ok(None),
        };
        let or = |name, default: &str| var(name).map(|v| v.unwrap_or_else(|| default.to_owned()));
        let or_home = |name, tail: &str| match var(name)? {
            Some(value) => Ok(value),
            None => match var("HOME")? {
                Some(home) => Ok(format!("{home}/{tail}")),
                None => refused(format!(
                    "HOME is not set, and the default of {name} needs it"
                )),
            },
        };
        // A setting with two values, the first the default. True means the second.
        let second = |name, [first, other]: [&str; 2]| match or(name, first)? {
            v if v == first => Ok(false),
            v if v == other => Ok(true),
            v => refused(format!("{name} must be {first} or {other}, got '{v}'")),
        };
        let image = |name, default: &str| {
            let value = or(name, default)?;
            let odd = |c: char| !(c.is_ascii_alphanumeric() || "._/:@-".contains(c));
            if value.contains(odd) {
                return refused(format!("{name}: odd characters in image name {value}"));
            }
            Ok(value)
        };

        // Container mode is always claude mode (R14).
        let pod = bed == Bed::Pod;
        let mode = if pod && second("WORKCELL_E2E_MODE", ["claude", "opencode"])? {
            Mode::Opencode
        } else {
            Mode::Claude
        };
        let tail = format!("workcell-e2e-{}-work", bed.as_str());
        let work = check_work(or_home("WORKCELL_E2E_WORK", &tail)?)?;
        let tag = format!("workcell-e2e-{}:dev", bed.as_str());
        let control_url = var("WORKCELL_E2E_CONTROL_URL")?;
        if let Some(url) = &control_url {
            one_line("WORKCELL_E2E_CONTROL_URL", url)?;
        }
        let systempaths = if !pod && second("WORKCELL_E2E_SYSTEMPATHS", ["unconfined", "masked"])? {
            SystemPaths::Masked
        } else {
            SystemPaths::Unconfined
        };
        let stage = match bed {
            Bed::Container => PathBuf::from(format!("{work}/stage")),
            Bed::Pod => check_stage(host, &or("WORKCELL_E2E_STAGE", "/var/tmp/wce2e")?)?,
        };
        let opencode = |name| match mode {
            Mode::Opencode => var(name),
            Mode::Claude => Ok(None),
        };
        Ok(Self {
            bed,
            mode,
            work: work.into(),
            stage,
            image: image("WORKCELL_E2E_IMAGE", &tag)?,
            rust_image: image("WORKCELL_E2E_RUST_IMAGE", "rust:1-bookworm")?,
            node_image: image("WORKCELL_E2E_NODE_IMAGE", "node:22-bookworm-slim")?,
            aa_name: check_aa_name(or("WORKCELL_E2E_AA_NAME", "workcell-srt")?)?,
            aa_replace: second("WORKCELL_E2E_AA_REPLACE", ["0", "1"])?,
            token_file: match bed {
                Bed::Pod => or_home(
                    "WORKCELL_E2E_TOKEN_FILE",
                    ".workcell-e2e/claude-oauth-token",
                )?,
                Bed::Container => or(
                    "WORKCELL_E2E_TOKEN_FILE",
                    "/root/.workcell-e2e/claude-oauth-token",
                )?,
            }
            .into(),
            control_url,
            c7_g_workflow: or("WCE2E_C7_G_WORKFLOW", "slow")?,
            systempaths,
            upstream: opencode("WORKCELL_E2E_UPSTREAM")?,
            model: opencode("WORKCELL_E2E_MODEL")?,
            egress_wait: or("WORKCELL_E2E_EGRESS_WAIT", "360")?,
        })
    }

    /// What `check` and `up` need on top: in opencode mode the upstream, the model and a key file.
    /// The key file's content and mode are not looked at here.
    ///
    /// # Errors
    ///
    /// One of them is missing, or the upstream is more than one line.
    pub fn check_run_settings(&self) -> Result<(), SettingError> {
        if self.mode == Mode::Claude {
            return Ok(());
        }
        let Some(upstream) = &self.upstream else {
            return refused(
                "opencode mode needs WORKCELL_E2E_UPSTREAM, for example \
                 http://models.example.com:8000/v1",
            );
        };
        if self.model.is_none() {
            return refused("opencode mode needs WORKCELL_E2E_MODEL, the model id of the server");
        }
        one_line("WORKCELL_E2E_UPSTREAM", upstream)?;
        if !self.token_file.exists() {
            return refused(format!(
                "opencode mode needs the API key file {} (WORKCELL_E2E_TOKEN_FILE)",
                self.token_file.display()
            ));
        }
        Ok(())
    }

    /// The seconds `up` waits for the model server. 0 skips the wait.
    ///
    /// # Errors
    ///
    /// The setting is not all digits, or does not fit in a `u64`.
    pub fn egress_wait(&self) -> Result<u64, SettingError> {
        // `parse` alone would take a leading `+`.
        let digits = self.egress_wait.bytes().all(|b| b.is_ascii_digit());
        match self.egress_wait.parse() {
            Ok(seconds) if digits => Ok(seconds),
            _ => refused("WORKCELL_E2E_EGRESS_WAIT must be a number of seconds"),
        }
    }
}

/// A value that goes to the unit as one `name=value` line: a line break would add a line.
fn one_line(name: &str, value: &str) -> Result<(), SettingError> {
    if value.contains(['\n', '\r']) {
        return refused(format!("{name} must be one line"));
    }
    Ok(())
}

/// The work dir is removed by `purge`: a plain path, no system directory, and a telling name.
fn check_work(path: String) -> Result<String, SettingError> {
    if let Err(why) = check_plain(&path) {
        return refused(format!("WORKCELL_E2E_WORK: work dir {path} {why}"));
    }
    let exact = ["/root", "/var", "/home"].contains(&path.as_str());
    let prefix = ["/etc", "/usr", "/bin", "/boot"];
    if exact || prefix.iter().any(|p| path.starts_with(p)) {
        return refused(format!("refusing work dir {path}"));
    }
    let name = path.rsplit('/').next().unwrap_or_default();
    if !name.starts_with("workcell-e2e") {
        let rule = "the work dir's name must start with workcell-e2e";
        return refused(format!("{rule}, got {name}"));
    }
    Ok(path)
}

/// The pod stage dir is one name directly under `var_tmp` (R6).
fn check_stage(host: &Host, path: &str) -> Result<PathBuf, SettingError> {
    let stage = PathBuf::from(path);
    if check_plain(path).is_err() || stage.parent() != Some(&host.var_tmp) {
        let under = host.var_tmp.display();
        let rule = "WORKCELL_E2E_STAGE must be one plain name directly under";
        return refused(format!("{rule} {under}, got {path}"));
    }
    Ok(stage)
}

fn check_aa_name(name: String) -> Result<String, SettingError> {
    let odd = |c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    let suffixed = name
        .strip_prefix("workcell-srt-")
        .is_some_and(|s| !s.is_empty() && !s.contains(odd));
    if name != "workcell-srt" && !suffixed {
        let rule = "WORKCELL_E2E_AA_NAME must be workcell-srt or workcell-srt-<a-z0-9->";
        return refused(format!("{rule}, got {name}"));
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    fn read(bed: Bed, env: &[(&str, &str)]) -> Result<Settings, SettingError> {
        Settings::read(bed, &Host::real(), |name| {
            let set = env.iter().find(|(n, _)| *n == name).map(|(_, v)| *v);
            set.or((name == "HOME").then_some("/home/user"))
                .map(OsString::from)
        })
    }

    fn refusal(bed: Bed, env: &[(&str, &str)]) -> String {
        read(bed, env).err().expect("must be refused").to_string()
    }

    #[test]
    fn defaults_per_bed_and_empty_is_unset() {
        let pod = read(Bed::Pod, &[("WORKCELL_E2E_WORK", "")]).ok().unwrap();
        assert_eq!(pod.work, PathBuf::from("/home/user/workcell-e2e-pod-work"));
        assert_eq!(pod.stage, PathBuf::from("/var/tmp/wce2e"));
        assert_eq!(pod.image, "workcell-e2e-pod:dev");
        let token = "/home/user/.workcell-e2e/claude-oauth-token";
        assert_eq!(pod.token_file, PathBuf::from(token));
        assert_eq!(
            (pod.aa_name.as_str(), pod.aa_replace),
            ("workcell-srt", false)
        );
        assert_eq!(pod.egress_wait().unwrap(), 360);
        assert_eq!(pod.c7_g_workflow, "slow");
        let env = [("WCE2E_C7_G_WORKFLOW", "other")];
        assert_eq!(read(Bed::Pod, &env).ok().unwrap().c7_g_workflow, "other");
        // Container mode ignores the mode and the stage dir (R14).
        let env = [
            ("WORKCELL_E2E_MODE", "x"),
            ("WORKCELL_E2E_STAGE", "/etc/x"),
            ("WORKCELL_E2E_SYSTEMPATHS", "masked"),
        ];
        let ctr = read(Bed::Container, &env).ok().unwrap();
        assert_eq!(ctr.mode, Mode::Claude);
        assert_eq!(ctr.stage, ctr.work.join("stage"));
        assert!(ctr.token_file.starts_with("/root"));
        assert_eq!(ctr.systempaths, SystemPaths::Masked);
    }

    #[test]
    fn refused_before_anything_changes() {
        for (name, value, part) in [
            ("WORKCELL_E2E_MODE", "x", "claude or opencode"),
            ("WORKCELL_E2E_WORK", "rel", "absolute"),
            (
                "WORKCELL_E2E_WORK",
                "/tmp/../workcell-e2e",
                "odd characters",
            ),
            ("WORKCELL_E2E_WORK", "/tmp/workcell-e2e/", "plain path"),
            ("WORKCELL_E2E_WORK", "/etc/workcell-e2e", "refusing"),
            ("WORKCELL_E2E_WORK", "/usrx/workcell-e2e", "refusing"),
            ("WORKCELL_E2E_WORK", "/bin/workcell-e2e", "refusing"),
            ("WORKCELL_E2E_WORK", "/boot/workcell-e2e", "refusing"),
            ("WORKCELL_E2E_WORK", "/root", "refusing"),
            ("WORKCELL_E2E_WORK", "/var", "refusing"),
            ("WORKCELL_E2E_WORK", "/home", "refusing"),
            ("WORKCELL_E2E_WORK", "/tmp/other", "start with workcell-e2e"),
            ("WORKCELL_E2E_IMAGE", "a b", "image name"),
            ("WORKCELL_E2E_RUST_IMAGE", "a;b", "image name"),
            ("WORKCELL_E2E_NODE_IMAGE", "$x", "image name"),
            ("WORKCELL_E2E_AA_NAME", "other", "AA_NAME"),
            ("WORKCELL_E2E_AA_NAME", "workcell-srt-", "AA_NAME"),
            ("WORKCELL_E2E_AA_NAME", "workcell-srt-A", "AA_NAME"),
            ("WORKCELL_E2E_AA_REPLACE", "2", "0 or 1"),
            (
                "WORKCELL_E2E_CONTROL_URL",
                "https://example.com\rx",
                "one line",
            ),
            ("WORKCELL_E2E_STAGE", "/etc/x", "directly under"),
            ("WORKCELL_E2E_STAGE", "/var/tmp", "directly under"),
            ("WORKCELL_E2E_STAGE", "/var/tmp/a/b", "directly under"),
            ("WORKCELL_E2E_STAGE", "/var/tmp/..", "directly under"),
        ] {
            let message = refusal(Bed::Pod, &[(name, value)]);
            assert!(message.contains(part), "{name}={value}: {message}");
            assert!(!message.contains("example.com"), "{message}");
        }
        let env = [("WORKCELL_E2E_SYSTEMPATHS", "x")];
        assert!(refusal(Bed::Container, &env).contains("unconfined or masked"));
        for name in ["workcell-srt-t-1", "workcell-srt"] {
            assert!(read(Bed::Pod, &[("WORKCELL_E2E_AA_NAME", name)]).is_ok());
        }
    }

    #[test]
    fn home_is_needed_only_by_a_default() {
        let set = [
            ("HOME", ""),
            ("WORKCELL_E2E_WORK", "/tmp/workcell-e2e"),
            ("WORKCELL_E2E_TOKEN_FILE", "key"),
        ];
        assert!(read(Bed::Pod, &set).is_ok());
        assert!(read(Bed::Container, &set[..2]).is_ok());
        assert!(refusal(Bed::Pod, &set[..2]).contains("HOME"));
        assert!(refusal(Bed::Container, &set[..1]).contains("HOME"));
    }

    #[test]
    fn non_utf8_is_refused() {
        let got = Settings::read(Bed::Pod, &Host::real(), |_| {
            Some(OsString::from_vec(vec![0xff]))
        });
        let message = got.err().expect("must be refused").to_string();
        assert!(message.contains("UTF-8"), "{message}");
    }

    #[test]
    fn opencode_needs_upstream_model_and_key_file() {
        const URL: &str = "http://models.example.com/v1";
        let run = |upstream, model, key| {
            let env = [
                ("WORKCELL_E2E_MODE", "opencode"),
                ("WORKCELL_E2E_UPSTREAM", upstream),
                ("WORKCELL_E2E_MODEL", model),
                ("WORKCELL_E2E_TOKEN_FILE", key),
            ];
            read(Bed::Pod, &env).ok().unwrap().check_run_settings()
        };
        // Any file that exists: its content and mode are not looked at here.
        let key = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        assert!(run(URL, "m", key).is_ok());
        for (upstream, model, key, part) in [
            ("", "m", key, "WORKCELL_E2E_UPSTREAM"),
            (URL, "", key, "WORKCELL_E2E_MODEL"),
            ("http://models.example.com\nkey=x", "m", key, "one line"),
            (URL, "m", "/no/such/key", "API key file"),
        ] {
            let error = run(upstream, model, key).unwrap_err();
            let shown = format!("{error} {error:?}");
            assert!(shown.contains(part), "{shown}");
            assert!(!shown.contains("models.example.com/"), "{shown}");
            assert!(!shown.contains("key=x"), "{shown}");
        }
    }

    #[test]
    fn egress_wait_is_digits_that_fit() {
        let wait = |value| {
            let env = [("WORKCELL_E2E_EGRESS_WAIT", value)];
            read(Bed::Pod, &env).ok().unwrap().egress_wait()
        };
        assert_eq!(wait("0").unwrap(), 0);
        for bad in ["x", "+1", "-1", " 1", "99999999999999999999999"] {
            assert!(wait(bad).is_err(), "{bad}");
        }
    }
}
