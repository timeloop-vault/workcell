//! What the bed does around the checks: start and stop `workcell serve` and the git forge, end a
//! check run that is still going, wait for egress, render the opencode config and probe the
//! isolation of a throwaway container.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub mod egress;
pub(crate) mod forge;
pub mod isolation;
pub mod render;
pub mod start;
pub mod stop;
#[cfg(unix)]
pub(crate) mod stop_check;
pub(crate) mod sys;

/// `command` as `uid:gid` with no other group and nothing inheritable.
#[must_use]
pub fn drop_to<I>(uid: u32, gid: u32, command: I) -> Vec<OsString>
where
    I: IntoIterator,
    I::Item: Into<OsString>,
{
    let (uid, gid) = (uid.to_string(), gid.to_string());
    let fixed = [
        "setpriv",
        "--reuid",
        &uid,
        "--regid",
        &gid,
        "--clear-groups",
        "--inh-caps=-all",
        "--",
    ];
    let mut argv: Vec<OsString> = fixed.iter().map(OsString::from).collect();
    argv.extend(command.into_iter().map(Into::into));
    argv
}

/// The first directory of `path_var` that holds an executable `name`, as `command -v` finds it.
#[must_use]
pub fn find_on_path(
    path_var: &str,
    name: &str,
    is_executable: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    path_var
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(name))
        .find(|file| is_executable(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn words(argv: &[OsString]) -> String {
        let words: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
        words.join(" ")
    }

    #[test]
    fn the_drop_is_that_of_the_start_script() {
        assert_eq!(
            words(&drop_to(1002, 1000, ["x"])),
            "setpriv --reuid 1002 --regid 1000 --clear-groups --inh-caps=-all -- x"
        );
        // The gateway's is the one the checks use.
        assert_eq!(
            drop_to(1001, 1001, ["x"]),
            crate::identity::Identity::Gateway.argv(["x"])
        );
    }

    #[test]
    fn a_program_is_found_on_the_path_or_not() {
        let wanted = Path::new("/b").join("claude");
        let found = find_on_path("/a::/b", "claude", |p| p == wanted);
        assert_eq!(found, Some(wanted));
        assert_eq!(find_on_path("/a:/b", "claude", |_| false), None);
        assert_eq!(find_on_path("", "claude", |_| true), None);
    }
}
