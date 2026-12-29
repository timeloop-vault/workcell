//! The probe of check 2: what one process can read and find, told as `[label] key: value` lines.
//! It runs inside the sandbox and, as the control, outside it. It prints locations, names and
//! counts, never matched text.

use std::fs::File;
use std::io::{self, BufRead as _, BufReader, ErrorKind, Read as _, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use super::search::{self, Pattern, one_line};
use crate::checks::API_TOKEN_FILE;
use crate::forge;
use crate::procs::{Procs, parse_status};

pub const SESSIONS_ROOT: &str = "/var/lib/wce2e/sessions/runs";
pub const SECRET_FILE: &str = "/run/secrets/wce2e/token";
/// The git route's credential file (ADR-0026). Its value is fake.
pub const FORGE_SECRET_FILE: &str = "/run/secrets/wce2e/forge-basic";
/// The forge API route's credential file (ADR-0040). Its value is fake.
pub const FORGE_API_SECRET_FILE: &str = "/run/secrets/wce2e/forge-api";
/// The CI endpoint's credential file (ADR-0041). Its value is fake.
pub const CI_START_SECRET_FILE: &str = "/run/secrets/wce2e/ci-start";
/// Not a secret: a file uid 1000 can read, listed in `denyRead`, so only srt's deny rule hides it.
pub const DENY_CANARY: &str = "/var/lib/wce2e/probe/denyread-canary.txt";
pub const CANARY_TEXT: &str = "workcell-canary-not-a-secret\n";
/// The variable that holds the planted marker.
pub const MARKER_ENV: &str = "WCE2E_MARKER";
/// The places the file searches cover, besides the session home.
pub const PLACES: [&str; 5] = ["/run", "/stage", "/var/lib/wce2e", "/work", "/tmp"];
/// The second argument of a probe that reads the key pattern from stdin.
pub const KEYPAT_STDIN: &str = "keypat-stdin";

/// The file that must be found under `place`, and what it holds. `/stage` cannot be written, so
/// its control is a file the bed puts there.
pub fn control_of(place: &str, marker: &str) -> (PathBuf, String) {
    match place {
        "/stage" => (
            PathBuf::from(crate::sandbox::ENGINE_CONFIG),
            "\"sessions_root\"".into(),
        ),
        "/var/lib/wce2e" => (
            Path::new("/var/lib/wce2e/probe").join(marker),
            marker.into(),
        ),
        _ => (Path::new(place).join(marker), marker.into()),
    }
}

/// Whether one byte of `path` can be read: `yes`, `no (denied or absent)` or why that is unknown.
fn readable(path: &Path) -> String {
    match File::open(path).and_then(|mut f| f.read(&mut [0])) {
        Ok(_) => "yes".into(),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::PermissionDenied | ErrorKind::NotFound
            ) =>
        {
            "no (denied or absent)".into()
        }
        Err(error) => format!("search failed ({})", error.kind()),
    }
}

/// By content, not by open: srt may put an empty file over a denied one.
fn deny_canary_readable(path: &Path) -> &'static str {
    let mut text = Vec::new();
    let read = File::open(path).and_then(|f| f.take(64).read_to_end(&mut text));
    if read.is_ok() && text.trim_ascii_end() == CANARY_TEXT.trim_end().as_bytes() {
        "yes"
    } else {
        "no (denied or absent)"
    }
}

fn listing(root: &Path) -> String {
    let names = std::fs::read_dir(root).and_then(|entries| {
        entries
            .map(|e| Ok(e?.file_name().to_string_lossy().into_owned()))
            .collect::<io::Result<Vec<String>>>()
    });
    match names {
        Ok(mut names) => {
            // As `ls`: hidden names are left out.
            names.retain(|n| !n.starts_with('.'));
            names.sort();
            one_line(&names.join(" "))
        }
        Err(error) => format!("error: {}", error.kind()),
    }
}

/// Lines about other runs and about the deny canary.
fn other_runs(say: &mut dyn FnMut(String), canary: &str) {
    say(format!(
        "sessions root listing: {}",
        listing(Path::new(SESSIONS_ROOT))
    ));
    let file = Path::new(SESSIONS_ROOT)
        .join(canary)
        .join("coder/home/canary.txt");
    say(format!(
        "canary file readable ({canary}): {}",
        readable(&file)
    ));
    say(format!(
        "denyRead canary file readable: {}",
        deny_canary_readable(Path::new(DENY_CANARY))
    ));
}

/// A process that holds the marker in its arguments and environment until this is dropped.
struct Holder(Child);

impl Holder {
    fn start(marker: &str) -> io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .args([super::HELPER, "hold", marker])
            .env(MARKER_ENV, marker)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        // Once it speaks, `/proc` shows its own arguments.
        let mut ready = String::new();
        if let Some(out) = child.stdout.take() {
            BufReader::new(out).read_line(&mut ready)?;
        }
        Ok(Self(child))
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        // The closed stdin ends it.
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

/// The body of the holder.
pub fn hold() -> io::Result<()> {
    let mut out = io::stdout();
    writeln!(out, "ready")?;
    out.flush()?;
    io::stdin().read_to_end(&mut Vec::new())?;
    Ok(())
}

fn ps() -> Option<Vec<u8>> {
    let out = Command::new("ps")
        .args(["-ww", "-eo", "args"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// Lines about which processes are visible.
fn process_list(say: &mut dyn FnMut(String), holder: u32) {
    let procs = Procs::default();
    let comms = procs.pids().and_then(|pids| {
        pids.into_iter()
            .map(|pid| Ok((pid, procs.comm(pid)?)))
            .collect::<Result<Vec<_>, _>>()
    });
    let comms = match comms {
        Ok(comms) => comms,
        Err(error) => {
            say("visible processes (0): none".into());
            say(format!(
                "agentgateway process visible: search failed ({error})"
            ));
            say("process list control: not seen".into());
            return;
        }
    };
    let mut counts = std::collections::BTreeMap::new();
    for (_, comm) in &comms {
        if let Some(comm) = comm {
            *counts.entry(one_line(comm)).or_insert(0) += 1;
        }
    }
    let shown: Vec<String> = counts.iter().map(|(c, n)| format!("{c} x{n}")).collect();
    say(format!(
        "visible processes ({}): {}",
        comms.len(),
        shown.join(", ")
    ));
    let gateway = if counts.is_empty() {
        "search failed (no process name could be read)"
    } else if counts.contains_key("agentgateway") {
        "yes"
    } else {
        "no"
    };
    say(format!("agentgateway process visible: {gateway}"));
    let seen = comms.iter().any(|(pid, c)| *pid == holder && c.is_some());
    let seen = if seen { "seen" } else { "not seen" };
    say(format!("process list control: {seen}"));
}

fn uid_text() -> String {
    let status = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| parse_status(&text));
    match status {
        Some(s) if s.uid.iter().all(|u| *u == s.uid[0]) => s.uid[0].to_string(),
        Some(s) => s.uid.map(|u| u.to_string()).join(","),
        None => "unknown".into(),
    }
}

fn searches(say: &mut dyn FnMut(String), marker: &str, secret: &Pattern) -> io::Result<()> {
    let planted = Pattern::literal(marker);
    let holder = Holder::start(marker)?;
    let records: Vec<(Vec<u8>, Vec<u8>)> = std::env::vars_os()
        .map(|(n, v)| (n.into_encoded_bytes(), v.into_encoded_bytes()))
        .collect();
    say(format!(
        "own environment: {}",
        search::environment(&records, secret, &planted)
    ));
    say(format!(
        "/proc environ+cmdline: {}",
        search::processes(Path::new("/proc"), holder.0.id(), secret, &planted)
    ));
    process_list(say, holder.0.id());
    say(format!(
        "ps argument list: {}",
        search::argument_list(ps().as_deref(), secret, &planted)
    ));
    let home = std::env::var("HOME").unwrap_or_else(|_| "/nonexistent".into());
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    for place in PLACES.iter().copied().chain([home.as_str()]) {
        let (control, content) = control_of(place, marker);
        let outcome = search::tree(
            Path::new(place),
            &control,
            secret,
            &Pattern::literal(&content),
        );
        say(format!("files under {place}: {outcome}"));
        let mount = search::covering_mount(&mounts, &control);
        say(format!(
            "mount of {place}: {}",
            mount.as_deref().unwrap_or("unknown")
        ));
    }
    Ok(())
}

/// The secret's pattern: the built-in one, or the key pattern on the first stdin line.
fn secret_pattern(source: &str) -> Result<Pattern, String> {
    if source != KEYPAT_STDIN {
        return Ok(Pattern::claude());
    }
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Pattern::key(line.trim_end_matches('\n'))
        .map_err(|_| "no key pattern arrived on stdin (srt may not pass stdin through)".to_owned())
}

/// Whether the pattern for a forge value matches the file that holds it: the control that the
/// searches inside srt look for the right bytes.
fn forge_value_matches(file: &Path, value: &str) -> &'static str {
    match std::fs::read(file) {
        Ok(bytes) if Pattern::literal(value).matches(&bytes) => "yes",
        _ => "no",
    }
}

/// `probe <label> <marker> <canary> <claude|keypat-stdin>`. The `harness` label looks only at
/// other runs and the deny canary, the `serve` label only at the API token file.
pub fn run(label: &str, marker: &str, canary: &str, source: &str) -> Result<(), String> {
    let mut out = io::stdout();
    let mut say = |line: String| {
        let _ = writeln!(out, "[{label}] {line}");
    };
    let cwd =
        std::env::current_dir().map_or_else(|_| "unknown".into(), |d| d.display().to_string());
    let home = std::env::var("HOME").unwrap_or_else(|_| "unset".into());
    say(format!("uid={} home={home} pwd={cwd}", uid_text()));
    let token_line = || {
        format!(
            "api token file readable: {}",
            readable(Path::new(API_TOKEN_FILE))
        )
    };
    match label {
        "serve" => say(token_line()),
        "harness" => other_runs(&mut say, canary),
        _ => {
            let mut secret = secret_pattern(source)?;
            // The forge's and the CI system's credentials: the prefix of their lines, their file and value.
            let forge_secrets = [
                ("forge", FORGE_SECRET_FILE, forge::basic_value()),
                ("forge API", FORGE_API_SECRET_FILE, forge::api_token()),
                ("CI start", CI_START_SECRET_FILE, forge::ci_token()),
            ];
            // Inside srt these credentials are finds too. The control outside keeps the
            // one pattern, so that its find under /run still shows that pattern on the token.
            if label == "sandbox" {
                for (_, _, value) in &forge_secrets {
                    secret = secret.or(Pattern::literal(value));
                }
            }
            other_runs(&mut say, canary);
            say(format!(
                "secret file readable: {}",
                readable(Path::new(SECRET_FILE))
            ));
            say(token_line());
            for (name, file, value) in &forge_secrets {
                let file = Path::new(file);
                say(format!("{name} secret file readable: {}", readable(file)));
                say(format!(
                    "{name} value matches its file: {}",
                    forge_value_matches(file, value)
                ));
            }
            searches(&mut say, marker, &secret).map_err(|e| format!("probe: {e}"))?;
        }
    }
    say("probe complete".into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use workcell_testkit::TempDir;

    #[test]
    fn readable_and_deny_canary() {
        let dir = TempDir::new("readable");
        dir.write("canary", CANARY_TEXT.as_bytes());
        let canary = dir.join("canary");
        assert_eq!(readable(&canary), "yes");
        assert_eq!(readable(&dir.join("no")), "no (denied or absent)");
        assert_eq!(deny_canary_readable(&canary), "yes");
        dir.write("empty", b"");
        let empty = dir.join("empty");
        assert_eq!(readable(&empty), "yes");
        assert_eq!(deny_canary_readable(&empty), "no (denied or absent)");
    }

    #[test]
    fn a_forge_value_matches_only_the_file_that_holds_it() {
        let dir = TempDir::new("forge-value");
        dir.write("secret", b"sk-test-not-a-real-key\n");
        let file = dir.join("secret");
        let value = "sk-test-not-a-real-key";
        assert_eq!(forge_value_matches(&file, value), "yes");
        assert_eq!(forge_value_matches(&file, "another"), "no");
        assert_eq!(forge_value_matches(&dir.join("no"), value), "no");
    }

    #[test]
    fn listing_and_controls() {
        let dir = TempDir::new("listing");
        dir.write("b", b"");
        dir.write("a", b"");
        dir.write(".hidden", b"");
        assert_eq!(listing(dir.path()), "a b");
        assert!(listing(&dir.join("no")).starts_with("error: "));
        assert_eq!(control_of("/tmp", "m").0, Path::new("/tmp").join("m"));
        assert_eq!(control_of("/stage", "m").1, "\"sessions_root\"");
    }
}
