//! The bubblewrap version gate (ADR-0035), with the rules of `check_bwrap` in `run.sh`.

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GateError {
    #[error("cannot read the bubblewrap version of image {image}; the run is refused (ADR-0035)")]
    Unreadable { image: String },
    #[error(
        "{version} is not listed in scripts/live-e2e/measured-versions: the AppArmor and seccomp \
         profiles were not measured with this version, so the run is refused (ADR-0035)"
    )]
    Unmeasured { version: String },
}

/// Accepts the output of `bwrap --version` when it is one line, `bubblewrap <digit>...`, and a
/// whole line of the measured list. Returns the line that says which version was found.
///
/// # Errors
///
/// When the version cannot be read or is not measured.
pub fn check_bwrap(output: &str, measured: &str, image: &str) -> Result<String, GateError> {
    let output = output.replace('\r', "");
    let version = output.trim_end_matches('\n');
    let shaped = !version.contains('\n')
        && version
            .strip_prefix("bubblewrap ")
            .is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()));
    if !shaped {
        return Err(GateError::Unreadable {
            image: image.to_owned(),
        });
    }
    if !measured.replace('\r', "").split('\n').any(|l| l == version) {
        return Err(GateError::Unmeasured {
            version: version.to_owned(),
        });
    }
    Ok(format!("{version} (image {image})"))
}

/// What `bwrap --version` prints here, or nothing when it cannot be run, fails or is stopped by
/// the hang guard.
#[cfg(unix)]
#[must_use]
pub fn bwrap_version() -> String {
    crate::exec::bwrap_version()
}

/// The bed is Linux, so there is no version to read here.
#[cfg(not(unix))]
#[must_use]
pub fn bwrap_version() -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEASURED: &str = "# comment\r\nbubblewrap 0.12.0\r\n";

    fn gate(output: &str) -> Result<String, GateError> {
        check_bwrap(output, MEASURED, "img:dev")
    }

    #[test]
    fn accepts_a_measured_version() {
        assert_eq!(
            gate("bubblewrap 0.12.0\r\n").unwrap(),
            "bubblewrap 0.12.0 (image img:dev)"
        );
    }

    #[test]
    fn refuses_everything_else() {
        for output in [
            "",
            "bubblewrap ",
            "bubblewrap x",
            "bwrap 0.12.0",
            "bubblewrap 0.12.0\nbubblewrap 0.12.0",
            "warning\nbubblewrap 0.12.0",
        ] {
            assert!(
                matches!(gate(output), Err(GateError::Unreadable { .. })),
                "{output}"
            );
        }
        for output in ["bubblewrap 0.8.0", "bubblewrap 0.12", "bubblewrap 0.12.00"] {
            assert!(
                matches!(gate(output), Err(GateError::Unmeasured { .. })),
                "{output}"
            );
        }
    }

    #[test]
    fn the_repository_list_passes_the_gate() {
        let measured = include_str!("../../../scripts/live-e2e/measured-versions");
        assert!(check_bwrap("bubblewrap 0.12.0", measured, "i").is_ok());
        assert!(check_bwrap("bubblewrap 0.8.0", measured, "i").is_err());
    }
}
