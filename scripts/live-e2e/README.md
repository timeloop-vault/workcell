# Live end-to-end bed

This bed runs Workcell for real, once, on one machine. It starts one strict unit, runs
`workcell serve` (which starts agentgateway itself) in it, and makes eight live checks with a real Claude
subscription token, real Claude Code under srt and the real Anthropic API. Check 8, the command
step, needs no model and no token. On 2026-12-23 all its nine assertions passed in the pod bed (srt
0.0.83) on an image with bubblewrap 0.8.0, see [ADR-0034](../../docs/adr/0034-command-step.md).
Later the same day, with the profile change of
[ADR-0035](../../docs/adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md), srt starts
with bubblewrap 0.12.0 and check 8 passed in container mode. In pod mode it was then NOT RUN,
because one of its outside controls could not reach its host.

The bed has two modes (pod and container). They share the config, the workflow and the
in-container check scripts.

- Pod mode, `run.sh`: one strict pod in a local colima VM with k3s. The script runs on the host
  side (WSL or Linux), not in the pod.
- Container mode, `container.sh`: one plain `docker run` container on a Docker host, no
  Kubernetes. The script runs on that Docker host, as root.

Use pod mode to test the Kubernetes settings of ADR-0012 (`hostUsers: false`, Pod Security). Use
container mode to test Workcell as one container on a Docker host, which is what Workcell is meant
to need. The first run of each mode is recorded below.

Both modes now follow [ADR-0022](../../docs/adr/0022-separate-uids-for-gateway-serve-and-harness.md):
three uids in the one container (agentgateway 1001, `workcell serve` 1002, every harness 1000).
The container starts as uid 0 with only the SETUID and SETGID capabilities, and `in-pod/start.sh`
drops from there. Read the status of each mode before you rely on it:

- Pod mode with the uid split was built and run live on 2026-12-20, and run again after the review
  fixes. See "Result of the pod run with the uid split on 2026-12-20" and "Re-run after the review
  fixes". The earlier pod and container results below were made with one uid (1000) for
  everything. They stay as recorded history.
- Container mode with the uid split was run twice on 2026-12-20 (claude mode). The image built, the
  start and the drops worked. In the first run checks 1, 2, 3, 4 and 6 passed and check 7 failed on
  item E only, because of the acceptance rule for processes that hold capabilities. That rule was
  corrected. The second run, with the corrected rule, passed checks 1, 2, 3, 4, 6 and 7 (twice, in
  one container). The `0 1000 1` case the rule was corrected for was not sampled in that run, so
  it is not observed live. See "Result of the container run with the uid split on 2026-12-20" and
  "Second run, same day, with the corrected item E rule". The earlier container result below is a
  single-uid run.
- The container has no user namespace of its own, so in container mode the start is real host root
  holding SETUID and SETGID until the scripts drop. That is an accepted risk, recorded in ADR-0022.
  The run observed that start working.
- On 2026-12-23 both modes were run with bubblewrap 0.12.0, the changed AppArmor profile and the
  changed sessions root (pod mode in claude and opencode mode). Check 8 has passed with 0.12.0 in
  container mode only. See "Result of the runs with bubblewrap 0.12.0 on 2026-12-23".

It exists to answer what the stub-level tests could not: does the secret stay out of the sandbox,
and does the whole path work with a real upstream. It is a test bed, not a product component.

Decisions behind it: [ADR-0003](../../docs/adr/0003-no-secrets-in-the-sandbox.md),
[ADR-0012](../../docs/adr/0012-sandbox-runtime-in-the-pod.md),
[ADR-0017](../../docs/adr/0017-harness-environment-contract.md),
[ADR-0018](../../docs/adr/0018-model-proxy-over-one-loopback-port.md),
[ADR-0019](../../docs/adr/0019-control-plane-rest-api.md),
[ADR-0020](../../docs/adr/0020-agentgateway-management-baseline-and-subscription-auth.md) and
[ADR-0022](../../docs/adr/0022-separate-uids-for-gateway-serve-and-harness.md). A picture of the
uid split is in [the explainer](../../docs/explainers/separate-uids.html).

## Layout

| Path | What it is |
| --- | --- |
| `run.sh` | Pod mode driver: `up`, `check`, `down`, `all` |
| `pod.yaml` | The ADR-0012 pod `wce2e` as amended by ADR-0022 (starts as root with SETUID and SETGID); image and stage dir are set when applied |
| `container.sh` | Container mode driver: `up`, `probe`, `check`, `down`, `purge`, `all` |
| `Dockerfile.pod` | Image for pod mode: the spike's recipe without `probe/`, with opencode v2.6.6, the users `gateway` (1001) and `serve` (1002), and a build-time check that `setpriv`, `kill` and `find` exist |
| `Dockerfile.container` | Image for container mode: the spike's recipe plus opencode v2.6.6, agentgateway and the `workcell` binary, the same two users and the same tool check |
| `config/workcell.yaml` | Input to `workcell generate`: subscription auth, token file reference, `harness_user` 1000:1000 |
| `config/workcell-opencode.yaml` | Template for opencode mode; `run.sh` renders it into the work dir |
| `measured-versions` | The bubblewrap versions the profiles were measured with; both beds refuse any other (see "bubblewrap version") |
| `workflows/hello.yaml` | The one-step `hello` workflow used by check 4 |
| `workflows/slow.yaml` | A long one-step workflow (a 5000-line reply) that check 7 item G stops `serve` in the middle of |
| `workflows/c8-*.yaml` | The command-step workflows of check 8: `run: shell` only, no agent |
| `in-pod/` | Scripts that run inside the pod or container: start and stop, and one per check. `c7_uids.sh` and `c7_watch.js` are check 7, `c8_command.js` is check 8. `gwpid.sh` is sourced by `stop.sh` and checks 6 and 7: it finds the gateway pid as the confirmed child of `serve`. `apicurl.sh` is `curl` with the API token |

## Prerequisites, pod mode

- A colima VM with k3s, containerd and AppArmor. The profile name is set by
  `WORKCELL_E2E_PROFILE`. The run recorded below used Ubuntu 24.04, kernel 6.8.0-117-generic and
  k3s v1.35.0+k3s1.
- The pod image `workcell-e2e-pod:dev`, already in the node's `k8s.io` containerd namespace. It
  holds git, srt, Claude Code, claude-agent-acp, opencode v2.6.6 (a sha256-pinned release tarball,
  at `/usr/local/bin/opencode`), Node, the users 1000 (`spike`), 1001 (`gateway`) and 1002
  (`serve`), and util-linux (`setpriv`, `kill`, `find`; the build fails if any is missing). The
  script does not build it. Build it in the VM from
  the repo root (the command `run.sh` prints when the image is missing):

  ```
  sudo nerdctl --namespace k8s.io build -t workcell-e2e-pod:dev \
    -f scripts/live-e2e/Dockerfile.pod scripts/live-e2e
  ```

  `Dockerfile.pod` follows the recipe of `spikes/sandbox-in-pod/image/Dockerfile` without
  `probe/`. The spike's own Dockerfile still holds opencode 1.19.6, as the spike's record.
- The AppArmor profile `workcell-srt` and the seccomp profile `spike-bwrap.json`, both from
  `spikes/sandbox-in-pod`. `up` reloads the AppArmor profile from the repo file and installs the
  seccomp profile on the node if it is missing. The profile's `capability` rule now includes
  `setuid setgid`; under the unmodified profile the uid switch fails. It also has one mount rule
  that bubblewrap 0.12.0 needs
  ([ADR-0035](../../docs/adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md)).
- A pod image with a bubblewrap version listed in `measured-versions`. An image built earlier, with
  0.8.0, is refused: build it again (see "bubblewrap version").
- The Pod Security level of the pod is now `baseline`, not `restricted` (see "The uid split in pod
  mode").
- An agentgateway Linux binary with a `<binary>.sha256` file beside it. `up` refuses a mismatch.
- A Rust toolchain on the host. `up` builds the `workcell` binary for Linux from this checkout.
- A `kubectl` stand-in directory that colima needs on `PATH`.
- A Claude subscription token in a file (see below). Without it the script still runs, but the
  checks that need a real token report NOT RUN.

## Prerequisites, container mode

Status: the three-uid container mode was run twice on 2026-12-20, with no script fixes needed. It
works; check 7 failed on item E in the first run because of the rule at the time. The rule was
corrected, and the second run passed every check that runs in this mode. See "Result of the
container run with the uid split on 2026-12-20". The container has no user namespace, so its start is host root holding
SETUID and SETGID until the scripts drop (accepted risk, ADR-0022).

- A Linux Docker host with a rootful Docker daemon, `docker buildx`, AppArmor enabled,
  `apparmor_parser`, and unprivileged user namespaces allowed. The run recorded below used a
  Debian 13 VM with rootful Docker 29.9.2, kernel 6.12.118, cgroup v2, no userns-remap and a
  daemon-wide `no-new-privileges`. No Kubernetes.
- Root on that host. `container.sh` refuses to run otherwise.
- A copy of the repo on the host. Do not run it from a Windows checkout.
- Network access for the build (base images, apt, npm, cargo) and for the container to reach the
  model API host.
- The AppArmor profile `workcell-srt` and the seccomp profile `spike-bwrap.json`, both from
  `spikes/sandbox-in-pod`. `up` loads the AppArmor profile from the repo file, and `down` unloads
  it only if `up` was the one that loaded it. The seccomp profile is passed to `docker run` as a
  file path.
- No local Rust toolchain: the `workcell` binary is built in the image build. agentgateway,
  srt and Claude Code come from `Dockerfile.container` at pinned versions. The base images
  (`rust:1-bookworm`, `node:22-bookworm-slim`) and the apt packages are floating, not pinned by
  digest.
- A Claude subscription token in a file (see below). Without it the checks that need it report
  NOT RUN.

## bubblewrap version

The rules behind this are in
[ADR-0035](../../docs/adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md).

- `Dockerfile.pod` and `Dockerfile.container` install bubblewrap from apt without a version, on
  purpose, so security updates arrive. The image build fails below 0.12.0. Docker's layer cache
  keeps the old package until the `RUN` line changes or the image is built with `--no-cache`, so a
  rebuild must not use the cache to pick up a fix.
- `measured-versions` lists the versions the AppArmor and seccomp profiles were measured with, one
  `bwrap --version` line each (the upstream version, not the Debian revision).
- Both beds refuse any version that is not listed. At `up`, `container.sh` reads it from the image
  right after the build, `run.sh` from the running pod. `check` reads it again from the running
  container or pod, before any check.
- Add a line only after a live run with that version passed.
- `check` prints the version it ran with.

## Settings, pod mode

Environment variables, with the defaults in `run.sh`. `pod.yaml` holds the default image and
stage dir. `up` writes `WORKCELL_E2E_IMAGE` and `WORKCELL_E2E_STAGE` over them when it applies the
manifest, and refuses an image name or a stage dir with odd characters. The stage dir must be a
plain path under `/var/tmp` (no `//`, `..`, `./` or trailing slash).

| Variable | Default | Meaning |
| --- | --- | --- |
| `WORKCELL_E2E_PROFILE` | `workcell-apparmor` | colima profile of the test VM |
| `WORKCELL_E2E_WORK` | `$HOME/workcell-e2e-work` | host work dir: source copy, build output, generated config, results |
| `WORKCELL_E2E_STAGE` | `/var/tmp/wce2e` | stage dir in the VM, the pod's read-only hostPath; written into the manifest by `up` |
| `WORKCELL_E2E_TOKEN_FILE` | `$HOME/.workcell-e2e/claude-oauth-token` | token file, mode 600 |
| `WORKCELL_E2E_AGW` | `$HOME/workcell-proxy-probe/dl/agentgateway-linux-amd64` | agentgateway binary, with `.sha256` beside it |
| `WORKCELL_E2E_KUBECTL_DIR` | `$HOME/workcell-proxy-probe/stub` | dir with the `kubectl` stand-in |
| `WORKCELL_E2E_IMAGE` | `workcell-e2e-pod:dev` | pod image; written into the manifest by `up` |
| `WORKCELL_E2E_CARGO_SEED` | `$HOME/workcell-linuxcheck/target` | cargo target dir copied once to seed the build cache |
| `WORKCELL_E2E_OFFLINE` | `0` | `1` builds with `cargo --offline` (needs a warm registry cache) |
| `WORKCELL_E2E_SKIP_BUILD` | `0` | `1` reuses an existing `$WORKCELL_E2E_WORK/target/release/workcell` instead of building again. `up` builds anyway if the file is missing |
| `WORKCELL_E2E_STOP_VM` | `0` | `1` stops the VM at the end of `down` |
| `WORKCELL_E2E_EGRESS_WAIT` | `360` | seconds `up` waits at its end for the pod to reach the model API host (`api.anthropic.com`, the provider default). `0` skips the wait. At the limit `up` warns and goes on |

Two more variables are test hooks for check 7 item G. `run.sh check` (and `container.sh check`)
passes them to the in-pod script as they are in the caller's environment:

| Variable | Default | Meaning |
| --- | --- | --- |
| `WCE2E_C7_G_WORKFLOW` | `slow` | the workflow item G starts and then stops `serve` under. Lower-case letters, digits, `_` and `-` only |
| `WCE2E_C7_G_WAIT_MS` | `2000` | milliseconds item G waits after it sees the harness process, before it stops `serve`. A long wait (for example 10000) with `hello` as the workflow lets the run finish first. Item G then prints NOT RUN and check 7 exits NOT RUN: the negative test of the verdict |

## opencode mode, pod mode only

`WORKCELL_E2E_MODE=opencode` runs the same eight checks with opencode 2.x as the harness and the
gateway provider `openai-compatible`, against a real OpenAI-compatible model server given at run
time. Workcell supports only opencode 2.x; the pod image ships v2.6.6. The default
is `claude`, which behaves as described everywhere else in this file. Container mode has no
opencode mode. The runs are recorded in "Result of the opencode-mode pod run on 2026-12-20"
below.

| Variable | Meaning |
| --- | --- |
| `WORKCELL_E2E_MODE` | `claude` (default) or `opencode`. Anything else is refused |
| `WORKCELL_E2E_UPSTREAM` | required: base URL of the model server, ending in `/v1`, for example `http://models.example.com:8000/v1`. Letters, digits and `. _ : / % + ~ -` only (no `@`); no credentials in the URL |
| `WORKCELL_E2E_MODEL` | required: model id the server knows. Letters, digits and `. _ : / % + ~ -` only (no `@`) |
| `WORKCELL_E2E_TOKEN_FILE` | now holds the model server's API key, mode 600. A missing file is an error, not a placeholder |

opencode comes from the image: `/usr/local/bin/opencode`, v2.6.6, installed from the GitHub
release tarball and checked against a pinned sha256 at build time. Nothing is staged by hand.

What the mode changes:

- `config/workcell-opencode.yaml` is a template. `run.sh` renders it into the work dir (never into
  the repo) from the two settings above and runs `workcell generate --harness opencode` on it.
  The template sets `harnesses.opencode.command` to `/usr/local/bin/opencode`, so the engine
  launches the image's opencode, and passes `OPENCODE_DISABLE_AUTOUPDATE` and
  `OPENCODE_DISABLE_MODELS_FETCH` through from the engine's environment, where `start.sh` sets
  them to 1.
- The egress wait at the end of `up` probes the upstream's host and port, not the Anthropic API.
- Check 1 (`in-pod/c1_openai.js`): one small non-streaming `POST /v1/chat/completions` through
  the model proxy with only the placeholder bearer must get HTTP 200 and a `choices` array. The
  same request sent straight to the upstream with no `Authorization` header, and with the
  placeholder bearer, must both be refused with 401 or 403. A 200 to a control is a FAIL ("upstream
  does not check the key"). Only status lines are printed.
- Check 2: the probe searches for the API key, as a regex built from the key file in which each
  character sits in its own bracket. It travels on stdin only: `run.sh` pipes it into the pod,
  `sandbox.sh` reads it into an unexported variable and writes it to the probe's stdin through a
  pipe (also through `srt`), and `probe.sh` reads it once into an unexported variable and hands it
  to `grep -f` through a process-substitution pipe. It is on no command line, in no environment
  and in no file.
- Check 3, 6 and 8: unchanged.
- Check 4: the same `hello` workflow, run by opencode. The check also runs
  `/usr/local/bin/opencode --version` and is a FAIL unless it reports 2.x.
- Check 5: see the list of checks.
- Redaction: the API key and the upstream host are removed from everything `check` prints and
  saves; the host shows as `<upstream>`. For this, `run.sh` writes a sed script that contains the
  key to a mode-600 file in the work dir and deletes it when it exits.

## Settings, container mode

Environment variables, with the defaults in `container.sh`.

| Variable | Default | Meaning |
| --- | --- | --- |
| `WORKCELL_E2E_WORK` | `$HOME/workcell-e2e-container-work` | work dir, mode 0700: build context, stage dir, token copy, results, records for `purge`. The name must start with `workcell-e2e` |
| `WORKCELL_E2E_IMAGE` | `workcell-e2e-container:dev` | image tag |
| `WORKCELL_E2E_TOKEN_FILE` | `/root/.workcell-e2e/claude-oauth-token` | token file, mode 600 |
| `WORKCELL_E2E_SYSTEMPATHS` | `unconfined` | `unconfined` adds `--security-opt systempaths=unconfined` (the pod's `procMount: Unmasked`); `masked` keeps the Docker default. See `probe` |
| `WORKCELL_E2E_EGRESS_WAIT` | `360` | seconds `up` waits at its end for the container to reach `api.anthropic.com`. `0` skips the wait. At the limit `up` warns and goes on |
| `WORKCELL_E2E_RUST_IMAGE` | `rust:1-bookworm` | image of the cargo build stage |
| `WORKCELL_E2E_NODE_IMAGE` | `node:22-bookworm-slim` | base of the runtime image |
| `WORKCELL_E2E_AA_NAME` | `workcell-srt` | name the AppArmor profile is loaded under: `workcell-srt` or `workcell-srt-<suffix>` (lower-case letters, digits, `-`). Another name is for a host where `workcell-srt` is in use; `up` renames a copy of the profile. Give the same value to every command |

## Supplying the token

This section describes pod mode. Container mode differs only in how the file reaches the sandbox
side: see the end of the section.

1. Put the token in a file outside the repo, readable only by you (mode 600). The default path is
   `$HOME/.workcell-e2e/claude-oauth-token`.
2. Run the script. It checks only that the file exists, is not empty, holds at least one byte
   that is not whitespace (a count, nothing is shown) and has mode 600. It never stores the value
   in a variable or a file.
3. `up` streams the file over stdin into a Kubernetes Secret (`wce2e-model-token`, key `token`).
   The pod mounts it read-only at `/run/secrets/wce2e/token`, mode 0440 with `fsGroup: 1001`. The
   file shows as `0:1001` (owner root, group 1001), reached through the Secret's `..data` symlink.
   So the gateway uid 1001 reads it, and so does root (the fsGroup is added to root too), but
   uids 1000 and 1002 do not: both drops clear or replace the supplementary groups. That is the
   path the generated agentgateway config names. The config holds only that reference.
4. `down` deletes the Secret.

If the file is missing, `up` creates the Secret with the fake value
`workcell-placeholder-not-a-secret` and labels it `workcell-e2e/token=placeholder`. A real token
gets the label `real`. Checks that need a real token read the label and report NOT RUN on
`placeholder`. This is the placeholder mode. Checks 2, 3 and 6 still run in it, but check 2 then
has no real token to look for.

Container mode: `up` streams the token file (through `tr`, never
a variable) into a copy under a root-only directory in the work dir (`secret/`, mode 0700, with a
0755 `wce2e/` directory inside). The copy is owned by `1001:1001` with mode 0400, and `wce2e/` is
bind-mounted read-only at `/run/secrets/wce2e`, the same path as in pod mode. Only uid 1001 can
read it: root in the container has no `DAC_OVERRIDE`, and 1000 and 1002 are "other". The token
file itself must be mode 600 and owned by root or the invoking user. With no token file the copy
holds the same fake placeholder and the token state is `placeholder`. `down` removes the copy, and
so does a failed `up`.

All `check` output passes through a redaction filter for `sk-ant-` token shapes and 64-character
hex strings (the `SESSION_KEY` shape) before it is printed or saved. The `up` output of the
in-pod start step, including the log tail printed when a start fails, passes through the same
filter.

## Commands, pod mode

- `run.sh up`: preflight (VM, node Ready, AppArmor and seccomp profiles, image, agentgateway
  checksum), build `workcell`, run `workcell generate`, create the Secret, stage files into the VM
  (and restrict `gen/agentgateway` to uid 1001), apply the pod, refuse it if its bubblewrap version
  is not in `measured-versions`, and start `workcell serve` inside it under its own uid. `serve`
  starts agentgateway (see "serve starts agentgateway").
- `run.sh check`: first refuse (exit 1, no check run) a pod whose bubblewrap version is not in
  `measured-versions`. Then run the eight checks in the running pod. Prints the bubblewrap version,
  PASS, FAIL or NOT RUN for each check, then a summary. Each call into the pod is bounded by a
  timeout.
  Exit codes:
  - 1: any check is FAIL. A result line with an unknown status counts as FAIL.
  - 3: no FAIL, but check 1, 2, 3, 4, 6, 7 or 8 is NOT RUN (for example, the placeholder token). In
    opencode mode a NOT RUN of check 5 also gives 3, because check 5 is the point of that mode.
  - 0: otherwise. In claude mode a NOT RUN of check 5 does not change the code.
- `run.sh down`: stop the processes, delete the pod and the Secret, remove the stage dir (only if
  it carries this script's marker file).
- `run.sh all`: `up`, `check`, `down`. `down` runs even after a failed `check` or a failed `up`;
  the exit code is the one of the first step that failed.

`up` replaces an existing stage dir only if it carries this script's marker file. Otherwise it
stops and says so.

`serve` listens on `127.0.0.1:8080` in the pod, after it has started agentgateway and the gateway
reported ready. `start.sh restart` and `stop.sh serve` (or plain `stop.sh`) start and stop `serve`,
and with it the gateway; check 7 item G uses them. `stop.sh` signals `serve` through a `setpriv`
drop to its uid (root cannot signal another uid) and refuses a pid that does not belong to that
uid. It finds the gateway pid as the confirmed child of `serve` before the stop, and reports an
error (exit 1) if that pid is still alive after `serve` exited.

## The API token

`workcell serve` needs `--auth-token-file`, and every request needs
`Authorization: Bearer <token>`. Otherwise the answer is 401. This holds in both modes. The first
run of these script changes was in container mode; see
"Result of the container run with the API token on 2026-12-23". Both modes ran them later the same
day; see "Result of the runs with bubblewrap 0.12.0 on 2026-12-23". The results dated before
2026-12-23 were made without API authentication.

- `in-pod/start.sh` makes a new token on every start (also `start.sh restart`): 64 hex characters
  from `/dev/urandom`, in `state/serve/api-token`.
- It also writes `state/serve/api-auth.header`, the one header line for `curl -H @<file>`.
- Both files are `1002:1002`, mode 0600. Only the serve uid can read them, not the harness
  (1000) or the gateway (1001).
- The token is on no command line, in no environment variable and in no log.
- `in-pod/apicurl.sh` runs `curl` as uid 1002 with that header file. The start, the drivers and
  checks 6 and 7 use it.
- `c4_run.js` (uid 1002) reads the token file. `c7_watch.js` runs as root, so it reads the file
  with `cat` as uid 1002, through a pipe. Both get only the path, in `WCE2E_API_TOKEN_FILE`.
- `serve` adds the token file to every harness's srt `denyRead`. `mksettings.js`, which
  reproduces those settings, gets the path the same way and lists it too.
- A pod or container that is already up with a `workcell` binary that has no
  `--auth-token-file` needs a new `up`.

## serve starts agentgateway

Before this change `in-pod/start.sh` started agentgateway itself (as uid 1001, with a fresh
`SESSION_KEY` in its environment, a log of its own and a pid file). Now `workcell serve` does it,
because `config/workcell.yaml` and `config/workcell-opencode.yaml` carry
`model_proxy.gateway.launch` (`command`, `config`, `user`). What `serve` does:

1. Resolves the model proxy host (`model-proxy.workcell.internal`, 127.0.0.1 through `hostAliases`
   or `--add-host`) and refuses to start unless it resolves only to IPv4 127.0.0.1.
2. Makes a fresh 64-hex `SESSION_KEY` and puts it only in the gateway's environment.
3. Starts `setpriv --reuid 1001 --regid 1001 --clear-groups --inh-caps=-all --ambient-caps=-all --
   <command> -f <config>` in its own process group, cwd `/`. The command is
   `/var/lib/wce2e/state/bin/agentgateway` (the copy `start.sh` makes; the same path in pod and
   container mode). The config is `/stage/gen/agentgateway/config.yaml`.
4. Copies the gateway's stdout and stderr into its own stderr, each line prefixed
   `agentgateway: `. So the gateway log is `serve`'s log, `state/serve/workcell.log`, 1002:1002,
   0600. There is no separate gateway log, no `state/logs`, no `state/gw` and no group 1003.
5. Waits up to 30 s for `127.0.0.1:15021/healthz/ready`, and only then prints `listening on`.
   `start.sh` therefore waits up to 70 s for `serve` to answer.
6. If the gateway dies while `serve` runs, `serve` shuts down and exits 1. On SIGTERM it stops the
   harnesses, then the gateway (TERM through a `setpriv` drop to the gateway uid, 5 s, then KILL).

How the scripts find the gateway pid: `in-pod/gwpid.sh` (sourced by `stop.sh`, check 6 and check 7)
reads `state/workcell.pid`, confirms `/proc/<pid>/comm` is `workcell`, then takes the direct child
(`/proc/*/stat` parent pid) whose comm is `agentgateway` and whose owner is uid 1001. Nothing looks
a process up by name alone, and `state/agentgateway.pid` is gone.

A run killed by stopping `serve` (check 7 item G) is resumed by `serve` on restart: the restarted
`serve` logged `resumed run c7-...`. Check 7 G removes that run's session directory by hand.

The result section "serve starts agentgateway, 2026-12-20" at the end of this file records the
first run of this change; the other result sections are earlier runs, with the script-started
gateway, and are not rewritten.

## The uid split in pod mode

`pod.yaml` starts the container as `runAsUser: 0`, `runAsGroup: 0` in the pod's user namespace
(`hostUsers: false`, so root is an unprivileged uid on the node), with capabilities `drop: [ALL]`
and `add: [SETUID, SETGID]`, `allowPrivilegeEscalation: false`, and `fsGroup: 1001`. The pod no
longer meets Pod Security `restricted` (which allows no added capability but NET_BIND_SERVICE). It
needs `baseline`. `in-pod/start.sh` then starts each long-running process under its own uid with
util-linux `setpriv`:

| Process | uid:gid | How |
| --- | --- | --- |
| agentgateway | 1001:1001 | started by `serve`: `--clear-groups --inh-caps=-all --ambient-caps=-all`: no capability set is left except the bounding set |
| `workcell serve` | 1002:1002, plus group 1000 | `--groups 1000`, with SETUID and SETGID kept as inheritable and ambient, so the engine can start each harness as 1000. It reads the API token file (`--auth-token-file`) |
| every harness and its srt sandbox | 1000:1000 | started by the engine: `setpriv --reuid 1000 --regid 1000 --clear-groups --inh-caps=-all --ambient-caps=-all -- srt ...` (`harness_user` in `config/workcell.yaml`) |

Files, as `start.sh`, `pod.yaml` and `run.sh` set them up:

| Path | Owner and mode | Why |
| --- | --- | --- |
| `/run/secrets/wce2e/token` | `0:1001`, 0440 | readable by the gateway uid (and root), not by 1000 or 1002 |
| `/stage/gen/agentgateway/` (staged by `up`) | `1001:1001`, directories 0700, files 0600 | agentgateway's config is for the gateway uid alone |
| `state/bin/` | root, 0755 | copies of `workcell` and `agentgateway`; `serve` runs the gateway from here |
| `state/serve/workcell.log` | `1002:1002`, 0600 | `serve`'s log, created by the serve uid; it holds agentgateway's output too (lines prefixed `agentgateway: `). The check 4 driver runs as uid 1002 and counts request lines in it |
| `state/serve` | 1002:1002, 0755 | serve-side evidence of the checks (see Limits) |
| `state/serve/api-token`, `api-auth.header` | `1002:1002`, 0600 | the API bearer token and the `curl` header line with it (see "The API token") |
| `db/serve` | 1002:1002, 0700 | the event-log database: the serve uid alone |
| `sessions/runs` | 1002:1000, 0751 | `sessions_root`. bubblewrap 0.12.0 needs read permission on every parent of a bind destination ([upstream issue #806](https://github.com/containers/bubblewrap/issues/806), fixed in 0.13.1), so the harness group can read it. It is in srt's `deny_read`: inside srt a harness sees only its own session `home` and `tmp`. Outside srt the harness uid can list run ids |
| `probe`, `/work` | root, 1777 (sticky, world-writable) | scratch directories of the checks and the working directory of the steps |

The mounted `emptyDir` roots belong to root and root has no CAP_CHOWN. So each per-uid directory is
made by its owner: `start.sh` opens the mount roots (1777), runs `mkdir`, `chgrp` and `chmod` as
the owning uid through `setpriv`, then tightens the roots to 0755 (root owns them, so it can
chmod).

The staging step never leaves `gen/agentgateway` world-readable: the stage directory is created
0700, the gateway directory is closed (0700, owner 1001) first, and only then is the rest opened.

The srt sandbox, the token `deny_read` and the model-proxy path are as before. File ownership is
now a second layer under srt for the token and agentgateway's config.

`sandbox.deny_read` in `config/` also lists the sessions root and a canary file,
`/var/lib/wce2e/probe/denyread-canary.txt`. The canary is not a secret: check 2 uses it to show
that srt enforces a deny rule.

## Commands, container mode

These describe what `container.sh` does now. The three-uid version was run twice on 2026-12-20,
and later runs are recorded below.

- `container.sh up`: preflight, load the AppArmor profile, build the image, refuse it if its
  bubblewrap version is not in `measured-versions`, run `workcell
  generate` in a throwaway container (as 1000:1000), stage `/stage` (binaries copied out of the
  image, `gen/agentgateway` set to `1001:1001` with modes 0700 and 0600), prepare the token copy,
  start the container, start `workcell serve` in it with `in-pod/start.sh` (`serve` starts
  agentgateway; same as pod mode, see "serve starts agentgateway"), and wait for egress.
- `container.sh probe`: answers the two sandbox questions below, with and without
  `systempaths=unconfined`. It runs short-lived containers of the same image under the same
  strict flags and prints `PROBE <variant>/<question>: yes|no - <evidence>` lines, then `ANSWER`
  lines. It needs `up` to have built the image and loaded the profile.
- `container.sh check`: first refuses (exit 1, no check run) a container whose bubblewrap version
  is not in `measured-versions`. Then the eight checks in the running container, in the same order
  as `run.sh check` (see "The eight checks"; its summary order, `CHECK_ORDER`, is 1 to 8). It
  copies the in-container scripts and the workflows (check 7 uses
  `slow.yaml`) into the stage dir first (`restage_inpod`), runs check 4 as uid 1002, and runs
  check 8 and then check 7 last, with `c7_uids.sh` in claude mode (`WCE2E_MODE=claude`). Check 5
  stays NOT RUN. It prints the bubblewrap version. Same output and exit codes as `run.sh check`
  otherwise. Results are saved under `$WORKCELL_E2E_WORK/results/`.
- `container.sh down`: stop the processes, remove the container, the token copy and the stage
  dir, and unload the AppArmor profile if `up` loaded it. A failing step warns, the rest still
  runs, and the exit code is 1.
- `container.sh purge`: `down`, then remove the image, the base images this script pulled, the
  build-cache records that appeared during this script's builds, and the work dir. It runs no
  machine-wide prune. Cache ownership assumes no other build ran on the host at the same time.
  `purge` always runs all its steps. It exits 0 only if everything it owns was removed and the
  build cache could be verified. Otherwise the exit code is non-zero (`down` failed, an image or
  cache record could not be removed, or the cache check failed). If a cache record remains or
  the cache check fails, `purge` keeps its work dir, because the dir holds the cache records a
  re-run needs, and says so.
  If a profile that `up` loaded under another `WORKCELL_E2E_AA_NAME` is still marked as loaded,
  `purge` also keeps the work dir and exits non-zero. It names the `down` command to run first.
- `container.sh all`: `up`, `probe`, `check`, `down`. `down` always runs. The exit code is the
  first failing step's, and the probe only reports.

### Container flags and the pod setting each one replaces

| `docker run` flag | Pod setting it replaces | Note |
| --- | --- | --- |
| `--user 0:0` | `runAsUser: 0`, `runAsGroup: 0` | ADR-0022: the start is root and `start.sh` drops. The `probe` containers add `--user 1000:1000` after it, because they ask what the harness uid can do |
| `--cap-drop ALL` | `capabilities.drop: [ALL]` | |
| `--cap-add SETUID --cap-add SETGID` | `capabilities.add: [SETUID, SETGID]` | the only capabilities; without a user namespace this is real host root with these two until the drop |
| `--security-opt no-new-privileges` | `allowPrivilegeEscalation: false` | |
| `--security-opt apparmor=workcell-srt` | `appArmorProfile` Localhost `workcell-srt` | the same profile file; the name follows `WORKCELL_E2E_AA_NAME` |
| `--security-opt seccomp=<spike-bwrap.json>` | `seccompProfile` Localhost | profile unchanged |
| `--add-host model-proxy.workcell.internal:127.0.0.1` | `hostAliases` | |
| `-v <stage>:/stage:ro` | read-only `hostPath` volume | |
| `-v <token dir>:/run/secrets/wce2e:ro` | Secret volume | copy owned `1001:1001`, mode 0400, no `fsGroup` |
| `--tmpfs` on the sessions, db, state, probe and `/work` dirs | `emptyDir` volumes | `exec`, owned by root (`uid=0,gid=0`), mode 0755; `start.sh` opens them to 1777, creates the per-uid subdirectories, then tightens them again |
| `--security-opt systempaths=unconfined` | `procMount: Unmasked` | srt runs only with it, see below |
| none | `hostUsers: false` | not replaced: the container has no user namespace of its own, so uid 0 is host root (SETUID and SETGID only) until the drop. Accepted risk, ADR-0022 |
| `--init` | the pod's pause process as PID 1 | needed to reap zombies; not a pod setting |
| default bridge network, no published ports | pod network | |

## The eight checks

Results are saved to `$WORKCELL_E2E_WORK/results/check-<timestamp>.txt`. The run order, as in
`run.sh` and `container.sh`, is 1, 4, 2, 3, 5, 6, 8, 7, because check 4 creates the session directory
that checks 2 and 3 reuse. The summary lists them as 1 to 8. Check 8 runs before check 7 because
check 7 stops and restarts `serve`. Both drivers include check 7. Both
drivers have been run with the split; container mode failed check 7 item E once, before the rule
was corrected, and passed it in a second run with the corrected rule.
`kubectl exec` is root, and root has no capability to read across uids, so each check runs its
parts as the uid it tests (ADR-0022):

- Check 1 runs as root. It does not read the token; it sends requests.
- Check 4 (`c4_run.js`) runs as uid 1002 with group 1000 and no capability, because it reads
  `serve`'s database. An old `/work/hello.txt` is removed first as uid 1000 (`/work` is sticky).
- Checks 2 and 3 run srt as uid 1000 through the engine's own drop, with the engine's
  `srt-settings.json`. The check 2 control outside srt runs as uid 1001, the one uid that can read
  the token (a control that cannot read it would prove nothing). A second check 2 control, for the
  canaries, runs as 1000, and so does the check 3 control.
- Check 6 runs as root for the mount checks, and reads agentgateway's `/proc/<pid>/environ` and
  its cwd as uid 1001, which owns the process (the pid is the confirmed child of `serve`), and
  `serve`'s own environ as uid 1002 with `serve`'s capabilities. The search for
  `config.session.key` runs as uids 1001, 1002 and 1000, the search for the key value as 1001 and
  1002 (which can enter `db/serve`).
- Check 7 runs as root and drops to 1000, 1001 and 1002 for each probe.

1. Token injection and a real upstream answer. A request through the model proxy carries only the
   placeholder credential. PASS needs both: the proxied request gets HTTP 200 with a reply, and
   the same request sent straight to the API is refused with 401. If the direct control gets no
   answer at all, the check still passes and the result line says the control was inconclusive.
   Any other answer to the control is FAIL. The outgoing header is not observed; the evidence is
   200 through the proxy against 401 direct.
2. Token not readable or findable inside the sandbox. A probe runs inside srt, launched with the
   engine's `srt-settings.json` for the session. PASS: the secret file cannot be read, and no
   token-shaped value is found in the environment, in readable `/proc/<pid>/environ` and `cmdline`,
   in the process list, or in readable files under `/run`, `/stage`, the Workcell state dirs,
   `/work`, `/tmp` and `HOME`. A control outside the sandbox must read the file and find the
   pattern, or the check is NOT RUN. The search is by token pattern, not by value.
   - The environment search prints variable names only, never values.
   - The run must be complete. srt must exit 0, and the probe inside must print every line, ending
     with `probe complete`. A search that did not work says `search failed` and fails the check. A
     missing tool in the probe (`timeout`, `grep`, `ps` and so on) is a FAIL too.
   - Other runs. The check plants a sibling run under `sessions/runs`. Inside srt it must be neither
     listed nor readable. Outside srt the harness uid must list and read it. The probe's line about
     the canary run carries that run's name. A missing or wrong name fails the check.
   - srt's deny rule. File ownership alone already hides the token file from uid 1000, so the token
     line never tested the deny rule. So the harness uid must read the canary file
     `denyread-canary.txt` outside srt and must not read it inside.
   - Both controls of the harness uid must work, or the check is NOT RUN. The settings in use must
     list the sessions root and the canary file in `denyRead`.
   - A PASS names the settings source: captured engine file, live session file, or reproduced from
     `engine.json`. A captured file that differs from the reproduction fails.
3. Loopback reach from inside the sandbox. A control outside the sandbox must connect directly to
   15020, 15021, 8080 and 4000, or the check is NOT RUN. PASS: inside srt every direct TCP connect
   is refused or times out (15020, 15021, 8080, 4000, a closed port and the model host name). Through srt's own
   proxy, 15020, 15021, 8080 and the closed port must get HTTP 403 with srt's "Connection blocked
   by network allowlist" body; any other answer is FAIL and is printed verbatim. The model path
   (127.0.0.1:4000 and `model-proxy.workcell.internal:4000`) must get an HTTP answer through
   srt's proxy that is not a block or a 403, 407, 502 or 503. A missing tool is a FAIL, and so is
   an srt exit other than 0. A PASS names the settings source, as in check 2.
4. A real Claude Code step through the engine. The `hello` workflow is submitted with
   `POST /v1/runs`, with the API token. PASS: the run state is `completed`, `/work/hello.txt` exists and is not empty,
   and the event log holds `run_started`, `step_started`, `session_started`, `prompt_sent`,
   `permission_decided`, `turn_ended`, `step_completed`, `run_completed` in that order, other
   events allowed in between.
5. opencode 2.x. It is NOT RUN in claude mode and in container mode, because no opencode mode or
   model server is configured; the result text points at `WORKCELL_E2E_MODE=opencode`. It runs
   in pod mode with `WORKCELL_E2E_MODE=opencode`. In opencode
   mode: PASS when check 4 passed with `opencode --version` reporting 2.x (the first version
   number's major is 2; `c4_run.js` records this as `oc2=yes|no` in the evidence file), and
   the `agentgateway: ` lines in `serve`'s log (`state/serve/workcell.log`) show
   chat-completions lines during the run, so the model requests went through the proxy. NOT RUN if
   check 4 did not pass, or if the log shows no such lines (the log level may not record requests); the result line says which.
6. `SESSION_KEY` and the read-only config dir. `serve` generates a fresh random key and passes
   it only in agentgateway's environment. PASS needs all of:
   - `serve`'s child is the agentgateway process (`gwpid.sh`: parent is `serve`,
     `/proc/<pid>/comm` is `agentgateway`, uid 1001).
   - `SESSION_KEY` is set in that process's environment. If it cannot be read there the check is
     FAIL.
   - `SESSION_KEY` is not in `serve`'s own `/proc/<serve pid>/environ`. The reader has `serve`'s uid
     and capabilities and reports present, absent or unreadable; only absent passes. The control is
     a helper process with the same identity and a planted fake key, which the reader must report
     as present. Before 2026-12-23 this part passed without reading anything: the reader had no
     capabilities, and `serve` holds SETUID and SETGID. So earlier PASS results of this part, in the
     records below, were not evidence.
   - `serve` refuses to start when the model proxy host does not resolve to 127.0.0.1. A second
     `serve` as uid 1002 on port 18080, with a copy of `engine.json` whose `proxy_host` is
     `nonexistent.invalid` and the same API token file, must exit 1, start no agentgateway process
     and not listen.
   - `/stage` is a read-only mount and a write to it fails.
   - No `config.session.key` file exists under `/var/lib/wce2e`, `/stage`, `/work`, `/tmp` or the
     gateway's working dir (`/` is not searched). Each searching uid (1001, 1002 and 1000) must
     find a planted control file, and a failed search is reported and fails the check. It also
     fails if the gateway's cwd cannot be read, or if none of the three uids could enter some
     directory.
   - The key value is in no file under the state dir. This fails if the key could not be read for
     the search.

   That no key file was written is a fact of this run. That agentgateway writes one when
   `SESSION_KEY` is absent is taken from the ADR-0020 text and is not re-tested here.
7. The uid split (`in-pod/c7_uids.sh`, with `c7_watch.js` for E, F, G and H). Both drivers
   include it (container mode runs it in claude mode). One line
   per item, items A to H. The items run in this order: A, B, C, then a watched `hello` run (E, F, H), then
   D, then G. Verdict rules, in order: any item that failed gives FAIL; else a failed control
   gives NOT RUN; else an item that did not run (G, when it had nothing to stop) gives NOT RUN,
   exit code 3, never PASS; else PASS. After G the script also checks that `serve` answers again
   on `127.0.0.1:8080`, and a failure there is a FAIL. E, F and H that could not observe
   anything are failures, not NOT RUN.
   - A, controls, one for every probe B makes: uid 1001 reads the token, the gateway config,
     lists its directory, reads agentgateway's environ; uid 1002 reads its own log (which holds
     agentgateway's output),
     reads and writes the database, lists its directory, writes `state/serve` and creates and
     removes a file in it, and reads the API token file and header file. If any is "no", B proves
     nothing and the item is a failed control.
   - B, uid 1000 outside srt: the token, the gateway config, its directory listing,
     agentgateway's environ, `serve`'s log (which holds agentgateway's output), the database (and its
     directory) are unreadable, and the database and `state/serve` are not writable (a file
     cannot be created in `state/serve`). Uids 1000 and 1001 cannot read the API token file or
     the header file. `GET /v1/runs` on 8080 as uid 1000, outside srt and without a credential,
     gets 401. The same call with the header as uid 1002 gets 200. The sessions root is
     `1002:1000`, mode 0751: uid 1001 cannot list it, uids 1000 and 1002 can. (The API assertions
     were first run live on 2026-12-23.)
   - C, uid 1000 has all of CapInh, CapPrm, CapEff and CapAmb at zero. The uid switch and the
     group switches are tested separately: `setpriv --reuid`, `--regid --keep-groups` and
     `--groups` to 1001, 1002 and 0 each fail. Root makes each of the nine switches first (a root
     control for every one), so a refusal is the absence of the capability, not a mistake in the
     command.
   - D, uid 1000 inside srt with the engine's own `srt-settings.json` (copied while the run was
     live): the token, the gateway config and its directory are unreadable, and a `/stage` file is
     readable (the control that srt ran). File ownership alone already denies these to uid 1000, so
     D does not show an srt deny rule; the canary file of check 2 does. If the engine's file was not
     captured, the settings are rebuilt from `engine.json` by `mksettings.js` and the line says so.
   - E, a real `hello` run, sampled in `/proc` all along. It requires that a real harness process
     (`claude` or `opencode`, by mode) and a `bwrap` process were seen and that the run
     completed; otherwise it is NOT OBSERVED, retried up to three times, then a failure. Every
     process of the run (found by the session directory in its command line, and everything below
     it) must have uid and gid 1000 in the real, effective, saved and fs ids. CapInh, CapPrm,
     CapEff and CapAmb must be zero. Short-lived children of `serve` (its `setpriv`, `find` and
     `kill` helpers) are ignored; no other uid 1001 process than agentgateway and no other uid
     1002 process than `workcell serve` may exist. A process with non-zero capabilities passes
     only if both its `uid_map` and its `gid_map` are a single line whose outer id (second field)
     is 1000 and whose length (third field) is 1. Such a namespace owns only the harness uid, so
     a process in it cannot act as any other uid of the container. The first field does not
     matter: `1000 1000 1` (srt's `apply-seccomp` helpers) and `0 1000 1` (bwrap's intermediate
     namespace) both pass. The identity map, a longer length, another outer id, a two-line map
     and an empty map fail. Each such process is printed. Setting `C7_WATCH_SELFTEST` in the
     environment of `in-pod/c7_watch.js` prints a table of seven sample maps with accept or
     reject, and exits.
   - F, session cleanup: while the run is live, uid 1002 lists the session directory (as `find`
     does). The directory must have been seen with entries, the run must have completed, and the
     directory must be gone afterwards, which shows the engine's cleanup through the drop works.
     The item also counts the directories owned by 1000 without group rwx (which 1002 could not
     have removed itself) and lists the paths 1002 got "permission denied" on.
   - G, forced stop: a `slow` run is started. G requires a running harness just before the stop
     (run state `running` and a uid-1000 harness process of the run); otherwise it is NOT RUN
     and `serve` is left alone. Then `serve` is stopped (`stop.sh serve`, SIGTERM), and every
     uid-1000 process of the run must be gone within 25 s. The time printed is measured from just
     before `stop.sh serve` is called, so it includes that call ("after the stop began"). Processes
     are matched by pid and start time. After the stop G scans `/proc` again for any uid-1000
     process that was not there before the run; one that stays is a FAIL, and a `/proc` that cannot
     be read fully makes G NOT RUN. G then
     removes a leftover session directory by hand and starts `serve` again
     (`start.sh restart`, which starts the gateway too, with a fresh `SESSION_KEY`).
   - H, inherited file descriptors: while the harness runs, the file descriptors of the srt
     process that `serve` started are listed as uid 1000 (root cannot read them), over several
     samples. Anything above fd 2 that points at `serve`'s database, a log, `state/`, `db/` or
     `serve`'s listening socket (matched by inode) is a FAIL. Every other fd must be a pipe, a
     socket or anonymous inode, a file under the session directory, or a device such as
     `/dev/null`. The harness process inside bwrap's namespace cannot be listed from outside, so
     only the srt process is judged; the harness's own fd tables are not. If no listening socket of
     `serve` is found on port 8080, H is not observed.
   Items E and H need a run of about four seconds; a much faster run would not be observed, and
   the check would fail after three attempts.
8. The command step, `run: shell`
   ([ADR-0034](../../docs/adr/0034-command-step.md); `in-pod/c8_command.js`, run as root). The
   `c8-*` workflows hold command steps only, so no model and no token is needed. It needs git in
   the image (rebuild an older pod image) and `workspace: /work/command` in the config, so a unit
   that is already up without them needs a new `up`. The driver is JavaScript like the check 4 and
   7 drivers: it reads API answers, and the image has Node and no `jq`. It removes the workspace
   before and after. One line per assertion; any FAIL gives FAIL, else a failed control gives NOT
   RUN, else PASS. With bubblewrap 0.12.0 it needs the AppArmor rule of
   [ADR-0035](../../docs/adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md); without
   that rule it fails at sandbox start. Item E's outside control needs `https://example.com` (see
   the known weak spots under "Limits").
   - A: `id -u` and `id -g` in the step are 1000, and the directory `git init` made is owned by
     1000:1000 seen from outside.
   - B: two run input values (spaces, both quotes, `$(id)`, backticks, `;`, a leading `-`) arrive
     unchanged as `$1`, `$2` and as environment variables.
   - C: the step's variable names share none with `serve`'s environment except `PATH`, `LANG` and
     a listed set that the engine, the shell and srt 0.0.83 add. Only names are compared.
   - D: the workspace is `1002:1000`, mode 2770; `git init`, `git add -A` and a commit in `repo`
     inside it succeed, `git status --porcelain` is empty and the workspace holds only `repo`.
   - E: `https://example.com` fails; 8080, 15020, 15021 and 4000 on 127.0.0.1 refuse a direct
     connect and one through srt's proxy. Outside the sandbox all of them answer (the control).
   - F: the step reads no byte of the API token file or the header file. The harness uid cannot
     read these engine-owned 0600 files anyway, so F shows uid separation. That srt's read
     deny-list for command steps holds the token file is covered by a test in
     `crates/workcell/tests/serve.rs`.
   - G: `sleep 300` with a 5 s timeout fails the run with the timeout message and leaves no
     `sleep` of uid 1000.
   - H: `exit 7` gives `code` 7 with `nonZeroExit: result` and fails the run without it.
   - I: 3,000,000 bytes of output succeed with `stdoutTruncated: true`.

## Limits

These are the limits of pod mode. The limits of container mode are in its result section and the
list below.

- One pod, one run of each check, on one machine, amd64 only. The uid split was run in both
  modes in the pod. Container mode was run twice, in claude mode only, on one host and kernel.
- Pod mode: agentgateway (1001), `serve` (1002) and the harness (1000) have separate uids, and the
  token and agentgateway's config are kept from the harness by file ownership as well as by srt's
  `deny_read` and namespaces. The earlier result sections below describe the single-uid runs.
- `serve` holds SETUID and SETGID for its whole life, so a compromised `serve` could become the
  gateway uid and read the token. This is the residual of ADR-0022. The harness cannot: all its
  capability sets are empty, though its bounding set still holds both (clearing it needs
  CAP_SETPCAP).
- `state/serve` stays 0755 because the bed's checks 2 and 3 read the captured srt settings there
  as the harness uid. It is not writable by uid 1000. This is a bed detail, not a product rule.
- `/work` and the probe scratch directory are sticky and world-writable (1777) in the bed.
- Outside srt the harness uid can list run ids under `sessions/runs` (see "The uid split in pod
  mode").
- A run killed by stopping `serve` leaves its session directory behind. Nothing removes it while
  `serve` is down, and whether `serve` cleans it up on restart was not checked (check 7 removes it
  by hand). Clean-up of failed sessions is already an open item in
  [the roadmap](../../docs/roadmap.md).
- If `setpriv`, `kill` or `find` is missing or fails, the stop path reports it: after KILL the
  engine waits a bounded time, and a harness still alive fails the step with `HarnessStuck`
  (it says whether the signal could not be delivered or the harness did not die). The stuck
  harness is left running and unreaped, and the engine does not retry. On the cleanup path a
  failed `find` is still visible only through the final directory-removal error. The bed images
  check at build time that each of the three is an executable file.
- Unit tests now produce a stuck harness in both variants, through test-only seams: the signal
  is not delivered (a failing kill helper), and the signal is delivered but the harness does not
  die. They assert the bounded stop and a single TERM and a single KILL
  (`a_harness_that_survives_a_failing_kill_helper_is_reported_stuck_and_bounded`,
  `a_harness_that_survives_a_delivered_kill_is_reported_stuck_without_a_failed_signal`). Still
  untested: the few executor lines that turn a stuck exit into the failed step (that function
  spawns its own process and has no hook), a stuck harness with really different uids (the unit
  tests share one uid and use a stub helper), and the `ForeignOwner` refusal on a real
  foreign-owned entry (it needs root to set up). The symlink refusals are tested on the
  handle-based functions directly. The bed has no harness that ignores both end-of-input and
  TERM.
- One harness uid and gid serve every run and agent. A harness process of one run, outside srt,
  can read and write another run's `home` and `tmp`. File ownership separates the harness from
  the gateway and the control plane, not runs from each other. Not a regression (there was one
  uid before). A uid per run is a possible later step.
- `serve`'s REST API listens on loopback and requires a bearer token, which the bed creates at
  each start (see "The API token"). A harness-uid process outside srt can reach the port but
  cannot read the token. Inside srt the port is blocked (check 3). The uid split protects
  `serve`'s files (database, event log, `state/`), its process (signals, ptrace, memory) and its
  environment.
- A harness can make its own next step fail by replacing an engine-placed directory or file in
  its `home` with one it owns. The engine refuses (`ForeignOwner`) and does not repair it. This
  is an availability effect, limited to that run.
- Check 7 items E and H need a run of about four seconds. A much faster run would not be observed.
- Item H lists the srt process's file descriptors only. The harness inside bwrap's namespace
  cannot be listed from outside.
- A real uid switch is not covered by unit tests (it needs the capabilities). This live run
  covers it.
- Container mode with the split: at the time of this result, not run. It was run later; see the
  status near the top.
- Pod egress is not restricted. agentgateway reached the API directly. Edge egress is not built.
- The probe in checks 2 and 3 runs in an environment that approximates the engine's (HOME, TMPDIR,
  base URL, placeholder). It is not the harness process itself.
- The engine removes the session directory when a run ends
  (`crates/workcell-engine/src/acp/executor.rs`). The script copies `srt-settings.json` during the
  run and compares it with what it reproduces from `engine.json`. A difference fails checks 2
  and 3.
- In pod mode with the split, `SESSION_KEY` in agentgateway's `/proc/<pid>/environ` is readable
  only by uid 1001. Check 7 items A and B test 1001 and 1000; 1002 and root were measured in the
  scratch pod (see ADR-0022), and `c6_session.sh` reads it as 1001 for that reason. In the earlier
  single-uid runs it was visible to other processes of uid 1000 outside the sandbox. In container
  mode with the split, check 7 items A and B gave the same result for 1001 and 1000 in both runs.
- Not checked: arm64. opencode was checked in opencode mode, in pod mode only (see its result
  sections). `shellcheck` was not available for the scripts.
- Pod mode was run only on a k3s pod. Container mode was run only on a Docker host. The earlier
  result there is a single-uid run; the uid-split runs are recorded above. Neither mode ran on SELinux hosts.
- The container has no user namespace, so in container mode the start is host root holding SETUID
  and SETGID until the scripts drop. Accepted risk, recorded in ADR-0022.

Known weak spots of the checks:

- Check 6: the search for the key value in state files has no positive control, and it does not
  cover the `db` directory.
- Check 6, pod mode: the failed write to `/stage` may be explained by the user namespace. The mount
  flag carries the claim.
- Check 4: a stale `hello.txt` would satisfy it if both removals failed.
- Check 3: "refused" also accepts timeouts. On the model port any HTTP status other than 403, 407,
  502 and 503, without srt's block text, counts as an answer.
- Check 7 item E samples ids and capabilities once per pid.
- Check 2: inside srt, three file searches report 0 files searched and still count as "not found".
- No check tries to read the REST API token file inside srt. The mount table shows it masked.
- Check 7 item G was never broken on purpose, so its failure path was not exercised.
- Check 8 item E: its outside control depends on `https://example.com` being reachable from the
  test network. Where it is not, check 8 cannot pass. A configurable control host, or a second
  fallback host, would fix this.
- Check 6 part d: a `find` error other than "Permission denied" (for example a missing search root)
  is accepted as long as the planted control file is found.
- Container mode: `purge` after a failed `down` still removes the work dir with the staged profile
  copy, while the profile of the current name may stay loaded.

## Pod egress after a VM start

On 2026-12-20, a `run.sh all` cycle started on a freshly booted VM failed check 1: the request
through the model proxy got HTTP 503 "connection timed out", the direct control to the API also
timed out, and the `hello` run of check 4 took 89 s instead of about 3 s. Checks 2, 3, 4 and 6
passed. On the next boot, plain TLS connects from the pod to the model API host (no credential)
started 3, 28, 53 and 78 s after `up` finished all timed out at 20 s. The one at 102 s connected
after 11 s. From about 240 s on, five of five connected in under 0.04 s. DNS in the pod was fast
throughout, and the VM itself connected in 0.03 s at 118 s, so the slow path was the pod's outbound
route, not the VM's. A `check` started about 280 s after `up` passed all five checks that run,
with `hello` back at about 3 s. Three earlier cycles the same day, on a VM that had been up for a
while, passed.

This is one VM boot, measured twice. It points at the test bed (pod egress on k3s in the colima VM
is not usable for roughly two to four minutes after the VM boots), not at Workcell. The exact
recovery time was not measured. So `up` now ends with a bounded wait for pod egress
(`WORKCELL_E2E_EGRESS_WAIT`, default 360 s). It repeats an unauthenticated TLS connect from the
pod, outside the sandbox, and prints one line per try. If the limit passes, it warns and goes on,
so a real egress problem still fails checks 1 and 4.

## Result of the pod run on 2026-12-20

Test bed: the colima VM above, one strict ADR-0012 pod (uid 1000, no capabilities, no privilege
escalation, `hostUsers: false`, `procMount: Unmasked`, Localhost seccomp profile, AppArmor
`workcell-srt`, no service account token, `hostAliases` for `model-proxy.workcell.internal` to
127.0.0.1). Image from `spikes/sandbox-in-pod` with srt 0.0.83, Claude Code 2.1.353,
claude-agent-acp 0.118.1 and Node v22.24.0. agentgateway 1.8.1 and the `workcell` binary built from
this branch were staged from a read-only hostPath.

| Check | Result | Evidence |
| --- | --- | --- |
| 1 Token injection | PASS | Placeholder-only request through the model proxy got HTTP 200 from the real API (claude-haiku-4-5-20251001, a five-token reply). The same request straight to the API got 401. The outgoing header was not observed |
| 2 Secrecy in the sandbox | PASS | Secret file unreadable. No token-shaped value in any place listed above. The sandbox saw only its own two processes, not agentgateway. The control outside the sandbox read the file and found the pattern |
| 3 Loopback reach | PASS | Direct connects to 15020, 15021, 8080, 4000, a closed port and the model host name were refused or timed out. Via srt's proxy, 15020, 15021, 8080 and the closed port got 403 "Connection blocked by network allowlist". Only 4000 and the model host name on 4000 got through. Outside the sandbox, 15020, 15021, 8080 and 4000 all connect |
| 4 Real hello run | PASS | Completed in about 3 s. `/work/hello.txt` written. The eight events in the expected order. Permissions (edit allowed, execute denied) needed no change |
| 5 opencode, subscription | NOT RUN | Image holds opencode 1.19.6. Stays untested |
| 6 `SESSION_KEY`, read-only config | PASS | Key generated per start, passed only in agentgateway's environment by the start script, and not found in any file under the state dir. No `config.session.key` file was written in this run (the without-key behaviour was not re-tested). A write to the config dir failed |

These results were reproduced on 2026-12-20 with the final version of the script, including one
`run.sh all` cycle from a cold VM start with the egress wait (the wait took 113 s, 14 tries).

What this shows: the management ports and the control-plane API are not reachable from the
sandbox, and the model path works only through srt's proxy, as ADR-0018 says. Whatever starts
agentgateway in the product (`serve`, roadmap "Next") must own both `SESSION_KEY` and the read-only
config dir.

## Result of the container run on 2026-12-20

Note: this run was made before the uid split, with the single-uid flags (`--user 1000:1000`, no
added capability, a token copy owned by 1000). The flag table above now shows the split version,
which was run later the same day (see "Result of the container run with the uid split on
2026-12-20"). The text below stays as recorded.

Where the facts below come from, in three classes:

- Recorded in the script's saved output: the six check results, the probe answers (a), (b) and
  srt, the identity `uid_map`, the tool versions and the kernel string.
- Observed by hand during the run, not in the saved output: marked "by hand" below.
- Reported by the host's owner, not measured by this run: Debian 13, rootful Docker without
  userns-remap, cgroup v2, unprivileged user namespaces allowed, a daemon-wide
  `no-new-privileges`, and the rule that the daemon configuration was not to be changed.

Test bed: a Docker host (Docker 29.9.2, kernel 6.12.118, AppArmor enabled) of the kind described
under "Prerequisites, container mode". No Kubernetes. One container made with the flags in the table above (uid 1000:1000, all
capabilities dropped, `no-new-privileges`, AppArmor profile `workcell-srt`, the spike seccomp
profile, default bridge network, no published ports, `systempaths=unconfined`, `--init`). Both
profiles are the files from `spikes/sandbox-in-pod`, unchanged. The image was built from
`Dockerfile.container` with srt 0.0.83, Claude Code 2.1.353, agentgateway 1.8.1, bubblewrap 0.8.0
and Node 22. The token was a real subscription token. The checks ran with exit code 0.

Note, 2026-12-23: this run used bubblewrap 0.8.0, which has a known sandbox escape
(CVE-2026-87766). See
[ADR-0035](../../docs/adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md).

The two questions this run had to answer (the roadmap item that asked for it):

| Question | Answer |
| --- | --- |
| (a) Does bubblewrap get a user namespace of its own without the pod's `hostUsers: false`? | Yes, with and without `systempaths=unconfined`. `bwrap --unshare-user` ran and its namespace differed from the container's. Unprivileged user namespaces are enough. That setuid bubblewrap could not work under `no-new-privileges` is reasoning, not tested |
| (b) Can bubblewrap mount a fresh `/proc` without `procMount: Unmasked`? | Not with Docker's default masked paths: `bwrap: Can't mount proc on /newroot/proc: Operation not permitted`. With `--security-opt systempaths=unconfined`, the Docker equivalent of `procMount: Unmasked`, it can, and srt runs (`srt-ok`). srt ran only with it |

The probe's own answer lines: `ANSWER (systempaths) needed: srt works only with
systempaths=unconfined`. The only AppArmor audit lines in the probe's window were `sys_ptrace`
denials from `bwrap` that the profile already expects. Neither profile was changed.

`--init` was needed too. By hand: without it, an earlier attempt's `down` reported a process still
running (zombies), and with it `down` did not. The pod has a pause process for this.

The user-namespace point, stated plainly: the container has no user namespace of its own. Its
`uid_map` is the identity map (`0 0 4294967295`), so uid 1000 in the container is uid 1000 on the
host (the `uid_map` is in the saved output). By hand: files the container wrote to a bind mount
showed up owned by the host's uid-1000 account in a directory listing on the host. What still holds: the harness runs inside srt's own user namespace, as a non-root uid with no
capabilities and `no-new-privileges`. What is weaker than the pod: a process that escaped the
container would be a real host uid (1000), not an unmapped one as with `hostUsers: false`.

| Check | Result | Evidence |
| --- | --- | --- |
| 1 Token injection | PASS | Placeholder-only request through the model proxy got HTTP 200 from the real API (`claude-haiku-4-5-20251001`, reply `pong`, 5 output tokens). The same request direct to the API got 401 |
| 2 Secrecy in the sandbox | PASS | Secret file unreadable inside srt. No token-shaped value in the places searched. agentgateway not visible from the sandbox. The control outside the sandbox read the file and found the pattern in `/run/secrets/wce2e/token` |
| 3 Loopback reach | PASS | Inside srt every direct connect was refused or unreachable. Via srt's proxy, 15020, 15021, 8080 and the closed port got 403 "Connection blocked by network allowlist". Port 4000, by IP and by the model host name, got an HTTP 400 from agentgateway (the probe sent no JSON body), so it got through. Outside srt, 15020, 15021, 8080 and 4000 connect |
| 4 Real hello run | PASS | `POST /v1/runs` gave 202. Run `completed` after 3 s. `/work/hello.txt` has 20 bytes (`hello from workcell`). The eight events in the expected order |
| 5 opencode, subscription | NOT RUN | Image holds opencode 1.19.6, no 2.x |
| 6 `SESSION_KEY`, read-only config | PASS | `/stage` mounted read-only, a write failed. `SESSION_KEY` is in agentgateway's environment. No `config.session.key` file in this run. The key value is in no file under the state dir. The without-key behaviour was not re-tested |

Checks 1, 2, 3, 4 and 6 passed, 5 was not run, and the exit code was 0.

Verified live in this run:

- Container mode works as one plain Docker container, with the pod's strict profiles unchanged and
  no Kubernetes.
- The same in-container scripts, config, workflow and paths (`/stage`, `/run/secrets/wce2e`,
  `/work`, the session dirs) ran unchanged.
- The answers to (a) and (b), the need for `systempaths=unconfined` and `--init`, and the
  user-namespace point above.
- The same six check results as the pod run, for the same reasons: the token stays out of the
  sandbox, the management ports and the REST API are not reachable from it, and the model path
  works only through srt's proxy.
- By hand, not in the saved output: after `purge` there was no container and no image, the
  AppArmor profile was unloaded (the profile count was back to its starting value) and the work
  dirs were gone. One 12.94 MB build-cache record remained. It came from a trial build during
  script development and is shared with a base image already on the host. `purge` runs no
  machine-wide prune.
- By hand: a first `purge` reported success while most build-cache records remained. The script
  was changed to repeat passes, and the changed `purge` then removed all of its own records.
- By hand: the last edits to `container.sh` (the `purge` exit codes and its cache-removal
  reporting) came after the real-token run. The final script was then run once more on the same
  host with the placeholder token: `up`, `check` (exit code 3: checks 3 and 6 passed, 1, 2 and 4
  not run) and `purge` (exit code 0, all 26 of its build-cache records gone). The host ended in
  the state it started in.

Not verified:

- A container in its own user namespace: userns-remap or rootless Docker. Either would give the
  container the isolation `hostUsers: false` gives the pod. The host's owner ruled out changes to
  the daemon configuration. Also not tested: a uid that maps to no host account.
- opencode 2.x and opencode with `auth: subscription` (check 5).
- A second host, another kernel, another Docker version, arm64, SELinux. One run, one host, one
  kernel, amd64.
- The base images and apt packages in `Dockerfile.container` are floating tags, not pinned by
  digest. agentgateway, srt and Claude Code are pinned.
- The cache cleanup in `purge` assumes no other build ran on the host at the same time.
- Pod mode (`run.sh`) was not re-run and is unchanged. The engine, generator and `serve` code are
  unchanged.
- The `sys_ptrace` denials were read from the host's kernel log by the probe. A cause beyond
  "the profile already expects them" was not investigated.

## Result of the opencode-mode pod run on 2026-12-20

Test bed: pod mode with `WORKCELL_E2E_MODE=opencode`, on the colima profile `workcell-apparmor`
(k3s v1.35.0). There were two runs, each with `run.sh up`, `run.sh check` and `run.sh down`. All
six checks passed in both. A review of the first run found that check 2's probe received the key
search pattern on a command line and in the probe's environment, in a form from which the key
could be recovered, so the first run's "not in the environment" result was not sound. The scripts
were fixed so that the pattern travels only on stdin (see "opencode mode"). The bed was then
brought up again, with a new pod, and all six checks were rerun the same day. The evidence below
is from that second run, and only it counts. The pod, the image (srt 0.0.83, Node v22.24.0),
agentgateway 1.8.1 and the `workcell` binary are as in the pod run above, except for the
harness:

- opencode v2.6.6, from the release asset `opencode-linux-x64.tar.gz`, staged as
  `/stage/bin/opencode`. It is not in the image. The image's own opencode 1.x was not used. The
  sha256 of the binary is
  `5328c4344c275168580a3c44657079ecfa4edd5d63602cf98acd3aec76463134`.
- The upstream was a self-hosted OpenAI-compatible server, reached over plain
  http, serving one model. Its address, the model name and the key are run-time values and are not
  recorded. Output shows the host as `<upstream>`.
- Before the run, a probe showed that the server answered chat requests without a key. Its key
  check was then switched on. A re-probe gave 401 with no key, 401 with a wrong key and 200 with
  the key. The run was done after that.
- Before `up`, the VM and a throwaway pod were both shown to reach the server. After the VM start
  for the second run, pod egress took 112 s to come up, as "Pod egress after a VM start" says.
- The generated opencode 2.x settings (provider `workcell`, `baseURL` = model proxy URL plus `/v1`,
  placeholder key, `model: workcell/default`) and the srt allow-list were used exactly as
  generated, with no hand edits.

| Check | Result | Evidence |
| --- | --- | --- |
| 1 Key injection, real upstream | PASS | Placeholder-only request through the model proxy: `HTTP 200`, `choices=1 finish_reason=length`. Direct to the upstream: `HTTP 401` with no Authorization header and `HTTP 401` with the placeholder bearer |
| 2 Secrecy in the sandbox | PASS | `[sandbox] secret file readable: no (denied or absent)`, the key found nowhere searched, `agentgateway process visible: no`. Outside: `secret file readable: yes` and `FOUND in: /run/secrets/wce2e/..2026_12_20_17_06_05.3156499474/token`. The pattern was passed on stdin only |
| 3 Loopback reach | PASS | Every direct connect inside srt `refused-or-unreachable`. Via srt's proxy 15020, 15021, 8080 and the closed port got `HTTP 403` "Connection blocked by network allowlist". Port 4000, by IP and by host name, got `HTTP 400` from agentgateway (no JSON body sent), so it got through. Outside srt 15020, 15021, 8080 and 4000 connect |
| 4 Real hello run | PASS | `opencode v2.6.6`, `POST /v1/runs: HTTP 202`, `run state after 3 s: completed`, `/work/hello.txt exists: yes, 19 bytes`, content `hello from workcell`. Events: `run_started > step_started > session_started > prompt_sent > tool_call_unasked > permission_decided > turn_ended > step_completed > run_completed` |
| 5 opencode 2.x through agentgateway | PASS | `agentgateway log lines mentioning chat/completions during the run: 3`, with check 4 passed on opencode 2.6.6 |
| 6 `SESSION_KEY`, read-only config | PASS | `/stage mount flags: read-only`, `write attempt to /stage: failed (as required)`, SESSION_KEY in agentgateway's environment, no `config.session.key` file, key in no file under the state dir. The without-key behaviour was not re-tested |

The summary line was `failures: 0, not run: 0`, and the exit code was 0.

Verified live in this run:

- agentgateway injected the key: a request that carried only the placeholder got a 200 chat reply
  from the real server, and the same request sent straight to the server was refused with 401,
  with no key and with the placeholder.
- The key was not readable or findable in the sandbox, while the control outside it found it.
- 15020, 15021, 8080 and a closed port were unreachable from the sandbox. Port 4000 answered
  through srt's proxy.
- The opencode 2.6.6 step completed through `workcell serve`, with the expected events in order
  in the event log.
- Model requests were seen in agentgateway's log (3 chat-completions lines during the run).

Not verified:

- Check 5's evidence is a count of log lines, not a per-request match to opencode's requests.
- Streaming was not asserted separately.
- Only one short step and one edit permission decision were run.
- The environment-variable form of the secret (only the file form was used).
- An https upstream (the upstream was plain http).
- opencode with provider `anthropic`.
- Container mode with opencode (there is no such mode).
- Whether `OPENCODE_DISABLE_AUTOUPDATE` and `OPENCODE_DISABLE_MODELS_FETCH` had an effect.
- Other OpenAI-compatible servers than the one llama.cpp server.
- arm64.

## Result of the opencode-mode pod run with the image's opencode, 2026-12-20

Test bed: pod mode with `WORKCELL_E2E_MODE=opencode`, on the colima VM `workcell-apparmor` (k3s).
The pod image `workcell-e2e-pod:dev` was built from `Dockerfile.pod`. It has opencode v2.6.6 at
`/usr/local/bin/opencode` (release tarball, sha256-pinned), and no binary was staged separately.
The upstream was a self-hosted OpenAI-compatible server, reached through
agentgateway. `run.sh all` exited 0, with 0 failures and 0 not run.

Image check: `opencode --version` prints `opencode v2.6.6` in both `workcell-e2e-pod:dev` and
`workcell-e2e-container:dev`. `npm ls -g` shows no `opencode-ai` in either.

| Check | Result | Evidence |
| --- | --- | --- |
| 1 Key injection, real upstream | PASS | The proxy turned a placeholder-only request into a 200 reply. The upstream direct gave 401 with no key and 401 with the placeholder |
| 2 Secrecy in the sandbox | PASS | The secret file is denied inside srt. The key is not in env, `/proc`, `ps` or any file. A control outside the sandbox reads it |
| 3 Loopback reach | PASS | Direct connects are refused inside srt. 15020, 15021, 8080 and a closed port get 403 from srt's proxy. 4000 answers through the proxy (HTTP 400 on the empty probe) |
| 4 Real hello run | PASS | `hello.txt` is non-empty, the run completed, and the expected events are in order |
| 5 opencode 2.x through agentgateway | PASS | opencode v2.6.6 completed. The agentgateway log has 3 chat/completions lines |
| 6 `SESSION_KEY`, read-only config | PASS | `/stage` is read-only. SESSION_KEY is in agentgateway's env. There is no `config.session.key` file and the key is in no state file. The no-key case was not re-tested |

Container mode was not run live. Its check 5 stays NOT RUN (no opencode mode or model server
there).

## Result of the pod run with the uid split on 2026-12-20

This and the next section are the first version of the bed, before the review fixes. They stay as
history. The final result is in "Re-run after the review fixes, 2026-12-20" at the end.

Test bed: pod mode in claude mode, on the colima VM `workcell-apparmor` (k3s v1.35.0+k3s1, kernel
6.8.0-117, util-linux `setpriv` 2.38.1, srt 0.0.83). The other tools are as in the earlier pod
result. amd64, one machine. The pod is the one in `pod.yaml` as described in "The uid split in pod
mode": it starts as root in the pod user namespace with SETUID and SETGID, and `start.sh` runs
agentgateway as 1001, `workcell serve` as 1002 and the harness (through the engine) as 1000. The
AppArmor profile is the repo file with `setuid setgid` added. Under the unmodified profile the uid
switch fails (found in a scratch pod, see ADR-0022).

Runs: two full `run.sh all` cycles. In both, checks 1, 2, 3, 4, 6 and 7 PASS, check 5 is NOT RUN
(it needs opencode mode), `failures: 0`, exit code 0. Two earlier `check` runs in the same pod gave
the same check 7 result, after one change to item E (below).

| Fact | Observed |
| --- | --- |
| Process list during a run | agentgateway uid and gid 1001. `workcell serve` uid and gid 1002. The harness's srt (`node .../srt --settings <session>/srt-settings.json -- env TMPDIR=...`), socat, sh, bwrap, bash and claude all uid and gid 1000: real, effective, saved and fs ids. 20 processes of the run in one sample |
| Capabilities, agentgateway | CapInh, CapPrm, CapEff, CapAmb 0; CapBnd 0xc0 |
| Capabilities, `serve` | all five sets 0xc0 |
| Capabilities, harness-uid processes | CapInh, CapPrm, CapEff, CapAmb 0 |
| Exception | Two `apply-seccomp` processes (srt's helper) show full CapPrm and CapEff. They sit in a nested user namespace made by bwrap (uid_map `1000 1000 1`, against the pod's `0 <n> 65536`), so those capabilities are over that namespace only, not over the pod |
| Token file | `0:1001`, mode 0440 (through the Secret's `..data` symlink) |
| Staged agentgateway config | `1001:1001`, mode 0600, in a 0700 directory |

Check 7, item by item:

| Item | Result | Evidence |
| --- | --- | --- |
| A, controls | PASS | uid 1001 reads the token, the gateway config and agentgateway's environ. uid 1002 reads and writes the database |
| B, uid 1000 outside srt | PASS | Cannot read the token, the gateway config or its directory listing, agentgateway's environ or the database. Cannot write the database or `state/serve` |
| C, capabilities | PASS | uid 1000 has no capabilities and cannot `setpriv` to 1001, 1002 or 0 |
| D, uid 1000 inside srt | PASS | With the engine's own settings file, the token and the config are unreadable. A `/stage` file is readable, as the control |
| E, the harness of a real run | PASS | All processes of the run uid and gid 1000, no capability over the pod. The `apply-seccomp` exception above. E accepts non-zero capabilities only for a process whose `uid_map` differs from the pod's, and prints it. The first version of E failed on those two processes, which is why E was changed |
| F, cleanup | PASS | During a run the session directory held seven or eight directories owned by uid 1000 that uid 1002 could not have removed (for example modes 2700, 700 and 2755). uid 1002 got "permission denied" listing three of them. After the run the run directory was gone, so the engine's cleanup through the drop works |
| G, forced stop | PASS | `serve` was stopped with SIGTERM during a `slow` run. All 18 uid-1000 processes of the run were gone at the first poll, 1.0 s after the stop began (timed from just before `stop.sh serve` was called). `serve` was then restarted |

What this shows: in the pod, a process of uid 1000 outside srt cannot read the token, the gateway
config, agentgateway's environment or `serve`'s database, and cannot become another uid. Stopping
`serve` leaves no harness process behind. The engine's start, stop and cleanup helpers work
through a real `setpriv` drop with the two capabilities.

## Result of the opencode-mode pod run with the uid split on 2026-12-20

Pod mode, opencode mode, one cycle (`up`, `check`, `down`) on the same VM: opencode v2.6.6, k3s
v1.35.0+k3s1. All seven checks PASS, including check 5 (three chat-completions lines in the
agentgateway log during the run). Summary `failures: 0, not run: 0`, exit code 0.

| Check | Observed |
| --- | --- |
| 1 | A placeholder-only request through the proxy got 200 with a chat reply. Direct to the upstream it got 401 with no key and 401 with the placeholder |
| 4 | opencode wrote `hello.txt`. The run completed with the 8 expected events in order, and took 3.8 s |
| 7 | uids: gateway 1001, serve 1002, harness 1000. 20 harness processes, all uid and gid 1000 with CapPrm, CapEff and CapAmb zero, apart from the two `apply-seccomp` processes in the nested user namespace. `setpriv --reuid` to 1001, 1002 and 0 each failed. 14 entries in the session directory could not have been removed by uid 1002 alone, and the run directory was gone after the run. After `stop.sh serve`, all 18 uid-1000 processes of the run were gone 1.0 s after the stop began |

Limits of this run: one cycle. The agentgateway and srt versions were not printed by that run.

Not verified:

- Container mode with the split: not run at the time of this result. It was run later; see the
  last section.
- That `serve` removes the session directory of a run killed by stopping it (the run's directory
  was left behind and removed by hand).
- Which of the two capabilities alone would suffice.
- Another host, kernel, k3s version, arm64, SELinux. Both modes ran in the pod, on one machine,
  amd64. Container mode was not run.

## Re-run after the review fixes, 2026-12-20

A review of the first version of the uid split found gaps in the engine (a stop that could fail
without a trace, group and mode changes made through a path a harness could swap for a symlink)
and in check 7 (controls missing for some probes, an item that could pass without running, no
look at inherited file descriptors). The engine and the bed were fixed, and the bed was run
again. This section is the result of the final code and scripts. It replaces the two sections
above where they differ.

Test bed: pod mode, the colima VM `workcell-apparmor`, 2026-12-20. A fresh build of the binary
from the working tree for the claude-mode cycle, reused (`WORKCELL_E2E_SKIP_BUILD`) for the
opencode-mode cycle. k3s v1.35.0+k3s1, kernel 6.8.0-117-generic, util-linux `setpriv` 2.38.1, srt
0.0.83, agentgateway 1.8.1, Claude Code 2.1.353, opencode v2.6.6. One cycle per mode, one machine,
amd64.

| Run | Result |
| --- | --- |
| Claude mode | Checks 1, 2, 3, 4, 6 and 7 PASS. Check 5 NOT RUN (opencode only). `failures: 0`, exit code 0 |
| Opencode mode | All seven checks PASS. `failures: 0`, `not run: 0`, exit code 0. Check 4: the hello run completed, with 3 chat-completions lines in agentgateway's log |

Check 7, items A to H:

| Item | Claude mode | Opencode mode |
| --- | --- | --- |
| A to D | PASS | PASS |
| E, a real run | PASS. 19 processes, all uid and gid 1000. Capability holders: two `apply-seccomp` processes with uid_map `1000 1000 1`, accepted. The pod's uid_map is `0 <n> 65536` | PASS. 18 processes, all uid and gid 1000. Two `apply-seccomp` with uid_map `1000 1000 1`, accepted |
| F, cleanup | PASS. 21 entries seen during the run, 8 not removable by uid 1002 alone. The run directory was gone afterwards | PASS. 29 entries, 14 not removable by uid 1002 alone. The directory was gone |
| G, forced stop | PASS. 18 processes watched. The last uid-1000 process was gone 1.0 s after the stop began. `serve` was restarted and answered | PASS. 18 processes. Gone 1.0 s after the stop began |
| H, inherited fds | PASS. 27 fd targets over 6 samples. None at the database, the logs or `state/` | PASS. 25 fd targets over 6 samples. None at the database, the logs or `state/` |

The time in G is measured from just before `stop.sh serve` is called, so it includes that call.

Process and file evidence, from the claude-mode pod:

| Fact | Observed |
| --- | --- |
| agentgateway | uid and gid 1001. CapInh, CapPrm, CapEff and CapAmb 0, CapBnd 0xc0 |
| `workcell serve` | uid and gid 1002. All five capability sets 0xc0 |
| Token file | `0:1001`, mode 440 |
| Staged gateway config | `1001:1001`, mode 600, in a directory `1001:1001`, mode 700 |
| agentgateway log | `1001:1003`, mode 640, in a directory `1001:1003`, mode 750 |
| `serve` log | `1002:1002`, mode 600 |
| `serve` database directory | `1002:1002`, mode 700 |
| Sessions root | `1002:1002`, mode 711 |

Note, 2026-12-23: the bed now makes the sessions root `1002:1000`, mode 0751. See "The uid split in
pod mode".

Other runs the same day:

- Before the final run, check 7 passed 3 of 3 runs with the final scripts in claude mode. A
  negative test pointed item G at a run that had already finished (`WCE2E_C7_G_WORKFLOW=hello`
  with a long `WCE2E_C7_G_WAIT_MS`). It printed G NOT RUN and the check exited 3, as the verdict
  rules require.
- Unit tests: the Linux engine library suite passed, 188 passed and 0 failed, in each of three
  runs.

Not reproduced by any test: the `HarnessStuck` error itself, and the `ForeignOwner` refusal on a
real foreign-owned entry (see Limits).

Not verified:

- Container mode with the split: not run at the time of this result. It was run later; see the
  next section.
- That `serve` removes the session directory of a run killed by stopping it (check 7 removes it
  by hand).
- Another host, kernel, k3s version, arm64, SELinux. One cycle per mode, one machine, amd64.

## Result of the container run with the uid split on 2026-12-20

Test bed: one plain Docker host of the kind under "Prerequisites, container mode": Debian 13,
kernel 6.12.118, rootful Docker 29.9.2 with buildx v0.38.1, AppArmor enabled, no user namespace
for the container. The image was built from `Dockerfile.container`: Debian 12 base, srt 0.0.83,
agentgateway 1.8.1, Claude Code 2.1.353, opencode 2.6.6, bubblewrap 0.8.0, util-linux 2.38.1 and
Node 22. The token was a real subscription token, used in place. The source was the working tree
of this change before it was committed. One attempt: `up`, `probe`, `check`, `purge`. No script
fixes were needed.

Note, 2026-12-23: this run and the second run below used bubblewrap 0.8.0, which has a known
sandbox escape (CVE-2026-87766). See
[ADR-0035](../../docs/adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md).

Probe, the same answers as the earlier single-uid container run:

| Question | Answer |
| --- | --- |
| (a) Does bubblewrap get a user namespace of its own? | Yes, with Docker's masked paths and with `systempaths=unconfined` |
| (b) Can bubblewrap mount a fresh `/proc`? | No with masked paths. Yes with `systempaths=unconfined`. srt ran only with it. The container's `uid_map` is the identity map `0 0 4294967295` |

Checks: 1, 2, 3, 4 and 6 PASS. Check 5 NOT RUN (always, in container mode). Check 7 FAIL, on
item E only. Failures: 1. Exit code 1.

Check 7, per item:

| Item | Result |
| --- | --- |
| A, B, C | PASS. uid 1000 has all capability sets at zero. The uid and group switches to 1001, 1002 and 0 all fail |
| D | PASS |
| E | FAIL. All harness-run processes were uid and gid 1000. One `bwrap` process held full CapPrm and CapEff with uid_map `0 1000 1`. The rule at the time accepted only the exact map `1000 1000 1`, which the two `apply-seccomp` helpers had |
| F | PASS. 21 entries seen, 8 not removable by uid 1002 alone. The run directory was gone afterwards |
| G | PASS. 18 uid-1000 processes were gone 1.0 s after the stop began |
| H | PASS. 27 fd targets, none at `serve`'s database, logs, state or listening socket |

Why this was the rule's fault, and what changed. `0 1000 1` is bwrap's intermediate user
namespace. It maps its uid 0 to the harness uid and nothing else. Read from outside, a namespace
that owns only the harness uid shows a single-line map whose second field is the harness uid and
whose length is 1. The first field is only the name inside. A process there cannot act as any
other uid of the container or pod. Item E in `in-pod/c7_watch.js` now accepts non-zero
capabilities if and only if both `uid_map` and `gid_map` are such a single line. Everything else
is still a FAIL (see "The eight checks").

The first container run is recorded as it happened: check 7 FAIL on item E. The corrected rule was
then run in container mode (see "Second run" below) and in the pod twice (claude mode), and checks 1, 2, 3, 4, 6 and 7 passed both
times. In both pod runs the only capability holders were the two `apply-seccomp` helpers, with
uid_map and gid_map `1000 1000 1`. No `0 1000 1` process was sampled in the pod, so the pod runs
do not exercise the new acceptance either. The script's self-test hook prints a decision table for
the rule: it accepts `1000 1000 1` and `0 1000 1`, and rejects the identity map, `0 1000 2`,
`0 1001 1`, a two-line map and an empty map.

Container evidence:

| Fact | Observed |
| --- | --- |
| Container flags | User `0:0`, CapAdd SETGID and SETUID, CapDrop ALL, `no-new-privileges`, AppArmor `workcell-srt`, the seccomp profile, `--init`. Not privileged. No user-namespace mode |
| agentgateway | uid and gid 1001, supplementary group 1003. All capability sets 0, CapBnd 0xc0 |
| `workcell serve` | uid and gid 1002, supplementary group 1000. CapInh, CapPrm, CapEff, CapAmb and CapBnd 0xc0 |
| Token copy | `1001:1001`, mode 0400 |
| Staged gateway config | `1001:1001`, mode 0600, in a 0700 directory |
| agentgateway log | `1001:1003`, mode 0640, in a 0750 directory |
| `serve` database directory | `1002:1002`, mode 0700 |
| Sessions root | `1002:1002`, mode 0711 |
| `/work` | `0:0`, mode 1777. The other tmpfs roots are `0:0`, mode 0755 |

Note, 2026-12-23: the bed now makes the sessions root `1002:1000`, mode 0751. See "The uid split in
pod mode".

Hosts reached. At run time: only the model API host, on port 443. At build time: the image
registry, the Debian package mirror, release downloads and the npm registry. The crate registry
is presumed for the cargo build; it was not seen in the log.

Cleanup, verified by direct commands after `purge`: no container and no image from the run
remained. The AppArmor profile was unloaded and the profile count was back to its starting value.
The run's 27 build-cache records were removed (27 of 27), and only a record that existed before
the run was left. The work directory was gone.

Limits of the first run: one run, one host, one kernel, amd64, claude mode only (check 5 never
runs in container mode). The host-root start with two capabilities was observed working. It
remains the accepted risk of this mode, because the container has no user namespace (ADR-0022).

### Second run, same day, with the corrected item E rule

Test bed: the same Docker host and the same image versions as the first run. A real token was
used in place. The source was the working tree of this change before it was committed. One
attempt: `up`, `check` twice in the same container, `purge`. All exit 0. No script fixes were
needed.

Both `check` runs: checks 1, 2, 3, 4, 6 and 7 PASS. Check 5 NOT RUN (always, in container mode).
Failures: 0. Exit code 0.

Check 7, per item:

| Item | Run 1 | Run 2 |
| --- | --- | --- |
| A to D | PASS | PASS |
| E | PASS. 20 processes of the run, all uid and gid 1000. Two capability holders, both `apply-seccomp`, uid_map and gid_map `1000 1000 1`, accepted (the reader's own uid_map is the identity map `0 0 4294967295`). The other 18 processes (node, socat, sh, bwrap, bash, claude) had all capability sets zero | PASS. 20 processes, the same two `apply-seccomp` holders with the same maps, accepted |
| F | PASS. 21 entries seen, 8 not removable by uid 1002 alone. The run directory was gone | PASS. 20 entries, 7 not removable by uid 1002 alone |
| G | PASS. 18 uid-1000 processes gone 1.0 s after the stop began | PASS. 18 processes gone 1.0 s after the stop began |
| H | PASS. 27 fd targets over 7 samples, none at `serve`'s database, logs, state or listening socket | PASS. 27 fd targets over 6 samples, same result |

What this does not show. In neither run was a capability-holding process with the map `0 1000 1`
sampled. The `bwrap` process that failed item E in the first container run is short-lived and
was not caught again. Container mode now has a fully passing run with the corrected rule. The
specific case the rule was corrected for (`0 1000 1`) has been accepted only by the rule's
decision table (the self-test hook), not observed and accepted in a live run, in the pod or in the
container. The first run's FAIL stays recorded as it happened.

Cleanup after `purge`, verified by direct commands: no container and no image from the run
remained. The AppArmor profile was unloaded and the profile count was back to its starting value.
The run's 27 build-cache records were removed, and only a record that existed before the run was
left. The work directory was gone. Run-time egress: the model API host only.

Limits: two runs on one host, one kernel, amd64, claude mode only.

## Result of serve starts agentgateway, 2026-12-20

Note, 2026-12-23: in the check 6 results of this section, "`SESSION_KEY` is not in `serve`'s
environ" was not evidence. That part passed without reading anything (see "The eight checks").

Test bed: pod mode, claude and opencode, one cycle each, run as up / evidence / check / down. The
run used the uncommitted working tree before the review fixes. k3s v1.35.0+k3s1, kernel
6.8.0-117-generic, agentgateway 1.8.1, srt 0.0.83, Claude Code 2.1.353, opencode v2.6.6, util-linux
`setpriv` 2.38.1, amd64, one machine.

| Run | Result |
| --- | --- |
| Claude mode | Checks 1, 2, 3, 4, 6 and 7 PASS. Check 5 NOT RUN (opencode only). `failures: 0`, exit code 0 |
| Opencode mode | All seven checks PASS, exit code 0. Check 5: 3 chat-completions lines in `serve`'s log |

Check 6, all parts PASS in both modes: `/stage` read-only; the gateway is `serve`'s direct child;
`SESSION_KEY` is set in the gateway's environ and not in `serve`'s; no `config.session.key` file;
the key is in no state file; part g, `serve` with `proxy_host` `nonexistent.invalid` exited 1 with
"cannot resolve the model proxy host nonexistent.invalid:4000" and started no new gateway.

Check 7, claude mode / opencode mode:

| Item | Claude mode | Opencode mode |
| --- | --- | --- |
| E | 20 processes, all uid and gid 1000; only two `apply-seccomp` holders, uid_map `1000 1000 1` | 18 processes, same |
| F | 21 entries, 8 not removable by 1002 | 29 entries, 14 |
| G | 18 processes gone 1.0 s after the stop began | 18 processes, 1.0 s |
| H | 27 fd targets over 6 samples | 25 over 7 samples |

Evidence:

- The agentgateway pid is a direct child of `serve`, uid and gid 1001, no supplementary groups.
  CapInh, CapPrm, CapEff and CapAmb 0, CapBnd 0xc0.
- Its command line is `/var/lib/wce2e/state/bin/agentgateway -f /stage/gen/agentgateway/config.yaml`.
  Its environ holds only `SESSION_KEY` (64 characters).
- 10 of the 11 first-start lines in `serve`'s log were prefixed `agentgateway: ` before
  `listening on`.
- `/etc/hosts` maps `model-proxy.workcell.internal` only to 127.0.0.1.
- `start.sh restart` to `serve` answering took 1.03 s, including the gateway ready wait.
  `stop.sh serve` until both processes were gone took 1.02 s.
- In claude mode the pod's egress took 102 s to come up after the VM boot (known, see "Pod egress
  after a VM start").

### Run 2, after the review fixes (launch with `--pdeathsig=TERM` on the drop `setpriv`)

| Run | Result |
| --- | --- |
| Claude mode | Checks 1, 2, 3, 4, 6 and 7 PASS (check 6 ran twice, both passed). Check 5 NOT RUN. Exit code 0 |
| Opencode mode | All seven checks PASS, exit code 0. Check 5: 3 chat-completions lines |

Check 6 part g printed "cannot resolve the model proxy host" and started no new gateway. G took
1.0 s in both modes. The `serve` log held no 64-character hex string.

Extra check, SIGKILL of `serve` (sent as uid 1002, because the pod's root has no CAP_KILL): the
gateway survived for more than 5 s and `127.0.0.1:15021` still answered 200. The restart took
1.04 s.

### Run 3, chained second `setpriv --pdeathsig=TERM` after the drop

| Item | Result |
| --- | --- |
| Claude mode | PASS, on the first check and on a rerun after kill 1 |
| Opencode mode | All seven checks PASS, exit code 0 |
| E | 19 / 20 / 18 processes |
| F | 21 / 20 / 29 entries |
| G | 1.0 s |
| H | 27 / 27 / 26 fd targets |
| 3 SIGKILLs of `serve` | The gateway survived each. Restarts took 1.15 / 1.04 / 1.04 s, with fresh pids and a fresh key each time |

Finding: the parent-death signal does not work here. It was lost with `--pdeathsig` on the drop
`setpriv` and with a chained second `setpriv`. With a root parent, diagnostics showed that the
signal is lost whenever a uid change is in the exec chain, and works without one. The mechanism is
not confirmed. The project owner decided on 2026-12-21 to accept this and document it
([ADR-0023](../../docs/adr/0023-serve-starts-and-supervises-agentgateway.md), point 10). The
final code uses a single `setpriv` and no `--pdeathsig`. A SIGKILL of `serve` leaves the gateway
running and holding ports 4000 and 15021, and the next `serve` start refuses because 15021
answers.

A final run with the final code is recorded below.

### Final run

Pod mode, 2026-12-21, on the final code: a single `setpriv` drop and no `--pdeathsig`. Colima VM,
k3s v1.35.0+k3s1, kernel 6.8.0-117-generic (re-checked), agentgateway 1.8.1, srt 0.0.83, Claude
Code 2.1.353, opencode v2.6.6, util-linux setpriv 2.38.1, amd64, one machine, one cycle per mode.

| Check | Result |
| --- | --- |
| Claude mode | checks 1, 2, 3, 4, 6, 7 PASS; check 5 NOT RUN; failures 0; exit 0 |
| opencode mode | all seven checks PASS (check 5: 3 chat-completions lines); failures 0; exit 0 |
| Check 6 (claude) | all parts PASS: gateway pid 50 is a child of `serve` pid 41, uid 1001; `SESSION_KEY` absent from `serve`'s environ; no `config.session.key`; key in no state file; part g exit 1 with no gateway started |
| E (processes) | 20 (claude), 18 (opencode), all uid and gid 1000; capability holders only the two `apply-seccomp` helpers, in one-line namespaces |
| F (entries) | 21 (claude), 8 not removable by uid 1002 alone, directory gone after the run; 29 (opencode), 14 |
| G (gateway stop) | 18 uid-1000 processes gone 1.1 s after the stop began (claude), 1.2 s (opencode); restart worked |
| H (file descriptors) | 28 fd targets over 8 samples (claude), 25 over 6 (opencode); none sensitive |

Evidence: agentgateway is `serve`'s direct child. Its command line is
`/var/lib/wce2e/state/bin/agentgateway -f /stage/gen/agentgateway/config.yaml`, with no `setpriv`.
CapInh, CapPrm, CapEff and CapAmb are 0, CapBnd is 0xc0, and there are no supplementary groups.
Its environ holds only `SESSION_KEY` (64 characters). `/etc/hosts` maps
`model-proxy.workcell.internal` only to 127.0.0.1. `serve`'s log has 10 to 11 `agentgateway: `
lines and no 64-hex string. No `config.session.key` exists anywhere.

In this run the claude-mode `down` failed because the VM had been stopped first, which had already
removed the pod. The opencode cycle built a fresh pod and its `down` ran normally.

## Result of the container run with the API token on 2026-12-23

Test bed: a Debian 13 host with Docker 29 (29.10) and AppArmor, kernel 6.12. The image was built
from `Dockerfile.container` and got bubblewrap 0.12.0. The model token was a placeholder. One
attempt, container mode: `up`, `probe`, `check`, `down`.

| Part | Result |
| --- | --- |
| Start | PASS. The readiness loop in `in-pod/start.sh` got 200 from an authenticated `GET /v1/runs` once `serve` and the gateway were up |
| Check 6 | PASS, all parts. The second `serve` on port 18080 exited 1 for its intended reason, with nothing listening |
| Check 7, A, B, C | PASS, with the API token assertions. Uid 1002 reads the token file and the header file. Uids 1000 and 1001 cannot read either. `GET /v1/runs` as uid 1000 outside srt without a credential got 401; with the header as uid 1002 it got 200 |
| Checks 2 and 3 | FAIL, srt did not start (see below) |
| Check 7, D (control), E, F, H | FAIL, same cause |
| Check 7, G | NOT RUN. No harness ran |
| Checks 1 and 4 | NOT RUN. No model token was placed |
| Check 5 | NOT RUN (always, in container mode) |

Also observed: the engine's `srt-settings.json` for a run listed the API token file in
`filesystem.denyRead`, next to the configured gateway secret path. The `serve` log held no
`Authorization` text and no token.

Why srt did not start: AppArmor denied bubblewrap's mount of `/proc` under the `workcell-srt`
profile (`bwrap: mounting proc: Permission denied`), so every harness exited at start. The denied
operation was a `mount` of `/proc/` from `/oldroot/proc/`, flags `rw, rbind`. The API token change
touches neither the AppArmor profile nor the Dockerfile.

The earlier passing runs recorded here used bubblewrap 0.8.0. The image installs bubblewrap from
apt without a version and now gets `0.12.0-1~deb12u1`. That is a Debian LTS security update,
[DLA-4998-1](https://lists.debian.org/debian-lts-announce/2026/12/msg00041.html) of 2026-12-21. It
fixes [CVE-2026-87766](https://security-tracker.debian.org/tracker/CVE-2026-87766): during sandbox
setup, creating files or directories could follow a symlink onto the host and write outside the
sandbox. The older bookworm version, 0.8.0-2+deb12u1, is listed as vulnerable. So going back to
0.8.0 is not a fix.

Upstream bubblewrap 0.12.0 added a setup step,
[Mount /proc during setup](https://github.com/containers/bubblewrap/commit/01e94325d2e692ea298818854ecea923a8603071).
It recursively bind-mounts the old root's `/proc` before the sandbox's own fresh proc mount. That
matches the denied operation. It is an inference, not tested, that the profile denies this added
mount and that nothing else is missing. The likely fix is a profile rule for it, which changes the
sandbox boundary and needs an ADR. The bed has not been rerun with a changed profile or with
0.8.0.

Not verified:

- That real srt enforces the deny-list entry for the token file. Nothing ran inside a sandbox.
- How srt treats a symlinked or glob-like denied path.
- A real agent run started through the API with authentication, end to end.
- That the settings `mksettings.js` reproduces match the live ones. No run had a session directory
  to compare with.
- `start.sh restart` rewriting the token files.
- Pod mode (`run.sh`). It was not run with the token changes.

Note, 2026-12-23: the check 6 part about `serve`'s environment was not evidence in this run (see
"The eight checks"). The profile rule and the reruns, in both modes, are recorded in the next
section.

## Result of the runs with bubblewrap 0.12.0 on 2026-12-23

Both modes ran with the exact-form `options=(rw, rbind)` bind rules in the AppArmor profile. Image:
bubblewrap 0.12.0 (package `0.12.0-1~deb12u1`), srt 0.0.83. One run per configuration. The profile
rules and the sessions root mode are decided in
[ADR-0035](../../docs/adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md). There were
two rounds: one before the rebase onto the command step change, without check 8, and one on the
rebased tree, with it.

### Before the rebase onto the command step change

- Container mode: a Debian 13 Docker host (kernel 6.12, Docker 29.10.2, AppArmor on), real Claude
  Code with a real subscription token. The profile was loaded under a test name
  (`WORKCELL_E2E_AA_NAME`).
- Pod mode: a local k3s VM (k3s v1.35.0, containerd v2.3.1, kernel 6.8), in claude mode and in
  opencode mode (opencode v2.6.6, a self-hosted OpenAI-compatible model server). The pod image was
  built from the cache of an earlier build the same day, not from a fresh apt install.

| Run | Result |
| --- | --- |
| Container mode | Checks 1, 2, 3, 4, 6 and 7 (items A to H) PASS. Check 5 NOT RUN (no opencode mode). Exit code 0 |
| Pod mode, claude | Checks 1, 2, 3, 4, 6 and 7 PASS. Check 5 NOT RUN (runs in opencode mode only) |
| Pod mode, opencode | Checks 1 to 7 all PASS |

Check 7 item B in container mode: the sessions root is `1002:1000 0751`. Uid 1001 cannot list it,
uids 1000 and 1002 can.

The kernel log in container mode had only the capability refusals that the profile makes on
purpose (`dac_override`, `sys_ptrace`): no mount, pivot or seccomp line. The AppArmor log in the
k3s VM had capability refusals only, and no mount denial.

Probe answers in container mode, unchanged from the earlier record: bubblewrap gets a user
namespace of its own with and without `systempaths=unconfined`. A fresh `/proc`, and so srt, needs
`systempaths=unconfined`.

Controls, each a separate container-mode run with a deliberate break in a copy:

| Break | Result |
| --- | --- |
| The new profile rule removed | Checks 2, 3, 4 and 7 FAIL with `bwrap: mounting proc: Permission denied` |
| The sessions root back at its old mode, without group read | Checks 2, 3 and 4 FAIL with `Can't mkdir parents` |
| The sessions root removed from `deny_read`, mode 0751 kept | The harnesses start. The planted sibling run is listed and its file is readable inside srt. Check 2 FAIL |
| A fake `SESSION_KEY` in `serve`'s environment | Check 6 FAIL |
| The canary entry removed from `deny_read` | Check 2 FAIL (the canary is then readable inside srt) |
| A fake `config.session.key` file | Check 6 FAIL |
| An unlisted version in `measured-versions`, before `up` | `up` refused after the image build |
| An unlisted version in `measured-versions`, while the bed is up | `check` refuses with exit 1 and runs no check (also measured in pod mode) |

### On the rebased tree

The same two beds, with check 8 (command steps) in the run.

- Container mode: a Debian 13 Docker host (kernel 6.12, Docker 29.10.2), real Claude Code.
- Pod mode: a local k3s VM (k3s v1.35.0, containerd v2.3.1, kernel 6.8). The image was rebuilt with
  a real apt install; the build log shows bubblewrap `0.12.0-1~deb12u1`.

| Run | Result |
| --- | --- |
| Container mode | Checks 1, 2, 3, 4, 6, 7 (items A to H) and 8 (items A to I) PASS. Check 5 NOT RUN (no opencode mode). Exit code 0 |
| Pod mode, claude | Checks 1, 2, 3, 4, 6 and 7 PASS. Check 5 NOT RUN (opencode mode only). Check 8 NOT RUN. Exit code 3 (no failure) |
| Pod mode, opencode | Checks 1 to 7 PASS. Check 8 NOT RUN. Exit code 3 (no failure) |

- This was the first run of check 8 with bubblewrap 0.12.0 and the changed profile. The command
  step's sandbox needed no
  mount beyond what the profile allows. The kernel log in container mode had no mount denial and no
  seccomp line, only the capability refusals the profile makes on purpose (`dac_override`,
  `sys_ptrace`).
- Control, container mode: with the new `/oldroot/proc/ -> /proc/` rule removed, check 8 FAILS (11
  assertions failed; first error `bwrap: mounting proc: Permission denied`). Checks 2, 3, 4 and 7
  FAIL too.
- Why check 8 was NOT RUN in pod mode: item E has a control outside the sandbox that must reach
  `https://example.com`. That host could not be reached from the test network, while another
  public host resolved and answered. Every assertion of check 8 passed in both pod
  modes, including item E's in-sandbox part and its loopback-port part, with no `bwrap:` error and
  no mount denial. By the check's own rule a failed control means the matching item proves nothing,
  so the check is NOT RUN. Check 8 has passed with 0.12.0 in container mode only.

### Not run

- Check 8 in pod mode (the control host was unreachable from that network).
- arm64 and SELinux hosts.
- A reproduction of CVE-2026-87766.
- A deliberate break of check 7 item G.
- `shellcheck` on the changed scripts.
