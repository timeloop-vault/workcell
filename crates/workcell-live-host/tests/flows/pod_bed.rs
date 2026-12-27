//! A pod bed on a temporary host, and the command lines that its commands run.

use std::fs::{self, Permissions};
use std::ops::{Deref, DerefMut};
use std::os::unix::fs::PermissionsExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use workcell_live_host::commands::Ctx;
use workcell_live_host::pod_commands::up;
use workcell_live_host::runner::Cmd;
use workcell_live_host::settings::Bed;
use workcell_live_host::teardown::Part;

use crate::aa_kernel::World;
use crate::container_bed::{KEY, Line, Ran, Unit, builder_of, says};
use crate::fake::{Answer, FAIL, OK};
use crate::import::{A, NAME, image, ls};
use crate::kube::{
    CREATE as CREATE_SECRET, GET_POD, GET_SECRET, OURS, RM_POD, RM_SECRET, WAIT as WAIT_NODE, k,
};

pub const POD_IMAGE: &str = "workcell-e2e-pod:dev";
pub const POD_YAML: &str = include_str!("../../../../scripts/live-e2e/pod.yaml");
pub const UPSTREAM: &str = "http://models.example.com/v1";
pub const CONTROL: &str = "https://control.example.com";

pub const CREATE_POD: &str = k!("create -f -");
pub const WAIT_POD: &str = k!("wait --for=condition=Ready pod/wce2e --timeout=300s");
pub const DESCRIBE_POD: &str = k!("describe pod wce2e");
pub const EXEC: &str = k!("exec -i wce2e -- /stage/bin/workcell-live-checks");

/// The answers of a claim of the pod or the Secret; `OURS` and `FOREIGN` are those of `kube`.
pub const ABSENT: Answer = OK;
pub const NO_ANSWER: Answer = FAIL;

/// Neither the key, plain or as the Secret holds it, nor a host of opencode mode is on a command
/// line or in the output.
#[track_caller]
pub fn assert_opencode_hidden(ran: &Ran) {
    let encoded = STANDARD.encode(KEY);
    for secret in [KEY, &encoded, "models.example.com", "control.example.com"] {
        ran.fake.assert_hidden(secret, ran.out.as_bytes());
    }
}

/// What an earlier run left, as `up` finds it.
#[derive(Debug, Clone, Copy, Default)]
// Each field is one thing that is there or not, in any combination; a test names those it sets.
#[allow(clippy::struct_excessive_bools)]
pub struct There {
    pub builder: bool,
    pub image: bool,
    /// k3s lists the image; its record must be in the work dir.
    pub k3s: bool,
    /// `importing` is in the work dir.
    pub importing: bool,
    pub pod: bool,
    pub secret: bool,
}

impl There {
    /// All that a completed `up` leaves.
    pub const ALL: Self = Self {
        builder: true,
        image: true,
        k3s: true,
        importing: false,
        pod: true,
        secret: true,
    };
}

/// A directory that the bed takes as safe, whatever the umask.
pub fn safe_dir(dir: &Path) {
    fs::create_dir(dir).unwrap();
    fs::set_permissions(dir, Permissions::from_mode(0o755)).unwrap();
}

/// A [`Unit`] that is switched to the pod bed, in claude or opencode mode.
pub struct PodUnit {
    pub unit: Unit,
    pub opencode: bool,
    /// The digest that `index.json` of the saved image names; `None` writes no archive.
    pub saved: Option<&'static str>,
}

impl Deref for PodUnit {
    type Target = Unit;

    fn deref(&self) -> &Unit {
        &self.unit
    }
}

impl DerefMut for PodUnit {
    fn deref_mut(&mut self) -> &mut Unit {
        &mut self.unit
    }
}

impl PodUnit {
    pub fn new() -> Self {
        Self::on(Unit::on(World::new()))
    }

    /// Shares the host of `unit`: `switch(Bed::Container)` gives the container bed back.
    pub fn on(mut unit: Unit) -> Self {
        let tmp = unit.world.tmp.path().to_path_buf();
        unit.world.host.var_tmp = tmp.join("var_tmp");
        let node = tmp.join("kubelet/seccomp/profiles/spike-bwrap.json");
        unit.world.host.seccomp_node = node;
        for dir in ["var_tmp", "kubelet", "kubelet/seccomp"] {
            safe_dir(&tmp.join(dir));
        }
        let e2e = unit.repo.join("scripts/live-e2e");
        fs::write(e2e.join("pod.yaml"), POD_YAML).unwrap();
        fs::write(e2e.join("config/workcell-opencode.yaml"), "b: 2\n").unwrap();
        unit.switch(Bed::Pod);
        Self {
            unit,
            opencode: false,
            saved: Some(A),
        }
    }

    /// Opencode mode with a key file of `key`, an upstream, a model and a control URL.
    pub fn use_opencode(&mut self, key: &str) {
        let file = self.world.tmp.join("key");
        fs::write(&file, format!("{key}\n")).unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        self.opencode = true;
        self.env = vec![
            ("WORKCELL_E2E_MODE", "opencode".into()),
            ("WORKCELL_E2E_UPSTREAM", UPSTREAM.into()),
            ("WORKCELL_E2E_MODEL", "test-model".into()),
            ("WORKCELL_E2E_CONTROL_URL", CONTROL.into()),
        ];
    }

    pub fn run(&mut self, part: Part<Ctx>, script: &[Line]) -> Ran {
        self.run_seeing(part, script, &mut |_| {})
    }

    /// Runs `part`; `docker save` writes the archive, and `seen` sees every command first.
    pub fn run_seeing(
        &mut self,
        part: Part<Ctx>,
        script: &[Line],
        seen: &mut dyn FnMut(&Cmd),
    ) -> Ran {
        let mut ctx = self.ctx();
        let (save, saved) = (self.save_line(), self.saved);
        let tar = self.work.join("image.tar");
        self.unit.run_with(&mut ctx, part, script, &mut |cmd| {
            if let Some(digest) = saved.filter(|_| cmd.to_string() == save) {
                fs::write(&tar, image(digest)).unwrap();
            }
            seen(cmd);
        })
    }

    /// An `up` that is killed after `script`: the fake panics at the next command, so no cleanup
    /// runs.
    pub fn killed_up(&mut self, script: &[Line]) {
        let killed = catch_unwind(AssertUnwindSafe(|| self.run(up, script)));
        let why = killed.err().expect("not killed");
        let why = why.downcast_ref::<String>().unwrap();
        assert!(why.contains("the script has ended"), "{why}");
    }

    /// The stage dir.
    pub fn stage(&self) -> PathBuf {
        self.world.host.var_tmp.join("wce2e")
    }

    fn save_line(&self) -> &'static str {
        self.line("docker save -o {work}/image.tar workcell-e2e-{bed}:dev")
    }

    /// `up` up to the claims of the pod and the Secret.
    pub fn preflight(pod: Answer, secret: Answer) -> Vec<Line> {
        let mut script = crate::container_bed::preflight(vec![]);
        script.extend([(WAIT_NODE, OK), (GET_POD, pod), (GET_SECRET, secret)]);
        script
    }

    /// `up` up to the gate of the image.
    pub fn to_import(&self, there: There) -> Vec<Line> {
        let claim = |ours| if ours { OURS } else { ABSENT };
        let mut script = Self::preflight(claim(there.pod), claim(there.secret));
        script.extend(builder_of("pod", there.builder));
        script.push((self.line("apparmor_parser -r {records}/profile"), OK));
        script.extend(self.build_lines(there.image));
        script
    }

    pub fn import(&self, there: There) -> Vec<Line> {
        let listed = if there.k3s { ls(&[(NAME, A)]) } else { ls(&[]) };
        let mut script = Vec::from_iter(there.importing.then_some(listed));
        let import = self.line("k3s ctr -n k8s.io images import {work}/image.tar");
        script.extend([listed, (self.save_line(), OK), (import, OK)]);
        script.push(ls(&[(NAME, A)]));
        script
    }

    /// `up` up to the old pod: all before anything of an earlier `up` is replaced.
    pub fn to_old_pod(&self, there: There) -> Vec<Line> {
        let mut script = self.to_import(there);
        script.extend(self.import(there));
        let mut harness = "claude-code";
        if self.opencode {
            let render = "-i --entrypoint /opt/workcell/bin/workcell-live-checks sha256:01 \
                          render-config --model test-model";
            script.push((self.throwaway(render), says("rendered: 1\n")));
            harness = "opencode";
        }
        script.push(self.generate_line(harness));
        script
    }

    pub fn secret(there: bool) -> Vec<Line> {
        if there {
            vec![(GET_SECRET, OURS), (RM_SECRET, OK), (CREATE_SECRET, OK)]
        } else {
            vec![(GET_SECRET, ABSENT), (CREATE_SECRET, OK)]
        }
    }

    /// The pod, its processes and the wait for the model server.
    pub fn pod(&self) -> Vec<Line> {
        let mode = if self.opencode { "opencode" } else { "claude" };
        let start = format!("{EXEC} start --mode {mode}").leak();
        let egress = format!("{EXEC} egress --mode {mode} --limit 360").leak();
        vec![(CREATE_POD, OK), (WAIT_POD, OK), (start, OK), (egress, OK)]
    }

    /// A whole `up` that finds `there`.
    pub fn up_script(&self, there: There) -> Vec<Line> {
        let mut script = self.to_old_pod(there);
        if there.pod {
            script.extend([(GET_POD, OURS), (RM_POD, OK)]);
        } else {
            script.push((GET_POD, ABSENT));
        }
        script.extend(self.cat_lines());
        script.extend(Self::secret(there.secret));
        script.extend(self.pod());
        script
    }

    /// A completed `up` on a bed with nothing.
    pub fn up(&mut self) {
        let script = self.up_script(There::default());
        let ran = self.run(up, &script);
        assert_eq!(ran.code, 0, "{}", ran.out);
    }

    /// A `down` of our pod, our Secret and a profile of ours.
    pub fn down_script(&self) -> Vec<Line> {
        let unload = self.line("apparmor_parser -R {records}/profile");
        vec![
            (GET_POD, OURS),
            (format!("{EXEC} stop").leak(), OK),
            (GET_POD, OURS),
            (RM_POD, OK),
            (GET_SECRET, OURS),
            (RM_SECRET, OK),
            (unload, OK),
        ]
    }
}
