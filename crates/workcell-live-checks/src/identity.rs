//! Who a process runs as, with the `setpriv` arguments the bed scripts use.

use std::ffi::OsString;

/// The uids of the unit (ADR-0022).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identity {
    /// As the caller is: no `setpriv`.
    Root,
    /// uid 1000.
    Harness,
    /// uid 1001.
    Gateway,
    /// uid 1002, with the harness group.
    Serve,
}

impl Identity {
    /// The identity the driver starts check `n` with.
    #[must_use]
    pub fn for_check(n: u8) -> Self {
        if n == 4 { Self::Serve } else { Self::Root }
    }

    fn setpriv_args(self) -> &'static [&'static str] {
        match self {
            Self::Root => &[],
            Self::Harness => &[
                "--reuid",
                "1000",
                "--regid",
                "1000",
                "--clear-groups",
                "--inh-caps=-all",
            ],
            Self::Gateway => &[
                "--reuid",
                "1001",
                "--regid",
                "1001",
                "--clear-groups",
                "--inh-caps=-all",
            ],
            Self::Serve => &[
                "--reuid",
                "1002",
                "--regid",
                "1002",
                "--groups",
                "1000",
                "--inh-caps=-all",
            ],
        }
    }

    /// The argument vector that runs `command` as this identity.
    #[must_use]
    pub fn argv<I>(self, command: I) -> Vec<OsString>
    where
        I: IntoIterator,
        I::Item: Into<OsString>,
    {
        let mut argv: Vec<OsString> = Vec::new();
        if self != Self::Root {
            argv.push("setpriv".into());
            argv.extend(self.setpriv_args().iter().map(OsString::from));
            argv.push("--".into());
        }
        argv.extend(command.into_iter().map(Into::into));
        argv
    }
}

/// The argument vector that runs `command` as serve with `SETUID` and `SETGID`, inheritable and
/// ambient. serve itself is started so, and a reader of serve's `/proc/<pid>/environ` needs every
/// capability of the target, or the kernel refuses even the same uid.
#[must_use]
pub fn serve_with_caps<I>(command: I) -> Vec<OsString>
where
    I: IntoIterator,
    I::Item: Into<OsString>,
{
    let mut argv: Vec<OsString> = [
        "setpriv",
        "--reuid",
        "1002",
        "--regid",
        "1002",
        "--groups",
        "1000",
        "--inh-caps",
        "+setuid,+setgid",
        "--ambient-caps",
        "+setuid,+setgid",
        "--",
    ]
    .map(OsString::from)
    .to_vec();
    argv.extend(command.into_iter().map(Into::into));
    argv
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(identity: Identity) -> String {
        identity
            .argv(["cmd", "arg"])
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn setpriv_argument_lists() {
        assert_eq!(line(Identity::Root), "cmd arg");
        assert_eq!(
            line(Identity::Harness),
            "setpriv --reuid 1000 --regid 1000 --clear-groups --inh-caps=-all -- cmd arg"
        );
        assert_eq!(
            line(Identity::Gateway),
            "setpriv --reuid 1001 --regid 1001 --clear-groups --inh-caps=-all -- cmd arg"
        );
        assert_eq!(
            line(Identity::Serve),
            "setpriv --reuid 1002 --regid 1002 --groups 1000 --inh-caps=-all -- cmd arg"
        );
    }

    #[test]
    fn serve_with_caps_gives_the_full_line_argument_by_argument() {
        let expected = [
            "setpriv",
            "--reuid",
            "1002",
            "--regid",
            "1002",
            "--groups",
            "1000",
            "--inh-caps",
            "+setuid,+setgid",
            "--ambient-caps",
            "+setuid,+setgid",
            "--",
            "cmd",
            "arg",
        ]
        .map(OsString::from);
        assert_eq!(serve_with_caps(["cmd", "arg"]), expected);
    }

    #[test]
    fn only_check_4_leaves_root() {
        for n in 1..=crate::summary::CHECKS {
            let expected = if n == 4 {
                Identity::Serve
            } else {
                Identity::Root
            };
            assert_eq!(Identity::for_check(n), expected);
        }
    }
}
