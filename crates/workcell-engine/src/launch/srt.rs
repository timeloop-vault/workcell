//! Renders the srt settings of a session.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::SandboxConfig;
use crate::launch::error::{SessionError, utf8};
use crate::launch::profile::Profile;
use crate::launch::session::SessionDir;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SrtSettings<'a> {
    enable_weaker_nested_sandbox: bool,
    network: SrtNetwork<'a>,
    filesystem: SrtFilesystem<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SrtNetwork<'a> {
    allowed_domains: &'a [String],
    denied_domains: [&'a str; 0],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SrtFilesystem<'a> {
    deny_read: &'a [String],
    allow_write: Vec<&'a str>,
    deny_write: Vec<&'a str>,
}

/// The srt settings for a session, pretty-printed with a trailing newline. Writable: the step's
/// working directory `cwd`, the session home and tmp. Nothing else is writable.
///
/// This is the plain builder for the given inputs. It is NOT an agent step's complete settings: it
/// adds no model listener, no start directory and no deny list. For those use
/// [`agent_srt_settings_json`].
///
/// # Errors
///
/// [`SessionError::NonUtf8Path`] when `cwd` or a session path is not valid UTF-8;
/// [`SessionError::Render`] when the settings cannot be serialized.
pub fn srt_settings_json(
    weaker_nested: bool,
    allowed_domains: &[String],
    deny_read: &[String],
    cwd: &Path,
    dir: &SessionDir,
) -> Result<String, SessionError> {
    render_srt_settings(
        weaker_nested,
        allowed_domains,
        deny_read,
        cwd,
        dir,
        None,
        &[],
    )
}

/// The complete srt settings of an agent step, pretty-printed with a trailing newline. The
/// executor itself writes its settings file with this content
/// (docs/adr/0037-per-step-sandbox-profiles-and-git-protection.md, D4).
///
/// The network allow-list is the agent profile's: the configured entries, then the model
/// listener's literal when `model_loopback_port` is set. `denyRead` is the configured list.
/// Writable: the step's working directory `cwd`, the session home and tmp, and `start` when given.
/// `denyWrite` is `deny_write`.
///
/// # Errors
///
/// [`SessionError::NoSandbox`] for [`SandboxConfig::None`], which has no settings;
/// [`SessionError::NonUtf8Path`] when a path in the settings is not valid UTF-8;
/// [`SessionError::Render`] when the settings cannot be serialized.
pub fn agent_srt_settings_json(
    sandbox: &SandboxConfig,
    cwd: &Path,
    dir: &SessionDir,
    start: Option<&Path>,
    deny_write: &[PathBuf],
) -> Result<String, SessionError> {
    let SandboxConfig::Srt {
        weaker_nested,
        allowed_domains,
        deny_read,
        model_loopback_port,
        ..
    } = sandbox
    else {
        return Err(SessionError::NoSandbox);
    };
    let profile = Profile::Agent {
        allowed_domains,
        model_loopback_port: *model_loopback_port,
    };
    render_srt_settings(
        *weaker_nested,
        &profile.allowed_domains(),
        deny_read,
        cwd,
        dir,
        start,
        deny_write,
    )
}

/// [`srt_settings_json`] with `extra_write` added to the writable paths and writes to
/// `deny_write` refused.
pub(super) fn render_srt_settings(
    weaker_nested: bool,
    allowed_domains: &[String],
    deny_read: &[String],
    cwd: &Path,
    dir: &SessionDir,
    extra_write: Option<&Path>,
    deny_write: &[PathBuf],
) -> Result<String, SessionError> {
    let mut allow_write = vec![utf8(cwd)?, utf8(&dir.home)?, utf8(&dir.tmp)?];
    if let Some(path) = extra_write {
        allow_write.push(utf8(path)?);
    }
    let settings = SrtSettings {
        enable_weaker_nested_sandbox: weaker_nested,
        network: SrtNetwork {
            allowed_domains,
            denied_domains: [],
        },
        filesystem: SrtFilesystem {
            deny_read,
            allow_write,
            deny_write: deny_write
                .iter()
                .map(|path| utf8(path))
                .collect::<Result<_, _>>()?,
        },
    };
    let mut text = serde_json::to_string_pretty(&settings)?;
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_settings_have_exactly_the_agreed_content() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        let cwd = Path::new("work");
        let domains = vec!["example.com".to_owned(), "models.example.org".to_owned()];
        let deny = vec!["/run/secrets".to_owned()];
        let text = srt_settings_json(true, &domains, &deny, cwd, &dir).unwrap();
        assert!(text.ends_with("}\n"));
        assert_eq!(
            text,
            srt_settings_json(true, &domains, &deny, cwd, &dir).unwrap()
        );
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let expected = serde_json::json!({
            "enableWeakerNestedSandbox": true,
            "network": {
                "allowedDomains": ["example.com", "models.example.org"],
                "deniedDomains": []
            },
            "filesystem": {
                "denyRead": ["/run/secrets"],
                "allowWrite": [
                    cwd.to_str().unwrap(),
                    dir.home.to_str().unwrap(),
                    dir.tmp.to_str().unwrap()
                ],
                "denyWrite": []
            }
        });
        assert_eq!(value, expected);
    }

    #[test]
    fn agent_srt_settings_json_refuses_no_sandbox() {
        let dir = SessionDir::locate(Path::new("root"), "run", "coder").unwrap();
        assert!(matches!(
            agent_srt_settings_json(&SandboxConfig::None {}, Path::new("work"), &dir, None, &[]),
            Err(SessionError::NoSandbox)
        ));
    }
}
