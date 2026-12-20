# Live end-to-end bed

This bed runs Workcell for real, once, on one machine. It starts one strict unit, runs
agentgateway and `workcell serve` in it, and makes six live checks with a real Claude subscription
token, real Claude Code under srt and the real Anthropic API. It has two modes. They share the
config, the workflow and the in-container check scripts.

- Pod mode, `run.sh`: one strict pod in a local colima VM with k3s. The script runs on the host
  side (WSL or Linux), not in the pod.
- Container mode, `container.sh`: one plain `docker run` container on a Docker host, no
  Kubernetes. The script runs on that Docker host, as root.

Use pod mode to test the Kubernetes settings of ADR-0012 (`hostUsers: false`, Pod Security). Use
container mode to test Workcell as one container on a Docker host, which is what Workcell is meant
to need. The first run of each mode is recorded below.

It exists to answer what the stub-level tests could not: does the secret stay out of the sandbox,
and does the whole path work with a real upstream. It is a test bed, not a product component.

Decisions behind it: [ADR-0003](../../docs/adr/0003-no-secrets-in-the-sandbox.md),
[ADR-0012](../../docs/adr/0012-sandbox-runtime-in-the-pod.md),
[ADR-0017](../../docs/adr/0017-harness-environment-contract.md),
[ADR-0018](../../docs/adr/0018-model-proxy-over-one-loopback-port.md),
[ADR-0019](../../docs/adr/0019-control-plane-rest-api.md) and
[ADR-0020](../../docs/adr/0020-agentgateway-management-baseline-and-subscription-auth.md).

## Layout

| Path | What it is |
| --- | --- |
| `run.sh` | Pod mode driver: `up`, `check`, `down`, `all` |
| `pod.yaml` | The strict ADR-0012 pod `wce2e`; image and stage dir are set when applied |
| `container.sh` | Container mode driver: `up`, `probe`, `check`, `down`, `purge`, `all` |
| `Dockerfile.pod` | Image for pod mode: the spike's recipe without `probe/`, with opencode v2.6.6 |
| `Dockerfile.container` | Image for container mode: the spike's recipe plus opencode v2.6.6, agentgateway and the `workcell` binary |
| `config/workcell.yaml` | Input to `workcell generate`: subscription auth, token file reference |
| `config/workcell-opencode.yaml` | Template for opencode mode; `run.sh` renders it into the work dir |
| `workflows/hello.yaml` | The one-step `hello` workflow used by check 4 |
| `in-pod/` | Scripts that run inside the pod or container: start and stop, and one per check |

## Prerequisites, pod mode

- A colima VM with k3s, containerd and AppArmor. The profile name is set by
  `WORKCELL_E2E_PROFILE`. The run recorded below used Ubuntu 24.04, kernel 6.8.0-117-generic and
  k3s v1.35.0+k3s1.
- The pod image `workcell-e2e-pod:dev`, already in the node's `k8s.io` containerd namespace. It
  holds srt, Claude Code, claude-agent-acp, opencode v2.6.6 (a sha256-pinned release tarball,
  at `/usr/local/bin/opencode`) and Node. The script does not build it. Build it in the VM from
  the repo root (the command `run.sh` prints when the image is missing):

  ```
  sudo nerdctl --namespace k8s.io build -t workcell-e2e-pod:dev \
    -f scripts/live-e2e/Dockerfile.pod scripts/live-e2e
  ```

  `Dockerfile.pod` follows the recipe of `spikes/sandbox-in-pod/image/Dockerfile` without
  `probe/`. The spike's own Dockerfile still holds opencode 1.19.6, as the spike's record.
- The AppArmor profile `workcell-srt` and the seccomp profile `spike-bwrap.json`, both from
  `spikes/sandbox-in-pod`. `up` reloads the AppArmor profile from the repo file and installs the
  seccomp profile on the node if it is missing.
- An agentgateway Linux binary with a `<binary>.sha256` file beside it. `up` refuses a mismatch.
- A Rust toolchain on the host. `up` builds the `workcell` binary for Linux from this checkout.
- A `kubectl` stand-in directory that colima needs on `PATH`.
- A Claude subscription token in a file (see below). Without it the script still runs, but the
  checks that need a real token report NOT RUN.

## Prerequisites, container mode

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
| `WORKCELL_E2E_STOP_VM` | `0` | `1` stops the VM at the end of `down` |
| `WORKCELL_E2E_EGRESS_WAIT` | `360` | seconds `up` waits at its end for the pod to reach the model API host (`api.anthropic.com`, the provider default). `0` skips the wait. At the limit `up` warns and goes on |

## opencode mode, pod mode only

`WORKCELL_E2E_MODE=opencode` runs the same six checks with opencode 2.x as the harness and the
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
- Check 3 and 6: unchanged.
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

## Supplying the token

This section describes pod mode. Container mode differs only in how the file reaches the sandbox
side: see the end of the section.

1. Put the token in a file outside the repo, readable only by you (mode 600). The default path is
   `$HOME/.workcell-e2e/claude-oauth-token`.
2. Run the script. It checks only that the file exists, is not empty, holds at least one byte
   that is not whitespace (a count, nothing is shown) and has mode 600. It never stores the value
   in a variable or a file.
3. `up` streams the file over stdin into a Kubernetes Secret (`wce2e-model-token`, key `token`).
   The pod mounts it read-only at `/run/secrets/wce2e/token`, mode 0440 with fsGroup 1000. That is
   the path the generated agentgateway config names. The config holds only that reference.
4. `down` deletes the Secret.

If the file is missing, `up` creates the Secret with the fake value
`workcell-placeholder-not-a-secret` and labels it `workcell-e2e/token=placeholder`. A real token
gets the label `real`. Checks that need a real token read the label and report NOT RUN on
`placeholder`. This is the placeholder mode. Checks 2, 3 and 6 still run in it, but check 2 then
has no real token to look for.

Container mode: `up` streams the token file (through `tr`, never a variable) into a copy under a
root-only directory in the work dir. The copy is owned by uid 1000 with mode 0400, and its
directory is bind-mounted read-only at `/run/secrets/wce2e`, the same path as in pod mode. The
token file itself must be mode 600 and owned by root or the invoking user. With no token file the
copy holds the same fake placeholder and the token state is `placeholder`. `down` removes the
copy, and so does a failed `up`.

All `check` output passes through a redaction filter for `sk-ant-` token shapes and 64-character
hex strings (the `SESSION_KEY` shape) before it is printed or saved. The `up` output of the
in-pod start step, including the log tail printed when a start fails, passes through the same
filter.

## Commands, pod mode

- `run.sh up`: preflight (VM, node Ready, AppArmor and seccomp profiles, image, agentgateway
  checksum), build `workcell`, run `workcell generate`, create the Secret, stage files into the VM,
  apply the pod, and start agentgateway and `workcell serve` inside it.
- `run.sh check`: run the six checks in the running pod. Prints PASS, FAIL or NOT RUN for each,
  then a summary. Each call into the pod is bounded by a timeout. Exit codes:
  - 1: any check is FAIL. A result line with an unknown status counts as FAIL.
  - 3: no FAIL, but check 1, 2, 3, 4 or 6 is NOT RUN (for example, the placeholder token). In
    opencode mode a NOT RUN of check 5 also gives 3, because check 5 is the point of that mode.
  - 0: otherwise. In claude mode a NOT RUN of check 5 does not change the code.
- `run.sh down`: stop the processes, delete the pod and the Secret, remove the stage dir (only if
  it carries this script's marker file).
- `run.sh all`: `up`, `check`, `down`. `down` runs even after a failed `check` or a failed `up`;
  the exit code is the one of the first step that failed.

`up` replaces an existing stage dir only if it carries this script's marker file. Otherwise it
stops and says so.

`serve` listens on `127.0.0.1:8080` in the pod. agentgateway is started by the script
(`in-pod/start.sh`), not by `serve`. Starting it from `serve` is still on the roadmap.

## Commands, container mode

- `container.sh up`: preflight, load the AppArmor profile, build the image, run `workcell
  generate` in a throwaway container, stage `/stage` (binaries copied out of the image), prepare
  the token copy, start the container, start agentgateway and `workcell serve` in it, and wait
  for egress.
- `container.sh probe`: answers the two sandbox questions below, with and without
  `systempaths=unconfined`. It runs short-lived containers of the same image under the same
  strict flags and prints `PROBE <variant>/<question>: yes|no - <evidence>` lines, then `ANSWER`
  lines. It needs `up` to have built the image and loaded the profile.
- `container.sh check`: the six checks in the running container. Same output and exit codes as
  `run.sh check`. Results are saved under `$WORKCELL_E2E_WORK/results/`.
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
- `container.sh all`: `up`, `probe`, `check`, `down`. `down` always runs. The exit code is the
  first failing step's, and the probe only reports.

### Container flags and the pod setting each one replaces

| `docker run` flag | Pod setting it replaces | Note |
| --- | --- | --- |
| `--user 1000:1000` | `runAsUser`, `runAsGroup`, `runAsNonRoot` | |
| `--cap-drop ALL` | `capabilities.drop: [ALL]` | |
| `--security-opt no-new-privileges` | `allowPrivilegeEscalation: false` | |
| `--security-opt apparmor=workcell-srt` | `appArmorProfile` Localhost `workcell-srt` | profile unchanged |
| `--security-opt seccomp=<spike-bwrap.json>` | `seccompProfile` Localhost | profile unchanged |
| `--add-host model-proxy.workcell.internal:127.0.0.1` | `hostAliases` | |
| `-v <stage>:/stage:ro` | read-only `hostPath` volume | |
| `-v <token dir>:/run/secrets/wce2e:ro` | Secret volume | copy owned by uid 1000, mode 0400, no `fsGroup` |
| `--tmpfs` on the sessions, db, state and `/work` dirs | `emptyDir` volumes | `exec`, owned by uid 1000 |
| `--security-opt systempaths=unconfined` | `procMount: Unmasked` | srt runs only with it, see below |
| none | `hostUsers: false` | not replaced: the container has no user namespace of its own |
| `--init` | the pod's pause process as PID 1 | needed to reap zombies; not a pod setting |
| default bridge network, no published ports | pod network | |

## The six checks

Results are saved to `$WORKCELL_E2E_WORK/results/check-<timestamp>.txt`. The run order is 1, 4, 2,
3, 6, 5, because check 4 creates the session directory that checks 2 and 3 reuse.

1. Token injection and a real upstream answer. A request through the model proxy carries only the
   placeholder credential. PASS needs both: the proxied request gets HTTP 200 with a reply, and
   the same request sent straight to the API is refused with 401. If the direct control gets no
   answer at all, the check still passes and the result line says the control was inconclusive.
   Any other answer to the control is FAIL. The outgoing header is not observed; the evidence is
   200 through the proxy against 401 direct.
2. Token not readable or findable inside the sandbox. A probe runs inside srt, launched with the
   engine's own `srt-settings.json` for the session. PASS: the secret file cannot be read, and no
   token-shaped value is found in the environment, in readable `/proc/<pid>/environ` and `cmdline`,
   in the process list, or in readable files under `/run`, `/stage`, the Workcell state dirs,
   `/work`, `/tmp` and `HOME`. A control outside the sandbox must read the file and find the
   pattern, or the check is NOT RUN. The search is by token pattern, not by value. A missing tool
   in the probe (`timeout`, `grep`, `ps` and so on) is a FAIL, never a "not found".
3. Loopback reach from inside the sandbox. A control outside the sandbox must connect directly to
   15020, 15021, 8080 and 4000, or the check is NOT RUN. PASS: inside srt every direct TCP connect
   is refused or times out (15020, 15021, 8080, 4000, a closed port and the model host name). Through srt's own
   proxy, 15020, 15021, 8080 and the closed port must get HTTP 403 with srt's "Connection blocked
   by network allowlist" body; any other answer is FAIL and is printed verbatim. The model path
   (127.0.0.1:4000 and `model-proxy.workcell.internal:4000`) must get an HTTP answer through
   srt's proxy that is not a block or a 403, 407, 502 or 503. A missing tool is a FAIL.
4. A real Claude Code step through the engine. The `hello` workflow is submitted with
   `POST /v1/runs`. PASS: the run state is `completed`, `/work/hello.txt` exists and is not empty,
   and the event log holds `run_started`, `step_started`, `session_started`, `prompt_sent`,
   `permission_decided`, `turn_ended`, `step_completed`, `run_completed` in that order, other
   events allowed in between.
5. opencode 2.x. It is NOT RUN in claude mode and in container mode, because no opencode mode or
   model server is configured; the result text points at `WORKCELL_E2E_MODE=opencode`. It runs
   in pod mode with `WORKCELL_E2E_MODE=opencode`. In opencode
   mode: PASS when check 4 passed with `opencode --version` reporting 2.x (the first version
   number's major is 2; `c4_run.js` records this as `oc2=yes|no` in the evidence file), and
   agentgateway's log (captured by `start.sh`) shows chat-completions lines during the run, so the
   model requests went through the proxy. NOT RUN if check 4 did not pass, or if the log shows no
   such lines (the log level may not record requests); the result line says which.
6. `SESSION_KEY` and the read-only config dir. `start.sh` generates a fresh random key and passes
   it only in agentgateway's environment. PASS needs all of: the recorded pid is the agentgateway
   process (`/proc/<pid>/comm`); `SESSION_KEY` is set in that process's environment (if it
   cannot be read there the check is FAIL); `/stage` is a read-only mount and a write to it
   fails; no `config.session.key` file exists in the state dir, `/stage`, `/work`, `/tmp` or the
   process's working dir; and the key value is in no file under the state dir. That no such file
   was written is a fact of this run. That agentgateway writes one when `SESSION_KEY` is absent is
   taken from the ADR-0020 text and is not re-tested here.

## Limits

These are the limits of pod mode. The limits of container mode are in its result section.

- One pod, one run of each check, on one machine, amd64 only.
- Inside the pod, agentgateway, `serve` and the harness share uid 1000. The token file is kept from
  the harness by srt's `deny_read` and namespaces, not by file ownership.
- Pod egress is not restricted. agentgateway reached the API directly. Edge egress is not built.
- The probe in checks 2 and 3 runs in an environment that approximates the engine's (HOME, TMPDIR,
  base URL, placeholder). It is not the harness process itself.
- The engine removes the session directory when a run ends
  (`crates/workcell-engine/src/acp/executor.rs`). The script copies `srt-settings.json` during the
  run and confirms it equals what it reproduces from `engine.json`.
- `SESSION_KEY` is visible in agentgateway's `/proc/<pid>/environ` to other processes of the same
  uid outside the sandbox. The sandbox cannot see that process.
- Not checked: arm64. opencode was checked once, in opencode mode, in pod mode only (see its result
  section). `shellcheck` was not available for the scripts.
- Pod mode was run only on a k3s pod. Container mode was run only on a Docker host, once. Neither
  mode ran on SELinux hosts.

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
