//! A container bed on a temporary host, and the command lines that its commands run.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use workcell_live_host::commands::{self, Ctx};
use workcell_live_host::docker::label_value;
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
     --label workcell-e2e.managed-by={label}";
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

/// The container bed's builder, made anew or found.
pub fn builder(listed: bool) -> Vec<Line> {
    builder_of("container", listed)
}

/// The builder of the bed `bed`.
pub fn builder_of(bed: &str, listed: bool) -> Vec<Line> {
    let line = |text: String| -> &'static str { text.replace("{bed}", bed).leak() };
    let boot = (
        line("docker buildx inspect --bootstrap workcell-e2e-{bed}".into()),
        OK,
    );
    if listed {
        let nodes = line("Nodes:\nName: workcell-e2e-{bed}-0a1b2c3d\n".into());
        let list = line("workcell-e2e-{bed} docker-container\n".into());
        let inspect = line("docker buildx inspect workcell-e2e-{bed}".into());
        return vec![(BLS, says(list)), (inspect, says(nodes)), boot];
    }
    let create = "docker buildx create --name workcell-e2e-{bed} --node \
         workcell-e2e-{bed}-0a1b2c3d --driver docker-container";
    vec![(BLS, OK), (line(create.into()), OK), boot]
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// The fake, with an `apparmor_parser` load or unload that changes the fake kernel.
struct Rig<'a> {
    fake: Fake,
    kernel: &'a mut Kernel,
    /// Sees every command before it runs.
    before: &'a mut dyn FnMut(&Cmd),
}

impl Runner for Rig<'_> {
    fn run(&mut self, cmd: &Cmd) -> Result<Done, RunError> {
        (self.before)(cmd);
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

/// One bed on a temporary host. [`Unit::switch`] gives the other bed of the same host.
pub struct Unit {
    pub bed: Bed,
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
        Self::on(World::new())
    }

    /// A container bed on `world`.
    pub fn on(world: World) -> Self {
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
            bed: Bed::Container,
            world,
            work,
            repo,
            env: Vec::new(),
            pending: None,
        }
    }

    /// Makes this the other bed, with a work dir of its own. Kernel, records and repo are shared.
    pub fn switch(&mut self, bed: Bed) {
        let work = match bed {
            Bed::Container => "workcell-e2e",
            Bed::Pod => "workcell-e2e-pod",
        };
        (self.bed, self.work) = (bed, self.world.tmp.join(work));
    }

    pub fn ctx(&self) -> Ctx {
        let fixed = [
            ("HOME", "/home/user".to_owned()),
            ("WORKCELL_E2E_WORK", text(&self.work)),
            ("WORKCELL_E2E_TOKEN_FILE", text(&self.world.tmp.join("key"))),
            // The container bed does not read it.
            (
                "WORKCELL_E2E_STAGE",
                text(&self.world.host.var_tmp.join("wce2e")),
            ),
        ];
        let get = |name: &str| {
            let mut all = self.env.iter().chain(&fixed);
            all.find(|(n, _)| *n == name).map(|(_, v)| v.into())
        };
        let host = self.world.host.clone();
        let settings = Settings::read(self.bed, &host, get).ok().unwrap();
        let mut ctx = Ctx::new(host, settings, self.repo.clone());
        ctx.env = Box::new(|_| None);
        ctx.chown = Box::new(|_, _, _| Ok(()));
        ctx.now = || UNIX_EPOCH + Duration::from_secs(NOW);
        ctx.nonce = || Ok("0a1b2c3d".to_owned());
        ctx
    }

    /// `line` with `{work}`, `{repo}`, `{records}`, `{bed}` and `{label}` filled in.
    pub fn line(&self, line: &str) -> &'static str {
        let records = text(&self.world.host.aa_records.join(NAME));
        line.replace("{work}", &text(&self.work))
            .replace("{repo}", &text(&self.repo))
            .replace("{records}", &records)
            .replace("{bed}", self.bed.as_str())
            .replace("{label}", label_value(self.bed))
            .leak()
    }

    /// Runs `part` with a context of its own, as one run of the program does. Every command of
    /// the script must run.
    pub fn run(&mut self, part: Part<Ctx>, script: &[Line]) -> Ran {
        let mut ctx = self.ctx();
        self.run_in(&mut ctx, part, script)
    }

    pub fn run_in(&mut self, ctx: &mut Ctx, part: Part<Ctx>, script: &[Line]) -> Ran {
        self.run_with(ctx, part, script, &mut |_| {})
    }

    /// As [`Unit::run_in`], and `before` sees every command before it runs.
    pub fn run_with(
        &mut self,
        ctx: &mut Ctx,
        part: Part<Ctx>,
        script: &[Line],
        before: &mut dyn FnMut(&Cmd),
    ) -> Ran {
        let mut rig = Rig {
            fake: Fake::new(script),
            kernel: &mut self.world.kernel,
            before,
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

    pub fn throwaway(&self, rest: &str) -> &'static str {
        self.line(&format!("{THROWAWAY} {rest}"))
    }

    /// All of `up` before the image is looked at.
    pub fn before_image(&self, container: Vec<Line>, listed: bool) -> Vec<Line> {
        let mut script = preflight(container);
        script.extend(builder(listed));
        script.push((self.line("apparmor_parser -r {records}/profile"), OK));
        script
    }

    /// `docker image inspect` of the bed's tag, which gives `shown`.
    pub fn inspect(&self, shown: &'static str) -> Line {
        let line = self.line(&INSPECT_I.replace("e2e-container", "e2e-{bed}"));
        (line, says(shown))
    }

    /// The bed's image, built by it.
    pub fn built(&self) -> Line {
        self.inspect(self.line("sha256:01 {label}\n"))
    }

    /// The build and the gate; `made` says that the tag is there already.
    pub fn build_lines(&self, made: bool) -> Vec<Line> {
        let mut script = if made {
            vec![self.built()]
        } else {
            let list = self.line("docker image ls --quiet workcell-e2e-{bed}:dev");
            vec![(self.inspect("").0, FAIL), (list, OK)]
        };
        let build = "docker buildx build --builder workcell-e2e-{bed} --load \
             --provenance=false --progress=plain -t workcell-e2e-{bed}:dev \
             -f {work}/Dockerfile --label workcell-e2e.managed-by={label} \
             --build-arg RUST_IMAGE=rust:1-bookworm \
             --build-arg NODE_IMAGE=node:22-bookworm-slim {work}/ctx";
        let gate = "-v {work}/measured-versions:/measured-versions:ro --entrypoint \
             /opt/workcell/bin/workcell-live-checks sha256:01 bwrap-gate --measured-versions \
             /measured-versions --image workcell-e2e-{bed}:dev";
        script.extend([
            (self.line(build), OK),
            self.built(),
            (self.throwaway(gate), OK),
        ]);
        script
    }

    /// `workcell generate` for `harness`.
    pub fn generate_line(&self, harness: &str) -> Line {
        let generate = "--tmpfs /tmp:rw,nosuid,nodev,uid=1000,gid=1000 -v {work}/config:/cfg:ro \
             --entrypoint bash sha256:01 -c set -e; /opt/workcell/bin/workcell generate \
             --harness \"$1\" /cfg /tmp/gen >&2; tar --format=ustar -cf - -C /tmp/gen . sh";
        let line = format!("{generate} {harness}");
        (self.throwaway(&line), says(good()))
    }

    /// The reading of the binaries, for the stage dir.
    pub fn cat_lines(&self) -> Vec<Line> {
        let cat = |name| format!("--entrypoint cat sha256:01 /opt/workcell/bin/{name}");
        let line = |name| (self.throwaway(&cat(name)), says("ELF"));
        BINARIES.into_iter().map(line).collect()
    }

    /// From the image to the stage dir.
    pub fn image_and_stage(&self, made: bool) -> Vec<Line> {
        let mut script = self.build_lines(made);
        script.push(self.generate_line("claude-code"));
        script.extend(self.cat_lines());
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
