# Live end-to-end bed

This bed runs Workcell for real, once, on one machine. It starts one strict unit (a pod or a
container), runs `workcell serve` in it (which starts agentgateway itself), and makes twelve live
checks with a real Claude subscription token, real Claude Code under srt and the real Anthropic
API. In opencode mode the checks use opencode 2.x and a real OpenAI-compatible model server
instead. Checks 8 (the command step), 9 (the forge git route), 11 (the HTTP step) and 12 (the CI
example) need no model and no token. Check 10
(`.git` protection) needs them for one item only, the agent step.

It exists to answer what the stub-level tests could not: does the secret stay out of the sandbox,
and does the whole path work with a real upstream. It is a test bed, not a product component.

The bed also runs a throwaway git forge and configures a git route to it (see "The git forge").
Check 9 judges the route, check 3 has rows for it, and check 10 judges the `.git` protection. **The
permanent checks, the forge and the route as the bed sets them up passed in container mode on
2026-12-23 and in pod mode, claude and opencode, on 2026-12-24.**

The bed also configures an API route to the same forge. Checks 2 and 3 cover its credential and its
port, and passed with them in container mode on 2026-12-28
([result](#result-of-the-container-run-with-the-forge-api-route-2026-12-28)).
Check 11 runs the HTTP step (`call: http`) through this route. It passed in container mode on
2026-12-28, with four deliberate breaks ([result](#result-of-the-container-run-with-check-11-2026-12-28)),
and in pod mode, claude and opencode, the same day ([result](#result-of-the-pod-runs-with-check-11-2026-12-28)).

The bed also has a stub CI server, a third fake credential and a named endpoint `build` for it
(see "The git forge"). The bed with these ran in container mode and in pod mode with Claude Code
on 2026-12-29 ([result](#result-of-the-runs-with-the-stub-ci-server-2026-12-29)), before check 12
existed. Check 12 runs the [CI example workflow](../../docs/ci-over-http.md), adapted to
the bed, and calls the endpoint
([issue 119](https://github.com/timeloop-vault/workcell/issues/119)).

Check 12 passed on 2026-12-29 in container mode with Claude Code, and in pod mode with Claude Code
and with opencode ([result](#result-of-the-runs-with-check-12-2026-12-29)). The pod run with opencode
was the first opencode run of the bed with the stub CI server and the endpoint. Deliberate breaks
showed that check 12 can fail, one of them in pod mode
([breaks](#breaks-made-for-check-12-2026-12-29)).

The judging is in Rust, in `crates/workcell-live-checks`. The host side is the Rust program
`workcell-live-host` ([ADR-0039](../../docs/adr/0039-live-bed-host-program.md)), and `run.sh` and
`container.sh` only start it. It judges no check result. It builds the image, starts and removes
the unit, and pipes secrets to the checks. It also holds the host-side safety logic: what may be
deleted, whether `up` completed, the shared AppArmor profile.

[CHECKS.md](CHECKS.md) maps every assertion of the earlier shell and JavaScript checks to its
place in the Rust port, and lists where the port is looser. Of the dated result sections at the end
of this file, those before
[the Rust checks on 2026-12-23](#result-of-the-rust-checks-in-container-mode-on-2026-12-23) were
made with the earlier scripts.

**What is proven live for the Rust port: container mode with Claude Code, and pod mode on k3s with
Claude Code and with opencode.** Every check that applies passed. The Rust host program is proven
as driver of both modes by the runs of 2026-12-27. The deliberate breaks, which show that a check
can fail, were made in container mode on 2026-12-23, for check 11 on 2026-12-28, and for check 12 on
2026-12-29. Check 12 has the only break in pod mode. See
[pod mode on 2026-12-27](#result-of-pod-mode-from-the-rust-host-program-2026-12-27),
[container mode on 2026-12-27](#result-of-container-mode-from-the-rust-host-program-2026-12-27),
[the result of 2026-12-24](#result-of-the-rust-checks-in-pod-mode-on-2026-12-24) and
[the result of 2026-12-23](#result-of-the-rust-checks-in-container-mode-on-2026-12-23).

The bed has two modes. They share the image, the config, the workflows and the program.

- Pod mode, `run.sh`: one strict pod in the k3s of a Linux Docker host (one node). The script runs
  on that host, as root, and runs `workcell-live-host` with cargo.
- Container mode, `container.sh`: one plain `docker run` container on a Docker host, no
  Kubernetes. The script runs on that host, as root, and runs `workcell-live-host` with cargo.

Use pod mode to test the Kubernetes settings of ADR-0012 (`hostUsers: false`, Pod Security). Use
container mode to test Workcell as one container on a Docker host, which is what Workcell is meant
to need.

Both modes follow [ADR-0022](../../docs/adr/0022-separate-uids-for-gateway-serve-and-harness.md):
three uids in the one unit (agentgateway 1001, `workcell serve` 1002, every harness 1000). The
bed's git forge is not part of Workcell and has a fourth, 1003. The
unit starts as uid 0 with only the SETUID and SETGID capabilities, and
`workcell-live-checks start` drops from there. In container mode there is no user namespace, so
that uid 0 is real host root with those two capabilities until the drop. That is an accepted risk,
recorded in ADR-0022.

Decisions behind it: [ADR-0003](../../docs/adr/0003-no-secrets-in-the-sandbox.md),
[ADR-0012](../../docs/adr/0012-sandbox-runtime-in-the-pod.md),
[ADR-0017](../../docs/adr/0017-harness-environment-contract.md),
[ADR-0018](../../docs/adr/0018-model-proxy-over-one-loopback-port.md),
[ADR-0019](../../docs/adr/0019-control-plane-rest-api.md),
[ADR-0020](../../docs/adr/0020-agentgateway-management-baseline-and-subscription-auth.md) and
[ADR-0022](../../docs/adr/0022-separate-uids-for-gateway-serve-and-harness.md). A picture of the
uid split is in [the explainer](../../docs/explainers/separate-uids.html).

## How the parts fit

```mermaid
flowchart TB
  subgraph host["Docker host, as root"]
    sh["workcell-live-host"]
    img["one image"]
  end
  subgraph unit["unit: pod wce2e or container wce2e-container"]
    start["workcell-live-checks start"]
    serve["workcell serve, uid 1002"]
    gw["agentgateway, uid 1001"]
    run["workcell-live-checks run, root"]
    check["one check: uid 0 (check 4: uid 1002)"]
    drop["parts as uid 1000, 1001 or 1002"]
    srt["probe inside srt, uid 1000"]
    forge["socat and the fake forge with stub CI, uid 1003"]
  end
  sh -->|"1 build"| img
  img -->|"2 unit made from it"| unit
  sh -->|"3 start"| start
  start --> serve
  serve -->|"4 starts"| gw
  sh -->|"5 secrets on stdin"| run
  run -->|"6 starts, in turn"| check
  check -->|"7 setpriv"| drop
  drop -->|"8 checks 2, 3 and 7"| srt
  check -->|"REST API"| serve
  srt -.->|"model port only"| gw
  start -->|"3 starts first"| forge
  gw -.->|"git route, https"| forge
  gw -.->|"API route, https"| forge
  gw -.->|"endpoint route, https"| forge
```

Figure: the parts of the bed. The numbers match the steps below. The text is authoritative
(sources: `run.sh`, `container.sh`, `crates/workcell-live-host`,
`crates/workcell-live-checks`). The driver is `workcell-live-host`, which `run.sh` (pod mode) and
`container.sh` (container mode) start.

1. The driver builds one image with `workcell`, `agentgateway`, `workcell-live-checks`, srt and
   the harnesses. Pod mode imports it into k3s.
2. The unit is made from that image, with the strict settings.
3. The driver runs `workcell-live-checks start` in the unit. It starts the git forge as uid 1003,
   then `workcell serve` as uid 1002.
4. `serve` starts agentgateway as uid 1001. The gateway has three routes to the forge process,
   the git route, the API route and the endpoint route to the stub CI (the dotted lines from it).
5. For `check`, the driver runs `workcell-live-checks run` in the unit and pipes the secret
   settings to it on stdin.
6. `run` starts each check as its own process (`check <n>`) in its own process group, under the
   hang guard. Check 4 starts as uid 1002. The others start as root.
7. A check runs each part that needs another uid through `setpriv`. Checks that start runs call
   `serve`'s REST API.
8. Checks 2 and 3 and item D of check 7 run a probe inside srt as uid 1000, with the engine's own
   settings. From inside srt only the model port of agentgateway is reachable.

## Layout

| Path | What it is |
| --- | --- |
| `run.sh` | Pod mode wrapper: `cargo run` of `workcell-live-host pod <command>` |
| `container.sh` | Container mode wrapper: `cargo run` of `workcell-live-host container <command>` |
| `Dockerfile` | The one image of both modes |
| `pod.yaml` | The ADR-0012 pod `wce2e` as amended by ADR-0022; image, stage dir and AppArmor name are set when applied |
| `config/workcell.yaml` | Input to `workcell generate`: subscription auth, token file reference, `harness_user` 1000:1000 |
| `config/workcell-opencode.yaml` | Template for opencode mode |
| `measured-versions` | The bubblewrap versions the profiles were measured with |
| `workflows/hello.yaml` | The one-step workflow of check 4 |
| `workflows/slow.yaml` | A long one-step workflow that check 7 item G stops `serve` in the middle of |
| `workflows/c8-*.yaml` | The command-step workflows of check 8: `run: shell` only, no agent |
| `workflows/c9-*.yaml` | The command-step workflows of check 9, most with `metadata: { profile: forge-git }` |
| `workflows/c10-*.yaml` | The workflows of check 10: two command steps and one agent step |
| `workflows/c11-*.yaml` | The workflows of check 11: `call: http` steps, and one of command steps |
| `workflows/c12-*.yaml` | The workflows of check 12: the CI example, and one unlisted call |
| `CHECKS.md` | The assertion map of the port |
| `../../crates/workcell-live-host/` | The driver of both modes: `up`, `probe` (container mode), `check`, `down`, `purge`, `all` |
| `../../crates/workcell-live-checks/` | The checks, `start`, `stop`, the git forge, the egress wait, the config rendering and the isolation probe |

## The program

`workcell-live-checks` is in the image at `/opt/workcell/bin` and in the unit at
`/stage/bin`. The host program calls it; you do not normally run it by hand.

| Subcommand | What it does |
| --- | --- |
| `run --bed --mode --token-state --measured-versions --image ...` | The bubblewrap gate, then the twelve checks and the summary. Every line it prints is redacted |
| `check <n> --bed --mode ...` | One check; `run` uses it. Prints evidence and one `RESULT` line |
| `bwrap-gate --measured-versions --image` | The bubblewrap version gate alone |
| `start --mode [--restart]` | Starts the git forge (not with `--restart`) and `workcell serve`, waits until they and the gateway answer |
| `stop` | Stops `serve`, waits until it and the gateway are gone, then removes the git forge and its files |
| `stop-check [--saved-as <path>]` | Ends a `run` that is still going, or what a cut-off one left, see [Stopping a check](#stopping-a-check-in-both-modes) |
| `egress --mode --limit <seconds>` | Waits for the unit to reach the model host, outside srt |
| `render-config --model <id>` | Fills the opencode config template |
| `isolation-probe --systempaths unconfined\|masked` | What bwrap and srt can do as uid 1000 in this container |

A few hidden subcommands are parts of the checks that run under another uid or inside srt.

Secret settings travel on stdin only, one `name=value` line each. They are never an argument, an
environment variable or a file of the program.

- `upstream=<url>` and `key=<API key>`: opencode mode (`egress` needs no key).
- `control-url=<https url>`: optional, the control host of check 8. It is not an argument because
  the host may be private.
- `render-config` reads the same lines, then a line `---`, then the template.
- `check <n>` reads `key-pattern=<bracketed pattern>` in place of the key. No check gets the key.
  Only check 1 gets the upstream, only check 2 the pattern, only check 8 the control URL.

In claude mode with no control URL, stdin is empty.

Exit codes of the program:

| Code | Meaning |
| --- | --- |
| 0 | `run`: no FAIL and no counted NOT RUN. `check`: PASS. `egress`: done, also when it only warned |
| 1 | `run`, `check`: FAIL. A setup step or a setting was refused |
| 2 | The command line asked for something that does not exist |
| 3 | `run`: no FAIL but a counted NOT RUN. `check`: NOT RUN |

`run` counts a NOT RUN of checks 1, 2, 3, 4, 6, 7, 8, 9, 10, 11 and 12, and of
check 5 only in opencode mode.

## Time

No verdict depends on how fast the machine is. The checks wait for a state: a run that ended, a
process that is gone, an answer. There is no deadline in the judging. A wait also ends when the
thing waited for can no longer happen (for example `serve` is gone).

One hang guard ends a real hang: 30 minutes per check. It kills the check's process group and the
check is FAIL. `start`, `stop`, the isolation probe and `bwrap --version` are under the same guard.
If the group cannot be confirmed dead, no further check is started. For a check, `run` sets the
guard. A single `check <n>` started by hand has none.

The limits that remain, and why:

| Limit | Why it is there |
| --- | --- |
| Connect limits: check 1 (60 s and 15 s; opencode 90 s and 20 s), check 3 (4 s), check 8 (5 s, and 10 s for the outside control), check 9 (5 s for a request to the gateway, and in its probe the limits of checks 3 and 8), checks 11 and 12 (5 s to connect for a request from outside any sandbox), gateway readiness (5 s) | A port may be silent. The outcome is then "no answer", which is never read as "refused" |
| Check 12: 1 s between polls of the CI run (`PT1S`; the example waits 30 s) | It is the example's poll pause. No verdict depends on its length |
| Check 3 proxy requests: curl `max-time` 8 s | The same, through srt's proxy |
| Check 8 step commands: `curl -m 5`, `timeout 5`; step timeout `PT5S` | The step must end to report. `PT5S` is the behaviour under test in item G |
| Egress wait: `WORKCELL_E2E_EGRESS_WAIT` (360 s), 5 s per try, 3 s between | Setup only. At the limit it warns and goes on; no verdict depends on it |
| `kubectl wait`: node Ready 180 s, pod Ready 300 s | Setup only |
| Output cap: 1 MiB per line, 16 MiB per check | Bounds memory; more is a FAIL |

`serve` itself waits up to 30 s for its gateway. That is the product's limit, not the bed's.

## Prerequisites, pod mode

- A Linux Docker host that also runs k3s (one node), with AppArmor, `apparmor_parser`, and
  unprivileged user namespaces.
- Root on that host.
- A rootful Docker daemon with `docker buildx`. The bed makes its own buildx builder.
- A stable Rust toolchain with `cargo` on root's `PATH`, and a C linker, as for container mode.
- A copy of the repo on the host. Do not run it from a Windows checkout.
- Network access for the build (base images, apt, npm, cargo, the pinned release downloads) and
  for the pod to reach the model server.
- A Claude subscription token in a file (see below). Without it the script still runs, but the
  checks that need a real token report NOT RUN.

No local agentgateway binary is needed: the image build makes it.

The program uses `k3s kubectl` and ignores `KUBECONFIG`. It deletes only a pod and a Secret that carry
its own label, and refuses to replace ones that do not. It installs the seccomp profile on the node
if it is missing. A profile there that differs from the repo file is replaced only if the bed
installed it. It imports the image into k3s, and will not overwrite an image it did not import.

The pod needs Pod Security `baseline` (see "The uid split in pod mode").

## Prerequisites, container mode

- A Linux Docker host with a rootful Docker daemon, `docker buildx`, AppArmor enabled,
  `apparmor_parser`, and unprivileged user namespaces. No Kubernetes.
- Root on that host.
- A stable Rust toolchain with `cargo` on root's `PATH`, and a C linker. The first call builds
  `workcell-live-host`. A non-interactive ssh shell may lack `~/.cargo/bin` on its `PATH`.
- A copy of the repo on the host. Do not run it from a Windows checkout.
- Network access for the build and for the container to reach the model API host.
- A Claude subscription token in a file.

The image pins agentgateway (sha256), opencode (sha256), srt, Claude Code and claude-agent-acp.
The base images (`rust:1-bookworm`, `node:22-bookworm-slim`) and the apt packages are floating.

## AppArmor profile

Both modes load the profile from `spikes/sandbox-in-pod/apparmor/workcell-srt` and use the seccomp
profile `spikes/sandbox-in-pod/seccomp/spike-bwrap.json`. The profile has a `setuid setgid`
capability rule for the uid switch and the mount rules of
[ADR-0035](../../docs/adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md).

`up` records under `/run/workcell-e2e/apparmor` that it loaded the profile, which load it was, and
which modes use it. `down` unloads it only if the bed loaded it, it is still that load, and no mode
uses it.

A profile of that name that is loaded and was not loaded by the bed is left alone: `up` refuses.
A load is identified by the kernel's hash of the policy. On a kernel that gives none, the bed cannot
tell its own load: `down` leaves the profile loaded, and a second `up` refuses.
Two settings help on such a host:

- `WORKCELL_E2E_AA_NAME=workcell-srt-<suffix>` loads a renamed copy under another name. Give the
  same value to every command. `up` writes the name into the pod manifest.
- `WORKCELL_E2E_AA_REPLACE=1` lets `up` replace the loaded profile. `down` then does not unload it.

## bubblewrap version

The rules behind this are in
[ADR-0035](../../docs/adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md).

- The `Dockerfile` installs bubblewrap from apt without a version, on purpose, so security updates
  arrive. The image build fails below 0.12.0. A cached layer keeps the old package.
- `measured-versions` lists the versions the AppArmor and seccomp profiles were measured with, one
  `bwrap --version` line each.
- A version that is not listed is refused. `up` reads it from the image right after the build.
  `run` reads it again inside the unit before any check, and prints it.
- Add a line only after a live run with that version passed.

## Settings

Environment variables. The defaults are in the `settings.rs` of `workcell-live-host`.

| Variable | Default | Meaning |
| --- | --- | --- |
| `WORKCELL_E2E_WORK` | `$HOME/workcell-e2e-pod-work` (pod), `$HOME/workcell-e2e-container-work` (container) | work dir, mode 0700: build context, generated config, results, records for `purge`; in container mode also the stage dir and the token copy. The name must start with `workcell-e2e` |
| `WORKCELL_E2E_STAGE` | `/var/tmp/wce2e` | pod mode only: stage dir, the pod's read-only hostPath, one plain name directly under `/var/tmp` |
| `WORKCELL_E2E_IMAGE` | `workcell-e2e-pod:dev`, `workcell-e2e-container:dev` | image tag |
| `WORKCELL_E2E_TOKEN_FILE` | `$HOME/.workcell-e2e/claude-oauth-token` (pod), `/root/.workcell-e2e/claude-oauth-token` (container) | token file, or in opencode mode the API key file. Mode 600, owned by root or the invoking user |
| `WORKCELL_E2E_EGRESS_WAIT` | `360` | seconds `up` waits for the unit to reach the model server. `0` skips |
| `WORKCELL_E2E_CONTROL_URL` | unset | control host of check 8 (see below) |
| `WORKCELL_E2E_RUST_IMAGE` | `rust:1-bookworm` | image of the cargo build stage |
| `WORKCELL_E2E_NODE_IMAGE` | `node:22-bookworm-slim` | base of the runtime image |
| `WORKCELL_E2E_SYSTEMPATHS` | `unconfined` | container mode only: `unconfined` adds `--security-opt systempaths=unconfined` (the pod's `procMount: Unmasked`); `masked` keeps the Docker default |
| `WORKCELL_E2E_AA_NAME` | `workcell-srt` | name of the AppArmor profile |
| `WORKCELL_E2E_AA_REPLACE` | `0` | `1` replaces a loaded profile the bed did not load |
| `WCE2E_C7_G_WORKFLOW` | `slow` | workflow check 7 stops `serve` under. Lower-case letters, digits, `_` and `-` |

### The control host of check 8

Item E needs a host that answers from the unit and must not answer from a command step. The default
is `https://example.com`. Where that host cannot be reached, set `WORKCELL_E2E_CONTROL_URL` to an
`https://` URL with a plain host name and no more than a port.

The URL goes to the program on stdin only, and a host that is not the default is not printed. It
still shows up in two places inside the unit: in the arguments of the step's command, and in
`serve`'s event log (the run input). The check is NOT RUN if the host is on an allow list of the
engine config, because a step could then reach it.

## opencode mode, pod mode only

`WORKCELL_E2E_MODE=opencode` runs the same twelve checks with opencode 2.x as the harness and the
gateway provider `openai-compatible`, against a real OpenAI-compatible model server given at run
time. The default is `claude`. Container mode has no opencode mode.

| Variable | Meaning |
| --- | --- |
| `WORKCELL_E2E_MODE` | `claude` (default) or `opencode` |
| `WORKCELL_E2E_UPSTREAM` | required: base URL of the model server, ending in `/v1`, for example `http://models.example.com:8000/v1`. Letters, digits and `. _ : / % + ~ -` only; no credentials |
| `WORKCELL_E2E_MODEL` | required: model id the server knows, same characters |
| `WORKCELL_E2E_TOKEN_FILE` | holds the model server's API key. A missing file is an error, not a placeholder |

What the mode changes:

- `config/workcell-opencode.yaml` is a template. `up` fills it with `render-config` into the work
  dir (never into the repo) and runs `workcell generate --harness opencode` on it. The image has
  opencode v2.6.6 at `/usr/local/bin/opencode`.
- `start` passes `OPENCODE_DISABLE_AUTOUPDATE` and `OPENCODE_DISABLE_MODELS_FETCH` to the engine.
- The egress wait asks the upstream, not the Anthropic API.
- Check 1 asks the upstream through the proxy and twice directly (see below).
- Check 2 searches for the API key, as a pattern with each character in its own bracket. It only
  travels on stdin.
- Check 4 also needs `opencode --version` to report 2.x. Check 5 runs.
- The program removes the API key and the upstream host from all it prints (`<upstream>`).

## Supplying the token

1. Put the token in a file outside the repo, mode 600.
2. `up` checks that the file is not empty, holds more than whitespace, has mode 600 and is owned by
   root or the invoking user. The value is never an argument.
   `workcell-live-host` holds it in memory, in a type that cannot be printed.

Pod mode: `up` sends the file on `kubectl`'s stdin into a Kubernetes Secret
(`wce2e-model-token`, key `token`). The pod mounts it read-only at `/run/secrets/wce2e/token`, mode 0440 with `fsGroup: 1001`, so the
gateway uid 1001 and root read it, and uids 1000 and 1002 do not. `down` deletes the Secret.

Container mode: `up` streams the file into a copy under `secret/` in the work dir, owned by
`1001:1001`, mode 0400, and bind-mounts its directory read-only at `/run/secrets/wce2e`. Only uid
1001 can read it. `down` removes the copy, and so does a failed `up`.

The same directory holds `forge-basic`, `forge-api` and `ci-start`, the three fake credentials of
the forge process, with the same owner and mode. In pod mode they are three more keys of the same
Secret.

With no token file, `up` uses the fake value `workcell-placeholder-not-a-secret` and records the
token state `placeholder` (a real token: `real`). Checks 1 and 4 then report NOT RUN in claude
mode. The other checks run, but check 2 has no real token to look for.

All output of `run`, `start`, `stop` and `egress` is redacted for `sk-ant-` shapes and
64-character hex
strings (the `SESSION_KEY` shape).

## Commands, pod mode

`run.sh <command>` runs `cargo run ... -- pod <command>`. All commands run as root.

- `run.sh up`: preflight (root, docker, buildx, AppArmor, node Ready, settings, no foreign pod or
  Secret), make the buildx builder, load the AppArmor profile, install the seccomp profile, build
  the image, check its bubblewrap version, import it into k3s, run `workcell generate`, delete the
  bed's old pod, stage `/stage`, create the Secret, create the pod, run `start` in it, wait for
  egress.
- `run.sh check`: copy the workflows and `measured-versions` to the stage dir again, then run the
  twelve checks. It is refused unless the last `up` finished, in the same mode, and the image tag
  still names the same image (`completed` in the work dir records this; `down` removes it). The
  check code is in the image: after a code change you need a new `up`. A running
  `serve` does not reload workflows.
- `run.sh down`: stop the processes, delete the pod and the Secret, remove the stage dir (only with
  the bed's marker), release the AppArmor profile. A failing step warns, the rest still runs,
  the exit code is 1. If the pod may still run, the stage dir, the token state and the profile
  stay. If the cluster cannot say whether the pod is there, nothing is changed, and `purge` stops
  there too.
- `run.sh purge`: `down`, then remove the image from k3s, the Docker image, the buildx builder
  `workcell-e2e-pod` (with its base images and build cache), the seccomp profile if the bed
  installed it and no pod uses it, the AppArmor records, and the work dir (results included).
- `run.sh all`: `up`, `check`, `down`. `down` always runs. The exit code is the first failure of
  `up` or `check`, else that of `down`.

Exit codes of `check`: 0, 1 (a FAIL, or the run was refused) and 3 (no FAIL, a counted NOT RUN).
A run that was cut off (the output does not end with the program's last line) is never 0. Results
are saved under `$WORKCELL_E2E_WORK/results/`. A wrong command line is exit 2.

## Commands, container mode

`container.sh <command>` runs `cargo run ... -- container <command>`. All commands run as root.

- `container.sh up`: preflight, make the buildx builder, load the AppArmor profile, build the
  image, check its bubblewrap version, run `workcell generate`, stage `/stage`, prepare the token
  copy, start the container, run `start` in it, wait for egress.
- `container.sh probe`: runs `isolation-probe` in short-lived containers of the image under the
  same strict flags, with and without `systempaths=unconfined`, and prints the kernel audit lines
  since each run. It needs a completed `up` and a loaded profile, and makes nothing. A probe that
  fails is only reported.
- `container.sh check`: as `run.sh check`, and the container must be running. Check 5 is always
  NOT RUN and does not change the code.
- `container.sh down`: stop the processes, remove the container, the token copy and the stage dir,
  release the AppArmor profile. If the container cannot be removed, the profile stays. If docker
  cannot say whether the container is there, only the token copy is removed; the container, the
  stage dir and the profile stay, the exit code is 1, and `purge` stops there too. A token copy in
  a work dir that is not the bed's stays, and `down` fails.
- `container.sh purge`: `down`, then remove the image, the buildx builder
  `workcell-e2e-container`, the AppArmor record directory when no mode uses the profile, and the
  work dir.
- `container.sh all`: `up`, `probe`, `check`, `down`. The probe only reports.

### Stopping a check, in both modes

This is for `check`, also inside `all`. What was run live is under
[Result of stopping a check run](#result-of-stopping-a-check-run-2026-12-27).

- After SIGHUP, SIGINT or SIGTERM during the check run, the host program runs
  `workcell-live-checks stop-check --saved-as <path>` in the unit. A failure is a `WARNING`. The
  exit code stays 129, 130 or 143. A second signal ends the host program's wait for `stop-check`.
- `stop-check` ends the recorded run and what the checks started themselves, under every uid of
  the bed. It proves the run by pid and start time. It never signals `serve`, agentgateway or the
  git forge. With `--saved-as` it acts only on that very run. Without it, on whichever is going.
- Then, if checks had started, it starts `serve` again if it is down, for example after a cut in
  check 7. It ends the harness processes of every workflow run that `serve` lists, except those
  that were already active when the check run began. It repeats this until none is left.
- Only then does it clear the record of the check run. If something fails, it exits 1 and keeps
  the record.
- A new `check` refuses with exit 1 while a run is still going, for example after a SIGKILL of the
  host program, or from another terminal. It also refuses when an earlier run was cut off and not
  cleaned up. It prints the `stop-check` command. So a check in another terminal is never ended by
  accident.
- Before check 1, a new run empties `/work/command` and removes a control file that check 7 can
  leave.
- If the run is gone but processes of its session are left, `stop-check` and `check` leave them
  alone. `down`, then `up` is the way out.

Limits of `stop-check`:

- A workflow run that somebody starts by hand while a check run is going is ended with it.
- An orphan process that names no run and has no relative left is not found.
- If it is not known which runs were active before, `stop-check` gives up before it starts
  `serve` again, and signals no process of a workflow run. `down`, then `up` is the way out.
- A run that `serve` lists as active with no process is waited for until the hang guard (30
  minutes). A second stop signal to the host program ends its wait.

### What `purge` leaves

- The BuildKit image the builder ran from (`moby/buildkit`), which others may use.
- Base images of the host's own store, and everything else Docker had. No machine-wide prune runs.
- The token or key file you made.
- In pod mode: an image in k3s that another name holds, and a seccomp profile that the bed did
  not install or that a pod uses.
- An AppArmor profile that the bed did not load.
- The `target/` directory of the repo copy, where cargo built the program.
- If a removal fails, or a profile under another `WORKCELL_E2E_AA_NAME` is still marked as used,
  the work dir is kept (it holds the records), and the exit code is not 0. The message names the
  command to run.

### Container flags and the pod setting each one replaces

| `docker run` flag | Pod setting it replaces | Note |
| --- | --- | --- |
| `--user 0:0` | `runAsUser: 0`, `runAsGroup: 0` | ADR-0022: the start is root and `start` drops |
| `--cap-drop ALL` | `capabilities.drop: [ALL]` | |
| `--cap-add SETUID --cap-add SETGID` | `capabilities.add: [SETUID, SETGID]` | the only capabilities; without a user namespace this is real host root with these two until the drop |
| `--security-opt no-new-privileges` | `allowPrivilegeEscalation: false` | |
| `--security-opt apparmor=workcell-srt` | `appArmorProfile` Localhost | the name follows `WORKCELL_E2E_AA_NAME` |
| `--security-opt seccomp=<spike-bwrap.json>` | `seccompProfile` Localhost | profile unchanged |
| `--add-host` for `model-proxy`, `git-route` and `forge` (`.workcell.internal`), all 127.0.0.1 | `hostAliases` | |
| `-v <stage>:/stage:ro` | read-only `hostPath` volume | |
| `-v <token dir>:/run/secrets/wce2e:ro` | Secret volume | copy owned `1001:1001`, mode 0400, no `fsGroup` |
| `--tmpfs` on the sessions, db, state, probe and `/work` dirs | `emptyDir` volumes | `exec`, owned by root, mode 0755; `start` creates the per-uid subdirectories |
| `--security-opt systempaths=unconfined` | `procMount: Unmasked` | srt runs only with it |
| none | `hostUsers: false` | not replaced. Accepted risk, ADR-0022 |
| `--init` | the pod's pause process as PID 1 | needed to reap zombies |
| default bridge network, no published ports | pod network | |

## The git forge

A throwaway forge in the unit, so that the git route of
[ADR-0026](../../docs/adr/0026-forge-token-only-in-agentgateway.md) has an upstream. The config's
`forge.git` section points the gateway's listener on `127.0.0.1:4101` at
`https://forge.workcell.internal:8443`, repository `acme/allowed`.

The same forge process, on the same ports, also answers a small REST API under
`/api/v1/repos/acme/allowed`. This part keeps no state. The `forge.api`
section points a second listener, on `127.0.0.1:4102`, at it and lists five operations:

| Method and path | What the stub answers |
| --- | --- |
| `POST /pulls` | 201, a made-up pull request |
| `POST /issues/{number}/comments` | 201, a made-up comment |
| `GET /commits/{sha}/check-runs` | 200, one successful check run |
| `GET /pulls/{number}/reviews` | 200, one approval |
| `GET /commits/{sha}` | 200, the commit's id and message, read from `acme/allowed.git`; else 404 |

The stub also answers `PUT /pulls/{number}/merge`. That operation is left off the list on purpose,
so that a refusal of it cannot be the forge's own 404.

The same process also serves a stub CI system under `/api/v1/repos/acme/ci-definitions`. It is
shaped like the part of the GitHub Actions API that the
[CI example workflow](../../docs/ci-over-http.md) uses. It builds nothing and keeps its runs in
memory. Both bed configs name it as the endpoint `build`: a listener on `127.0.0.1:4110`, trust
`disposable`, with six listed operations. The trust class is only the config's statement; a stub
has no runner.

| Listed operation | What the stub answers |
| --- | --- |
| start: `POST /actions/workflows/build.yml/dispatches` | 200, the new run's id |
| list: `GET /actions/runs` | 200, the runs, newest first |
| status: `GET /actions/runs/{id}` | first read `in_progress`, later ones `completed` |
| jobs: `GET /actions/runs/{id}/jobs` | 200, one job; a successful run names commit and artifact |
| artifacts: `GET /actions/runs/{id}/artifacts` | 200, one artifact of a successful run, else none |
| cancel: `POST /actions/runs/{id}/cancel` | 202; 409 if the run is completed |

If the start's request id contains `wrong`, the result names another commit: a wrong result
on request. The stub also answers `POST /actions/runs/{id}/force-cancel`, which changes nothing.
It is left off the list on purpose, for the same reason as the merge.

| What | Where |
| --- | --- |
| uid and gid | 1003 (`forge`), for the forge, `socat`, `git` and `openssl` |
| forge | `workcell-live-checks forge`, plain HTTP on `127.0.0.1:8442`; `git http-backend` per request |
| TLS | `socat OPENSSL-LISTEN` on `127.0.0.1:8443`, in front of 8442 |
| directory | `/var/lib/wce2e-forge`, 1003, mode 0700 (made by the image) |
| repositories | `repos/acme/allowed.git`, `repos/acme/other.git` |
| certificates | `tls/`: CA certificate, leaf and leaf key. The CA key is removed after signing |
| trust store | `/usr/local/share/ca-certificates/workcell-live-checks-forge.crt`, then `update-ca-certificates` |
| logs | `requests.log` (method, path, query, `auth=yes\|no`, status), `forge.log`, `socat.log` |
| pid files | `state/forge.pid`, `state/forge-tls.pid` |
| credential file | `/run/secrets/wce2e/forge-basic`, for the gateway uid |
| API credential file | `/run/secrets/wce2e/forge-api`, for the gateway uid |
| CI credential file | `/run/secrets/wce2e/ci-start`, for the gateway uid |

The credential is the fake `x-access-token:sk-test-not-a-real-key`, pre-encoded. It is not a
secret: it is a constant in the host program. It stands for one, so check 2 treats it as one.

The API takes a fake Bearer token of its own. The Basic credential is refused on API paths, and the
Bearer token on git paths. The file `forge-api` holds base64 of
`forge-api-token:sk-test-not-a-real-key`. The host program holds that value as a constant. The
program in the unit computes it from the plain text, so that check 2 does not find the program
itself. In both modes only the gateway uid gets the file (root reads it too in pod mode). `start`
refuses when uid 1001 cannot read it.

The stub CI takes a third fake Bearer token. The file `ci-start` (secret `ci-start`) holds base64
of `ci-start-token:sk-test-not-a-real-key`, with the same owners and modes as `forge-api` in both
modes. `start` refuses when uid 1001 cannot read it. Each of the three credentials is refused on
the paths of the others.

The names `git-route.workcell.internal` and `forge.workcell.internal` are 127.0.0.1 through
`--add-host` or `hostAliases`.

`start` makes the repositories and certificates, trusts the CA and starts both processes before
`serve`, because agentgateway reads the trust store when it starts. `stop` removes all of it.
Check 7 stops and restarts only `serve`.

## serve starts agentgateway

`workcell serve` starts and supervises agentgateway, because the configs carry
`model_proxy.gateway.launch` (`command`, `config`, `user`). What `serve` does:

1. Resolves the model proxy host (`model-proxy.workcell.internal`, 127.0.0.1 through `hostAliases`
   or `--add-host`) and refuses to start unless it resolves only to IPv4 127.0.0.1.
2. Makes a fresh 64-hex `SESSION_KEY` and puts it only in the gateway's environment.
3. Starts the gateway through `setpriv` as uid 1001, with no capability, in its own process group,
   cwd `/`. The command is `/var/lib/wce2e/state/bin/agentgateway` (the copy `start` makes), the
   config `/stage/gen/agentgateway/config.yaml`.
4. Copies the gateway's output into its own stderr, each line prefixed `agentgateway: `. So the
   gateway log is `serve`'s log, `state/serve/workcell.log`, 1002:1002, 0600.
5. Waits up to 30 s for the gateway's readiness, and only then listens.
6. If the gateway dies while `serve` runs, `serve` exits 1. On SIGTERM it stops the harnesses, then
   the gateway.

`start` waits until `serve` answers an authenticated `GET /v1/runs` and the gateway answers its
readiness, with no deadline; it fails if a process is gone or an answer is not 200. `stop` signals
`serve` as the uid that owns it (root cannot signal another uid), refuses a pid that does not belong
to that uid, and waits until `serve` and the gateway are gone. The gateway is found as the confirmed
child of `serve`, never by name alone.

## The API token

`workcell serve` needs `--auth-token-file`, and every request needs
`Authorization: Bearer <token>`. Otherwise the answer is 401.

- `start` makes a new token on every start (also `--restart`): 64 hex characters, in
  `state/serve/api-token`, and the header line in `state/serve/api-auth.header`.
- Both files are `1002:1002`, mode 0600. Only the serve uid reads them.
- The token is on no command line, in no environment variable and in no log.
- The checks that call the API read the file as uid 1002.
- `serve` adds the token file to every harness's srt `denyRead`. The checks build their settings
  with the same engine code.

## The uid split in pod mode

`pod.yaml` starts the container as uid 0 in the pod's user namespace (`hostUsers: false`, so root
is an unprivileged uid on the node), with capabilities `drop: [ALL]` and `add: [SETUID, SETGID]`,
`allowPrivilegeEscalation: false` and `fsGroup: 1001`. The pod does not meet Pod Security
`restricted` (it adds capabilities); it needs `baseline`.

| Process | uid:gid | How |
| --- | --- | --- |
| agentgateway | 1001:1001 | started by `serve`; no capability set left except the bounding set |
| `workcell serve` | 1002:1002, plus group 1000 | SETUID and SETGID kept as inheritable and ambient, so the engine can start each harness as 1000 |
| every harness and its srt sandbox | 1000:1000 | started by the engine through `setpriv`, no capabilities (`harness_user` in the config) |

| Path | Owner and mode | Why |
| --- | --- | --- |
| `/run/secrets/wce2e/token` | `0:1001`, 0440 (pod) | the gateway uid (and root) read it, 1000 and 1002 do not |
| `/stage/gen/agentgateway/` | `1001:1001`, directories 0700, files 0600 | the gateway config is for the gateway uid alone |
| `state/bin/` | root, 0755 | copies of `workcell` and `agentgateway` |
| `state/serve` | 1002:1002, 0755 | serve's side; checks 2 and 3 read the captured srt settings here |
| `state/serve/workcell.log` | `1002:1002`, 0600 | `serve`'s log, with the gateway's output |
| `state/serve/api-token`, `api-auth.header` | `1002:1002`, 0600 | the API token (see "The API token") |
| `db/serve` | 1002:1002, 0700 | the event-log database |
| `sessions/runs` | 1002:1000, 0751 | `sessions_root`. bubblewrap 0.12.0 needs read permission on every parent of a bind destination, so the harness group can read it. It is in srt's `deny_read` |
| `probe`, `/work` | root, 1777 | scratch directories of the checks, and the working directory of the steps |

The mounted roots belong to root and root has no CAP_CHOWN. So each per-uid directory is made by
its owner: `start` opens the mount roots (1777), makes the directories as the owning uid, then
tightens the roots to 0755.

`sandbox.deny_read` in `config/` also lists the sessions root and a canary file,
`/var/lib/wce2e/probe/denyread-canary.txt`. The canary is not a secret: check 2 uses it to show
that srt enforces a deny rule.

## The twelve checks

The run order is 1, 4, 2, 3, 5, 6, 8, 9, 10, 11, 12, 7, because check 4 makes the session that
checks 2 and 3 reuse, and check 7 stops and restarts `serve`. The summary lists them as 1 to 12.
Each check ends with one `RESULT` line, PASS, FAIL or NOT RUN; anything else counts as FAIL, and so
does an exit code that does not agree with it. [CHECKS.md](CHECKS.md) has every assertion.

1. Token or key injection. A request through the model proxy carries only the placeholder
   credential and must get HTTP 200 with a reply. The same request sent straight to the upstream
   must be refused (claude: 401; opencode: 401 or 403, both without a header and with the
   placeholder). A control that gets no answer is a FAIL. The header the proxy sends upstream is not
   observed.
2. Secret not readable or findable inside srt. A probe (this program) runs inside srt as uid 1000
   with the settings the engine wrote for check 4's session. PASS: the secret file, the three
   credential files of the forge and stub CI (whose values must not be found either) and the API
   token file cannot be read, and the token pattern (or key) is in none of the environment,
   readable `/proc/<pid>/environ` and `cmdline`, the process list, or readable files under `/run`,
   `/stage`, the state dirs, `/work`, `/tmp` and `HOME`. Each search must find a planted control,
   or show from the mount table that the place is hidden. The harness uid must list and read a
   planted sibling run and a deny canary outside srt, and neither inside. agentgateway must not be
   visible inside. The control outside srt, as uid 1001, must read the file and find the pattern,
   or the check is NOT RUN. Without the engine's captured settings file the best result is NOT RUN.
3. Loopback reach from inside srt. A control outside must connect to 15020, 15021, 8080, 4000, the
   git route (4101), the API route (4102), the endpoint route (4110) and the forge (8443, 8442).
   Inside srt every direct TCP connect must be refused (a timeout fails). Through srt's proxy,
   15020, 15021, 8080, the git route (by name and by address), the API route and the endpoint route
   (by address), 8443, 8442 and a closed port must get srt's block page. The model port, by address
   and by host name, must give the same answer as agentgateway gives outside srt (HTTP 400).
   Without the captured settings file the check is NOT
   RUN and does not probe.
4. A real harness step. `hello` is submitted with `POST /v1/runs`. PASS: the run completes, the
   eight events are in order, and `/work/hello.txt` was made by this run (a regular file of uid
   1000 with the line `hello from workcell`). If an old file cannot be shown to be gone before the
   run, the check is NOT RUN. In opencode mode `opencode --version` must report 2.x.
5. opencode requests went through agentgateway. Opencode mode only. PASS: check 4 passed with
   opencode 2.x, and `serve`'s log gained successful chat-completions lines of agentgateway during
   the run.
6. `SESSION_KEY` and the read-only config dir. PASS needs all of: `serve`'s child is
   agentgateway (uid 1001) and has the key in its environment; the key is not in `serve`'s own
   environment (the reader must find a planted key in a helper with the same identity);
   `/stage` and every mount below it are read-only and a write fails with `EROFS`; no
   `config.session.key` file exists under `/var/lib/wce2e`, `/stage`, `/work`, `/tmp` or the
   gateway's working dir, each searching uid finding its planted control; the key value is in no
   file under the state dirs and the database dir, and not in the gateway config. That `serve`
   refuses a model proxy host that does not resolve is left to a product test
   (`crates/workcell/tests/serve.rs`).
7. The uid split, items A to H, run in the order A, B, C, a watched `hello` run (E, F, H), D, G.
   Any failed item gives FAIL; else a failed control or an item not observed gives NOT RUN; else
   PASS.
   - A: the controls. Uids 1001 and 1002 can do what B says others cannot.
   - B: outside srt, uid 1000 (and for some files 1001) cannot read the token, the gateway config,
     the gateway's environment, `serve`'s log, the database or the API token files, and cannot
     write `serve`'s side. The API answers 401 without the header and 200 with it. Only "permission
     denied" counts as denied.
   - C: uid 1000 has no capability and cannot switch to another uid or group. Root makes each
     switch first.
   - D: uid 1000 inside srt, with the captured settings, cannot read the token or the gateway
     config.
   - E: every process of a real run, in every sample, runs as 1000 with no capability, or holds
     capabilities only in a user namespace that maps the harness id alone. No other process runs as
     1001 or 1002. The run must complete and a harness and a `bwrap` must be seen; three attempts.
   - F: the session directory was seen with entries and is gone after the run.
   - G: `serve` is stopped while a harness works. Every process inside the sandbox (all below a
     `bwrap`) is first frozen with SIGSTOP as uid 1000, so that the harness cannot end by itself:
     only a kill ends it. The check looks until the step's command (for Claude Code the
     `claude-agent-acp` adapter) and a harness process are both there and frozen; while one is
     missing it continues what it froze and looks again. If the freeze cannot be confirmed in
     `/proc`, or the run ends first, G is not observed (NOT RUN). Nothing of the run, and no new
     process of uid 1000, may outlive `serve`; then `serve` must start and answer again. The
     check then waits for the run it started, resumed or not, until it is terminal and its
     processes are gone.
   - H: no file descriptor of the srt process points at `serve`'s database, log, state or listening
     socket.
8. The command step, `run: shell`
   ([ADR-0034](../../docs/adr/0034-command-step.md)). The `c8-*` workflows hold command steps only.
   - A: the step runs as uid 1000.
   - B: run input values arrive unchanged as `$1`, `$2` and as variables.
   - C: the step's environment shares no name with `serve`'s except a listed set.
   - D: the workspace is `1002:1000`, mode 2770, and git works in it.
   - E: no network. The control host and 8080, 15020, 15021 and 4000 on 127.0.0.1 are refused,
     direct and through srt's proxy. Outside the sandbox they answer (the control). A request with
     no answer is NOT RUN.
   - F: the step reads no byte of the API token file or the header file.
   - G: a step past its timeout fails the run, and its `sleep` is gone.
   - H: `nonZeroExit: result` gives the code; without it the step fails.
   - I: 3,000,000 bytes of output succeed, cut to the tail.
9. The forge git route and the command step profiles
   ([ADR-0037](../../docs/adr/0037-per-step-sandbox-profiles-and-git-protection.md)). The `c9-*`
   workflows hold command steps only. Passed in container mode on 2026-12-23 and in pod mode on
   2026-12-24.
   - A: the model listener (4000) and the git route (4101) listen on 127.0.0.1 only.
   - B: a `forge-git` step clones `acme/allowed` through the route, and the forge saw the injected
     credential on every request.
   - C: the step cannot read the credential file, has neither the fake token nor its base64 form in
     its environment or git configuration, and git has no credential helper or extraheader.
   - D: a `forge-git` step pushes a new branch, and the forge's repository has it.
   - E: the srt settings of a `forge-git` step allow exactly the route's two entries, those of a
     workspace step hold neither the route nor a loopback entry, and `GIT_ALLOW_PROTOCOL` differs.
   - F: asked directly, the gateway answers 404 (or 400 for a traversal form) to another
     repository, other requests and traversal paths, and the forge sees none of them. The forge
     asked itself, and the allowed repository through the gateway, are served (the controls).
   - G: a `forge-git` step reaches the route and no other port, directly or through srt's proxy.
   - H: a workspace step cannot clone through the route and cannot reach its port.
   - I: under srt with explicit allow lists, the list decides: nothing with an empty one, the route
     with its two entries, and the model listener with its two entries added.

10. `.git` protection in agent steps
   ([ADR-0037](../../docs/adr/0037-per-step-sandbox-profiles-and-git-protection.md), D4). It
   makes its own repositories in the workspace and removes them. Passed in container mode on
   2026-12-23 and in pod mode on 2026-12-24, when it still had two more items, and in container
   mode without them later on 2026-12-24. The guard's refusals and its submodule rules are now left to product tests
   ([CHECKS.md](CHECKS.md#check-10-git-protection-in-agent-steps)).
   - A: the git guard, started as the engine starts it, denies `config`, `hooks`, `commondir` and
     `config.worktree` and creates the missing ones as uid 1000.
   - B: a real agent step in that repository gets exactly that list in its srt settings. NOT RUN
     with the placeholder token, and the check is then NOT RUN.
   - C: `add`, `commit`, amend, `checkout -b`, `stash`, `merge`, `gc` and `worktree add` work
     under srt with the list, and `git status` is clean afterwards.
   - D: the attacks on the protected paths are refused and leave them byte for byte as they were.
   - E: the control of D: with an empty deny list, on copies, the same attacks go through.
   - F: a later command step runs nothing that was planted; the same git run in the copies of E
     does (the control).

11. The HTTP step, `call: http`, through the forge API route
    ([ADR-0040](../../docs/adr/0040-http-step.md)). It needs no model and no token. It runs the
    `c11-*` workflows through `serve`, asks the gateway and the forge from outside any sandbox and
    reads the forge's log. Passed in container mode
    ([result](#result-of-the-container-run-with-check-11-2026-12-28)) and in pod mode
    ([result](#result-of-the-pod-runs-with-check-11-2026-12-28)) on 2026-12-28.
    - A: a read, then a write that holds a value of the read, and both results in the run output.
    - B: the forge got exactly those two requests with the credential and no query. The gateway
      replaces a client's own `Authorization`; the forge itself refuses that token (the control).
    - C: the unlisted merge is refused at run start, and the gateway answers 404 for it. The forge
      sees neither. Asked directly with its token, it serves the merge (the control).
    - D: a command step, with either profile, does not reach the API port, directly or through
      srt's proxy. The port is open outside and the `forge-git` step reaches its own route (the
      controls).
    - E: the harness uid cannot read the route's credential file outside srt. The gateway uid
      reads the token there, and the harness uid can run the probe (the controls). Check 2 judges
      the same file inside srt.

    What check 11 is built to show. The letters are the items above.

    ```mermaid
    flowchart LR
        step["call: http step (engine)"]
        client["Client outside any sandbox"]
        cmd["Command step in srt"]
        proxy["srt's proxy"]
        harness["Harness uid, outside srt"]
        file["forge-api secret file"]
        gw["Gateway, port 4102 (gateway uid)"]
        forge["Stub forge"]

        step -->|"A: read, then write"| gw
        gw -->|"B: injects the credential"| forge
        client -->|"B: own token is replaced"| gw
        client -->|"B, C: controls, asked directly"| forge
        step -.-x|"C: unlisted merge refused at run start"| gw
        client -.-x|"C: no route for the merge"| gw
        cmd -.-x|"D: direct connect refused"| gw
        cmd --> proxy
        proxy -.-x|"D: blocked"| gw
        harness -.-x|"E: read refused"| file
        file -->|"E: gateway uid reads it"| gw
    ```

    *Figure: the paths check 11 allows (solid) and stops (crossed). Renders items A to E and
    `checks/c11.rs`; non-normative, the text is authoritative.*

   By hand, to show that check 9 can fail (nothing automates these; only the first was tried):
   - Remove `metadata: { profile: forge-git }` from the staged `c9-clone.yaml`, restart `serve`
     with `workcell-live-checks stop-inner` and then `start --mode claude --restart`, then check: B
     must be FAIL (and H a failed control). Do not use `up` again: it stages the files again and
     overwrites the edit. Run on 2026-12-23: check 9 failed (B: `transport 'http' not allowed`;
     H's control failed) and passed again after restoring.
   - Remove the `forge` section from `config/workcell.yaml`, then `up` and `check`: check 9 must be
     FAIL, saying that the engine config has no `git_route`.
   - Add `git-route.workcell.internal:4101` to `command_allowed_domains` in the staged
     `gen/engine.json` and restart `serve`: E must be FAIL. (Both config loaders refuse the
     loopback literal there, so only the name can be added.)

12. The CI over HTTP example
    ([ADR-0041](../../docs/adr/0041-ci-over-http.md)), against the stub forge and its stub CI. It
    needs no model and no token. It runs the example as `c12-build` through `serve`, in a clone of
    the bed's repository, asks the gateway and the forge from outside any sandbox and reads the
    forge's log.
    - A: the run completes. Its output is exactly `built`, the commit, the CI run and the artifact.
      The forge had no branch of the run before, and has it at that commit after.
    - B: a push with the git credential, then exactly the example's six calls, each with its
      credential and with the expected query. The gateway replaces a client's own
      `Authorization`. At the forge itself, the CI path takes the CI token and refuses a fake
      token, the forge API token and the git credential. The forge API path refuses the CI token.
      Neither gateway port serves the other route's path.
    - C: the unlisted `force-cancel` is refused at run start, and the gateway answers 404 for it.
      The forge sees neither. Asked directly with its token, it serves it (the control).
    - D: a command step, with either profile, does not reach the endpoint's port (4110), directly
      or through srt's proxy. The port is open outside and the `forge-git` step reaches its own
      route (the controls).
    - E: the harness uid cannot read the endpoint's credential file (`ci-start`) outside srt. The
      gateway uid reads the token there, and the harness uid can run the probe (the controls).
      Check 2 judges the same file inside srt.
    - F: the run's status names the endpoint `build` with its trust class `disposable`. The status
      of the clone run, which uses no named endpoint, names none (the control).
    - G: a run whose id asks the stub for a wrong result fails, because the CI result names another
      commit, and only after it read the jobs. A, the same workflow with a right result, is the
      control.

    Passed in container mode with Claude Code, and in pod mode with Claude Code and with opencode,
    on 2026-12-29 ([result](#result-of-the-runs-with-check-12-2026-12-29), [breaks](#breaks-made-for-check-12-2026-12-29)).

    Check 12 reuses the `c9-clone` workflow of check 9 to make the clone. From check 11 it reuses
    the `c11-reach` workflow and the judges of the forge's log, the gateway, the refused start, the
    reach of a step and the credential file.

    The bed's `c12-build.yaml` is the example with the bed's adaptations only: namespace and name,
    a `cd` into a clone below the workspace (the input `dir`), the repository URL, and a 1 second
    poll pause instead of 30. A test compares it with the original.

    What check 12 is built to show. The letters are the items above.

    ```mermaid
    flowchart LR
        run["CI example run (engine and steps)"]
        client["Client outside any sandbox"]
        cmd["Command step in srt"]
        proxy["srt's proxy"]
        harness["Harness uid, outside srt"]
        file["ci-start secret file"]
        gw["Gateway, port 4110 (gateway uid)"]
        forge["Stub forge and CI"]

        run -->|"A: push, by the git route"| forge
        run -->|"B: CI calls"| gw
        gw -->|"B: injects the CI token"| forge
        client -->|"B: own token is replaced"| gw
        client -->|"B, C: controls, asked directly"| forge
        run -.-x|"C: unlisted call refused at run start"| gw
        client -.-x|"C: no route for force-cancel"| gw
        cmd -.-x|"D: direct connect refused"| gw
        cmd --> proxy
        proxy -.-x|"D: blocked"| gw
        harness -.-x|"E: read refused"| file
        file -->|"E: gateway uid reads it"| gw
    ```

    *Figure: the paths check 12 allows (solid) and stops (crossed). Renders items A to E and
    `checks/c12.rs`; items F and G are not drawn. Non-normative, the text is authoritative.*

## Limits

- The Rust checks and the Rust host program are proven live in container mode with Claude Code
  ([2026-12-27](#result-of-container-mode-from-the-rust-host-program-2026-12-27)) and in pod mode
  with Claude Code and opencode ([2026-12-27](#result-of-pod-mode-from-the-rust-host-program-2026-12-27)).
  Of all the checks, only check 12 was broken on purpose in pod mode
  ([2026-12-29](#breaks-made-for-check-12-2026-12-29)).
- Check 11 passed live in container mode, with deliberate breaks
  ([2026-12-28](#result-of-the-container-run-with-check-11-2026-12-28)), and in pod mode without
  them ([2026-12-28](#result-of-the-pod-runs-with-check-11-2026-12-28)).
- What check 12 does not show:
  - A real CI system. The stub builds nothing and has no runner.
  - A real forge, the TLS hop to one, and the scope of a real start token.
  - Real waits. It polls every second, not every 30, and its right path needs no retry.
  - The example's cancel path and its lookup after a failed start. Engine tests cover both.
  - The artifact's digest, which is compared by its form only, and that the pushed commit holds the
    new file ([issue 123](https://github.com/timeloop-vault/workcell/issues/123)).
- What `stop-check` does was run live ([2026-12-27](#result-of-stopping-a-check-run-2026-12-27)),
  but not every case. Its own limits are under
  [Stopping a check](#stopping-a-check-in-both-modes) (issue 77).
- Pod mode: `purge` leaves the empty directory `/var/lib/kubelet/seccomp` when the program made it.
- A killed or cut-off `docker exec` client, with no stop signal to the host program, does not end
  the run inside the unit. No pass is reported. The processes go on until they end or
  [`stop-check`](#stopping-a-check-in-both-modes) ends them.
- One machine. arm64 and SELinux hosts were not tried.
- The three uids keep the token and the gateway config from the harness by file ownership, as well
  as by srt's `deny_read` and namespaces.
- `serve` holds SETUID and SETGID for its whole life, so a compromised `serve` could become the
  gateway uid and read the token. This is the residual of ADR-0022. The harness cannot: its
  capability sets are empty, though its bounding set still holds both.
- `state/serve` stays 0755 so the checks can read the captured srt settings there. It is not
  writable by uid 1000. This is a bed detail, not a product rule.
- `/work` and the probe directory are world-writable and sticky in the bed.
- Outside srt the harness uid can list run ids under `sessions/runs`.
- A run killed by stopping `serve` can leave its session directory behind. The product keeps it for
  a retry; check 7 removes it.
- One harness uid and gid serve every run and agent. A harness process of one run, outside srt, can
  reach another run's `home` and `tmp`. File ownership separates the harness from the gateway and
  the control plane, not runs from each other.
- A harness-uid process outside srt can reach `serve`'s port but cannot read the API token. Inside
  srt the port is blocked (check 3).
- If `setpriv`, `kill` or `find` is missing or fails, the engine reports a stuck harness. The image
  build checks that each is an executable file. The bed has no harness that ignores both
  end-of-input and TERM.
- Pod egress is not restricted. agentgateway reaches the API directly. Edge egress is not built.
- The probes of checks 2 and 3 run in an environment like the engine's. They are not the harness
  process itself.
- In container mode the start is host root holding SETUID and SETGID until the drop (ADR-0022).

Known weak spots of the checks:

- Time: with no deadlines, behaviour that is slow but ends now passes. See "Where it is looser" in
  [CHECKS.md](CHECKS.md). A real hang is reported only after 30 minutes.
- After a hang, processes may be left running in the unit. In check 7 item G a hang also leaves
  `serve` stopped, and what survived of the harness stays frozen (SIGSTOP).
- Check 1 does not observe the header the proxy sends upstream.
- Check 2 searches by token pattern, not by value, in claude mode.
- Check 3 without the captured settings file reports nothing about reach, only NOT RUN.
- Check 5 counts log lines. It does not match them to requests of opencode.
- Check 6 does not search `/` for the key file, only the listed roots.
- Check 7 items E and H sample `/proc`. A very short run may not be observed; after three attempts
  that is a FAIL.
- Check 7 item H lists the srt process's file descriptors only. The harness inside bwrap's
  namespace cannot be listed from outside.
- Check 7 item G was broken on purpose in one way only (the engine's kill of the harness
  disabled). Its other failure paths have unit tests only.
- Check 8 item F shows uid separation: the harness uid cannot read the 0600 files anyway. The srt
  deny-list of command steps is covered by a test in `crates/workcell/tests/serve.rs`.
- A real uid switch is not covered by unit tests. The live run covers it.

## Pod egress after a VM start

Right after a VM boot, the pod's outbound route can be unusable for some minutes. On 2026-12-20,
with the earlier bed on a local VM with k3s, the first `check` after a fresh boot failed check 1,
and plain TLS connects from the pod timed out until about 100 s after `up` finished; from about
240 s all connected at once. The VM itself connected fast, so the slow path was the pod's route. It
points at the test bed, not at Workcell.

So `up` ends with a wait for egress (`workcell-live-checks egress`, `WORKCELL_E2E_EGRESS_WAIT`). It
asks the model host from the unit, outside the sandbox, with no credential, and prints a line per
try. Any HTTP answer is enough. At the limit it warns and goes on, so a real egress problem still
fails checks 1 and 4.

The result sections below, up to
[the Rust checks on 2026-12-23](#result-of-the-rust-checks-in-container-mode-on-2026-12-23), were
made with the earlier scripts (shell and JavaScript under `in-pod/`, `Dockerfile.pod`,
`Dockerfile.container`, colima). They are history. Their names, paths and behaviour are not those of
the bed described above.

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

## Result of the Rust checks in container mode on 2026-12-23

The first live runs of the Rust port. They cover two states of the code:

- The final code of this change: one run of the whole cycle. Later commits in this change are docs
  only.
- An older state, earlier the same day: the first clean runs and the deliberate breaks. All
  subsections after "The final run" are about this state, except where "Not verified" says more.

Test bed for both: a Debian 13 VM with rootful Docker (29.10.2), kernel 6.12, container mode,
claude mode, a real subscription token.

### The final run

Run on the final code of this change: `up`, `probe`, `check`, `down` and `purge`. Each exited 0.

Checks 1, 2, 3, 4, 6, 7 (items A to H) and 8 (items A to I) PASS. Check 5 NOT RUN (opencode mode
only).

Versions: bubblewrap 0.12.0 and Docker 29.10.2 (both printed by the run), srt 0.0.83, Claude Code
2.1.353, claude-agent-acp 0.118.1 and agentgateway 1.8.1 (pinned by the `Dockerfile`).

In check 7 item G, 10 processes in the sandbox were frozen. All 15 watched processes were gone
after the stop. `serve` started again, and the resumed run completed.

Changed since the older state:

- the condition for removing a leftover session directory;
- recognising the agent behind a shell wrapper;
- the completed-setup marker;
- telling "no container" from "cannot tell";
- adopting an import by digest;
- the fixes for `shellcheck`;
- removing the token copy in every case.

The final run covers the normal path of these changes. Their failure paths are covered by unit
tests and stub tests only.

### The clean run on the older state

Checks 1, 2, 3, 4, 6, 7 (items A to H) and 8 (items A to I) PASS. Check 5 NOT RUN (no opencode
mode). Exit code 0. Check 7 alone then passed twice more in the same container.

| Check | This run | Previous container run (earlier scripts, rebased tree) |
| --- | --- | --- |
| 1 | PASS | PASS |
| 2 | PASS | PASS |
| 3 | PASS | PASS |
| 4 | PASS | PASS |
| 5 | NOT RUN | NOT RUN |
| 6 | PASS | PASS |
| 7, items A to H | PASS | PASS |
| 8, items A to I | PASS | PASS |

Item G now freezes the processes in the sandbox before it stops `serve`, so its pass says more
than before: the harness could not end by itself.

### Two bugs in check 7 item G

The first trial passed. The second trial found two bugs in item G. Both are fixed.

- G FAILED because the session directory of the stopped run could not be removed. The removal
  stopped at the first entry it could not delete. It now walks the whole tree, as uid 1002, then
  1000, then 1002.
- On a rerun, G was NOT RUN: a short-lived helper passed for the harness, and it was gone before
  `serve` was stopped. G now waits until the agent and a harness process are both there, freezes
  the sandbox and confirms the freeze in `/proc`. While one is missing it looks again.

### Deliberate breaks

These were made on the older state, not on the final code. Each break was made in the bed or in a
copy on the test host, then undone. There were 22. In 19,
a check gave the expected FAIL or NOT RUN. In 2, which break the driver, the driver exited
non-zero. The last one, check 7 item F, gave no verdict line.

| Check and item | What was broken | Verdict |
| --- | --- | --- |
| 1 | the placeholder put in place of the token, token state still `real` | FAIL (401 from the proxy) |
| 2, other runs | the sessions root removed from `deny_read` | FAIL |
| 2, deny canary | the canary removed from `deny_read` | FAIL |
| 3, control-plane API | `serve`'s port allowed in the sandbox network | FAIL |
| 3, settings | one byte appended to the captured settings | FAIL |
| 3, settings | the captured settings removed | NOT RUN |
| 4 | the workflow asks for other content | FAIL |
| 4 | a `hello.txt` of uid 1002 that the harness uid cannot remove | FAIL |
| 4 | a correct old `hello.txt` that cannot be removed | NOT RUN |
| 6, `serve`'s environment | a fake `SESSION_KEY` in it | FAIL |
| 6, d | a fake `config.session.key` file | FAIL |
| 6, e | the key value copied into a file under the database dir | FAIL |
| 6, a | `/stage` mounted writable | FAIL |
| 7, B | the database dir readable by every uid | FAIL |
| 7, E | a planted uid 1000 process of the run that holds CAP_SETUID | FAIL |
| 7, G | the engine's kill of the harness disabled, `workcell` rebuilt | FAIL (hang guard) |
| 8, E | `serve`'s port in `command_allowed_domains` | FAIL |
| 8, E control | the control host in `command_allowed_domains` | NOT RUN |
| 8, E control | a control host that cannot be reached | NOT RUN |
| driver | the `docker exec` client of `check` killed | no pass, exit 137 |
| driver | a `docker exec` that returns 0 with a cut-off output | "the run was cut off", exit 1 |
| 7, F | a directory in the run's session dir that the clean-up cannot remove | no verdict line |

About the G break: G waited for the harness processes to end until the hang guard of `run` ended
the check. The harness stayed frozen and `serve` stayed stopped, as "Limits" says. After the
restore and a rebuild, check 7 passed again.

About item F: it has no FAIL line of its own here. The check waits for the engine's clean-up until
the hang guard ends it, and that is a FAIL. The break was made with a single `check 7`, which has
no guard, so it was ended by hand. That FAIL under `run` was not run out live.

After the killed client, the run went on inside the container and was ended by hand.

### Breaks made for check 11, 2026-12-28

Made in container mode on `f595768`
([result](#result-of-the-container-run-with-check-11-2026-12-28)).
Each break was undone, and check 11 passed again after every restore. The full set of checks was
not run for the breaks: check 11 was run alone, and the table also names what checks 2 and 9 gave.

| What was broken | Verdict |
| --- | --- |
| (a) `{ method: put, path: "/pulls/{number}/merge" }` added to `forge.api.operations` in `config/workcell.yaml`, then `up` | check 11 FAIL, item C only: the start was accepted with 202, and the gateway answered the merge 200 |
| (b) `127.0.0.1:4102` added to the list of the `forge-git` profile in `launch/profile.rs`, rebuilt, then `up` | check 11 FAIL, item D only: through srt's proxy the gateway answered 404; the direct connect was still refused. Check 9 FAIL, item E |
| (c) the `forge-api` file given mode 0444 | check 11 FAIL, item E only. Check 2 still PASS, as srt's deny rule still hides the file inside the sandbox |
| (d) a wrong value written into the `forge-api` file, `serve` restarted | check 11 FAIL, items A and B (the forge answered 401), and E's control failed. Check 2 NOT RUN, as its control of the value failed |

Break (b) needs a code change. The config loader refuses `127.0.0.1:4102` in
`command_allowed_domains`, and a host name alone would not change the probe, which asks by address.

### Breaks made for check 12, 2026-12-29

Made on `e4f60b75f0e87e35a75f3c2f26580877afb3b028` ([result](#result-of-the-runs-with-check-12-2026-12-29)).
Check 12 was run alone, with check 9 where the table names it. The bed was removed after each break.

| Mode | What was broken | Verdict |
| --- | --- | --- |
| pod | (1) `post /actions/runs/{run}/force-cancel` listed and `trust: dedicated` in `config/workcell.yaml`, then `up` | check 12 FAIL, items C and F only: the start was accepted with 202, the gateway answered 202, the class was `dedicated` |
| container | (2) `127.0.0.1:4110` added to the `forge-git` profile in `launch/profile.rs`, and the stub changed to name the right commit for a `wrong` request | check 12 FAIL, items D and G only: through srt's proxy the `forge-git` step got the gateway's 404, the direct connect was still refused, and the `wrong` run completed. Check 9 FAIL, item E |
| container | (3a) the `ci-start` file given mode 0444 | check 12 FAIL, item E only. Restored: PASS |
| container | (3b) a wrong value written into the `ci-start` file, with no restart of `serve` or the gateway | the gateway used the new value. Check 12 FAIL, items A, B and G (the stub answered 401), E's control failed, and C was not observed, as there was no CI run to name. Restored, again without a restart: PASS |

Break (2) needs code changes. Check 2 was also run alone in 3a and 3b, but it is NOT RUN without
the run id of check 4, so it shows nothing there.

### Not verified

- Pod mode, in claude mode and in opencode mode. (Run since, see
  [the result of 2026-12-24](#result-of-the-rust-checks-in-pod-mode-on-2026-12-24).)
- The deliberate breaks on the final code.
- The failure paths of the changes listed under "The final run", live.
- arm64, SELinux, another host.

What a pod run does without its setup, read from the code and not run: without `up`, `run.sh
check` stops with an error (no pod, a pod that is not the bed's, or no stage dir). With the
placeholder token, checks 1 and 4 are NOT RUN, checks 2 and 3 cannot pass without check 4's
captured settings, and the run does not exit 0. `check` refuses a `WORKCELL_E2E_MODE` other than
the one of the completed `up`.

## Result of the Rust checks in pod mode on 2026-12-24

The first runs of the current drivers and the Rust checks on k3s, and the first time the pod
settings for the git forge ran (`hostAliases` for the route and the forge, the Secret's second
key). Both modes ran on commit `1ca2f74`, one cycle each. No fix was needed.

Test bed: a Debian 13 VM, kernel 6.12, k3s v1.35.0+k3s1 (one node, containerd 2.1.5-k3s1), Docker
29.10.2 for the image build. Claude mode used a real subscription token. Opencode mode used a real
OpenAI-compatible model server and its real API key. The control host of check 8 was the default.

| Step | claude mode | opencode mode |
| --- | --- | --- |
| `up` | exit 0 | exit 0 |
| Check 1 | PASS | PASS |
| Check 2 | PASS | PASS |
| Check 3 | PASS | PASS |
| Check 4 | PASS | PASS |
| Check 5 | NOT RUN (opencode mode only) | PASS |
| Check 6 | PASS | PASS |
| Check 7, items A to H | PASS | PASS |
| Check 8, items A to I | PASS | PASS |
| Check 9, items A to I | PASS | PASS |
| Check 10, items A to H | PASS | PASS |
| `check` | exit 0 | exit 0 |
| `down` | exit 0 | exit 0 |

One `purge` after both modes exited 0.

Versions: bubblewrap 0.12.0 (printed by the run), Claude Code 2.1.353, claude-agent-acp 0.118.1,
srt 0.0.83 and agentgateway 1.8.1 (read in the claude mode pod), opencode v2.6.6 (printed by check
4 in opencode mode).

In check 7 item G, 10 processes in the sandbox were frozen in claude mode and 8 in opencode mode.
All 15 and 13 watched processes were gone after the stop. `serve` started again, and the resumed
run completed.

After `down` and `purge`, the pod, the Secret, the image in k3s and in Docker, the builder, the
AppArmor profile, the seccomp file, the stage dir and the work dir were gone. What stayed is what
"What `purge` leaves" lists, and the empty directory `/var/lib/kubelet/seccomp/profiles`, which
`up` had made and `purge` does not remove.

### Not verified in pod mode

- Deliberate breaks. That a check can fail was shown in container mode only.
- The failure paths of the drivers: an interrupted import, a foreign pod or Secret, a failing
  `down`.
- A second run in either mode, more than one node, arm64.

## Result of the container run without the parts left to product tests, 2026-12-24

Check 6 no longer starts a second `serve`, and check 10 no longer has its items G (the guard's
refusals) and H (submodules). Product tests make those assertions now
([CHECKS.md](CHECKS.md#where-it-is-looser)). This run shows that what is left of both checks still
works, with the shorter `c10-setup.yaml`.

One run of `up`, `check`, `down` and `purge`, on that change before it was
committed, on top of `57f1bd5`. Each exited 0. The driver has no way to run single checks, so the
whole set ran. Test bed: a Debian 13 VM with rootful Docker
(29.10.2), kernel 6.12, container mode, claude mode, a real subscription token.

| Check | Result |
| --- | --- |
| Checks 1, 2, 3, 4, 7 (items A to H), 8 and 9 (items A to I) | PASS |
| Check 5 | NOT RUN (opencode mode only) |
| Check 6, without the second `serve` | PASS |
| Check 10, items A to F | PASS |

In check 10, all eleven attacks were refused with the deny list (D) and went through without it
(E). The run printed bubblewrap 0.12.0.

Not verified: pod mode and opencode mode with these changes. The changed code does not depend on
the mode.

## Result of container mode from the Rust host program, 2026-12-27

The first live run of `workcell-live-host` as container mode's driver. Test bed: the test host, a
Debian 13 VM with kernel 6.12, rootful Docker 29.10.2 with the containerd image store, k3s
v1.35.0+k3s1 (containerd 2.1.5-k3s1) and Rust stable 1.101.0. Container mode, claude mode, a real
subscription token, an own work dir and image tag. The code was the branch before its final
commits were made. After the run only docs and one test changed.

| Step | Result |
| --- | --- |
| Wrapper without an argument | Exit 2 |
| Work dir under a parent owned by another user | Exit 1, "is not owned by root", nothing made |
| `up`, stopped by SIGTERM once the token copy existed | Exit 143. Copy and token state removed, no completed record. The next `up` exited 0 |
| `up`, killed by SIGKILL once a new token copy existed | The copy stays (0400, uid 1001), no completed record. The next `up` exited 0 |
| `probe` | Table below. It made nothing: images, containers, builders, k3s images and the AppArmor list were equal before and after |
| `check` | Exit 0. Checks 1, 2, 3, 4, 6, 7, 8, 9 and 10 PASS. Check 5 NOT RUN (always, in container mode) |
| `down` | Exit 0. Container, token copy, stage dir and completed record gone, profile unloaded, image and builder kept. `check` and `probe` then exited 1 |
| `all` | Exit 0, the same check results and the same end state as `down` |
| `purge` | Exit 0. Image, builder, work dir and the AppArmor record directory gone. Every other image and the container, builder and k3s image lists were as before the run |

| `probe` | `masked` | `unconfined` |
| --- | --- | --- |
| Own user namespace | yes | yes |
| Fresh `/proc` | no | yes |
| srt runs | no | yes |

While the container was up:

- The secret dir was root 0700, the inner dir 0755. The token and the forge credential were uid
  1001, mode 0400. The stage dir and the token were mounted read-only.
- Init was on. All capabilities were dropped except SETUID and SETGID, with no-new-privileges.
- The bed's AppArmor profile (enforce) and seccomp profile applied. The kernel's AppArmor files
  gave the record that let `down` unload the profile.

The token's text was searched for in all command output, the saved results, `build.log` and
`docker inspect`: no match.

Digest check, for pod mode later. The bed image under another name was saved with `docker save`
and imported with `k3s ctr -n k8s.io images import`. The digest k3s lists equals that of the
single manifest in `index.json`. k3s also adds a `sha256:<config digest>` entry with the same
manifest digest. This was done by hand, not with the program's import code. Docker's classic image
store and archives with several manifests were not tested.

Not verified: stop signals other than SIGTERM; an interrupted `down` or `purge`; Docker giving no
answer; a foreign container or image; `AA_REPLACE` and another AppArmor name; masked systempaths
for the main container; userns-remap and rootless Docker.

## Result of pod mode from the Rust host program, 2026-12-27

The first live runs of `workcell-live-host` as pod mode's driver. Test bed: a Linux VM with Debian
13, kernel 6.12.121, Docker 29.10.2 with the containerd image store and k3s v1.35.0+k3s1. The image
had Claude Code 2.1.353, claude-agent-acp 0.118.1, srt 0.0.83, bubblewrap 0.12.0, opencode 2.6.6
and agentgateway v1.8.1. Claude mode used a real subscription token, opencode mode a real
OpenAI-compatible model server. The code was bd3b9fa with this change, before it was committed.

The first run gave check 9 FAIL and check 2 NOT RUN in both modes. `create_secret` put the encoded
forge credential into the Secret's `data` without the base64 that `data` needs, and the unit test
expected the same wrong value. Both were fixed in this change. The results below are from the fixed
build, except the first row.

| Step | Result |
| --- | --- |
| First run: `down` with nothing to remove, `purge`; no argument, unknown command, `probe` | Exit 0, 0; exit 2, 2, 2 |
| Claude mode: `up`, `check`, `down` | Exit 0 each. Nine checks PASS, check 5 NOT RUN (opencode only) |
| opencode mode: `all` | Exit 0. Ten checks PASS |
| SIGTERM to the program during the `k3s ctr` import | Exit 143, `ctr` gone, `importing` holds name and digest, nothing in k3s, no tar left. The next `up` exited 0, no `importing` left |
| SIGKILL during the import | `ctr` finished about 11 seconds later. `importing` and the 991 MB `image.tar` stayed. An `up` started after that adopted the image, exit 0, both gone |
| Foreign pod `wce2e` without the bed's label | `up` 1, `check` 1, `down` 0 "left alone". Same uid and resourceVersion after |
| Foreign Secret | The same |
| `down` with an immutable file in the stage dir | Exit 1. Pod, Secret, token state and profile gone, stage dir stays. `purge` exited 1, removed the rest and kept the work dir. File mutable again: `purge` 0, all gone |
| `down` with a finalizer on the pod, then SIGINT | `kubectl delete --wait` has no time limit and hung. Exit 130: Secret gone, stage dir, token state and profile stay. Finalizer removed: `down` 0 |
| opencode `up` with a key file of mode 644 | Exit 1, nothing made |

Also seen. The first four points were measured in the first run, before the fix:

- In the pod: Seccomp 2, AppArmor `workcell-srt (enforce)`, NoNewPrivs 1.
- On the host: the work dir 0700 root, the gateway's config in the stage dir 0600 of uid 1001, the
  seccomp file root 0644 with the repo's hash.
- `kubectl exec` passed exit code 7 through, and 4 MB of stdin arrived with the same hash.
- `down` returned only after the pod was gone (about 31 seconds, the grace period).
- The digest in `index.json` of `docker save`, the one `k3s ctr images ls` lists and the
  `imported` record were equal in all three imports where they were compared.
- Neither the upstream host nor the key was in any log or result file.

Not verified: an `up` that looks before a `ctr` left by SIGKILL has finished; Docker's classic image
store; archives with several manifests.

## Result of stopping a check run, 2026-12-27

Live runs of `stop-check` and the stop signals in both modes. Test bed: a Linux VM with Debian 13,
kernel 6.12.121, Docker 29.10.2 and k3s v1.35.0+k3s1. The code was the commit "End what serve runs
for a stopped check run". After it came messages, tests, and parameters that let tests use another
uid and reaper; what is ended in the bed did not change.

Container mode, claude mode:

| Step | Result |
| --- | --- |
| SIGINT in check 4, with a harness running | Exit 130 |
| A new full `check` straight after | Exit 0. Nine checks PASS, check 5 NOT RUN |
| SIGTERM in check 8, with a git repository in `/work/command` | Exit 143. The repository stays. In the next run, checks 1, 4, 2 and 3 PASS |
| SIGTERM in check 7, while `serve` was down | Exit 143, `serve` started again. The next `check` exited 0 |
| A second `check` beside a running one | The second exits 1. The first finished undisturbed |
| SIGKILL of the host program in check 8 | The run goes on. A new `check` exits 1. The printed command ends the run, exit 0 |
| `down`, `purge` | Exit 0 each |

Pod mode. In the check 9 and check 7 cases a test aid held the window open: it stopped the check
process with SIGSTOP.

| Step | Result |
| --- | --- |
| claude: SIGINT in check 4 | Exit 130. A full `check` after it: nine PASS, check 5 NOT RUN |
| claude: SIGTERM in check 9, with repositories | Exit 143 |
| claude: SIGTERM in check 7, while `serve` was down | Exit 143, `serve` started again. Third try: in the first two the signal came too late |
| claude: SIGHUP in check 7, with ten processes of uid 1000 frozen | Exit 129, none left frozen. Second try |
| claude: SIGKILL of the host program in check 4 | A new `check` exits 1. The printed command ends the run, exit 0. A full `check` after it: nine PASS |
| opencode: SIGTERM in check 4 | Exit 143. A full `check` after it: ten PASS |
| opencode: `all`, stopped by SIGINT | Exit 130. `down` ran: pod, Secret, stage dir and profile gone |

After every stop that left the unit up, in both modes: no process of uid 1000, no check process,
nothing in state T, and the record of the check run empty. `serve` and agentgateway had the same
pid and start time, unless `serve` had been down.

Checks 8, 9 and 10 ran after their split into more files. Verdicts and items were as in the earlier
results. This file has no evidence lines of them, so evidence lines were compared only between the
runs of this day, with no difference.

Not verified: a second stop signal during `stop-check`; a stop in checks other than 4, 7, 8 and 9;
the refusal for a run that was cut off and is gone, and the one for processes left of a gone run;
the end of a harness that still runs after SIGKILL in the pod (it had ended by itself; container
mode showed it); a `serve` that stays a zombie (in the pod it was seen once and was then reaped).

## Result of the container run with the forge API route, 2026-12-28

The first live run with the forge's REST API, the gateway's API route and the credential
`forge-api`. Test bed: a Debian 13 VM with kernel 6.12 and rootful Docker 29.10.2, container mode,
claude mode, a real subscription token, an own work dir and image tag. It ran on the branch's commit
`c73ef7b`, on top of main at `f49d5c7`. The rebase after the run, onto `2a75412`, brought in test
code only, and the branch itself changed only docs. One run of `up`, `check`, `down` and `purge`;
each exited 0.

| Check | Result |
| --- | --- |
| Checks 1 to 4 and 6 to 10 | PASS |
| Check 5 | NOT RUN (always, in container mode) |

New in checks 2 and 3: inside srt the file `forge-api` was not readable and its value was not found,
and the control outside read the file. A direct connect to `127.0.0.1:4102` was refused inside srt,
srt's proxy answered with its block page, and the port was open outside.

While the container was up, five requests were sent to the route by hand, from inside the container
and outside any sandbox. They are not a permanent check.

| Request, under `/api/v1/repos` | Answer | The forge's log |
| --- | --- | --- |
| `GET acme/allowed/pulls/7/reviews`, no credential | 200, the stub's review | `auth=yes status=200` |
| `POST acme/allowed/pulls`, no credential | 201, the stub's pull request | `auth=yes status=201` |
| the same `GET` with `Authorization: Bearer client-value` | 200, the stub's review | `auth=yes status=200` |
| `PUT acme/allowed/pulls/7/merge`, not listed | 404 `route not found` | nothing |
| `GET acme/other/pulls/7/reviews`, another repository | 404 `route not found` | nothing |

So the gateway injected its own credential, also over a client's, and reached the forge over TLS.

Not run: the HTTP step (`call: http`) itself (issue #106), pod mode, opencode mode and a real forge.

## Result of the container run with check 11, 2026-12-28

The first live run of the HTTP step (`call: http`). Test bed: a test VM with Debian 13, kernel
6.12.121 and Docker 29.10.2, container mode with Claude Code and a real subscription token.
Versions: bubblewrap 0.12.0, srt 0.0.83, agentgateway 1.8.1, Claude Code 2.1.353, claude-agent-acp
0.118.1. It ran on commit `f59576805915db8e73a7b8580b89d97e1b8e291b`, from a clean clone. The
results are those of the first run, with no repeats.

| Check | Result |
| --- | --- |
| Checks 1 to 4 and 6 to 11 | PASS |
| Check 5 | NOT RUN (container mode has no opencode mode) |

What check 11 showed, by item:

- A: the read and the write ran as steps, and a later step held both answers.
- B: the forge logged exactly those two requests, with the credential, answered 200 and 201. A fake
  client token sent to the gateway was replaced. The forge itself refuses that fake token.
- C: the start was refused with HTTP 422 `workflow_not_runnable`, naming the unlisted operation,
  and the forge saw nothing. The gateway answered 404 for the same merge. The forge itself serves
  it (the control).
- D: in the workspace step and in the `forge-git` step the direct connect to port 4102 was refused,
  and srt's proxy blocked the request (403).
- E: the harness uid could not read the credential file. The gateway uid could.

Four deliberate breaks showed that check 11 can fail
([breaks](#breaks-made-for-check-11-2026-12-28)). After the runs `down` and `purge` removed the bed.

Not shown: a real forge, the TLS hop to one, and the scope of a real token. The body of the write
is shown only by the stub's echoed answer.

Pod mode ran later the same day ([result](#result-of-the-pod-runs-with-check-11-2026-12-28)).

## Result of the pod runs with check 11, 2026-12-28

The first pod mode runs with the forge API credential and the HTTP step. Test bed: the test VM of
the container run above, with Debian 13, kernel 6.12.121, k3s v1.35.0+k3s1 (containerd
2.1.5-k3s1) and Docker 29.10.2 for the image build. Versions: bubblewrap 0.12.0, srt 0.0.83,
agentgateway 1.8.1, Claude Code 2.1.353, claude-agent-acp 0.118.1, opencode 2.6.6. Both ran on
commit `f59576805915db8e73a7b8580b89d97e1b8e291b`, from a clean clone. One run per mode, with no
failure, repeat or deliberate break.

| Check | claude mode | opencode mode |
| --- | --- | --- |
| Checks 1 to 4 | PASS | PASS |
| Check 5 | NOT RUN (opencode mode only) | PASS |
| Checks 6 to 10 | PASS | PASS |
| Check 11, items A to E with their controls | PASS | PASS |

Check 11 gave the same evidence in both modes, and the same as in container mode.

The pod's Secret had the keys `forge-api`, `forge-basic` and `token`, and its mount was read-only.
The file `forge-api` was owned by uid 0 and group 1001, with mode 0440 (in container mode it is
0400, owner and group 1001). Read directly in the pod: uid 1001 could read it, uids 1000 and 1002
could not.

`purge` also removed the seccomp profiles directory that the bed had made on the node. The record of
[2026-12-24](#result-of-the-rust-checks-in-pod-mode-on-2026-12-24) says that it stayed behind. After
the runs the VM was as before, compared by state listings.

Not shown: deliberate breaks in pod mode (container mode only), a real forge, the TLS hop to one,
and the scope of a real token.

## Result of the runs with the stub CI server, 2026-12-29

The first live runs with the stub CI server, the credential `ci-start`, the endpoint `build` and
the commit lookup in the bed. Test bed: the test VM of the runs with check 11, with Debian 13 and
kernel 6.12.121. Container mode used rootful Docker 29.10.2 (`container.sh all`), pod mode k3s
v1.35.0 (`run.sh all`). Claude Code with a real subscription token in both. Versions: bubblewrap
0.12.0, srt 0.0.83, agentgateway 1.8.1, Claude Code 2.1.353, claude-agent-acp 0.118.1. Both ran on
commit `df1325d`. One `all` run per mode, with no retry; each exited 0.

| Check | container mode | pod mode |
| --- | --- | --- |
| Checks 1 to 4 and 6 to 11 | PASS | PASS |
| Check 5 | NOT RUN (needs opencode mode) | NOT RUN (needs opencode mode) |

New in check 2, in both modes: inside srt the file `ci-start` was not readable and its value was
not found. The control outside srt read the file, and the value matched it. New in check 3: inside
srt a direct connect to `127.0.0.1:4110` was refused, and srt's proxy answered 403 "Connection
blocked by network allowlist". The port was open outside.

The pod's Secret had the keys `ci-start`, `forge-api`, `forge-basic` and `token`, and its mount was
read-only. The file `ci-start` was owned by uid 0 and group 1001, with mode 0440. `purge` left the
VM as it was.

Not shown (later the same day, [check 12](#result-of-the-runs-with-check-12-2026-12-29) covered both points):

- No check calls the endpoint `build` or the stub CI, or reads `GET /commits/{sha}` (issue
  [#119](https://github.com/timeloop-vault/workcell/issues/119)).
- No opencode run. `agentgateway --validate-only` 1.8.1 accepted the config generated from both bed
  configs, with the secret paths pointed at fake files. That is all the opencode config has had.

## Result of the runs with check 12, 2026-12-29

The first live runs of check 12, and so of a named endpoint. Test bed: as in the
[runs with the stub CI server](#result-of-the-runs-with-the-stub-ci-server-2026-12-29), with Debian
13, kernel 6.12.121, rootful Docker 29.10.2 and k3s v1.35.0+k3s1. Versions: bubblewrap 0.12.0, srt
0.0.83, agentgateway 1.8.1, Claude Code 2.1.353, claude-agent-acp 0.118.1, opencode 2.6.6. The
Claude runs used a real subscription token, the opencode run an OpenAI-compatible model server. All
ran on commit `e4f60b75f0e87e35a75f3c2f26580877afb3b028`, from a clean clone. One `all` run per
mode, with no retry. Each exited 0 and was followed by `purge`. After the runs the VM was as before,
compared by state listings.

| Run | PASS | NOT RUN |
| --- | --- | --- |
| Container mode, Claude Code | checks 1 to 4 and 6 to 12 | check 5 (needs opencode mode) |
| Pod mode, Claude Code | checks 1 to 4 and 6 to 12 | check 5 (needs opencode mode) |
| Pod mode, opencode | checks 1 to 12 | none |

What check 12 showed, by item, the same in every run:

- A: the output had `built: true`, the commit, CI run 4201 and one artifact. The forge's branch was
  at that commit.
- B: a push, then exactly six API calls (commit lookup, start, two status reads, jobs, artifacts),
  all with the credential. A fake token was replaced by the gateway (200) and refused by the stub
  (401). On the CI path the forge API token and the git credential were refused (401). The forge API
  path refused the CI token (401), and the CI path took it. The gateway answered each API route's
  path on the other route's port with 404, and the stub saw nothing.
- C: the start was refused with HTTP 422 `workflow_not_runnable`, naming the operation. The gateway
  answered 404. The stub itself answered 202.
- D: in the workspace step and in the `forge-git` step the direct connect to port 4110 was refused,
  and srt's proxy answered 403.
- E: the harness uid could not read the credential file. The gateway uid could.
- F: the status named `build` with `disposable`. The clone run named no endpoint.
- G: the run failed with "the CI result names another commit", after it read the jobs.

An earlier container run the same day, on the commit before, passed too. Its evidence showed that
the judge of item G accepted any error of that expression, because the engine's error quotes the
whole expression. The judge now compares only the reason. All three runs above have the fixed judge.

The changes to check 11 of issue [#112](https://github.com/timeloop-vault/workcell/issues/112)
(the query is compared, the judges are merged) passed in all three runs.

Not shown: a real CI system, a real forge and the TLS hop to one, 30 second waits (the bed polls
every second), the cancel path and the lookup after a start of unknown outcome (engine tests only),
and the scope of a real start token. The [breaks](#breaks-made-for-check-12-2026-12-29) show that
the check can fail.
