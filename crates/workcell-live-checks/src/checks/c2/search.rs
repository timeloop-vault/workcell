//! The searches of check 2. Each looks for the secret's pattern and, with the same code, for a
//! planted marker that it must find.

use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

use crate::procs::{Procs, parse_stat};
use crate::secrets::{SecretsError, key_pattern_chars};

/// The errno of a read from a process that just ended.
const ESRCH: i32 = 3;
const CHUNK: usize = 64 * 1024;
/// The most paths a `FOUND` line names.
const SHOWN: usize = 5;

/// The end of an outcome, by what became of the positive control.
pub const CONTROL_SEEN: &str = ", control seen";
pub const CONTROL_NOT_SEEN: &str = ", control not seen";
/// The control file itself cannot be seen from here.
pub const CONTROL_NOT_VISIBLE: &str = ", control not visible";

/// A set of bytes.
#[derive(Clone, Copy, Default)]
struct ByteSet([u64; 4]);

impl ByteSet {
    fn add(&mut self, byte: u8) {
        self.0[usize::from(byte >> 6)] |= 1 << (byte & 63);
    }

    fn of(byte: u8) -> Self {
        let mut set = Self::default();
        set.add(byte);
        set
    }

    fn has(&self, byte: u8) -> bool {
        self.0[usize::from(byte >> 6)] & (1 << (byte & 63)) != 0
    }
}

/// Runs of byte sets, any one of which is a match. A key pattern stays one set per character: the key is never in one piece.
pub struct Pattern(Vec<Vec<ByteSet>>);

impl Pattern {
    /// `sk-ant-[A-Za-z0-9_-]{8,}`: eight such characters after the prefix are a match.
    pub fn claude() -> Self {
        let mut class = ByteSet::default();
        (0..=u8::MAX)
            .filter(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
            .for_each(|b| class.add(b));
        let mut sets: Vec<ByteSet> = b"sk-ant-".iter().map(|&b| ByteSet::of(b)).collect();
        sets.extend([class; 8]);
        Self(vec![sets])
    }

    /// The bracketed API key pattern.
    pub fn key(pattern: &str) -> Result<Self, SecretsError> {
        let sets = key_pattern_chars(pattern)?.map(|c| c.map(ByteSet::of));
        Ok(Self(vec![sets.collect::<Result<_, _>>()?]))
    }

    /// A marker that is not a secret. It must not be empty.
    pub fn literal(text: &str) -> Self {
        Self(vec![text.bytes().map(ByteSet::of).collect()])
    }

    /// Either of the two.
    #[must_use]
    pub fn or(mut self, other: Self) -> Self {
        self.0.extend(other.0);
        self
    }

    pub fn matches(&self, bytes: &[u8]) -> bool {
        self.0.iter().any(|run| {
            bytes
                .windows(run.len().max(1))
                .any(|window| run.iter().zip(window).all(|(set, &b)| set.has(b)))
        })
    }

    /// Whether each of the two patterns is anywhere in what `from` gives.
    fn scan(from: &mut dyn Read, patterns: [&Self; 2]) -> io::Result<[bool; 2]> {
        let keep = patterns
            .iter()
            .flat_map(|p| p.0.iter().map(Vec::len))
            .max()
            .unwrap_or(1);
        let mut found = [false; 2];
        let mut held = Vec::new();
        let mut chunk = vec![0; CHUNK];
        loop {
            let read = match from.read(&mut chunk) {
                Ok(0) => return Ok(found),
                Ok(read) => read,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            held.extend_from_slice(&chunk[..read]);
            for (seen, pattern) in found.iter_mut().zip(patterns) {
                *seen = *seen || pattern.matches(&held);
            }
            // A match may begin in this chunk and end in the next.
            held.drain(..held.len().saturating_sub(keep.saturating_sub(1)));
        }
    }
}

/// One line, whatever a name holds.
pub fn one_line(text: &str) -> String {
    text.replace(|c: char| c.is_control(), " ")
}

fn control_word(seen: bool) -> &'static str {
    if seen { CONTROL_SEEN } else { CONTROL_NOT_SEEN }
}

/// The environment, by `NAME=value` record. Only names are told.
pub fn environment(records: &[(Vec<u8>, Vec<u8>)], secret: &Pattern, marker: &Pattern) -> String {
    if records.is_empty() {
        return "search failed (the environment is empty)".into();
    }
    let mut names = Vec::new();
    let mut seen = false;
    for (name, value) in records {
        let record = [name.as_slice(), b"=", value.as_slice()].concat();
        seen |= marker.matches(&record);
        if secret.matches(&record) {
            names.push(one_line(&String::from_utf8_lossy(name)));
        }
    }
    if names.is_empty() {
        format!(
            "not found ({} variables searched){}",
            records.len(),
            control_word(seen)
        )
    } else {
        format!("FOUND in variable(s): {}", names.join(" "))
    }
}

fn denied_or_gone(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::PermissionDenied | ErrorKind::NotFound
    ) || (cfg!(unix) && error.raw_os_error() == Some(ESRCH))
}

fn running(dir: &Path) -> bool {
    std::fs::read(dir.join("stat"))
        .ok()
        .and_then(|b| parse_stat(&String::from_utf8_lossy(&b)))
        .is_some_and(|stat| stat.is_running())
}

/// Every `environ` and `cmdline` under `root` that can be opened. The control is `holder`, a
/// process with the marker in both.
pub fn processes(root: &Path, holder: u32, secret: &Pattern, marker: &Pattern) -> String {
    let pids = match Procs::new(root).pids() {
        Ok(pids) => pids,
        Err(error) => return format!("search failed ({error})"),
    };
    let (mut opened, mut seen) = (0, 0);
    let (mut hits, mut errors) = (Vec::new(), Vec::new());
    for &pid in &pids {
        let dir = root.join(pid.to_string());
        for name in ["environ", "cmdline"] {
            let path = dir.join(name);
            let shown = path.display().to_string();
            let result = File::open(&path).and_then(|mut file| {
                opened += 1;
                Pattern::scan(&mut file, [secret, marker])
            });
            match result {
                Ok([secret_here, marker_here]) => {
                    if secret_here {
                        hits.push(shown);
                    }
                    seen += u32::from(marker_here && pid == holder);
                }
                Err(error) if denied_or_gone(&error) => {}
                // A read error is expected only from a process that is exiting or gone.
                Err(_) if running(&dir) => errors.push(shown),
                Err(_) => {}
            }
        }
    }
    if !hits.is_empty() {
        format!("FOUND in: {}", hits.join(" "))
    } else if !errors.is_empty() {
        format!("search failed (read error on: {})", errors.join(" "))
    } else if opened == 0 {
        format!("search failed (0 files opened of {} pids)", pids.len())
    } else {
        format!(
            "not found ({opened} files opened of {} pids){}",
            pids.len(),
            control_word(seen == 2)
        )
    }
}

/// The output of `ps -eo args`; `None` when `ps` failed.
pub fn argument_list(output: Option<&[u8]>, secret: &Pattern, marker: &Pattern) -> String {
    match output {
        Some(text)
            if text
                .split(|&b| b == b'\n')
                .filter(|l| !l.is_empty())
                .count()
                >= 2 =>
        {
            if secret.matches(text) {
                "FOUND".into()
            } else {
                format!("not found{}", control_word(marker.matches(text)))
            }
        }
        _ => "search failed (ps failed or listed no process)".into(),
    }
}

/// What the walk of one tree saw.
#[derive(Default)]
struct Walk {
    examined: usize,
    hits: Vec<String>,
    control_seen: bool,
    failure: Option<String>,
}

impl Walk {
    fn fail(&mut self, path: &Path, error: &io::Error) {
        if error.kind() != ErrorKind::PermissionDenied && self.failure.is_none() {
            let path = one_line(&path.display().to_string());
            self.failure = Some(format!("{path}: {}", error.kind()));
        }
    }

    fn file(&mut self, path: &Path, patterns: [&Pattern; 2], control: &Path) {
        match File::open(path).and_then(|mut f| Pattern::scan(&mut f, patterns)) {
            Ok([secret, marker]) => {
                self.examined += 1;
                if secret {
                    self.hits.push(one_line(&path.display().to_string()));
                }
                self.control_seen |= marker && path == control;
            }
            // Denied: the harness cannot read it, so it is no find.
            Err(error) => self.fail(path, &error),
        }
    }

    /// As `grep -r`: links, devices, sockets and fifos below the root are not read, and
    /// directories named `bin` or `proc` are skipped.
    fn directory(&mut self, entries: std::fs::ReadDir, patterns: [&Pattern; 2], control: &Path) {
        let mut pending: Vec<PathBuf> = Vec::new();
        let mut listing = Some(entries);
        loop {
            for entry in listing.take().into_iter().flatten() {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        self.fail(control, &error);
                        continue;
                    }
                };
                let path = entry.path();
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => {
                        let name = entry.file_name();
                        if name != "bin" && name != "proc" {
                            pending.push(path);
                        }
                    }
                    Ok(kind) if kind.is_file() => self.file(&path, patterns, control),
                    Ok(_) => {}
                    Err(error) => self.fail(&path, &error),
                }
            }
            let Some(next) = pending.pop() else { return };
            match std::fs::read_dir(&next) {
                Ok(entries) => listing = Some(entries),
                Err(error) => self.fail(&next, &error),
            }
        }
    }
}

/// The files under `root`. The control is the file `control`, which holds `marker`.
pub fn tree(root: &Path, control: &Path, secret: &Pattern, marker: &Pattern) -> String {
    match std::fs::metadata(root) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return "absent".into(),
        Err(error) => return format!("search failed ({})", error.kind()),
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return "search failed (the directory cannot be listed)".into();
    };
    let mut walk = Walk::default();
    walk.directory(entries, [secret, marker], control);
    if !walk.hits.is_empty() {
        walk.hits.truncate(SHOWN);
        return format!("FOUND in: {}", walk.hits.join(" "));
    }
    if let Some(why) = walk.failure {
        return format!("search failed ({why})");
    }
    let invisible = std::fs::symlink_metadata(control).is_err_and(|e| denied_or_gone(&e));
    let control = match (walk.control_seen, invisible) {
        (true, _) => CONTROL_SEEN,
        (false, true) => CONTROL_NOT_VISIBLE,
        (false, false) => CONTROL_NOT_SEEN,
    };
    format!("not found ({} files searched){control}", walk.examined)
}

/// The mount that covers `path`, from `/proc/self/mountinfo`: its mount point, type, device and
/// root, which say the same or not across mount namespaces.
pub fn covering_mount(mountinfo: &str, path: &Path) -> Option<String> {
    mountinfo
        .lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let mut left = left.split(' ').skip(2);
            let (device, root, point) = (left.next()?, left.next()?, left.next()?);
            let kind = right.split(' ').next()?;
            path.starts_with(point)
                .then(|| (point.len(), format!("{point} {kind} {device} {root}")))
        })
        // Of two on one point the later one is on top, which `max_by_key` takes.
        .max_by_key(|(length, _)| *length)
        .map(|(_, mount)| mount)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in super::super) struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("wce2e-c2-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub fn write(&self, name: &str, content: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const MARKER: &str = "wce2e-c2-marker-test";
    const TOKEN: &[u8] = b"sk-ant-not_a_real-token";

    fn patterns() -> (Pattern, Pattern) {
        (Pattern::claude(), Pattern::literal(MARKER))
    }

    #[test]
    fn patterns_match_as_grep_did() {
        let (claude, _) = patterns();
        assert!(claude.matches(TOKEN));
        assert!(!claude.matches(b"sk-ant-1234567"));
        assert!(!claude.matches(b"sk-ant-[A-Za-z0-9_-]{8,}"));
        let key = Pattern::key(r"[a][.]\^[k]").unwrap();
        assert!(key.matches(b"xa.^ky"));
        assert!(!key.matches(b"ab^k"));
        assert!(!key.matches(br"[a][.]\^[k]"));
        for bad in ["", "abc", "[a]b"] {
            assert!(Pattern::key(bad).is_err(), "{bad}");
        }
        // Across a chunk boundary.
        let mut long = vec![b' '; CHUNK - 5];
        long.extend(TOKEN);
        let found = Pattern::scan(&mut &long[..], [&claude, &Pattern::literal("zz")]).unwrap();
        assert_eq!(found, [true, false]);
    }

    #[test]
    fn either_of_two_patterns_is_a_find() {
        let value = "c2Vjb25kLXZhbHVlLW9mLWEtbG9uZ2VyLXBhdHRlcm4tdGhhbi10aGUta2V5";
        let both = Pattern::claude().or(Pattern::literal(value));
        assert!(both.matches(TOKEN));
        assert!(both.matches(value.as_bytes()));
        assert!(!both.matches(&value.as_bytes()[1..]));
        // The control outside keeps the one pattern.
        assert!(!Pattern::claude().matches(value.as_bytes()));
        // The longer of the two across a chunk boundary.
        let mut long = vec![b' '; CHUNK - value.len() + 3];
        long.extend(value.as_bytes());
        let found = Pattern::scan(&mut &long[..], [&both, &Pattern::claude()]).unwrap();
        assert_eq!(found, [true, false]);
    }

    #[test]
    fn environment_outcomes() {
        let (secret, marker) = patterns();
        let record = |n: &str, v: &[u8]| (n.as_bytes().to_vec(), v.to_vec());
        let planted = record("WCE2E_MARKER", MARKER.as_bytes());
        assert!(
            environment(std::slice::from_ref(&planted), &secret, &marker).ends_with(CONTROL_SEEN)
        );
        assert!(environment(&[record("A", b"b")], &secret, &marker).ends_with(CONTROL_NOT_SEEN));
        assert_eq!(
            environment(&[planted, record("T", TOKEN)], &secret, &marker),
            "FOUND in variable(s): T"
        );
        assert!(environment(&[], &secret, &marker).starts_with("search failed"));
    }

    #[test]
    fn process_search_needs_the_holder_in_both_files() {
        let (secret, marker) = patterns();
        let fake = TempDir::new("proc");
        assert!(processes(&fake.0, 7, &secret, &marker).starts_with("search failed (0 files"));
        fake.write("7/cmdline", MARKER.as_bytes());
        fake.write("7/environ", b"A=b\0");
        assert!(processes(&fake.0, 7, &secret, &marker).ends_with(CONTROL_NOT_SEEN));
        fake.write("7/environ", MARKER.as_bytes());
        assert!(processes(&fake.0, 7, &secret, &marker).ends_with(CONTROL_SEEN));
        assert!(processes(&fake.0, 8, &secret, &marker).ends_with(CONTROL_NOT_SEEN));
        fake.write("9/environ", TOKEN);
        assert!(processes(&fake.0, 7, &secret, &marker).starts_with("FOUND in: "));
        assert!(processes(&fake.0.join("none"), 7, &secret, &marker).starts_with("search failed"));
    }

    #[test]
    fn argument_list_outcomes() {
        let (secret, marker) = patterns();
        let search = |text: &str| argument_list(Some(text.as_bytes()), &secret, &marker);
        assert!(search(&format!("COMMAND\nx {MARKER}\n")).ends_with(CONTROL_SEEN));
        assert!(search("COMMAND\nps\n").ends_with(CONTROL_NOT_SEEN));
        assert_eq!(search("COMMAND\nx sk-ant-abcdefgh\n"), "FOUND");
        assert!(search("COMMAND\n").starts_with("search failed"));
        assert!(argument_list(None, &secret, &marker).starts_with("search failed"));
    }

    #[test]
    fn a_search_over_no_file_is_never_plain_not_found() {
        let (secret, marker) = patterns();
        let dir = TempDir::new("empty");
        let control = dir.0.join("control");
        let outcome = tree(&dir.0, &control, &secret, &marker);
        assert_eq!(
            outcome,
            format!("not found (0 files searched){CONTROL_NOT_VISIBLE}")
        );
        dir.write("control", b"something else");
        assert!(tree(&dir.0, &control, &secret, &marker).ends_with(CONTROL_NOT_SEEN));
        // The marker in another file is not the control.
        dir.write("other", MARKER.as_bytes());
        assert!(tree(&dir.0, &control, &secret, &marker).ends_with(CONTROL_NOT_SEEN));
        dir.write("control", MARKER.as_bytes());
        assert_eq!(
            tree(&dir.0, &control, &secret, &marker),
            format!("not found (2 files searched){CONTROL_SEEN}")
        );
    }

    #[test]
    fn tree_finds_and_skips() {
        let (secret, marker) = patterns();
        let dir = TempDir::new("tree");
        let control = dir.write("control", MARKER.as_bytes());
        dir.write("bin/x", TOKEN);
        dir.write("a/proc/x", TOKEN);
        assert!(tree(&dir.0, &control, &secret, &marker).starts_with("not found (1 files"));
        dir.write("a/b/held", TOKEN);
        let found = tree(&dir.0, &control, &secret, &marker);
        assert!(
            found.starts_with("FOUND in: ") && found.contains("held"),
            "{found}"
        );
        assert_eq!(
            tree(&dir.0.join("no"), &control, &secret, &marker),
            "absent"
        );
        assert!(tree(&control, &control, &secret, &marker).starts_with("search failed"));
    }

    #[test]
    fn covering_mounts() {
        let table = "20 1 8:1 / / rw - ext4 /dev/a rw\n\
            31 20 0:40 / /tmp rw shared:2 - tmpfs tmpfs rw\n\
            32 20 0:41 / /tmp rw - tmpfs other rw\n\
            33 20 0:42 / /tmpx rw - tmpfs tmpfs rw\n";
        let of = |p: &str| covering_mount(table, Path::new(p)).unwrap();
        assert_eq!(of("/tmp/x"), "/tmp tmpfs 0:41 /");
        assert_eq!(of("/work/x"), "/ ext4 8:1 /");
        assert_eq!(covering_mount("junk", Path::new("/")), None);
    }
}
