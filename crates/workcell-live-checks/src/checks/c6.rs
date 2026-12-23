//! Check 6: `SESSION_KEY` and the read-only config directory. Nothing here runs inside srt.
//!
//! The check runs as root, which can read neither the gateway's environment nor the private
//! directories of the other uids. Those parts run this program again as the uid concerned, as the
//! hidden subcommand [`PROBE`].
//!
//! The key value never is in an argument, an environment variable, a file or the output. As the
//! gateway uid it is read and searched for in one process. Only that uid can read it, so for the
//! search as serve it goes through a pipe from a reader to the searcher; root never holds it.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, IsTerminal as _, Read, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

use super::{API_TOKEN_FILE, CheckContext};
use crate::identity::Identity;
use crate::items::{ItemState, Items};
use crate::procs::{ProcessId, Procs};
use crate::sandbox::load_config;
use crate::verdict::Verdict;
use crate::wait::wait_until;

/// The hidden subcommand that does a part of this check under another uid.
pub(crate) const PROBE: &str = "c6-probe";

const STAGE: &str = "/stage";
const WRITE_TEST: &str = "/stage/.wce2e-write-test";
const ENGINE_JSON: &str = "/stage/gen/engine.json";
const STATE: &str = "/var/lib/wce2e/state";
const DB_DIR: &str = "/var/lib/wce2e/db";
const SESSIONS: &str = "/var/lib/wce2e/sessions/runs";
const PROBE_DIR: &str = "/var/lib/wce2e/probe";
/// The roots of the key file search; the gateway's working directory is added unless it is `/`.
const NAME_ROOTS: [&str; 4] = ["/var/lib/wce2e", STAGE, "/work", "/tmp"];
const KEY_FILE_PREFIX: &str = "config.session.key";
const NAME_CONTROL: &str = "/var/lib/wce2e/probe/config.session.key.wce2e-control";
const STATE_CONTROL: &str = "/var/lib/wce2e/state/serve/wce2e-c6-control";
const DB_CONTROL: &str = "/var/lib/wce2e/db/serve/wce2e-c6-control";
/// What the planted controls of the value search hold. Not a secret.
const FAKE_VALUE: &str = "wce2e-c6-fake-state-value-not-a-secret";
/// What every gateway config holds: the positive control of the search in it.
const CONFIG_KNOWN: &str = "llm:";
/// The key of the helper that the environment reader must detect. Not a secret.
const CANARY_KEY: &str = "workcell-canary-not-a-secret";
const ENV_NAME: &str = "SESSION_KEY";
const REFUSE_DIR: &str = "/var/lib/wce2e/probe/c6-refuse";
const BAD_HOST: &str = "nonexistent.invalid";
const TEST_PORT: u16 = 18080;
const SERVE_PORT: u16 = 8080;
/// A port that stays silent is "no answer", never "refused".
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// serve's identity exactly as the bed's start gives it. `/proc/<pid>/environ` opens only for a reader
/// that has every capability of the target.
const SERVE_WITH_CAPS: [&str; 10] = [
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
];

const PASS: &str = "/stage is read-only, SESSION_KEY is in agentgateway's environment and not in \
    serve's (the reader was shown to detect a planted key), no config.session.key file under \
    /var/lib/wce2e, /stage, /work, /tmp (and the gateway's cwd when it is not /) (the without-key \
    behaviour was not re-tested), the key value is in no file under the state and db dirs and not \
    in agentgateway's config file, and serve refuses to start when the model proxy host does not \
    resolve to 127.0.0.1";

// --- judging ---

/// What an environment says about `SESSION_KEY`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnvKey {
    Set,
    Empty,
    Absent,
    /// Not read, or with no `NAME=value` entry at all.
    Unreadable,
}

impl EnvKey {
    const ALL: [Self; 4] = [Self::Set, Self::Empty, Self::Absent, Self::Unreadable];

    fn word(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Empty => "empty",
            Self::Absent => "absent",
            Self::Unreadable => "unreadable",
        }
    }

    fn from_word(word: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|k| k.word() == word)
            .unwrap_or(Self::Unreadable)
    }
}

/// The value of `SESSION_KEY` in the bytes of an `environ` file, if it is there.
fn key_value(environ: &[u8]) -> Option<&[u8]> {
    environ
        .split(|&b| b == 0)
        .find_map(|entry| entry.strip_prefix(ENV_NAME.as_bytes())?.strip_prefix(b"="))
}

fn env_key(environ: &[u8]) -> EnvKey {
    let named = environ.split(|&b| b == 0).any(|entry| {
        let name = entry.split(|&b| b == b'=').next().unwrap_or_default();
        name.len() < entry.len()
            && name.first().is_some_and(|b| !b.is_ascii_digit())
            && name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    });
    match key_value(environ) {
        _ if !named => EnvKey::Unreadable,
        None => EnvKey::Absent,
        Some([]) => EnvKey::Empty,
        Some(_) => EnvKey::Set,
    }
}

/// serve's environment is shown not to hold the key only if the reader detected the planted one.
fn judge_serve_env(control: EnvKey, serve: EnvKey) -> Result<(), String> {
    if control != EnvKey::Set {
        return Err(format!(
            "the reader cannot detect a key in a serve-like process (control: {}), so reading \
             serve's environ proves nothing",
            control.word()
        ));
    }
    match serve {
        EnvKey::Absent => Ok(()),
        EnvKey::Set | EnvKey::Empty => {
            Err("SESSION_KEY is in serve's own environment, it must be \
                                            only in agentgateway's"
                .to_owned())
        }
        EnvKey::Unreadable => Err(
            "serve's environ could not be read, so it is not shown that \
                                   SESSION_KEY is not in it"
                .to_owned(),
        ),
    }
}

/// The options of the mount at `/stage`, if it and every mount below it are read-only.
fn judge_mount(mountinfo: &str) -> Result<String, String> {
    let mut at_stage = None;
    let mut writable_below = Vec::new();
    for line in mountinfo.lines() {
        let mut fields = line.split(' ').skip(4);
        let (Some(point), Some(options)) = (fields.next(), fields.next()) else {
            return Err(format!("unreadable mountinfo line: {line}"));
        };
        let read_only = options.split(',').any(|o| o == "ro");
        if point == STAGE {
            // A later line is mounted over an earlier one.
            at_stage = Some((options, read_only));
        } else if below(point, STAGE) && !read_only {
            writable_below.push(point);
        }
    }
    match at_stage {
        None => Err("nothing is mounted at /stage".to_owned()),
        Some((options, false)) => Err(format!("NOT read-only ({options})")),
        Some(_) if !writable_below.is_empty() => Err(format!(
            "NOT read-only below it: {}",
            writable_below.join(" ")
        )),
        Some((options, true)) => Ok(options.to_owned()),
    }
}

/// The write must fail with `EROFS`, in the pod and in the container alike: Linux answers the
/// creation of a new name on a read-only mount with `EROFS` before it looks at any permission or
/// user namespace mapping. A permission error therefore does not show a read-only mount.
fn judge_write(written: Result<(), ErrorKind>) -> Result<(), String> {
    match written {
        Err(ErrorKind::ReadOnlyFilesystem) => Ok(()),
        Err(other) => Err(format!("failed, but not with EROFS ({other})")),
        Ok(()) => Err("SUCCEEDED".to_owned()),
    }
}

fn below(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// The directories the key file search may be refused at, by uid. Each must still be searched by
/// another uid.
///
/// - anything below `/tmp`, `/work`, the probe dir and the sessions root: private directories that
///   any uid may make there;
/// - the sessions root itself, mode 0751: uid 1001 cannot list it;
/// - `db/serve`, serve's alone: uids 1001 and 1000;
/// - the staged gateway config dir, the gateway's alone: uids 1002 and 1000.
fn expected_denial(uid: u32, path: &str) -> bool {
    ["/tmp", "/work", PROBE_DIR, SESSIONS]
        .iter()
        .any(|dir| below(path, dir))
        || match path {
            SESSIONS => uid == 1001,
            "/var/lib/wce2e/db/serve" => uid == 1001 || uid == 1000,
            "/stage/gen/agentgateway" => uid == 1002 || uid == 1000,
            _ => false,
        }
}

/// What one search saw. Paths are escaped, so each is one line.
#[derive(Debug, Default, PartialEq, Eq)]
struct Scan {
    /// What matched (`name`, `key` or `known`) and where.
    hits: BTreeSet<(String, String)>,
    /// Refused for lack of permission.
    denied: BTreeSet<String>,
    /// Not searched for any other reason, a missing root among them.
    errors: BTreeSet<String>,
    files: u64,
    /// Something below a root was gone when it was looked at. Never set in a report.
    vanished: bool,
}

impl Scan {
    fn report(&self) -> String {
        let hits = self.hits.iter().map(|(t, p)| format!("hit\t{t}\t{p}\n"));
        let denied = self.denied.iter().map(|p| format!("denied\t{p}\n"));
        let errors = self.errors.iter().map(|p| format!("error\t{p}\n"));
        let rest: String = hits.chain(denied).chain(errors).collect();
        format!("{rest}files\t{}\ndone\n", self.files)
    }

    /// `None` unless the report is whole and every line of it is understood.
    fn parse(text: &str) -> Option<Self> {
        let mut scan = Self::default();
        let mut lines = text.strip_suffix("done\n")?.lines();
        for line in &mut lines {
            match line.split_once('\t')? {
                ("hit", rest) => {
                    let (tag, path) = rest.split_once('\t')?;
                    scan.hits.insert((tag.to_owned(), path.to_owned()));
                }
                ("denied", path) => {
                    scan.denied.insert(path.to_owned());
                }
                ("error", why) => {
                    scan.errors.insert(why.to_owned());
                }
                ("files", n) => scan.files = n.parse().ok()?,
                _ => return None,
            }
        }
        Some(scan)
    }
}

/// The search of one uid and the control it must report.
struct Search {
    uid: u32,
    /// Tag and path of each planted thing this uid can reach.
    controls: Vec<(&'static str, &'static str)>,
    scan: Result<Scan, String>,
}

impl Search {
    fn failure(&self) -> Option<String> {
        let scan = match &self.scan {
            Ok(scan) => scan,
            Err(why) => return Some(why.clone()),
        };
        self.controls
            .iter()
            .find(|(tag, path)| !scan.hits.contains(&((*tag).to_owned(), (*path).to_owned())))
            .map(|(_, path)| format!("the planted control {path} was not found"))
    }

    /// Whether this search saw what is inside `path`.
    fn reached(&self, path: &str) -> bool {
        self.failure().is_none()
            && self
                .scan
                .as_ref()
                .is_ok_and(|scan| !scan.denied.iter().any(|d| d == path || below(path, d)))
    }
}

/// Everything that keeps the searches from showing that nothing is there. `finding` is the tag
/// that must not match; the planted controls are no findings. `expected` limits the refusals.
fn judge_searches(
    searches: &[Search],
    finding: &str,
    expected: impl Fn(u32, &str) -> bool,
) -> Vec<String> {
    let mut problems = Vec::new();
    let mut found = BTreeSet::new();
    let mut denied = BTreeSet::new();
    for search in searches {
        if let Some(why) = search.failure() {
            problems.push(format!("search as uid {} failed: {why}", search.uid));
        }
        let Ok(scan) = &search.scan else { continue };
        // The matches of a failed search count too.
        for (tag, path) in &scan.hits {
            if tag == finding && !search.controls.iter().any(|(_, c)| c == path) {
                found.insert(path.as_str());
            }
        }
        for why in &scan.errors {
            problems.push(format!("uid {} could not search {why}", search.uid));
        }
        for path in &scan.denied {
            if !expected(search.uid, path) {
                problems.push(format!(
                    "uid {} was refused at {path}, where no refusal is expected",
                    search.uid
                ));
            }
            denied.insert(path.as_str());
        }
    }
    let unsearched: Vec<&str> = denied
        .into_iter()
        .filter(|path| !searches.iter().any(|s| s.reached(path)))
        .collect();
    if !unsearched.is_empty() {
        problems.push(format!(
            "incomplete, not searched: {}",
            unsearched.join(" ")
        ));
    }
    if !found.is_empty() {
        let found: Vec<&str> = found.into_iter().collect();
        problems.push(format!("FOUND: {}", found.join(" ")));
    }
    problems
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Connect {
    Open,
    Refused,
    /// Neither connected nor refused.
    NoAnswer,
}

/// What the second serve did.
struct Refusal {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    gateways_before: Result<usize, String>,
    gateways_after: Result<usize, String>,
    /// The database files that are there, or could not be told to be absent.
    database: Vec<String>,
    test_port: Connect,
    /// The running serve's port: shows that a listener is seen.
    serve_port: Connect,
}

/// serve resolves the host before it opens the database, starts the gateway or listens
/// (`serve.rs`), and ends with `error: <GatewayError::Resolve>` and exit code 1.
fn judge_refusal(seen: &Refusal, proxy_port: u16) -> Vec<String> {
    let mut problems = Vec::new();
    if seen.code != Some(1) {
        problems.push(format!("exit code {:?}, not 1", seen.code));
    }
    let message = format!("error: cannot resolve the model proxy host {BAD_HOST}:{proxy_port}: ");
    let last = seen.stderr.lines().rfind(|l| !l.is_empty());
    if !last.is_some_and(|l| l.starts_with(&message)) {
        problems.push("it did not end with the refusal of the model proxy host".to_owned());
    }
    if [&seen.stdout, &seen.stderr]
        .iter()
        .any(|text| text.contains("listening on"))
    {
        problems.push("it said it was listening".to_owned());
    }
    match (&seen.gateways_before, &seen.gateways_after) {
        (Ok(0), _) => problems
            .push("control: the running agentgateway was not among the processes".to_owned()),
        (Ok(before), Ok(after)) if before == after => {}
        (before, after) => problems.push(format!(
            "agentgateway processes before and after: {before:?}, {after:?}"
        )),
    }
    if !seen.database.is_empty() {
        problems.push(format!("database: {}", seen.database.join(" ")));
    }
    if seen.test_port != Connect::Refused {
        problems.push(format!("port {TEST_PORT}: {:?}", seen.test_port));
    }
    if seen.serve_port != Connect::Open {
        problems.push(format!(
            "control: port {SERVE_PORT} of the running serve: {:?}",
            seen.serve_port
        ));
    }
    problems
}

/// `engine.json` with another model proxy host and nothing else changed.
fn with_bad_host(engine_json: &str) -> Option<String> {
    let mut config: Value = serde_json::from_str(engine_json).ok()?;
    *config.pointer_mut("/gateway/proxy_host")? = Value::from(BAD_HOST);
    Some(config.to_string())
}

// --- searching ---

/// What a walk looks for.
enum Look<'a> {
    /// Entries of any kind whose name starts so.
    Names(&'a str),
    /// Regular files that hold one of these non-empty values, each with its tag.
    Content(&'a [(&'a str, &'a [u8])]),
}

fn shown(path: &Path) -> String {
    path.as_os_str()
        .as_encoded_bytes()
        .escape_ascii()
        .to_string()
}

fn refused(scan: &mut Scan, path: &Path, error: &io::Error) {
    if error.kind() == ErrorKind::PermissionDenied {
        scan.denied.insert(shown(path));
    } else {
        scan.errors
            .insert(format!("{} ({})", shown(path), error.kind()));
    }
}

/// As [`refused`] for what a directory below a root listed: gone by now, it is not an error, but
/// the pass has to be made again.
fn refused_below(scan: &mut Scan, path: &Path, error: &io::Error) {
    if error.kind() == ErrorKind::NotFound {
        scan.vanished = true;
    } else {
        refused(scan, path, error);
    }
}

/// Makes passes until one sees nothing vanish. What any pass found, was refused or could not
/// search stays.
fn until_settled(mut pass: impl FnMut() -> Scan) -> Scan {
    let mut all = Scan::default();
    loop {
        let scan = pass();
        all.hits.extend(scan.hits);
        all.denied.extend(scan.denied);
        all.errors.extend(scan.errors);
        all.files = scan.files;
        if !scan.vanished {
            return all;
        }
    }
}

/// Which of `needles` the stream holds.
fn holds(mut from: impl Read, needles: &[(&str, &[u8])]) -> io::Result<Vec<bool>> {
    let keep = needles.iter().map(|(_, n)| n.len()).max().unwrap_or(1) - 1;
    let mut found = vec![false; needles.len()];
    let mut buffer = vec![0; keep + 64 * 1024];
    let mut held = 0;
    loop {
        let n = match from.read(&mut buffer[held..]) {
            Ok(0) => return Ok(found),
            Ok(n) => n,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let end = held + n;
        for (found, (_, needle)) in found.iter_mut().zip(needles) {
            let first = needle[0];
            *found = *found
                || buffer[..end]
                    .windows(needle.len())
                    .any(|w| w[0] == first && w == *needle);
        }
        // A match across two reads is found in the next round.
        held = end.min(keep);
        buffer.copy_within(end - held..end, 0);
    }
}

/// Walks the roots until a whole pass sees nothing vanish: files come and go under a running
/// unit. A root may be a symlink; below a root no symlink is followed.
fn walk(roots: &[PathBuf], look: &Look<'_>) -> Scan {
    until_settled(|| walk_once(roots, look))
}

/// One pass over the roots. A root that is not there is an error.
fn walk_once(roots: &[PathBuf], look: &Look<'_>) -> Scan {
    let mut scan = Scan::default();
    let mut todo = Vec::new();
    for root in roots {
        match fs::metadata(root) {
            Ok(meta) => todo.push((root.clone(), meta.file_type())),
            Err(error) => refused(&mut scan, root, &error),
        }
    }
    while let Some((path, kind)) = todo.pop() {
        if let Look::Names(prefix) = look
            && path
                .file_name()
                .is_some_and(|n| n.as_encoded_bytes().starts_with(prefix.as_bytes()))
        {
            scan.hits.insert(("name".to_owned(), shown(&path)));
        }
        if kind.is_dir() {
            let entries = match fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(error) => {
                    refused_below(&mut scan, &path, &error);
                    continue;
                }
            };
            for entry in entries {
                match entry.and_then(|e| Ok((e.path(), e.file_type()?))) {
                    Ok(next) => todo.push(next),
                    Err(error) => refused_below(&mut scan, &path, &error),
                }
            }
        } else if kind.is_file()
            && let Look::Content(needles) = look
        {
            match fs::File::open(&path).and_then(|file| holds(file, needles)) {
                Ok(found) => {
                    scan.files += 1;
                    for ((tag, _), _) in needles.iter().zip(found).filter(|(_, f)| *f) {
                        scan.hits.insert(((*tag).to_owned(), shown(&path)));
                    }
                }
                Err(error) => refused_below(&mut scan, &path, &error),
            }
        }
    }
    scan
}

// --- the probe, run under another uid ---

fn environ(pid: &str) -> Option<Vec<u8>> {
    let pid: u32 = pid.parse().ok()?;
    fs::read(format!("/proc/{pid}/environ")).ok()
}

fn value_search(source: &str, known: &str, roots: &[PathBuf]) -> Option<String> {
    let bytes = if source == "-" {
        let mut bytes = Vec::new();
        io::stdin().read_to_end(&mut bytes).ok()?;
        bytes
    } else {
        key_value(&environ(source)?)?.to_vec()
    };
    // An empty key would match every file, or none: nothing was searched for.
    if bytes.is_empty() || known.is_empty() {
        return None;
    }
    let needles = [("key", bytes.as_slice()), ("known", known.as_bytes())];
    Some(walk(roots, &Look::Content(&needles)).report())
}

fn plant(path: &Path) -> io::Result<()> {
    let mut content = Vec::new();
    io::stdin().read_to_end(&mut content)?;
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(&content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    Ok(())
}

/// What `c6-probe <args>` prints, or `None` when it cannot do what it is asked.
fn answer(args: &[String]) -> Option<String> {
    let paths = |args: &[String]| args.iter().map(PathBuf::from).collect::<Vec<_>>();
    match args.split_first()? {
        (what, [pid]) if what == "env" => Some(
            environ(pid)
                .map_or(EnvKey::Unreadable, |bytes| env_key(&bytes))
                .word()
                .to_owned(),
        ),
        (what, [pid]) if what == "key" => {
            // Raw bytes, only ever into the searcher's pipe.
            let environ = environ(pid)?;
            let key = key_value(&environ).filter(|k| !k.is_empty())?;
            let mut out = io::stdout();
            (!out.is_terminal()).then_some(())?;
            out.write_all(key).and_then(|()| out.flush()).ok()?;
            Some(String::new())
        }
        (what, roots) if what == "names" => {
            Some(walk(&paths(roots), &Look::Names(KEY_FILE_PREFIX)).report())
        }
        (what, [source, known, roots @ ..]) if what == "content" => {
            value_search(source, known, &paths(roots))
        }
        (what, [path]) if what == "plant" => plant(Path::new(path)).ok().map(|()| String::new()),
        _ => None,
    }
}

/// The hidden subcommand [`PROBE`].
pub(crate) fn probe(args: &[String]) -> u8 {
    let Some(text) = answer(args) else {
        eprintln!("{PROBE}: cannot do that");
        return 1;
    };
    let mut out = io::stdout();
    u8::from(
        out.write_all(text.as_bytes())
            .and_then(|()| out.flush())
            .is_err(),
    )
}

// --- gathering ---

fn command(argv: &[OsString]) -> Command {
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]).stdin(Stdio::null());
    command
}

fn probe_argv(args: &[&str]) -> io::Result<Vec<OsString>> {
    let mut line = vec![std::env::current_exe()?.into_os_string(), PROBE.into()];
    line.extend(args.iter().map(OsString::from));
    Ok(line)
}

fn serve_with_caps(program: Vec<OsString>) -> Vec<OsString> {
    let mut argv: Vec<OsString> = vec!["setpriv".into()];
    argv.extend(SERVE_WITH_CAPS.iter().map(OsString::from));
    argv.push("--".into());
    argv.extend(program);
    argv
}

/// The stdout of a command that ran to a successful end. Its stderr goes into the evidence.
fn output_of(mut command: Command) -> Result<String, String> {
    let out = command
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("it cannot be run: {e}"))?;
    if !out.status.success() {
        return Err(format!("it ended with {}", out.status));
    }
    String::from_utf8(out.stdout).map_err(|_| "its output is not text".to_owned())
}

fn scan_of(command: Command) -> Result<Scan, String> {
    Scan::parse(&output_of(command)?).ok_or_else(|| "its report is not whole".to_owned())
}

fn env_of(argv: io::Result<Vec<OsString>>) -> EnvKey {
    argv.ok()
        .and_then(|argv| output_of(command(&argv)).ok())
        .map_or(EnvKey::Unreadable, |word| EnvKey::from_word(&word))
}

fn gateway_env(pid: u32) -> EnvKey {
    let pid = pid.to_string();
    env_of(probe_argv(&["env", &pid]).map(|p| Identity::Gateway.argv(p)))
}

fn serve_env(pid: u32) -> EnvKey {
    let pid = pid.to_string();
    env_of(probe_argv(&["env", &pid]).map(serve_with_caps))
}

/// The reader's positive control: a child of serve's identity with a planted key, which lives
/// until its stdin is closed here.
fn reader_control(procs: &Procs) -> EnvKey {
    let argv = serve_with_caps(vec!["cat".into()]);
    let spawned = command(&argv)
        .env(ENV_NAME, CANARY_KEY)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn();
    let Ok(mut helper) = spawned else {
        return EnvKey::Unreadable;
    };
    let pid = helper.id();
    // Until the exec of cat, the pid is still setpriv.
    let running = wait_until(
        || matches!(procs.comm(pid), Ok(Some(comm)) if comm == "cat"),
        || matches!(helper.try_wait(), Ok(None)),
    );
    let seen = if running {
        serve_env(pid)
    } else {
        EnvKey::Unreadable
    };
    drop(helper.stdin.take());
    let _ = helper.wait();
    seen
}

/// A file planted as one uid and removed as that uid when dropped.
struct Planted {
    identity: Identity,
    path: &'static str,
}

impl Planted {
    /// A failure shows as a control that no search finds.
    fn new(identity: Identity, path: &'static str, content: &str) -> Self {
        let planted = Self { identity, path };
        planted.remove();
        let _ = plant_as(identity, path, content);
        planted
    }

    fn remove(&self) {
        let _ = output_of(command(&self.identity.argv(["rm", "-f", "--", self.path])));
    }
}

impl Drop for Planted {
    fn drop(&mut self) {
        self.remove();
    }
}

fn plant_as(identity: Identity, path: &str, content: &str) -> Result<(), String> {
    let argv = probe_argv(&["plant", path]).map_err(|e| e.to_string())?;
    let mut child = command(&identity.argv(argv))
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let written = child
        .stdin
        .take()
        .map_or(Ok(()), |mut pipe| pipe.write_all(content.as_bytes()));
    let status = child.wait().map_err(|e| e.to_string())?;
    written.map_err(|e| e.to_string())?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("{path} could not be written ({status})"))
}

/// The search for key files as one uid.
fn name_search(identity: Identity, uid: u32, roots: &[&str]) -> Search {
    let mut args = vec!["names"];
    args.extend(roots);
    let scan = probe_argv(&args)
        .map_err(|e| e.to_string())
        .and_then(|argv| scan_of(command(&identity.argv(argv))));
    Search {
        uid,
        controls: vec![("name", NAME_CONTROL)],
        scan,
    }
}

/// The search for the key value as the gateway uid, which reads the key itself.
fn value_as_gateway(gateway: u32, known: &str, roots: &[&str]) -> Result<Scan, String> {
    let pid = gateway.to_string();
    let mut args = vec!["content", &pid, known];
    args.extend(roots);
    let probe = probe_argv(&args).map_err(|e| e.to_string())?;
    scan_of(command(&Identity::Gateway.argv(probe)))
}

/// The search for the key value as serve, which gets the key from a reader of the gateway uid.
fn value_as_serve(gateway: u32, known: &str, roots: &[&str]) -> Result<Scan, String> {
    let pid = gateway.to_string();
    let reader = probe_argv(&["key", &pid]).map_err(|e| e.to_string())?;
    let mut args = vec!["content", "-", known];
    args.extend(roots);
    let searcher = probe_argv(&args).map_err(|e| e.to_string())?;
    let mut reader = command(&Identity::Gateway.argv(reader))
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("the key reader cannot be run: {e}"))?;
    let key = reader.stdout.take().map_or_else(Stdio::null, Stdio::from);
    let mut search = command(&Identity::Serve.argv(searcher));
    search.stdin(key);
    let scan = scan_of(search);
    let read = reader.wait().is_ok_and(|status| status.success());
    if !read {
        return Err("the key could not be read from agentgateway's environ".to_owned());
    }
    scan
}

fn connect(port: u16) -> Connect {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
        Ok(_) => Connect::Open,
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => Connect::Refused,
        Err(_) => Connect::NoAnswer,
    }
}

fn gateway_count(procs: &Procs) -> Result<usize, String> {
    let mut count = 0;
    for pid in procs.pids().map_err(|e| e.to_string())? {
        let comm = procs.comm(pid).map_err(|e| e.to_string())?;
        count += usize::from(comm.as_deref() == Some("agentgateway"));
    }
    Ok(count)
}

fn database_left() -> Vec<String> {
    ["refuse.db", "refuse.db-wal", "refuse.db-shm"]
        .iter()
        .filter_map(|name| {
            let path = Path::new(REFUSE_DIR).join(name);
            match fs::symlink_metadata(&path) {
                Ok(_) => Some(format!("{name} was created")),
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                Err(e) => Some(format!("{name}: {e}")),
            }
        })
        .collect()
}

/// Makes the refuse dir and its config, and returns the gateway's port.
fn prepare_refusal() -> Result<u16, String> {
    let serve = Identity::Serve;
    output_of(command(&serve.argv(["rm", "-rf", "--", REFUSE_DIR])))?;
    output_of(command(
        &serve.argv(["mkdir", "-m", "0755", "--", REFUSE_DIR]),
    ))?;
    let original = fs::read_to_string(ENGINE_JSON).map_err(|e| e.to_string())?;
    let changed = with_bad_host(&original).ok_or("engine.json has no gateway.proxy_host")?;
    let path = format!("{REFUSE_DIR}/engine.json");
    plant_as(serve, &path, &changed)?;
    let config = load_config(Path::new(&path)).map_err(|e| e.to_string())?;
    config
        .gateway()
        .filter(|g| g.proxy_host == BAD_HOST)
        .map(|g| g.proxy_port)
        .ok_or_else(|| "the changed engine.json has no such host".to_owned())
}

/// Starts a second serve with serve's own identity, so that it could start a gateway. It ends by
/// itself; if it serves instead, the hang guard fires.
fn second_serve(procs: &Procs) -> Result<Refusal, String> {
    let program = [
        &format!("{STATE}/bin/workcell"),
        "serve",
        "--config",
        &format!("{REFUSE_DIR}/engine.json"),
        "--workflows",
        "/stage/workflows",
        "--db",
        &format!("{REFUSE_DIR}/refuse.db"),
        "--listen",
        &format!("127.0.0.1:{TEST_PORT}"),
        "--auth-token-file",
        API_TOKEN_FILE,
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let gateways_before = gateway_count(procs);
    let out = command(&serve_with_caps(program))
        .current_dir("/work")
        .output()
        .map_err(|e| format!("the second serve cannot be run: {e}"))?;
    Ok(Refusal {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        gateways_before,
        gateways_after: gateway_count(procs),
        database: database_left(),
        test_port: connect(TEST_PORT),
        serve_port: connect(SERVE_PORT),
    })
}

// --- the parts of the check ---

fn record(
    context: &mut CheckContext<'_>,
    items: &mut Items,
    name: &str,
    ok: &str,
    problems: &[String],
) {
    let (state, detail) = if problems.is_empty() {
        (ItemState::Ok, ok.to_owned())
    } else {
        (ItemState::Failed, problems.join("; "))
    };
    context.evidence(&items.record(name, state, &detail));
}

fn stage_part(context: &mut CheckContext<'_>, items: &mut Items) {
    let mount = fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| format!("cannot read mountinfo: {e}"))
        .and_then(|text| judge_mount(&text));
    let detail = mount.as_ref().map_or("", String::as_str);
    record(
        context,
        items,
        "a mount",
        &format!("/stage mount flags: read-only ({detail})"),
        &mount
            .as_ref()
            .err()
            .map(|why| format!("/stage mount flags: {why}"))
            .into_iter()
            .collect::<Vec<_>>(),
    );
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(WRITE_TEST);
    if written.is_ok() {
        let _ = fs::remove_file(WRITE_TEST);
    }
    let problem = judge_write(written.map(drop).map_err(|e| e.kind())).err();
    record(
        context,
        items,
        "a write",
        "write attempt to /stage: failed with EROFS (as required)",
        &problem
            .map(|why| format!("write attempt to /stage: {why}"))
            .into_iter()
            .collect::<Vec<_>>(),
    );
}

/// Parts b and c. An error is the sentence of a FAIL that ends the check.
fn processes_part(context: &mut CheckContext<'_>, procs: &Procs) -> Result<ProcessId, String> {
    let state = Path::new(STATE);
    let serve = procs
        .serve(state)
        .map_err(|e| format!("workcell serve cannot be looked up: {e}"))?
        .ok_or("workcell serve is not running")?;
    let gateway = procs
        .gateway(state)
        .map_err(|e| format!("agentgateway cannot be looked up: {e}"))?
        .ok_or("agentgateway is not running as a child of serve")?;
    context.evidence(&format!(
        "pid {} is agentgateway (comm), uid 1001, child of serve pid {}",
        gateway.pid, serve.pid
    ));
    let held = gateway_env(gateway.pid);
    if held != EnvKey::Set {
        context.evidence(&format!(
            "SESSION_KEY in agentgateway environ: {}",
            held.word()
        ));
        return Err(
            "SESSION_KEY was not found in agentgateway's environment, where it was \
                    supposed to be supplied"
                .to_owned(),
        );
    }
    let control = reader_control(procs);
    context.evidence(&format!(
        "SESSION_KEY reader control (helper with a planted canary key, identity as serve): {}",
        control.word()
    ));
    let own = serve_env(serve.pid);
    context.evidence(&format!(
        "SESSION_KEY in serve's own /proc/{}/environ (read as uid 1002 with serve's \
         capabilities): {}",
        serve.pid,
        own.word()
    ));
    judge_serve_env(control, own)?;
    Ok(gateway)
}

fn key_file_part(context: &mut CheckContext<'_>, items: &mut Items, gateway: u32) {
    let cwd = output_of(command(
        &Identity::Gateway.argv(["readlink", &format!("/proc/{gateway}/cwd")]),
    ));
    let cwd = match cwd {
        Ok(cwd) if !cwd.trim_end().is_empty() => cwd.trim_end().to_owned(),
        _ => {
            let why = format!("the gateway's cwd could not be read (readlink /proc/{gateway}/cwd)");
            record(context, items, "d key files", "", &[why]);
            return;
        }
    };
    context.evidence(&format!("agentgateway cwd: {cwd}"));
    let mut roots = NAME_ROOTS.to_vec();
    if cwd != "/" {
        roots.push(&cwd);
    }
    let _control = Planted::new(Identity::Gateway, NAME_CONTROL, "");
    let searches: Vec<Search> = [
        (Identity::Gateway, 1001),
        (Identity::Serve, 1002),
        (Identity::Harness, 1000),
    ]
    .into_iter()
    .map(|(identity, uid)| name_search(identity, uid, &roots))
    .collect();
    for search in &searches {
        if let (None, Ok(scan)) = (search.failure(), &search.scan) {
            context.evidence(&format!(
                "search as uid {}: found the planted control; {} directories it could not enter",
                search.uid,
                scan.denied.len()
            ));
        }
    }
    let problems = judge_searches(&searches, "name", expected_denial);
    record(
        context,
        items,
        "d key files",
        "config.session.key files in this run: none under /var/lib/wce2e, /stage, /work, /tmp or \
         its cwd (/ is not searched)",
        &problems,
    );
    context.evidence(
        "note: what agentgateway writes when SESSION_KEY is absent (a config.session.key file, or \
         the key inside its config file) was not re-tested here; the key value is searched for in \
         both places",
    );
}

/// Judges the value searches and says what each one read.
fn record_values(
    context: &mut CheckContext<'_>,
    items: &mut Items,
    name: &str,
    ok: &str,
    searches: &[Search],
) {
    for search in searches {
        if let Ok(scan) = &search.scan {
            context.evidence(&format!(
                "SESSION_KEY value search as uid {}: {} files read, {} refused",
                search.uid,
                scan.files,
                scan.denied.len()
            ));
        }
    }
    // A refusal is judged by whether another uid read the path.
    let problems = judge_searches(searches, "key", |_, _| true);
    record(context, items, name, ok, &problems);
}

fn value_part(context: &mut CheckContext<'_>, items: &mut Items, gateway: u32) {
    let roots = [STATE, DB_DIR];
    let _state = Planted::new(Identity::Serve, STATE_CONTROL, FAKE_VALUE);
    let _db = Planted::new(Identity::Serve, DB_CONTROL, FAKE_VALUE);
    let searches = [
        Search {
            uid: 1001,
            controls: vec![("known", STATE_CONTROL)],
            scan: value_as_gateway(gateway, FAKE_VALUE, &roots),
        },
        Search {
            uid: 1002,
            controls: vec![("known", STATE_CONTROL), ("known", DB_CONTROL)],
            scan: value_as_serve(gateway, FAKE_VALUE, &roots),
        },
    ];
    record_values(
        context,
        items,
        "e key value",
        &format!("SESSION_KEY value in files under {STATE} and {DB_DIR}: not found"),
        &searches,
    );
}

/// The config file the running gateway was started with, as `engine.json` names it.
fn gateway_config(procs: &Procs, gateway: u32) -> Result<String, String> {
    let config = load_config(Path::new(ENGINE_JSON)).map_err(|e| e.to_string())?;
    let file = &config.gateway().ok_or("engine.json has no gateway")?.config;
    let args = procs
        .cmdline(gateway)
        .map_err(|e| e.to_string())?
        .ok_or("the gateway is gone")?;
    args.windows(2)
        .any(|w| w[0] == "-f" && w[1] == *file)
        .then(|| file.clone())
        .ok_or_else(|| format!("agentgateway was not started with -f {file}"))
}

fn config_part(context: &mut CheckContext<'_>, items: &mut Items, procs: &Procs, gateway: u32) {
    let file = match gateway_config(procs, gateway) {
        Ok(file) => file,
        Err(why) => {
            record(context, items, "e config file", "", &[why]);
            return;
        }
    };
    // The path is from engine.json; the control is matched against its shown form.
    let shown_file = shown(Path::new(&file));
    let mut scan = value_as_gateway(gateway, CONFIG_KNOWN, &[&file]);
    let known = ("known".to_owned(), shown_file);
    if scan.as_ref().is_ok_and(|s| !s.hits.contains(&known)) {
        scan = Err(format!(
            "'{CONFIG_KNOWN}', which every gateway config holds, was not found in {file}"
        ));
    }
    let search = Search {
        uid: 1001,
        controls: Vec::new(),
        scan,
    };
    record_values(
        context,
        items,
        "e config file",
        &format!("SESSION_KEY value in {file}: not found"),
        &[search],
    );
}

fn refusal_part(context: &mut CheckContext<'_>, items: &mut Items, procs: &Procs) {
    let seen = prepare_refusal().and_then(|port| Ok((second_serve(procs)?, port)));
    let problems = match &seen {
        Ok((seen, port)) => {
            let first = seen.stderr.lines().next().unwrap_or_default();
            context.evidence(&format!(
                "serve with proxy_host {BAD_HOST}: exit {:?}; agentgateway processes {:?} before, \
                 {:?} after; first line: {}",
                seen.code,
                seen.gateways_before,
                seen.gateways_after,
                first.chars().take(200).collect::<String>()
            ));
            judge_refusal(seen, *port)
        }
        Err(why) => vec![format!(
            "the refuse test did not run: it could not be prepared or started: {why}"
        )],
    };
    record(
        context,
        items,
        "g refusal",
        "serve refused to start on an unresolvable model proxy host, created no database, started \
         no gateway and did not listen",
        &problems,
    );
    let _ = output_of(command(
        &Identity::Serve.argv(["rm", "-rf", "--", REFUSE_DIR]),
    ));
}

fn check(context: &mut CheckContext<'_>, items: &mut Items) -> Result<(), String> {
    let procs = Procs::default();
    stage_part(context, items);
    let gateway = processes_part(context, &procs)?;
    key_file_part(context, items, gateway.pid);
    value_part(context, items, gateway.pid);
    config_part(context, items, &procs, gateway.pid);
    // The searches were for the key of this process: it must still be the one, and hold it.
    if !procs.is_alive(gateway).unwrap_or(false) || gateway_env(gateway.pid) != EnvKey::Set {
        return Err(
            "the state files were not searched for the key, because agentgateway changed \
                    or its key could not be read any more"
                .to_owned(),
        );
    }
    context.evidence(&format!(
        "SESSION_KEY visible in agentgateway /proc/{}/environ from outside the sandbox: yes",
        gateway.pid
    ));
    refusal_part(context, items, &procs);
    Ok(())
}

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let mut items = Items::new();
    match check(context, &mut items) {
        Ok(()) => items.verdict(PASS),
        Err(sentence) => Verdict::fail(sentence),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environ_states() {
        for (bytes, state) in [
            (&b"A=1\0SESSION_KEY=abc\0"[..], EnvKey::Set),
            (b"A=1\0SESSION_KEY=\0", EnvKey::Empty),
            (b"A=1\0XSESSION_KEY=abc\0SESSION_KEYS=1\0", EnvKey::Absent),
            (b"", EnvKey::Unreadable),
            (b"not an entry\0=x\0", EnvKey::Unreadable),
        ] {
            assert_eq!(env_key(bytes), state, "{bytes:?}");
            assert_eq!(EnvKey::from_word(state.word()), state);
        }
        assert_eq!(key_value(b"A=1\0SESSION_KEY=a=b\0"), Some(&b"a=b"[..]));
        assert_eq!(EnvKey::from_word("present?"), EnvKey::Unreadable);
    }

    #[test]
    fn serve_env_needs_the_control_and_an_absent_key() {
        assert!(judge_serve_env(EnvKey::Set, EnvKey::Absent).is_ok());
        for control in [EnvKey::Empty, EnvKey::Absent, EnvKey::Unreadable] {
            assert!(judge_serve_env(control, EnvKey::Absent).is_err());
        }
        for serve in [EnvKey::Set, EnvKey::Empty, EnvKey::Unreadable] {
            assert!(judge_serve_env(EnvKey::Set, serve).is_err());
        }
    }

    fn mount(point: &str, options: &str) -> String {
        format!("9 1 0:1 / {point} {options} shared:1 - ext4 /dev/x rw\n")
    }

    #[test]
    fn the_stage_mount_is_read_only() {
        let root = mount("/", "rw,relatime");
        let good = format!("{root}{}", mount("/stage", "ro,relatime"));
        assert_eq!(judge_mount(&good), Ok("ro,relatime".to_owned()));
        for bad in [
            root.clone(),
            mount("/", "ro"),
            format!("{root}{}", mount("/stage", "rw,nodev")),
            format!("{good}{}", mount("/stage", "rw")),
            format!("{good}{}", mount("/stage/gen", "rw")),
            "garbage\n".to_owned(),
        ] {
            assert!(judge_mount(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_erofs_shows_a_read_only_stage() {
        assert!(judge_write(Err(ErrorKind::ReadOnlyFilesystem)).is_ok());
        for bad in [
            Ok(()),
            Err(ErrorKind::PermissionDenied),
            Err(ErrorKind::NotFound),
            Err(ErrorKind::AlreadyExists),
        ] {
            assert!(judge_write(bad).is_err(), "{bad:?}");
        }
    }

    fn scan(hits: &[(&str, &str)], denied: &[&str], errors: &[&str]) -> Scan {
        let set = |of: &[&str]| of.iter().map(|&s| s.to_owned()).collect();
        Scan {
            hits: hits
                .iter()
                .map(|(t, p)| ((*t).to_owned(), (*p).to_owned()))
                .collect(),
            denied: set(denied),
            errors: set(errors),
            files: 3,
            vanished: false,
        }
    }

    const C: (&str, &str) = ("name", NAME_CONTROL);
    const DB: &str = "/var/lib/wce2e/db/serve";

    fn search(uid: u32, scan: Result<Scan, String>) -> Search {
        Search {
            uid,
            controls: vec![C],
            scan,
        }
    }

    fn judged(first: Result<Scan, String>, second: Result<Scan, String>) -> Vec<String> {
        judge_searches(
            &[search(1001, first), search(1002, second)],
            "name",
            expected_denial,
        )
    }

    #[test]
    fn searches_that_show_nothing_is_there() {
        let ok = || Ok(scan(&[C], &[], &[]));
        assert_eq!(judged(ok(), ok()), [""; 0]);
        assert_eq!(judged(Ok(scan(&[C], &[DB], &[])), ok()), [""; 0]);
    }

    #[test]
    fn searches_that_do_not() {
        let ok = || Ok(scan(&[C], &[], &[]));
        let key = ("name", "/work/config.session.key");
        for (why, first, second) in [
            (
                "a match",
                Ok(scan(&[C, key], &[], &[])),
                Ok(scan(&[C], &[], &[])),
            ),
            (
                "a match of a failed search",
                Ok(scan(&[key], &[], &[])),
                ok(),
            ),
            ("no control", Ok(scan(&[], &[], &[])), ok()),
            ("no report", Err("exit 1".to_owned()), ok()),
            (
                "a missing root",
                Ok(scan(&[C], &[], &["/stage (entity not found)"])),
                ok(),
            ),
            (
                "an unexpected refusal",
                Ok(scan(&[C], &["/stage"], &[])),
                ok(),
            ),
            (
                "nobody entered",
                Ok(scan(&[C], &[DB], &[])),
                Ok(scan(&[C], &["/var/lib/wce2e/db"], &[])),
            ),
            (
                "only a failed search entered",
                Ok(scan(&[C], &[DB], &[])),
                Ok(scan(&[], &[], &[])),
            ),
        ] {
            assert!(!judged(first, second).is_empty(), "{why}");
        }
    }

    #[test]
    fn refusals_that_are_expected() {
        for (uid, path) in [
            (1001, DB),
            (1001, SESSIONS),
            (1002, "/stage/gen/agentgateway"),
            (1002, "/var/lib/wce2e/sessions/runs/r/coder/home/.x"),
            (1000, "/tmp/private"),
        ] {
            assert!(expected_denial(uid, path), "{uid} {path}");
        }
        for (uid, path) in [
            (1002, DB),
            (1001, "/stage/gen/agentgateway"),
            (1002, SESSIONS),
            (1001, "/tmp"),
            (1001, "/var/lib/wce2e/state/serve"),
        ] {
            assert!(!expected_denial(uid, path), "{uid} {path}");
        }
    }

    #[test]
    fn reports_are_whole_or_nothing() {
        let full = scan(&[C], &[DB], &["/x (other)"]);
        assert_eq!(Scan::parse(&full.report()), Some(full));
        for bad in ["", "files\t1\n", "junk\ndone\n", "files\tx\ndone\n"] {
            assert_eq!(Scan::parse(bad), None, "{bad:?}");
        }
    }

    /// Gives one byte a read, so that every match spans reads.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            let n = self.0.len().min(1);
            to[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn needles_across_reads() {
        let needles: [(&str, &[u8]); 3] = [("a", b"abc"), ("b", b"x"), ("c", b"abd")];
        let found = holds(Trickle(b"..ababc.."), &needles).unwrap();
        assert_eq!(found, [true, false, false]);
        let mut big = vec![b'.'; 200_000];
        big[65_535..65_538].copy_from_slice(b"abc");
        assert_eq!(holds(&big[..], &needles).unwrap(), [true, false, false]);
    }

    #[test]
    fn walking_finds_names_and_values_and_reports_a_missing_root() {
        let root = std::env::temp_dir().join(format!("wce2e-c6-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("db/serve")).unwrap();
        fs::write(root.join("db/serve/control"), "has fake-known in it").unwrap();
        fs::write(root.join("config.session.key.x"), "has fake-key in it").unwrap();
        let roots = [root.clone(), root.join("missing")];
        let at = |parts: &str| shown(&parts.split('/').fold(root.clone(), |p, part| p.join(part)));

        let names = walk(&roots, &Look::Names(KEY_FILE_PREFIX));
        let name_hit = ("name".to_owned(), at("config.session.key.x"));
        assert_eq!(names.hits, BTreeSet::from([name_hit]));
        assert_eq!(names.errors.len(), 1);

        let needles: [(&str, &[u8]); 2] = [("key", b"fake-key"), ("known", b"fake-known")];
        let content = walk(&roots, &Look::Content(&needles));
        assert_eq!(
            content.hits,
            BTreeSet::from([
                ("key".to_owned(), at("config.session.key.x")),
                ("known".to_owned(), at("db/serve/control")),
            ])
        );
        assert_eq!((content.files, content.errors.len()), (2, 1));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_vanished_entry_repeats_the_walk_and_keeps_what_was_found() {
        let mut gone = Scan::default();
        let not_found = io::Error::from(ErrorKind::NotFound);
        refused_below(&mut gone, Path::new("a"), &not_found);
        assert!(gone.vanished && gone.errors.is_empty());
        gone.hits.insert(("key".into(), "a".into()));
        let mut unreadable = Scan::default();
        refused_below(&mut unreadable, Path::new("b"), &ErrorKind::Other.into());
        assert!(!unreadable.vanished);
        unreadable.files = 3;

        let mut passes = vec![unreadable, gone];
        let all = until_settled(|| passes.pop().unwrap());
        assert_eq!(passes.len(), 0);
        assert_eq!((all.hits.len(), all.errors.len(), all.files), (1, 1, 3));
        assert!(!all.vanished);
    }

    fn refusal() -> Refusal {
        Refusal {
            code: Some(1),
            stdout: String::new(),
            stderr: format!("error: cannot resolve the model proxy host {BAD_HOST}:4000: no\n"),
            gateways_before: Ok(1),
            gateways_after: Ok(1),
            database: Vec::new(),
            test_port: Connect::Refused,
            serve_port: Connect::Open,
        }
    }

    #[test]
    fn a_refusal_is_that_very_refusal() {
        assert_eq!(judge_refusal(&refusal(), 4000), [""; 0]);
        let changes: [fn(&mut Refusal); 12] = [
            |r| r.code = Some(2),
            |r| r.code = None,
            |r| r.stderr = "error: cannot listen on 127.0.0.1:18080\n".to_owned(),
            |r| r.stderr.push_str("error: something else\n"),
            |r| r.stdout = "listening on http://127.0.0.1:18080\n".to_owned(),
            |r| r.gateways_after = Ok(2),
            |r| r.gateways_before = Ok(0),
            |r| r.gateways_after = Err("unreadable".to_owned()),
            |r| r.database.push("refuse.db was created".to_owned()),
            |r| r.test_port = Connect::Open,
            |r| r.test_port = Connect::NoAnswer,
            |r| r.serve_port = Connect::Refused,
        ];
        for (n, change) in changes.into_iter().enumerate() {
            let mut seen = refusal();
            change(&mut seen);
            assert!(!judge_refusal(&seen, 4000).is_empty(), "change {n}");
        }
        assert_ne!(judge_refusal(&refusal(), 4001), [""; 0]);
    }

    #[test]
    fn only_the_proxy_host_changes() {
        let changed = with_bad_host(r#"{"a":1,"gateway":{"proxy_host":"h","proxy_port":4}}"#);
        assert_eq!(
            serde_json::from_str::<Value>(&changed.unwrap()).unwrap(),
            serde_json::json!({"a": 1, "gateway": {"proxy_host": BAD_HOST, "proxy_port": 4}})
        );
        assert_eq!(with_bad_host(r#"{"gateway":{}}"#), None);
    }
}
