# Live end-to-end bed

`run.sh` runs Workcell for real, once, on one machine. It starts one strict pod in a local colima
VM. Inside the pod it runs agentgateway and `workcell serve`. It then makes six live checks with
a real Claude subscription token, real Claude Code under srt and the real Anthropic API.

It exists to answer what the stub-level tests could not: does the secret stay out of the sandbox,
and does the whole path work with a real upstream. It is a test bed, not a product component. The
script runs on the host side (WSL or Linux), not in the pod.

Decisions behind it: [ADR-0003](../../docs/adr/0003-no-secrets-in-the-sandbox.md),
[ADR-0012](../../docs/adr/0012-sandbox-runtime-in-the-pod.md),
[ADR-0017](../../docs/adr/0017-harness-environment-contract.md),
[ADR-0018](../../docs/adr/0018-model-proxy-over-one-loopback-port.md),
[ADR-0019](../../docs/adr/0019-control-plane-rest-api.md) and
[ADR-0020](../../docs/adr/0020-agentgateway-management-baseline-and-subscription-auth.md).

## Layout

| Path | What it is |
| --- | --- |
| `run.sh` | The driver: `up`, `check`, `down`, `all` |
| `pod.yaml` | The strict ADR-0012 pod `wce2e`; image and stage dir are set when applied |
| `config/workcell.yaml` | Input to `workcell generate`: subscription auth, token file reference |
| `workflows/hello.yaml` | The one-step `hello` workflow used by check 4 |
| `in-pod/` | Scripts that run inside the pod: start and stop, and one per check |

## Prerequisites

- A colima VM with k3s, containerd and AppArmor. The profile name is set by
  `WORKCELL_E2E_PROFILE`. The run recorded below used Ubuntu 24.04, kernel 6.8.0-117-generic and
  k3s v1.35.0+k3s1.
- The pod image from `spikes/sandbox-in-pod`, already in the node's `k8s.io` containerd
  namespace. It holds srt, Claude Code, claude-agent-acp and Node. The script does not build it.
- The AppArmor profile `workcell-srt` and the seccomp profile `spike-bwrap.json`, both from
  `spikes/sandbox-in-pod`. `up` reloads the AppArmor profile from the repo file and installs the
  seccomp profile on the node if it is missing.
- An agentgateway Linux binary with a `<binary>.sha256` file beside it. `up` refuses a mismatch.
- A Rust toolchain on the host. `up` builds the `workcell` binary for Linux from this checkout.
- A `kubectl` stand-in directory that colima needs on `PATH`.
- A Claude subscription token in a file (see below). Without it the script still runs, but the
  checks that need a real token report NOT RUN.

## Settings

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
| `WORKCELL_E2E_IMAGE` | `workcell-spike-a:dev` | pod image; written into the manifest by `up` |
| `WORKCELL_E2E_CARGO_SEED` | `$HOME/workcell-linuxcheck/target` | cargo target dir copied once to seed the build cache |
| `WORKCELL_E2E_OFFLINE` | `0` | `1` builds with `cargo --offline` (needs a warm registry cache) |
| `WORKCELL_E2E_STOP_VM` | `0` | `1` stops the VM at the end of `down` |
| `WORKCELL_E2E_EGRESS_WAIT` | `360` | seconds `up` waits at its end for the pod to reach the model API host (`api.anthropic.com`, the provider default). `0` skips the wait. At the limit `up` warns and goes on |

## Supplying the token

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

All `check` output passes through a redaction filter for `sk-ant-` token shapes and 64-character
hex strings (the `SESSION_KEY` shape) before it is printed or saved. The `up` output of the
in-pod start step, including the log tail printed when a start fails, passes through the same
filter.

## Commands

- `run.sh up`: preflight (VM, node Ready, AppArmor and seccomp profiles, image, agentgateway
  checksum), build `workcell`, run `workcell generate`, create the Secret, stage files into the VM,
  apply the pod, and start agentgateway and `workcell serve` inside it.
- `run.sh check`: run the six checks in the running pod. Prints PASS, FAIL or NOT RUN for each,
  then a summary. Each call into the pod is bounded by a timeout. Exit codes:
  - 1: any check is FAIL. A result line with an unknown status counts as FAIL.
  - 3: no FAIL, but check 1, 2, 3, 4 or 6 is NOT RUN (for example, the placeholder token).
  - 0: otherwise. Check 5 is always NOT RUN and does not change the code.
- `run.sh down`: stop the processes, delete the pod and the Secret, remove the stage dir (only if
  it carries this script's marker file).
- `run.sh all`: `up`, `check`, `down`. `down` runs even after a failed `check` or a failed `up`;
  the exit code is the one of the first step that failed.

`up` replaces an existing stage dir only if it carries this script's marker file. Otherwise it
stops and says so.

`serve` listens on `127.0.0.1:8080` in the pod. agentgateway is started by the script
(`in-pod/start.sh`), not by `serve`. Starting it from `serve` is still on the roadmap.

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
5. opencode with `auth: subscription`. Always NOT RUN: the test image holds opencode 1.19.6, not
   2.x.
6. `SESSION_KEY` and the read-only config dir. `start.sh` generates a fresh random key and passes
   it only in agentgateway's environment. PASS needs all of: the recorded pid is the agentgateway
   process (`/proc/<pid>/comm`); `SESSION_KEY` is set in that process's environment (if it
   cannot be read there the check is FAIL); `/stage` is a read-only mount and a write to it
   fails; no `config.session.key` file exists in the state dir, `/stage`, `/work`, `/tmp` or the
   process's working dir; and the key value is in no file under the state dir. That no such file
   was written is a fact of this run. That agentgateway writes one when `SESSION_KEY` is absent is
   taken from the ADR-0020 text and is not re-tested here.

## Limits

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
- Not checked: a Docker-only host, opencode, arm64. `shellcheck` was not available for the scripts.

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

## Result of the run on 2026-12-20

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
