//! The bed's one `AppArmor` profile, shared by both modes (O9, R13, D5, D7, D9, E5).
//!
//! The records under [`Host::aa_records`] have the names and formats that the former shell drivers
//! used, so that what they left on a host is still understood.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, DirEntry};
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::Claim;
use crate::paths::{Host, PathError, check_safe_dir};
use crate::runner::{Cmd, RunError, Runner};
use crate::settings::Bed;
use crate::teardown::{Outcome, say};
use crate::work::is_marker;

/// The name that the repo file gives the profile.
const BASE: &str = "workcell-srt";

const PROFILE: &str = "profile";
const OWNED: &str = "loaded-by-bed";
const LOAD: &str = "load";
const MARK: &str = "user-";
/// The files that [`AppArmor::remove_records`] may delete.
const KNOWN: [&str; 4] = [PROFILE, LOAD, "profile.new", "load.new"];

/// Why the profile cannot be loaded or its records cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum AaError {
    #[error(transparent)]
    Path(#[from] PathError),
    #[error(transparent)]
    Run(#[from] RunError),
    #[error("cannot use {}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("cannot use the profile in {} as {name}: {why}", .path.display())]
    Profile {
        path: PathBuf,
        name: String,
        why: &'static str,
    },
    #[error("cannot tell whether {name} is the bed's: {why}")]
    Unknown { name: String, why: String },
    #[error(
        "the AppArmor profile {name} {why}; load under another name with \
         WORKCELL_E2E_AA_NAME={BASE}-<suffix>, replace it knowingly with \
         WORKCELL_E2E_AA_REPLACE=1, or unload it by hand"
    )]
    NotOurs { name: String, why: &'static str },
    #[error("{0} is not loaded")]
    NotLoaded(String),
    #[error("{0} is still loaded after apparmor_parser -R")]
    StillLoaded(String),
}

fn at<T>(path: &Path, result: io::Result<T>) -> Result<T, AaError> {
    result.map_err(|source| AaError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// `None` if the thing is not there.
fn found<T>(path: &Path, result: io::Result<T>) -> Result<Option<T>, AaError> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => at(path, other).map(Some),
    }
}

/// The entries of `dir`, sorted by name, or `None` if there is no such directory.
fn entries(dir: &Path) -> Result<Option<Vec<DirEntry>>, AaError> {
    let Some(read) = found(dir, fs::read_dir(dir))? else {
        return Ok(None);
    };
    let mut all = at(dir, read.collect::<io::Result<Vec<_>>>())?;
    all.sort_by_key(DirEntry::file_name);
    Ok(Some(all))
}

/// The names of the `user-*` marks in a record directory.
fn marks(dir: &Path) -> Result<Vec<OsString>, AaError> {
    let names = entries(dir)?.unwrap_or_default();
    let names = names.iter().map(DirEntry::file_name);
    Ok(names
        .filter(|name| name.as_encoded_bytes().starts_with(MARK.as_bytes()))
        .collect())
}

fn owned(dir: &Path) -> Result<bool, AaError> {
    let file = dir.join(OWNED);
    at(&file, is_marker(&file))
}

fn remove(file: &Path) -> Result<(), AaError> {
    found(file, fs::remove_file(file)).map(drop)
}

/// Writes `file` so that it is there whole or not at all.
fn write_whole(file: &Path, content: &[u8]) -> Result<(), AaError> {
    let mut part = file.as_os_str().to_owned();
    part.push(".new");
    let part = PathBuf::from(part);
    at(&part, fs::write(&part, content))?;
    at(file, fs::rename(&part, file))
}

/// `apparmor_parser -R` unloads whatever its file names, so the file must name only `name`.
fn check_header(text: &str, name: &str) -> Result<(), &'static str> {
    let mut headers = text.lines().filter_map(|l| l.strip_prefix("profile "));
    let (Some(header), None) = (headers.next(), headers.next()) else {
        return Err("it must have exactly one unindented profile header");
    };
    if header.split_ascii_whitespace().next() != Some(name) {
        return Err("its header names another profile");
    }
    Ok(())
}

/// The repo's profile, renamed to `name` (R13). A form that the rename does not know is refused.
fn render(source: &str, name: &str) -> Result<String, &'static str> {
    let mut text = source.replace('\r', "");
    if name != BASE {
        let header = format!("profile {BASE} ");
        let renamed = format!("profile {name} ");
        text = text
            .split_inclusive('\n')
            .map(|line| match line.strip_prefix(&header) {
                Some(rest) => format!("{renamed}{rest}"),
                None => line.to_owned(),
            })
            .collect();
        for end in [",", "//"] {
            let (old, new) = (format!("peer={BASE}{end}"), format!("peer={name}{end}"));
            text = text.replace(&old, &new);
        }
    }
    check_header(&text, name)?;
    let mut rules = text.lines().filter(|l| !l.trim_start().starts_with('#'));
    let old_left = |l: &str| {
        l.match_indices(BASE)
            .any(|(i, _)| !l[i..].starts_with(name))
    };
    if name != BASE && rules.any(old_left) {
        return Err("a line still holds the old name after the rename");
    }
    Ok(text)
}

/// What the kernel and the records say about the profile.
enum Load {
    Absent,
    /// The load in the kernel is the one in the record.
    Matches {
        owned: bool,
    },
    /// Loaded, and why it is not the recorded load.
    Other(&'static str),
}

/// The proof that the load in the kernel is the bed's own. Only [`AppArmor::claim`] makes it.
#[derive(Debug)]
pub struct OurLoad {
    /// The copy that was loaded.
    profile: PathBuf,
}

/// The profile `name`, as one mode of the bed uses it.
pub struct AppArmor<'a> {
    host: &'a Host,
    bed: Bed,
    name: &'a str,
}

impl<'a> AppArmor<'a> {
    #[must_use]
    pub fn new(host: &'a Host, bed: Bed, name: &'a str) -> Self {
        Self { host, bed, name }
    }

    fn dir(&self) -> PathBuf {
        self.host.aa_records.join(self.name)
    }

    fn mark(&self) -> String {
        format!("{MARK}{}", self.bed.as_str())
    }

    fn loaded(&self) -> Result<bool, AaError> {
        let list = &self.host.aa_profiles;
        let text = at(list, fs::read(list))?;
        let start = format!("{} (", self.name);
        Ok(text
            .split(|&b| b == b'\n')
            .any(|line| line.starts_with(start.as_bytes())))
    }

    /// Identifies the load in the kernel: the policy directory, whose number is new after an unload,
    /// and the hash of the policy. `None` if that cannot be told, as a name alone says too little.
    fn identity(&self) -> Result<Option<Vec<u8>>, AaError> {
        let prefix = format!("{}.", self.name);
        let mut identity = Vec::new();
        for entry in entries(&self.host.aa_policy)?.unwrap_or_default() {
            let file_name = entry.file_name();
            let Some(dir_name) = file_name.to_str() else {
                continue;
            };
            let number = dir_name.strip_prefix(&prefix);
            if !number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
                continue;
            }
            let dir = entry.path();
            if !found(&dir, fs::metadata(&dir))?.is_some_and(|m| m.is_dir()) {
                continue;
            }
            let mut hash = Vec::new();
            for file in ["sha256", "sha1"].map(|f| dir.join(f)) {
                hash.extend(found(&file, fs::read(&file))?.unwrap_or_default());
            }
            hash.iter_mut()
                .filter(|b| **b == b'\n')
                .for_each(|b| *b = b' ');
            if hash.iter().all(|&b| b == b' ') {
                return Ok(None);
            }
            identity.extend_from_slice(dir_name.as_bytes());
            identity.push(b' ');
            identity.extend(hash);
            identity.push(b'\n');
        }
        Ok((!identity.is_empty()).then_some(identity))
    }

    fn survey(&self) -> Result<Load, AaError> {
        let dir = self.dir();
        check_safe_dir(self.host, &dir)?;
        if !self.loaded()? {
            return Ok(Load::Absent);
        }
        let file = dir.join(LOAD);
        let record = found(&file, fs::read(&file))?.unwrap_or_default();
        let trim = |mut text: &[u8]| {
            while let Some(rest) = text.strip_suffix(b"\n") {
                text = rest;
            }
            text.to_vec()
        };
        let record = trim(&record);
        if record.iter().all(u8::is_ascii_whitespace) {
            return Ok(Load::Other(
                "is loaded, and there is no record to identify the load",
            ));
        }
        Ok(match self.identity()? {
            None => Load::Other("is loaded, and the load cannot be identified: no hash"),
            Some(now) if trim(&now) == record => Load::Matches {
                owned: owned(&dir)?,
            },
            Some(_) => Load::Other("was loaded again since the bed loaded it"),
        })
    }

    /// Whose is the load in the kernel? Changes nothing.
    #[must_use]
    pub fn claim(&self) -> Claim<OurLoad> {
        let name = self.name;
        match self.survey() {
            Ok(Load::Absent) => Claim::Absent,
            Ok(Load::Matches { owned: true }) => Claim::Ours(OurLoad {
                profile: self.dir().join(PROFILE),
            }),
            Ok(Load::Matches { owned: false }) => Claim::Foreign(format!(
                "{name} was replaced by the bed, which does not own it"
            )),
            Ok(Load::Other(why)) => Claim::Foreign(format!("{name} {why}")),
            Err(e) => Claim::Unknown(e.to_string()),
        }
    }

    /// Loads the profile from `source` and notes that this mode uses it. `replace` takes a load
    /// that is not the bed's, without owning it.
    ///
    /// # Errors
    ///
    /// The profile cannot be rendered, the load in the kernel is not to be touched, a record
    /// cannot be written or the load fails.
    pub fn acquire(
        &self,
        source: &Path,
        replace: bool,
        runner: &mut dyn Runner,
        out: &mut dyn Write,
    ) -> Result<(), AaError> {
        let text = at(source, fs::read_to_string(source))?;
        let text = render(&text, self.name).map_err(|why| self.bad_profile(source, why))?;
        check_safe_dir(self.host, &self.dir())?;
        let load = self.survey().map_err(|e| AaError::Unknown {
            name: self.name.to_owned(),
            why: e.to_string(),
        })?;
        if let Load::Other(why) = load
            && !replace
        {
            let name = self.name.to_owned();
            return Err(AaError::NotOurs { name, why });
        }
        self.record_intent(&load, &text)?;
        let file = self.dir().join(PROFILE);
        let cmd = Cmd::new("apparmor_parser").args(["-r"]).args([file]);
        runner.check(&cmd)?;
        self.record_load(out)?;
        say(out, format_args!("{} loaded", self.name));
        Ok(())
    }

    fn bad_profile(&self, path: &Path, why: &'static str) -> AaError {
        AaError::Profile {
            path: path.to_path_buf(),
            name: self.name.to_owned(),
            why,
        }
    }

    /// The records before the act (E5). The order matters: a kill between two writes must not
    /// leave a load that is not ours looking as ours.
    fn record_intent(&self, load: &Load, text: &str) -> Result<(), AaError> {
        let dir = self.dir();
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o755);
        at(&dir, builder.create(&dir))?;
        let owned = dir.join(OWNED);
        match load {
            // The stale record goes before ownership is claimed.
            Load::Absent => {
                remove(&dir.join(LOAD))?;
                at(&owned, fs::write(&owned, ""))?;
            }
            // Ownership goes before the record that could back it.
            Load::Other(_) => {
                remove(&owned)?;
                remove(&dir.join(LOAD))?;
            }
            Load::Matches { .. } => {}
        }
        write_whole(&dir.join(PROFILE), text.as_bytes())?;
        let mark = dir.join(self.mark());
        at(&mark, fs::write(&mark, ""))
    }

    fn record_load(&self, out: &mut dyn Write) -> Result<(), AaError> {
        if !self.loaded()? {
            return Err(AaError::NotLoaded(self.name.to_owned()));
        }
        let file = self.dir().join(LOAD);
        if let Some(identity) = self.identity()? {
            return write_whole(&file, &identity);
        }
        remove(&file)?;
        say(
            out,
            format_args!(
                "WARNING: cannot identify this load under {}; the bed will leave {} loaded",
                self.host.aa_policy.display(),
                self.name
            ),
        );
        Ok(())
    }

    /// Ends this mode's use. The profile is unloaded only if the bed loaded it, it is still that
    /// load and no mode uses it (D5).
    pub fn release(&self, runner: &mut dyn Runner) -> Outcome {
        self.try_release(runner)
            .unwrap_or_else(|e| Outcome::Failed(e.to_string()))
    }

    fn try_release(&self, runner: &mut dyn Runner) -> Result<Outcome, AaError> {
        let (name, dir) = (self.name, self.dir());
        if !check_safe_dir(self.host, &dir)? {
            return Ok(Outcome::Nothing(format!("no records of {name}")));
        }
        let mark = dir.join(self.mark());
        if !owned(&dir)? {
            remove(&mark)?;
            return Ok(Outcome::LeftAlone(format!(
                "{name} was not loaded by the bed (or is already unloaded)"
            )));
        }
        let ours = self.mark();
        if let Some(other) = marks(&dir)?.iter().find(|m| **m != *ours) {
            remove(&mark)?;
            let other = other.to_string_lossy();
            let mode = other.strip_prefix(MARK).unwrap_or(&other);
            return Ok(Outcome::LeftAlone(format!(
                "{name} is still used by the {mode} mode; left loaded"
            )));
        }
        Ok(match self.claim() {
            Claim::Absent => {
                self.drop_records()?;
                Outcome::Nothing(format!("{name} is not loaded"))
            }
            Claim::Foreign(why) => {
                self.drop_records()?;
                Outcome::LeftAlone(format!("{why}; left loaded"))
            }
            Claim::Unknown(why) => Outcome::Failed(self.kept(&why)),
            Claim::Ours(proof) => match self.unload(proof, runner) {
                Ok(()) => {
                    self.drop_records()?;
                    Outcome::Done(format!("unloaded {name}"))
                }
                Err(e) => Outcome::Failed(self.kept(&e.to_string())),
            },
        })
    }

    /// Names the command to run by hand only for a copy that would unload this profile alone.
    fn kept(&self, why: &str) -> String {
        let (name, copy) = (self.name, self.dir().join(PROFILE));
        let way = match self.check_copy(&copy) {
            Ok(()) => format!("with: apparmor_parser -R {}", copy.display()),
            Err(_) => format!("by its name, {name}, and not with {}", copy.display()),
        };
        format!(
            "{why}; the records of {name} are kept; if the loaded profile is the bed's, unload it \
             {way}"
        )
    }

    fn check_copy(&self, copy: &Path) -> Result<(), AaError> {
        let text = at(copy, fs::read_to_string(copy))?;
        check_header(&text, self.name).map_err(|why| self.bad_profile(copy, why))
    }

    fn unload(&self, proof: OurLoad, runner: &mut dyn Runner) -> Result<(), AaError> {
        let OurLoad { profile } = proof;
        self.check_copy(&profile)?;
        let cmd = Cmd::new("apparmor_parser").args(["-R"]).args([profile]);
        runner.check(&cmd)?;
        if self.loaded()? {
            return Err(AaError::StillLoaded(self.name.to_owned()));
        }
        Ok(())
    }

    /// Ownership goes first and our mark last, so that a rerun finds what is left.
    fn drop_records(&self) -> Result<(), AaError> {
        let dir = self.dir();
        for file in [OWNED, LOAD, &self.mark()] {
            remove(&dir.join(file))?;
        }
        Ok(())
    }

    /// Profiles under other names that still need their records, so `purge` must stop (D7).
    #[must_use]
    pub fn other_names(&self) -> Outcome {
        match self.find_other_names() {
            Ok(ways) if ways.is_empty() => {
                Outcome::Nothing("no profile under another name is in use".to_owned())
            }
            Ok(ways) => Outcome::Failed(ways.join("; ")),
            Err(e) => Outcome::Failed(e.to_string()),
        }
    }

    fn find_other_names(&self) -> Result<Vec<String>, AaError> {
        let root = &self.host.aa_records;
        check_safe_dir(self.host, root)?;
        let script = match self.bed {
            Bed::Pod => "run.sh",
            Bed::Container => "container.sh",
        };
        let ours = self.mark();
        let mut ways = Vec::new();
        for entry in entries(root)?.unwrap_or_default() {
            let (dir, name) = (entry.path(), entry.file_name());
            if name == self.name || !at(&dir, entry.file_type())?.is_dir() {
                continue;
            }
            let marks = marks(&dir)?;
            // Owned with no mark: a release was interrupted or failed.
            if marks.iter().any(|m| **m == *ours) || (marks.is_empty() && owned(&dir)?) {
                let name = name.to_string_lossy();
                ways.push(format!(
                    "the AppArmor profile {name} still needs its records; release it first: \
                     WORKCELL_E2E_AA_NAME={name} {script} down, then purge again"
                ));
            }
        }
        Ok(ways)
    }

    /// Removes the records that no mode needs, and the record directory when empty (D9).
    #[must_use]
    pub fn remove_records(&self) -> Outcome {
        let mut swept = Swept::default();
        if let Err(e) = self.sweep(&mut swept) {
            swept.failed.push(e.to_string());
        }
        swept.outcome()
    }

    fn sweep(&self, swept: &mut Swept) -> Result<(), AaError> {
        let root = &self.host.aa_records;
        if !check_safe_dir(self.host, root)? {
            return Ok(());
        }
        for entry in entries(root)?.unwrap_or_default() {
            let path = entry.path();
            match sweep_name(&path, &entry) {
                Ok(None) => swept.removed.push(path.display().to_string()),
                Ok(Some(why)) => swept.left.push(format!("{}: {why}", path.display())),
                Err(e) => swept.failed.push(e.to_string()),
            }
        }
        if entries(root)?.is_some_and(|rest| rest.is_empty()) {
            at(root, fs::remove_dir(root))?;
            swept.removed.push(root.display().to_string());
        }
        Ok(())
    }
}

/// Removes the record directory of one name, or says why it stays. Never recursive: only files
/// that the bed writes are deleted.
fn sweep_name(dir: &Path, entry: &DirEntry) -> Result<Option<String>, AaError> {
    if !at(dir, entry.file_type())?.is_dir() {
        return Ok(Some("is not a directory".to_owned()));
    }
    if owned(dir)? || !marks(dir)?.is_empty() {
        return Ok(Some("the profile is still in use".to_owned()));
    }
    for file in KNOWN {
        remove(&dir.join(file))?;
    }
    let rest = entries(dir)?.unwrap_or_default();
    if !rest.is_empty() {
        let names: Vec<_> = rest
            .iter()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        return Ok(Some(format!("holds {}", names.join(", "))));
    }
    at(dir, fs::remove_dir(dir))?;
    Ok(None)
}

/// What [`AppArmor::remove_records`] did.
#[derive(Default)]
struct Swept {
    removed: Vec<String>,
    left: Vec<String>,
    failed: Vec<String>,
}

impl Swept {
    fn outcome(self) -> Outcome {
        let mut parts = Vec::new();
        for (what, list) in [
            ("failed", &self.failed),
            ("left", &self.left),
            ("removed", &self.removed),
        ] {
            if !list.is_empty() {
                parts.push(format!("{what} {}", list.join(", ")));
            }
        }
        let text = parts.join("; ");
        if !self.failed.is_empty() {
            Outcome::Failed(text)
        } else if !self.left.is_empty() {
            Outcome::LeftAlone(text)
        } else if !self.removed.is_empty() {
            Outcome::Done(text)
        } else {
            Outcome::Nothing("no AppArmor records".to_owned())
        }
    }
}
