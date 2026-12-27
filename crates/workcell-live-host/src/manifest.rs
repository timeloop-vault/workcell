//! The manifest of the bed's pod: `scripts/live-e2e/pod.yaml` with this run's image, stage dir and
//! `AppArmor` profile name written in.

use std::io;
use std::path::{Path, PathBuf};

use crate::files::read_repo_file;
use crate::settings::Settings;

/// Why there is no manifest.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("pod.yaml: the {what} line must be there exactly once, found {hits} times")]
    NotOnce { what: &'static str, hits: usize },
    #[error("cannot use {}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
}

/// `text` with the three lines that hold defaults replaced by those of `settings`. The settings
/// are already checked to be plain, so nothing is escaped.
///
/// # Errors
///
/// One of the three lines is not there exactly once.
pub fn render(text: &str, settings: &Settings) -> Result<String, ManifestError> {
    let lines = [
        (
            "image",
            "      image: workcell-e2e-pod:dev",
            format!("      image: {}", settings.image),
        ),
        (
            "hostPath",
            "      hostPath: {path: /var/tmp/wce2e, type: Directory}",
            format!(
                "      hostPath: {{path: {}, type: Directory}}",
                settings.stage.display()
            ),
        ),
        (
            "AppArmor profile",
            "      localhostProfile: workcell-srt",
            format!("      localhostProfile: {}", settings.aa_name),
        ),
    ];
    let mut hits = [0; 3];
    let mut out = String::with_capacity(text.len());
    for whole in text.split_inclusive('\n') {
        let line = whole.strip_suffix('\n').unwrap_or(whole);
        match lines.iter().position(|(_, default, _)| *default == line) {
            Some(i) => {
                hits[i] += 1;
                out.push_str(&lines[i].2);
                out.push_str(&whole[line.len()..]);
            }
            None => out.push_str(whole),
        }
    }
    for ((what, ..), hits) in lines.into_iter().zip(hits) {
        if hits != 1 {
            return Err(ManifestError::NotOnce { what, hits });
        }
    }
    Ok(out)
}

/// [`render`] of the pod manifest of `repo`.
///
/// # Errors
///
/// The file cannot be read, or those of [`render`].
pub fn read(repo: &Path, settings: &Settings) -> Result<String, ManifestError> {
    let path = repo.join("scripts/live-e2e/pod.yaml");
    let text = read_repo_file(&path).and_then(|bytes| {
        String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    });
    match text {
        Ok(text) => render(&text, settings),
        Err(source) => Err(ManifestError::Io { path, source }),
    }
}
