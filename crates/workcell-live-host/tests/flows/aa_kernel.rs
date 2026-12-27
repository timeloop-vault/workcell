//! A kernel made of temporary files, with an `apparmor_parser` that starts no process, and the
//! bed's records around it.

use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::hash::{DefaultHasher, Hasher};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use workcell_live_host::Claim;
use workcell_live_host::apparmor::{AaError, AppArmor, OurLoad};
use workcell_live_host::paths::Host;
use workcell_live_host::runner::{Cmd, Done, RunError, Runner};
use workcell_live_host::settings::Bed;
use workcell_live_host::signal::Stop;
use workcell_live_host::teardown::Outcome;
use workcell_testkit::TempDir;

pub const NAME: &str = "workcell-srt";
pub const SOURCE: &str = "# workcell-srt, as in the repo\n\
    profile workcell-srt flags=(attach_disconnected) {\n  signal peer=workcell-srt,\n}\n";

/// What goes wrong with the next command.
#[derive(Debug, Clone, Copy)]
pub enum Fault {
    /// Exit code 1 or, for `Idle`, 0, and nothing happens.
    Fail,
    Idle,
    InterruptBefore,
    InterruptAfter,
}

#[derive(Debug, Clone, Copy)]
pub enum Hash {
    Real,
    Blank,
    None,
}

pub struct Kernel {
    pub profiles: PathBuf,
    pub policy: PathBuf,
    seq: u32,
    pub hash: Hash,
    pub fault: Option<Fault>,
    /// The command lines, in order.
    pub calls: Vec<String>,
    /// The record files that were there when each command ran.
    pub seen: Vec<Vec<String>>,
}

/// The file names in `dir`, sorted, or `None` if there is no such directory.
pub fn names(dir: &Path) -> Option<Vec<String>> {
    let mut all: Vec<_> = fs::read_dir(dir)
        .ok()?
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    all.sort();
    Some(all)
}

impl Kernel {
    pub fn loaded(&self, name: &str) -> bool {
        let list = fs::read_to_string(&self.profiles).unwrap();
        list.lines()
            .any(|l| l.starts_with(&format!("{name} (enforce)")))
    }

    pub fn dirs(&self, name: &str) -> Vec<PathBuf> {
        let all = names(&self.policy).unwrap_or_default();
        let ours = all
            .iter()
            .filter(|d| d.rsplit_once('.').is_some_and(|(stem, _)| stem == name));
        ours.map(|d| self.policy.join(d)).collect()
    }

    /// `apparmor_parser -r`, also as someone else runs it.
    pub fn load(&mut self, name: &str, text: &str) {
        if !self.loaded(name) {
            let list = fs::read_to_string(&self.profiles).unwrap();
            fs::write(&self.profiles, format!("{list}{name} (enforce)\n")).unwrap();
            self.seq += 1;
            fs::create_dir_all(self.policy.join(format!("{name}.{}", self.seq))).unwrap();
        }
        let mut hasher = DefaultHasher::new();
        hasher.write(text.as_bytes());
        let hash = match self.hash {
            Hash::Real => Some(format!("{:016x}\n", hasher.finish())),
            Hash::Blank => Some("\n".to_owned()),
            Hash::None => None,
        };
        if let Some(hash) = hash {
            for dir in self.dirs(name) {
                fs::write(dir.join("sha256"), &hash).unwrap();
            }
        }
    }

    /// `apparmor_parser -R`, also as someone else runs it.
    pub fn unload(&mut self, name: &str) {
        let list = fs::read_to_string(&self.profiles).unwrap();
        let start = format!("{name} (");
        let rest: String = list
            .split_inclusive('\n')
            .filter(|l| !l.starts_with(&start))
            .collect();
        fs::write(&self.profiles, rest).unwrap();
        for dir in self.dirs(name) {
            fs::remove_dir_all(dir).unwrap();
        }
    }
}

impl Runner for Kernel {
    fn run(&mut self, cmd: &Cmd) -> Result<Done, RunError> {
        assert_eq!(cmd.get_program(), "apparmor_parser");
        let [flag, file] = cmd.get_args() else {
            panic!("unexpected command `{cmd}`");
        };
        self.calls.push(cmd.to_string());
        let file = Path::new(file);
        self.seen.push(names(file.parent().unwrap()).unwrap());
        let text = fs::read_to_string(file).unwrap();
        let header = text.lines().find_map(|l| l.strip_prefix("profile "));
        let name = header.unwrap().split(' ').next().unwrap();
        let fault = self.fault.take();
        match fault {
            Some(Fault::Fail) => return Ok(exit(1)),
            Some(Fault::Idle) => return Ok(exit(0)),
            Some(Fault::InterruptBefore) => return Err(RunError::Interrupted(Stop::Interrupt)),
            Some(Fault::InterruptAfter) | None => {}
        }
        match flag.to_str() {
            Some("-r") => self.load(name, &text),
            Some("-R") => self.unload(name),
            _ => panic!("unexpected command `{cmd}`"),
        }
        match fault {
            Some(_) => Err(RunError::Interrupted(Stop::Interrupt)),
            None => Ok(exit(0)),
        }
    }

    fn take_stop(&mut self) -> Option<Stop> {
        None
    }
}

fn exit(code: i32) -> Done {
    let (code, stdout) = (Some(code), Vec::new());
    Done {
        code,
        stdout,
        unsaved: None,
    }
}

pub fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

/// A host in a temporary directory, its kernel and the profile of the repo.
pub struct World {
    pub tmp: TempDir,
    pub host: Host,
    pub source: PathBuf,
    pub kernel: Kernel,
}

impl World {
    pub fn new() -> Self {
        let tmp = TempDir::new("live-host-aa");
        chmod(tmp.path(), 0o755);
        let host = Host {
            root_uid: tmp.path().metadata().unwrap().uid(),
            trust_root: tmp.path().to_path_buf(),
            aa_profiles: tmp.join("profiles"),
            aa_policy: tmp.join("policy"),
            aa_records: tmp.join("run/workcell-e2e/apparmor"),
            ..Host::real()
        };
        tmp.write("profiles", "docker-default (enforce)\n");
        tmp.write("source", SOURCE);
        let kernel = Kernel {
            profiles: host.aa_profiles.clone(),
            policy: host.aa_policy.clone(),
            seq: 0,
            hash: Hash::Real,
            fault: None,
            calls: Vec::new(),
            seen: Vec::new(),
        };
        let source = tmp.join("source");
        Self {
            tmp,
            host,
            source,
            kernel,
        }
    }

    pub fn record(&self, name: &str, file: &str) -> PathBuf {
        self.host.aa_records.join(name).join(file)
    }

    pub fn records(&self, name: &str) -> Vec<String> {
        names(&self.host.aa_records.join(name)).unwrap_or_default()
    }

    pub fn snapshot(&self, name: &str) -> BTreeMap<String, String> {
        let read = |f: String| {
            let text = fs::read_to_string(self.record(name, &f)).unwrap();
            (f, text)
        };
        self.records(name).into_iter().map(read).collect()
    }

    /// The flags of the commands since the last look.
    pub fn ran(&mut self) -> Vec<String> {
        let flag = |line: String| line.split(' ').nth(1).unwrap().to_owned();
        self.kernel.calls.drain(..).map(flag).collect()
    }

    pub fn acquire(&mut self, bed: Bed, name: &str, replace: bool) -> Result<String, AaError> {
        let mut out = Vec::new();
        AppArmor::new(&self.host, bed, name).acquire(
            &self.source,
            replace,
            &mut self.kernel,
            &mut out,
        )?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[track_caller]
    pub fn up(&mut self, bed: Bed, name: &str) -> String {
        self.acquire(bed, name, false).unwrap()
    }

    pub fn down(&mut self, bed: Bed, name: &str) -> Outcome {
        AppArmor::new(&self.host, bed, name).release(&mut self.kernel)
    }

    pub fn claim(&self, name: &str) -> Claim<OurLoad> {
        AppArmor::new(&self.host, Bed::Pod, name).claim()
    }
}
