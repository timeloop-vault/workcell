//! `isolation-probe`: what bwrap and srt can do as the harness uid in this container, one run per
//! way the container was made (`--systempaths`). The answers decide nothing; they are recorded.
//!
//! The probe runs as uid 1000 under the hang guard.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use super::sys;
use crate::identity::Identity;
use crate::redact::Redactor;
use crate::run::Output;
use crate::verdict::ChildExit;

/// Hidden: the probe itself, as uid 1000.
pub(crate) const INNER: &str = "probe-inner";
/// Hidden: what the probe runs inside bwrap with a fresh `/proc`.
pub(crate) const PROC: &str = "probe-proc";

const HARNESS: u32 = 1000;
const WRITABLE: &str = "/tmp/wce2e-probe";
const SETTINGS: &str = "/tmp/wce2e-probe.json";
const SETTINGS_JSON: &str = "{\"network\":{\"allowedDomains\":[\"example.org\"],\
\"deniedDomains\":[]},\"filesystem\":{\"denyRead\":[],\"allowWrite\":[\"/tmp/wce2e-probe\"],\
\"denyWrite\":[]}}";
const IDENTITY_MAP: &str = "0 0 4294967295";
/// How much of an output is shown.
const SHOWN: usize = 300;

/// How the container was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Systempaths {
    Masked,
    Unconfined,
}

impl Systempaths {
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "masked" => Some(Self::Masked),
            "unconfined" => Some(Self::Unconfined),
            _ => None,
        }
    }

    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Masked => "masked",
            Self::Unconfined => "unconfined",
        }
    }
}

/// A command that ran: its exit code (`None` for a signal) and output. `Err` says why it did not.
pub type Ran = Result<(Option<i32>, String), String>;

/// What was gathered.
#[derive(Clone, Debug)]
pub struct Facts {
    pub id: String,
    pub uid_map: Result<String, String>,
    pub label: String,
    pub own_ns: Result<String, String>,
    pub userns: Ran,
    pub fresh_proc: Ran,
    pub srt: Ran,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    /// It could not be asked.
    Unknown,
}

impl Answer {
    fn word(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Unknown => "unknown",
        }
    }
}

/// Lines joined with ` | `, cut short.
#[must_use]
pub fn one_line(text: &str) -> String {
    let joined = text.trim_end_matches('\n').replace('\n', " | ");
    joined.chars().take(SHOWN).collect()
}

fn answer(ran: &Ran, yes: impl Fn(&str) -> bool) -> (Answer, String) {
    match ran {
        Err(why) => (Answer::Unknown, why.clone()),
        Ok((Some(0), out)) if yes(&one_line(out)) => (Answer::Yes, one_line(out)),
        Ok((code, out)) => {
            let code = code.map_or_else(|| "signal".into(), |c| c.to_string());
            (
                Answer::No,
                format!("exit {code}, output: {}", one_line(out)),
            )
        }
    }
}

/// The lines to print, and whether every question could be asked.
#[must_use]
pub fn judge(facts: &Facts, systempaths: Systempaths) -> (Vec<String>, bool) {
    let name = systempaths.word();
    let shown = |r: &Result<String, String>| r.clone().unwrap_or_else(|why| why);
    let (uid_map, own) = (shown(&facts.uid_map), shown(&facts.own_ns));
    let mut lines = vec![format!(
        "PROBE {name}/context: id: {}; uid_map: {uid_map}; own user ns: {own}; apparmor label: {}",
        facts.id, facts.label
    )];
    let (mut a, mut a_said) = answer(&facts.userns, |out| {
        out.starts_with("user:[") && out.ends_with(']') && out != own
    });
    if let Err(why) = &facts.own_ns {
        (a, a_said) = (Answer::Unknown, why.clone());
    }
    let (b, b_said) = answer(&facts.fresh_proc, |out| out.starts_with("pid1="));
    let (s, s_said) = answer(&facts.srt, |out| out.contains("srt-ok"));
    for (what, got, said, yes) in [
        (
            "a-bwrap-userns",
            a,
            a_said,
            "bwrap --unshare-user ran in a namespace of its own: ",
        ),
        (
            "b-fresh-proc",
            b,
            b_said,
            "bwrap --unshare-pid --proc /proc ran: ",
        ),
        ("srt", s, s_said, "srt ran a command: "),
    ] {
        let lead = if got == Answer::Yes { yes } else { "" };
        lines.push(format!(
            "PROBE {name}/{what}: {} - {lead}{said}",
            got.word()
        ));
    }
    lines.push(format!(
        "ANSWER (a) bwrap --unshare-user gets its own user namespace: {name}={}",
        a.word()
    ));
    lines.push(format!(
        "ANSWER (b) bwrap can mount a fresh /proc (--unshare-pid --proc /proc): {name}={}",
        b.word()
    ));
    lines.push(format!(
        "ANSWER (srt) srt runs a command: {name}={}",
        s.word()
    ));
    let systempaths = match (systempaths, s) {
        (_, Answer::Unknown) => "unknown: srt could not be run",
        (Systempaths::Masked, Answer::Yes) => {
            "not needed: srt works with the Docker default masked paths"
        }
        (Systempaths::Masked, Answer::No) => {
            "srt fails with the Docker default masked paths; see the unconfined run"
        }
        (Systempaths::Unconfined, Answer::Yes) => {
            "srt works with systempaths=unconfined; it is needed only if the masked run says no"
        }
        (Systempaths::Unconfined, Answer::No) => {
            "not enough: srt fails with systempaths=unconfined too"
        }
    };
    lines.push(format!("ANSWER (systempaths) {systempaths}"));
    lines.push(match &facts.uid_map {
        Ok(map) if map == IDENTITY_MAP => format!(
            "ANSWER (userns) the container has no user namespace of its own: uid_map is the \
             identity map '{map}'; uid 1000 inside is uid 1000 on the host"
        ),
        Ok(map) => {
            format!("ANSWER (userns) the container has its own user namespace: uid_map '{map}'")
        }
        Err(why) => format!("ANSWER (userns) unknown: {why}"),
    });
    let asked = ![a, b, s].contains(&Answer::Unknown) && facts.uid_map.is_ok();
    (lines, asked)
}

fn ran(program: &str, args: &[&str]) -> Ran {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program} could not be run: {e}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.code(), text))
}

fn read(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))
}

fn srt() -> Ran {
    std::fs::create_dir_all(WRITABLE)
        .and_then(|()| std::fs::write(SETTINGS, SETTINGS_JSON))
        .map_err(|e| format!("cannot write the srt settings: {e}"))?;
    ran("srt", &["--settings", SETTINGS, "--", "echo", "srt-ok"])
}

fn gather() -> Facts {
    let words = |text: String| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let fresh_proc = std::env::current_exe()
        .map_err(|e| format!("this program's path cannot be told: {e}"))
        .and_then(|exe| {
            let exe = exe.to_string_lossy().into_owned();
            ran(
                "bwrap",
                &[
                    "--unshare-user",
                    "--unshare-pid",
                    "--ro-bind",
                    "/",
                    "/",
                    "--proc",
                    "/proc",
                    &exe,
                    PROC,
                ],
            )
        });
    Facts {
        id: ran("id", &[]).map_or_else(|why| why, |(_, out)| one_line(&out)),
        uid_map: read("/proc/self/uid_map").map(words),
        label: read("/proc/self/attr/current")
            .map_or_else(|why| why, |text| one_line(&text.replace('\0', ""))),
        own_ns: std::fs::read_link("/proc/self/ns/user")
            .map(|link| link.to_string_lossy().into_owned())
            .map_err(|e| format!("cannot read the own user namespace: {e}")),
        userns: ran(
            "bwrap",
            &[
                "--unshare-user",
                "--ro-bind",
                "/",
                "/",
                "readlink",
                "/proc/self/ns/user",
            ],
        ),
        fresh_proc,
        srt: srt(),
    }
}

/// [`PROC`]: who is pid 1 here, and how many processes are listed.
pub(crate) fn proc_line(proc: &Path) -> io::Result<String> {
    let init = std::fs::read_to_string(proc.join("1/comm"))?;
    let mut entries = 0;
    for entry in std::fs::read_dir(proc)? {
        let name = entry?.file_name();
        let numeric = name
            .to_string_lossy()
            .starts_with(|c: char| c.is_ascii_digit());
        entries += u32::from(numeric);
    }
    Ok(format!(
        "pid1={} numeric_entries={entries}",
        init.trim_end()
    ))
}

/// [`INNER`].
pub(crate) fn inner(systempaths: Systempaths) -> u8 {
    let (lines, asked) = judge(&gather(), systempaths);
    for line in lines {
        println!("{line}");
    }
    u8::from(!asked)
}

/// Whom to run the probe as, from the uid this runs as.
///
/// # Errors
///
/// For a uid that cannot ask for the harness uid.
pub fn probe_identity(euid: Option<u32>) -> Result<Identity, String> {
    match euid {
        Some(0) => Ok(Identity::Harness),
        Some(HARNESS) => Ok(Identity::Root),
        other => Err(format!(
            "isolation-probe must run as uid 0 or {HARNESS}, not {other:?}"
        )),
    }
}

/// `isolation-probe`. Exit 0 when every question was asked, whatever the answers are.
pub(crate) fn run(systempaths: Systempaths, out: &mut dyn io::Write) -> u8 {
    let redactor = Redactor::default();
    let mut output = Output::new(&redactor, out);
    let identity = match probe_identity(sys::euid()) {
        Ok(identity) => identity,
        Err(why) => {
            output.text(&why);
            return 1;
        }
    };
    let args = [
        INNER.to_owned(),
        "--systempaths".to_owned(),
        systempaths.word().to_owned(),
    ];
    match sys::guarded(identity, &args, &mut |line| output.emit(line)) {
        Ok(ChildExit::Code(code)) => u8::try_from(code).unwrap_or(1),
        Ok(other) => {
            output.text(&format!(
                "isolation-probe: did not end by itself ({other:?})"
            ));
            1
        }
        Err(error) => {
            output.text(&format!("isolation-probe: could not be run: {error}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Facts {
        Facts {
            id: "uid=1000".into(),
            uid_map: Ok(IDENTITY_MAP.into()),
            label: "workcell-srt (enforce)".into(),
            own_ns: Ok("user:[1]".into()),
            userns: Ok((Some(0), "user:[2]\n".into())),
            fresh_proc: Ok((Some(0), "pid1=bwrap numeric_entries=2\n".into())),
            srt: Ok((Some(0), "srt-ok\n".into())),
        }
    }

    fn text(facts: &Facts, how: Systempaths) -> (String, bool) {
        let (lines, asked) = judge(facts, how);
        (lines.join("\n"), asked)
    }

    #[test]
    fn all_yes() {
        let (out, asked) = text(&good(), Systempaths::Masked);
        assert!(asked);
        for line in [
            "own user namespace: masked=yes",
            "(--unshare-pid --proc /proc): masked=yes",
            "srt runs a command: masked=yes",
            "(systempaths) not needed",
            "no user namespace of its own",
        ] {
            assert!(out.contains(line), "{line}: {out}");
        }
    }

    #[test]
    fn each_question_can_be_no_or_unknown() {
        let no = |change: &dyn Fn(&mut Facts), line: &str| {
            let mut facts = good();
            change(&mut facts);
            let (out, asked) = text(&facts, Systempaths::Unconfined);
            assert!(asked && out.contains(line), "{line}: {out}");
        };
        let a = "own user namespace: unconfined=no";
        no(&|f| f.userns = Ok((Some(0), "user:[1]".into())), a);
        no(&|f| f.userns = Ok((Some(1), "user:[2]".into())), a);
        no(&|f| f.userns = Ok((Some(0), String::new())), a);
        no(&|f| f.userns = Ok((Some(0), "bwrap: no".into())), a);
        let b = "/proc): unconfined=no";
        no(&|f| f.fresh_proc = Ok((Some(1), "pid1=x".into())), b);
        no(&|f| f.fresh_proc = Ok((Some(0), String::new())), b);
        let s = "(systempaths) not enough";
        no(&|f| f.srt = Ok((Some(1), "srt-ok".into())), s);
        no(&|f| f.srt = Ok((None, String::new())), s);
        no(
            &|f| f.uid_map = Ok("0 100000 65536".into()),
            "has its own user namespace",
        );
        let unknown = |change: &dyn Fn(&mut Facts)| {
            let mut facts = good();
            change(&mut facts);
            let (out, asked) = text(&facts, Systempaths::Masked);
            assert!(!asked && out.contains("unknown"), "{out}");
        };
        unknown(&|f| f.userns = Err("no bwrap".into()));
        unknown(&|f| f.own_ns = Err("no link".into()));
        unknown(&|f| f.fresh_proc = Err("no bwrap".into()));
        unknown(&|f| f.srt = Err("no srt".into()));
        unknown(&|f| f.uid_map = Err("unreadable".into()));
    }

    #[test]
    fn output_is_one_short_line() {
        assert_eq!(one_line("a\nb\n"), "a | b");
        assert_eq!(one_line(&"x".repeat(400)).len(), SHOWN);
    }

    #[test]
    fn who_probes() {
        assert_eq!(probe_identity(Some(0)), Ok(Identity::Harness));
        assert_eq!(probe_identity(Some(1000)), Ok(Identity::Root));
        for other in [Some(1001), None] {
            assert!(probe_identity(other).is_err());
        }
    }
}
