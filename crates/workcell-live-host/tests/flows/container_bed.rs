//! A container bed on a temporary host, and the command lines that its commands run.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use workcell_live_host::commands::{self, Ctx};
use workcell_live_host::image_run::BINARIES;
use workcell_live_host::runner::{Cmd, Done, RunError, Runner};
use workcell_live_host::settings::{Bed, Settings};
use workcell_live_host::signal::Stop;
use workcell_live_host::teardown::{Part, run_part};

use crate::aa_kernel::{Kernel, NAME, SOURCE, World};
use crate::fake::{Answer, FAIL, Fake, OK};
use crate::image_run::good;

pub type Line = (&'static str, Answer);

pub const KEY: &str = "sk-test-not-a-real-key";
pub const IMAGE: &str = "workcell-e2e-container:dev";
/// 2024-02-29 12:34:56 UTC.
pub const NOW: u64 = 1_709_210_096;

pub const PS: &str = "docker ps -a --format {{.Names}}";
pub const INSPECT_C: &str = "docker inspect --type container -f {{.Id}} {{.State.Running}} \
     {{index .Config.Labels \"workcell-e2e.managed-by\"}} wce2e-container";
pub const INSPECT_I: &str = "docker image inspect -f {{.Id}} \
     {{index .Config.Labels \"workcell-e2e.managed-by\"}} workcell-e2e-container:dev";
pub const INFO: &str = "docker info";
pub const BLS: &str = "docker buildx ls";
pub const STOP: &str = "docker exec -i wce2e-container /stage/bin/workcell-live-checks stop";
pub const START: &str =
    "docker exec -i wce2e-container /stage/bin/workcell-live-checks start --mode claude";
pub const EGRESS: &str = "docker exec -i wce2e-container /stage/bin/workcell-live-checks \
     egress --mode claude --limit 360";
pub const RM: &str = "docker rm -f cid1";
const THROWAWAY: &str = "docker run --rm --init --log-driver none --user 1000:1000 \
     --cap-drop ALL --security-opt no-new-privileges --network none --read-only \
     --label workcell-e2e.managed-by=container.sh";
/// The one long-running container, every flag of it.
const RUN: &str = "docker run -d --name wce2e-container --init --user 0:0 --cap-drop ALL \
     --cap-add SETUID --cap-add SETGID --security-opt no-new-privileges \
     --security-opt apparmor=workcell-srt \
     --security-opt seccomp={repo}/spikes/sandbox-in-pod/seccomp/spike-bwrap.json \
     --add-host model-proxy.workcell.internal:127.0.0.1 \
     --add-host git-route.workcell.internal:127.0.0.1 \
     --add-host forge.workcell.internal:127.0.0.1 \
     --label workcell-e2e.managed-by=container.sh{systempaths} \
     -v {work}/stage:/stage:ro -v {work}/secret/wce2e:/run/secrets/wce2e:ro \
     --tmpfs /var/lib/wce2e/sessions:rw,exec,nosuid,nodev,uid=0,gid=0,mode=0755 \
     --tmpfs /var/lib/wce2e/db:rw,exec,nosuid,nodev,uid=0,gid=0,mode=0755 \
     --tmpfs /var/lib/wce2e/state:rw,exec,nosuid,nodev,uid=0,gid=0,mode=0755 \
     --tmpfs /var/lib/wce2e/probe:rw,exec,nosuid,nodev,uid=0,gid=0,mode=0755 \
     --tmpfs /work:rw,exec,nosuid,nodev,uid=0,gid=0,mode=0755 sha256:01";

pub const fn says(stdout: &'static str) -> Answer {
    Answer::Exit(0, stdout)
}

pub fn absent() -> Vec<Line> {
    vec![(PS, OK)]
}

/// A container of that name, as `docker inspect` shows it: id, running and label.
pub fn there(shown: &'static str) -> Vec<Line> {
    vec![(PS, says("wce2e-container\n")), (INSPECT_C, says(shown))]
}

pub fn ours() -> Vec<Line> {
    there("cid1 true container.sh\n")
}

pub fn image(id: &'static str) -> Line {
    (INSPECT_I, says(id))
}

pub fn our_image() -> Line {
    image("sha256:01 container.sh\n")
}

pub fn preflight(container: Vec<Line>) -> Vec<Line> {
    let mut script = vec![
        (INFO, OK),
        ("docker buildx version", OK),
        ("apparmor_parser --version", OK),
    ];
    script.extend(container);
    script
}

/// The builder, made anew or found.
pub fn builder(listed: bool) -> Vec<Line> {
    let boot = (
        "docker buildx inspect --bootstrap workcell-e2e-container",
        OK,
    );
    if listed {
        let nodes = "Nodes:\nName: workcell-e2e-container-0a1b2c3d\n";
        return vec![
            (BLS, says("workcell-e2e-container docker-container\n")),
            ("docker buildx inspect workcell-e2e-container", says(nodes)),
            boot,
        ];
    }
    let create = "docker buildx create --name workcell-e2e-container --node \
         workcell-e2e-container-0a1b2c3d --driver docker-container";
    vec![(BLS, OK), (create, OK), boot]
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// The fake, with an `apparmor_parser` load or unload that changes the fake kernel.
struct Rig<'a> {
    fake: Fake,
    kernel: &'a mut Kernel,
}

impl Runner for Rig<'_> {
    fn run(&mut self, cmd: &Cmd) -> Result<Done, RunError> {
        let done = self.fake.run(cmd)?;
        let flag = cmd.get_args().first().and_then(|a| a.to_str());
        if cmd.get_program() == "apparmor_parser"
            && matches!(flag, Some("-r" | "-R"))
            && done.code == Some(0)
        {
            self.kernel.run(cmd)?;
        }
        Ok(done)
    }

    fn take_stop(&mut self) -> Option<Stop> {
        self.fake.take_stop()
    }
}

/// What a command came to.
pub struct Ran {
    pub code: u8,
    pub out: String,
    pub fake: Fake,
}

pub struct Unit {
    pub world: World,
    pub work: PathBuf,
    pub repo: PathBuf,
    /// Settings on top of the work dir and the token file, which is not there.
    pub env: Vec<(&'static str, String)>,
    /// A stop signal that is there before the next run.
    pub pending: Option<Stop>,
}

impl Unit {
    pub fn new() -> Self {
        let world = World::new();
        let (work, repo) = (world.tmp.join("workcell-e2e"), world.tmp.join("repo"));
        for (name, text) in [
            ("spikes/sandbox-in-pod/apparmor/workcell-srt", SOURCE),
            ("spikes/sandbox-in-pod/seccomp/spike-bwrap.json", "{}"),
            ("scripts/live-e2e/Dockerfile", "FROM scratch\n"),
            ("scripts/live-e2e/measured-versions", "1.0\n"),
            ("scripts/live-e2e/config/workcell.yaml", "a: 1\n"),
            ("scripts/live-e2e/workflows/hello.yaml", "old\n"),
        ] {
            let file = repo.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        Self {
            world,
            work,
            repo,
            env: Vec::new(),
            pending: None,
        }
    }

    pub fn ctx(&self) -> Ctx {
        let fixed = [
            ("HOME", "/home/user".to_owned()),
            ("WORKCELL_E2E_WORK", text(&self.work)),
            ("WORKCELL_E2E_TOKEN_FILE", text(&self.world.tmp.join("key"))),
        ];
        let get = |name: &str| {
            let mut all = self.env.iter().chain(&fixed);
            all.find(|(n, _)| *n == name).map(|(_, v)| v.into())
        };
        let host = self.world.host.clone();
        let settings = Settings::read(Bed::Container, &host, get).ok().unwrap();
        let mut ctx = Ctx::new(host, settings, self.repo.clone());
        ctx.env = Box::new(|_| None);
        ctx.chown = Box::new(|_, _, _| Ok(()));
        ctx.now = || UNIX_EPOCH + Duration::from_secs(NOW);
        ctx.nonce = || Ok("0a1b2c3d".to_owned());
        ctx
    }

    /// `line` with `{work}`, `{repo}` and `{records}` filled in.
    pub fn line(&self, line: &str) -> &'static str {
        let records = text(&self.world.host.aa_records.join(NAME));
        line.replace("{work}", &text(&self.work))
            .replace("{repo}", &text(&self.repo))
            .replace("{records}", &records)
            .leak()
    }

    /// Runs `part` with a context of its own, as one run of the program does. Every command of
    /// the script must run.
    pub fn run(&mut self, part: Part<Ctx>, script: &[Line]) -> Ran {
        let mut ctx = self.ctx();
        self.run_in(&mut ctx, part, script)
    }

    pub fn run_in(&mut self, ctx: &mut Ctx, part: Part<Ctx>, script: &[Line]) -> Ran {
        let mut rig = Rig {
            fake: Fake::new(script),
            kernel: &mut self.world.kernel,
        };
        if let Some(stop) = self.pending.take() {
            rig.fake.signal(stop);
        }
        let mut out = Vec::new();
        let code = run_part(part, ctx, &mut rig, &mut out);
        rig.fake.finish();
        Ran {
            code,
            out: String::from_utf8(out).unwrap(),
            fake: rig.fake,
        }
    }

    /// A completed `up` on a bed with nothing.
    pub fn up(&mut self) {
        let script = self.up_script();
        let ran = self.run(commands::up, &script);
        assert_eq!(ran.code, 0, "{}", ran.out);
    }

    pub fn run_line(&self, systempaths: &str) -> &'static str {
        self.line(&RUN.replace("{systempaths}", systempaths))
    }

    fn throwaway(&self, rest: &str) -> &'static str {
        self.line(&format!("{THROWAWAY} {rest}"))
    }

    /// All of `up` before the image is looked at.
    pub fn before_image(&self, container: Vec<Line>, listed: bool) -> Vec<Line> {
        let mut script = preflight(container);
        script.extend(builder(listed));
        script.push((self.line("apparmor_parser -r {records}/profile"), OK));
        script
    }

    /// From the image to the stage dir; `made` says that the tag is there already.
    pub fn image_and_stage(&self, made: bool) -> Vec<Line> {
        let mut script = if made {
            vec![our_image()]
        } else {
            vec![
                (INSPECT_I, FAIL),
                ("docker image ls --quiet workcell-e2e-container:dev", OK),
            ]
        };
        let build = "docker buildx build --builder workcell-e2e-container --load \
             --provenance=false --progress=plain -t workcell-e2e-container:dev \
             -f {work}/Dockerfile --label workcell-e2e.managed-by=container.sh \
             --build-arg RUST_IMAGE=rust:1-bookworm \
             --build-arg NODE_IMAGE=node:22-bookworm-slim {work}/ctx";
        let gate = "-v {work}/measured-versions:/measured-versions:ro --entrypoint \
             /opt/workcell/bin/workcell-live-checks sha256:01 bwrap-gate --measured-versions \
             /measured-versions --image workcell-e2e-container:dev";
        let generate = "--tmpfs /tmp:rw,nosuid,nodev,uid=1000,gid=1000 -v {work}/config:/cfg:ro \
             --entrypoint bash sha256:01 -c set -e; /opt/workcell/bin/workcell generate \
             --harness \"$1\" /cfg /tmp/gen >&2; tar --format=ustar -cf - -C /tmp/gen . sh \
             claude-code";
        script.extend([
            (self.line(build), OK),
            our_image(),
            (self.throwaway(gate), OK),
            (self.throwaway(generate), says(good())),
        ]);
        for name in BINARIES {
            let cat = format!("--entrypoint cat sha256:01 /opt/workcell/bin/{name}");
            script.push((self.throwaway(&cat), says("ELF")));
        }
        script
    }

    /// The container step: what is there before, the run and what is there after.
    pub fn run_unit(&self, before: Vec<Line>) -> Vec<Line> {
        let mut script = before;
        if script.len() > 1 {
            script.push((RM, OK));
        }
        script.push((self.run_line(" --security-opt systempaths=unconfined"), OK));
        script.extend(ours());
        script
    }

    /// A whole `up` on a bed with nothing.
    pub fn up_script(&self) -> Vec<Line> {
        let mut script = self.before_image(absent(), false);
        script.extend(self.image_and_stage(false));
        script.extend(self.run_unit(absent()));
        script.extend([(START, OK), (EGRESS, OK)]);
        script
    }

    /// The command line of `check`, and the output of a whole run.
    pub fn check_lines(&self) -> (&'static str, &'static str) {
        let file = "{work}/results/check-20240229-123456.txt";
        let line = format!(
            "docker exec -i wce2e-container /stage/bin/workcell-live-checks run --bed container \
             --mode claude --token-state placeholder --measured-versions \
             /stage/measured-versions --image {IMAGE} --unit wce2e-container \
             --started 2024-02-29T12:34:56Z --saved-as {file} --c7-g-workflow slow"
        );
        (self.line(&line), self.line(&format!("saved: {file}\n")))
    }

    /// A `down` of a running container and a profile of ours.
    pub fn down_script(&self) -> Vec<Line> {
        let mut script = ours();
        let unload = self.line("apparmor_parser -R {records}/profile");
        script.extend([(STOP, OK), (RM, OK), (unload, OK)]);
        script
    }

    pub fn has(&self, name: &str) -> bool {
        self.work.join(name).exists()
    }

    /// Which of the token copy, its state, the record and the stage dir are there.
    pub fn left(&self) -> Vec<&'static str> {
        let all = ["secret", "token-state", "completed", "stage"];
        all.into_iter().filter(|name| self.has(name)).collect()
    }

    pub fn loaded(&self) -> bool {
        self.world.kernel.loaded(NAME)
    }
}
