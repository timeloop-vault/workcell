//! Container mode's copy of the token and the token-state record, which pod mode uses too (O10,
//! S2, S4, S6, E1, E5, D1). The copy is under the work dir, and that is all the proof it needs.
//!
//! `<work>/secret` (0700, root) holds `wce2e` (0755), which holds `token`, `forge-basic`,
//! `forge-api` and `ci-start`, all of the gateway uid with mode 0400.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::Claim;
use crate::files::{make_dir, remove_tree, write_new};
use crate::secrets::{CI_START, FORGE_API, FORGE_BASIC, Token, TokenState};
use crate::stage::{Chown, GATEWAY_ID};
use crate::teardown::Outcome;
use crate::work::WorkDir;

/// The directory of the copy in the work dir.
const TREE: &str = "secret";
/// The directory in [`TREE`] that the unit gets.
const INNER: &str = "wce2e";
/// The file in the work dir that holds the token state.
pub(crate) const STATE: &str = "token-state";

/// Why the token copy or the token state cannot be written or removed. It never holds content.
#[derive(Debug, thiserror::Error)]
#[error("cannot use {}: {source}", .path.display())]
pub struct TokenCopyError {
    path: PathBuf,
    source: io::Error,
}

fn at<T>(path: &Path, result: io::Result<T>) -> Result<T, TokenCopyError> {
    result.map_err(|source| TokenCopyError {
        path: path.to_path_buf(),
        source,
    })
}

/// Makes the copy anew and returns the directory to mount read-only at `/run/secrets/wce2e`. The
/// state record is removed first and written last, so it never describes another copy.
///
/// After an error it leaves what is there, and the caller must then call [`remove`] (E1). A later
/// `make` or `remove` recovers from any point.
///
/// # Errors
///
/// Something cannot be removed, written or given to the gateway uid.
pub fn make(
    work: &WorkDir,
    token: &Token,
    chown: &mut Chown<'_>,
) -> Result<PathBuf, TokenCopyError> {
    clear_state(work)?;
    let tree = work.path().join(TREE);
    at(&tree, remove_tree(&tree))?;
    at(&tree, make_dir(&tree, 0o700))?;
    let inner = tree.join(INNER);
    at(&inner, make_dir(&inner, 0o755))?;
    for (name, bytes) in [
        ("token", token.secret.expose()),
        ("forge-basic", FORGE_BASIC.as_bytes()),
        ("forge-api", FORGE_API.as_bytes()),
        ("ci-start", CI_START.as_bytes()),
    ] {
        let file = inner.join(name);
        at(&file, write_new(&file, 0o400, bytes))?;
        at(&file, chown(&file, GATEWAY_ID, GATEWAY_ID))?;
    }
    write_state(work, token.state)?;
    Ok(inner)
}

/// Removes the copy and the state record, and tries both even if one fails. In a work dir at
/// `path` that is not ours it deletes nothing, and fails if a copy may be there.
#[must_use]
pub fn remove(work: &Claim<WorkDir>, path: &Path) -> Outcome {
    remove_by(work, path, remove_tree)
}

/// [`remove`]; a test passes its own remover, as nothing else stops root from removing.
fn remove_by(
    work: &Claim<WorkDir>,
    path: &Path,
    remover: impl Fn(&Path) -> io::Result<()>,
) -> Outcome {
    let work = match work {
        Claim::Ours(work) => work,
        Claim::Absent => return Outcome::Nothing("no work dir, so no token copy".into()),
        Claim::Foreign(why) => {
            let tree = path.join(TREE);
            return if is_gone(&tree) {
                Outcome::LeftAlone(format!("{why}; left alone"))
            } else {
                Outcome::Failed(format!("{why}; {}", not_removed(&tree)))
            };
        }
        Claim::Unknown(why) => return Outcome::Failed(why.clone()),
    };
    let (tree, state) = (work.path().join(TREE), work.path().join(STATE));
    let shown = format!("the token copy {} and {}", tree.display(), state.display());
    if is_gone(&tree) && is_gone(&state) {
        return Outcome::Nothing(format!("no {}", shown.trim_start_matches("the ")));
    }
    let tree_removed = remover(&tree);
    let state_removed = remover(&state);
    let mut failed = Vec::new();
    if let Err(e) = tree_removed {
        failed.push(format!("{}: {e}", not_removed(&tree)));
    }
    if let Err(e) = state_removed {
        failed.push(format!("cannot remove {}: {e}", state.display()));
    }
    if failed.is_empty() {
        Outcome::Done(format!("removed {shown}"))
    } else {
        Outcome::Failed(failed.join("; "))
    }
}

/// The loud line for a copy that stays.
fn not_removed(tree: &Path) -> String {
    format!(
        "COULD NOT REMOVE THE TOKEN COPY {}; remove it by hand",
        tree.display()
    )
}

/// Whether there is surely nothing at `path`.
fn is_gone(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// Records the token state in place of any older record.
///
/// # Errors
///
/// The record cannot be written.
pub fn write_state(work: &WorkDir, state: TokenState) -> Result<(), TokenCopyError> {
    clear_state(work)?;
    let record = work.path().join(STATE);
    let line = format!("{}\n", state.as_str());
    at(&record, write_new(&record, 0o600, line.as_bytes()))
}

/// Removes the token-state record. None is fine.
///
/// # Errors
///
/// The record is there and cannot be removed.
pub fn clear_state(work: &WorkDir) -> Result<(), TokenCopyError> {
    let record = work.path().join(STATE);
    at(&record, remove_tree(&record))
}

/// The recorded token state. `None`: there is no record, it cannot be read, or it says neither.
#[must_use]
pub fn read_state(work: &WorkDir) -> Option<TokenState> {
    let mut text = fs::read(work.path().join(STATE)).ok()?;
    text.retain(|b| !b"\r\n".contains(b));
    [TokenState::Real, TokenState::Placeholder]
        .into_iter()
        .find(|state| state.as_str().as_bytes() == text)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use workcell_testkit::TempDir;

    use super::*;
    use crate::paths::Host;
    use crate::settings::Bed;

    #[test]
    fn a_tree_that_stays_is_said_loudly_and_the_state_still_goes() {
        let tmp = TempDir::new("live-host-token-remove");
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let host = Host {
            root_uid: tmp.path().metadata().unwrap().uid(),
            trust_root: tmp.path().to_path_buf(),
            ..Host::real()
        };
        let path = tmp.path().join("work");
        let work = WorkDir::prepare(&host, Bed::Container, &path).unwrap();
        let (tree, state) = (path.join(TREE), path.join(STATE));
        fs::create_dir(&tree).unwrap();
        write_state(&work, TokenState::Real).unwrap();
        let got = remove_by(&Claim::Ours(work), &path, |p| {
            if p == tree {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                remove_tree(p)
            }
        });
        let Outcome::Failed(why) = got else {
            panic!("{got:?}");
        };
        let loud = format!(
            "COULD NOT REMOVE THE TOKEN COPY {}; remove it by hand",
            tree.display()
        );
        assert!(why.starts_with(&loud), "{why}");
        assert!(!state.exists() && tree.exists());
    }
}
