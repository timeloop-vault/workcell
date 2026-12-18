# Spike: srt inside a Kubernetes pod

Asked: can the sandbox runtime (srt, `@anthropic-ai/sandbox-runtime`) run inside a k8s pod and
with what privileges; does it force Node into the image; do its proxies work as the allowlist.
Answers: (1) conditional yes, without root, capabilities or `privileged`, but only with a node
AppArmor profile that is `flags=(unconfined)` in the spike (it removes the container's default
AppArmor confinement) and a seccomp profile that allows eight extra syscalls for every process in
the container; Pod Security Admission shows neither. On kind: conditional, weak mode only, and
only on a host without the Ubuntu userns restriction. (2) yes, Node 22.12 or later; (3) yes,
wherever srt started with its helper.
Proposed decision: [ADR-proposal.md](ADR-proposal.md). This spike is throwaway code.

"Sandbox" here means the srt instance that wraps a harness, not the container. The probe in the
pod ran `curl`, `sh` and `node` inside srt. No real harness (opencode, Claude Code) was run.

Facts are marked as one of: measured (run in this spike), RESEARCH (read from upstream docs or
source, not run), or UNTESTED.

## Answers

### 1. Can srt run in a pod, and with what privileges?

**Conditional yes.** Not privileged, not root, no added capabilities. It needs a Localhost
seccomp profile and a non-default AppArmor profile. On a cluster whose nodes are VMs or hosts
(k3s here) that gives weak mode under Pod Security Admission (PSA) `restricted`. Strict mode also
needs `hostUsers: false` and `procMount: Unmasked`, and then PSA `baseline`. Caveat for every
"admitted by PSA" statement below: the AppArmor profile used in the spike is `flags=(unconfined)`,
so it removes the container's default AppArmor confinement, and the seccomp profile allows eight
extra syscalls for every process in the container. PSA shows neither. On kind: **conditional**,
weak mode only, and only on a host without the Ubuntu userns restriction; kind is not a faithful
test bed for the strict, user-namespaced deployment (see
[kind is not a faithful test bed](#findings-that-affect-the-design)).

Definitions used in the ladder:

- Base: uid/gid 1000, `runAsNonRoot`, `allowPrivilegeEscalation: false`, capabilities drop ALL,
  seccomp `RuntimeDefault`, default AppArmor.
- Localhost seccomp: `seccomp/spike-bwrap.json`, the moby v27.3.1 default profile plus an
  unconditional allow for `unshare`, `clone`, `clone3`, `setns`, `mount`, `umount2`,
  `pivot_root` and `sethostname`.
- AppArmor userns: Localhost profile `apparmor/spike-userns`,
  `profile spike-userns flags=(unconfined) { userns, }`.
- Modes: strict (default; bwrap `--proc /proc`), weak (`enableWeakerNestedSandbox: true`; bwrap
  `--bind /proc /proc`), and "nohelper" variants of each (`network.allowAllUnixSockets: true`,
  which makes srt skip its vendored `apply-seccomp` helper).

The ladder: 19 pod variants in `manifests/rungs/`, run on k3s with
`kernel.apparmor_restrict_unprivileged_userns` at 1 and at 0. P = srt started and all 10
behaviour checks passed; F = srt did not start. PSA = strictest level that admits the pod
(R restricted, B baseline, P privileged only).

| Rung | What it adds to base | PSA | sysctl=1 strict | sysctl=1 weak | sysctl=0 strict | sysctl=0 weak |
|---|---|---|---|---|---|---|
| 01 restricted | nothing | R | F | F | F | F |
| 02 userns | hostUsers false | R | F | F | F | F |
| 03 seccomp-localhost | Localhost seccomp | R | F | F | F | F |
| 04 | 03 + hostUsers false | R | F | F | F | F |
| 05 | 04 + procMount Unmasked | B | F | F | F | F |
| 06 seccomp-unconfined | seccomp Unconfined | P | F | F | F | F |
| 07 | 06 + AppArmor Unconfined | P | F | F | F | P |
| 08 | 07 + hostUsers false + procMount Unmasked | P | F | F | P | P |
| 09 root-sysadmin | root, add SYS_ADMIN+SETFCAP, RuntimeDefault | P | F | F | F | F |
| 10 | 09 + seccomp and AppArmor Unconfined | P | F | F (nohelper weak: P) | F | P |
| 11 privileged | privileged: true | P | F (nohelper: P) | F (nohelper: P) | P | P |
| 12 apparmor-userns | AppArmor userns (RuntimeDefault seccomp) | R | F | F | F | F |
| 13 | Localhost seccomp + AppArmor userns | R | F | P | F | P |
| 14 | seccomp Unconfined + AppArmor userns | P | F | P | F | P |
| 15 | 13 + hostUsers false + procMount Unmasked | B | P | P | P | P |
| 16 | hostUsers false, root, add SYS_ADMIN SETFCAP SETUID SETGID NET_ADMIN, RuntimeDefault, Unmasked | P | F | F | F | F |
| 17 | 16 + AppArmor userns | P | F | F | F | F |
| 18 | 17 with Localhost seccomp | P | P | P | P | P |
| 19 | root, add SYS_ADMIN+SETFCAP, Localhost seccomp, AppArmor userns, no hostUsers | P | F | P | F | P |

Raw data: [k3s, sysctl=1](evidence/k3s-restrict1-summary.tsv),
[k3s, sysctl=0](evidence/k3s-restrict0-summary.tsv),
[admission](evidence/k3s-admission.tsv),
[kind-nerdctl, sysctl=1](evidence/kind-nerdctl-restrict1-summary.tsv) (rungs 13 and 15 never
started, shown as a `pod-start` row),
[kind-nerdctl, sysctl=0](evidence/kind-nerdctl-restrict0-summary.tsv),
[kind-docker](evidence/kind-docker-summary.tsv) and
[admission on kind-docker](evidence/kind-docker-admission.tsv).

The two least-privilege rungs that work:

- **Rung 13, weak mode.** uid 1000, no capabilities, `no_new_privs`, Localhost seccomp,
  Localhost AppArmor. Admitted by PSA `restricted`, but the AppArmor profile is
  `flags=(unconfined)` (the container's default AppArmor confinement is removed) and the seccomp
  profile allows eight extra syscalls for every process in the container; PSA shows neither.
  In-pod status: Seccomp 2, NoNewPrivs 1,
  CapEff 0, uid_map `0 0 4294967295` (host user namespace), AppArmor label
  `spike-userns (unconfined)`.

```yaml
spec:
  securityContext:
    runAsUser: 1000
    runAsGroup: 1000
    runAsNonRoot: true
    seccompProfile:
      type: Localhost
      localhostProfile: profiles/spike-bwrap.json
    appArmorProfile:
      type: Localhost
      localhostProfile: spike-userns
  containers:
    - name: probe
      securityContext:
        allowPrivilegeEscalation: false
        capabilities:
          drop: ["ALL"]
```

- **Rung 15, strict mode.** Rung 13 plus `hostUsers: false` and `procMount: Unmasked`. Admitted by
  PSA `baseline`, rejected by `restricted` (because of `procMount`). The same two caveats apply:
  the AppArmor profile is `flags=(unconfined)` and the seccomp profile allows eight extra
  syscalls for every process in the container; PSA shows neither. uid_map `0 329318400 65536`.
  Needs Kubernetes 1.33 or later (RESEARCH: read from the Kubernetes documentation, not
  measured; the spike ran user-namespaced pods only on k3s 1.35) with user namespace support in
  the runtime and the kernel.

```yaml
spec:
  hostUsers: false          # added to rung 13
  securityContext:          # same as rung 13
    runAsUser: 1000
    runAsGroup: 1000
    runAsNonRoot: true
    seccompProfile:
      type: Localhost
      localhostProfile: profiles/spike-bwrap.json
    appArmorProfile:
      type: Localhost
      localhostProfile: spike-userns
  containers:
    - name: probe
      securityContext:
        allowPrivilegeEscalation: false
        procMount: Unmasked  # added to rung 13
        capabilities:
          drop: ["ALL"]
```

First line of the error for each blocker, as seen:

- Default seccomp (rungs 01, 02, 12): `bwrap: No permissions to create new namespace, likely
  because the kernel does not allow non-privileged user namespaces...`
- Default containerd AppArmor profile, `cri-containerd.apparmor.d (enforce)` (rungs 03, 04, 05,
  06, 09, 16): `bwrap: Failed to make / slave: Permission denied`
- Ubuntu userns restriction with an AppArmor-unconfined pod, sysctl=1: `bwrap: setting up uid
  map: Permission denied` and `bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted`
  (rungs 07, 08); in srt's helper `apply-seccomp: write /proc/self/setgroups (nested userns is
  capability-restricted; caller must provide CAP_SYS_ADMIN): Permission denied` (rung 10 weak,
  rung 11 strict and weak).
- Masked `/proc`: `bwrap: Can't mount proc on /newroot/proc: Operation not permitted` (strict
  mode wherever `procMount` is not Unmasked: rungs 07, 10, 13, 14, 19).
- RuntimeDefault seccomp even with SYS_ADMIN: `bwrap: pivot_root: Operation not permitted`
  (rung 17; also rung 09 on kind-docker).

Readings:

- Two settings are necessary and together sufficient for weak mode: a seccomp profile that lets
  the eight syscalls through, and an AppArmor profile that is not the containerd default (and,
  on hosts with the Ubuntu userns restriction, one that grants `userns`).
- Capabilities do not help. Adding SYS_ADMIN, even inside a pod user namespace (rungs 16, 17),
  never made a failing rung pass. With RuntimeDefault seccomp, `pivot_root` stays blocked.
- `privileged: true` is not sufficient on a host with the Ubuntu userns restriction: srt with
  its helper fails there (rung 11, sysctl=1). It passes with the sysctl at 0.
- Strict mode needs a fresh procfs mount, which needs `procMount: Unmasked`, which Kubernetes
  only allows with `hostUsers: false`. Exception seen: privileged with sysctl=0.

### 2. Does srt force Node into the image?

**Yes.** srt 0.0.83 needs Node 22.12 or later (RESEARCH: npm registry and README). It is
Apache-2.0, the CLI is `dist/cli.js`, and its dependencies are zod, commander, node-forge and
@pondwader/socks5-server. No standalone `srt` binary is published; the GitHub release has no
assets. It needs `bwrap` and `socat` (mandatory) and ripgrep. It ships a prebuilt static
`apply-seccomp` for x64 and arm64. Upstream mentions `bun build --compile` for a proxy-only
`srt-proxy`; not tried here.

Measured image sizes:

| Image | Content size | Disk usage |
|---|---|---|
| debian:bookworm-slim | 28.3 MB | 114 MB |
| node:22-bookworm-slim | 80.0 MB | 326 MB |
| bwrap-only (same apt packages, no Node, no srt) | 36.5 MB | 144 MB |
| srt image (node:22-bookworm-slim + srt, bwrap, socat, ripgrep) | 101.8 MB | 406 MB |

Node plus srt cost about 65 MB of content and about 262 MB on disk over the bwrap-only image.
Breakdown in the srt image: the `node` binary 124.7 MB; global node_modules 37 MB, of which npm
18 MB and the srt package 19 MB (vendor 8.9 MB: Windows helper 7.6 MB, seccomp 1.4 MB;
node_modules 7.3 MB; dist 2.7 MB); node headers 6.6 MB; bwrap 72 KB, socat 412 KB, rg 4.6 MB.

The dpkg package count is the same in both images (116). The added attack surface is the Node
runtime, npm (removable) and srt's four npm dependencies with their trees, not more OS packages.

Alternative: raw bwrap with no Node. Raw bwrap passed its namespace tests in every rung where srt
started. In addition, with the host restriction on (sysctl=1), raw bwrap passed in rungs 10 and
11, where srt with its helper failed. So raw bwrap is at least as easy to run as srt. It does not
include the proxies, the helper or the deny paths. The bwrap-only image was also run on
kind-docker (rungs 01 and 06, failing for the same reasons as the full image). Driving bwrap
from Rust is therefore feasible for the namespace and filesystem part. It would mean
re-implementing what srt adds: the domain-filtering HTTP and SOCKS proxies with the socat
bridge, the seccomp AF_UNIX filter helper, and the mandatory deny paths. NOT built or tested.

Workcell's harnesses (opencode, Claude Code) may need Node in the image anyway; ADR-0006 already
notes this. Not measured here.

### 3. Do srt's proxies work as the in-sandbox allowlist in the pod?

**Yes**, wherever srt started with its helper (strict and weak mode). In every rung where srt
started, in both sysctl runs, all ten checks passed. The table shows what was observed in rung
13, weak mode, sysctl=1, with controls outside the sandbox (the denied-read file is readable,
example.com returns 200 directly, the API server answers 401).

| Check | Observed |
|---|---|
| net-allowed: curl https://example.com (in allowedDomains) | http 200 |
| net-denied: curl https://example.org | `curl: (56) CONNECT tunnel failed, response 403` |
| net-noproxy: curl --noproxy '*' https://example.com | `Could not resolve host: example.com` |
| net-apiserver: curl to the cluster API service IP | `Failed to connect ... Couldn't connect to server` |
| fs-write-allowed: write in the allowWrite dir | ok |
| fs-write-outside: write elsewhere | `Read-only file system` |
| fs-write-denied: write in a denyWrite dir inside allowWrite | `Read-only file system` |
| fs-read-denied: read a denyRead path | `No such file or directory` (path hidden) |
| unix-blocked: create an AF_UNIX socket | `EPERM` |
| proc-isolated: read another process's environ | not readable (see process visibility below) |

- In the nohelper modes nine checks passed and unix-blocked failed (`not blocked: listening`),
  as expected: without the helper, AF_UNIX sockets are not filtered.
- The proxies (HTTP and SOCKS) run outside bwrap, in the pod's network namespace. The sandbox
  has no network interface of its own and reaches them through socat over Unix sockets (RESEARCH,
  consistent with `net-noproxy`).
- Process visibility. Strict mode, and weak mode on rungs with `procMount: Unmasked`, give the
  sandbox its own PID namespace view: 5 to 12 entries in `/proc`, and processes outside the
  sandbox do not exist there. Weak mode without Unmasked (rungs 07, 10, 13, 14, 19) shows the
  pod's `/proc`. For a decoy process outside the sandbox, `cmdline`, `status` and the `fd`
  listing were readable; `environ` and the `cwd` link gave Permission denied; `kill -0` and
  `kill -TERM` gave "No such process" and the decoy survived.
- Environment. srt passes the caller's whole environment into the sandbox, in strict and weak
  mode (a canary variable set on the pod was visible inside). With `env -i PATH HOME` in front,
  srt still ran and the canary was unset. srt itself adds proxy variables (HTTP_PROXY,
  HTTPS_PROXY, ALL_PROXY, NO_PROXY and lower-case forms, FTP_PROXY, GRPC_PROXY, RSYNC_PROXY,
  DOCKER_HTTP_PROXY, DOCKER_HTTPS_PROXY, CLOUDSDK_PROXY_*, CLAUDE_CODE_HOST_HTTP_PROXY_PORT,
  CLAUDE_CODE_HOST_SOCKS_PROXY_PORT), GIT_CONFIG_PARAMETERS, GIT_SSH_COMMAND,
  JAVA_TOOL_OPTIONS, SANDBOX_RUNTIME and TMPDIR.

Consequence for [ADR-0003](../../docs/adr/0003-no-secrets-in-the-sandbox.md): whatever launches
srt must start it with a scrubbed environment, and no process in the container may carry a
secret in its command line.

## Privilege boundaries

```mermaid
flowchart TB
  subgraph NODE["Kubernetes node: kernel"]
    PSA["1 Pod Security Admission at the API"]
    POL["1 node profiles. seccomp: default plus 8 syscalls. AppArmor: unconfined in the spike"]
    subgraph POD["Pod, optional user namespace (2)"]
      subgraph CTR["Container: uid 1000, no capabilities (3)"]
        LCH["Launcher: control plane"]
        PRX["srt HTTP and SOCKS proxies, allowlist (5)"]
        subgraph SBX["srt sandbox: bwrap, own user PID mount net namespaces, srt seccomp (4)"]
          HAR["Harness runs here"]
          BRG["socat bridge"]
        end
      end
    end
  end
  NET["Pod network"]
  PSA -->|"1 admits the pod spec"| POD
  POL -->|"1 confines the container"| CTR
  LCH -->|"4 starts, scrubbed env"| SBX
  HAR -->|"5 Unix socket"| BRG
  BRG -->|"5 Unix socket"| PRX
  PRX -->|"5 only allowed domains"| NET
```

Figure: which boundary enforces what, from the node down to the harness, and the only network
path out of the sandbox.

Source note (non-normative): renders the Answers section above and the findings below; the text
is authoritative.

1. Node and API. Pod Security Admission at the API decides which pod spec is admitted (rung 13:
   `restricted`; rung 15: `baseline`). It does not see that the node-level AppArmor profile in
   the spike is `flags=(unconfined)` or that the seccomp profile adds eight syscalls. The kernel
   on the node enforces the Localhost seccomp and AppArmor profiles, which must be loaded on the
   node first. On Ubuntu the kernel's userns
   restriction also applies here and decides whether bwrap may create a user namespace.
2. Pod. `hostUsers: false` gives the pod its own user namespace. It is optional and is needed
   for strict mode (rung 15) because `procMount: Unmasked` requires it.
3. Container. One container, uid 1000, all capabilities dropped, `no_new_privs`. It holds the
   launcher (the future control plane), srt's proxies and the sandbox.
4. srt sandbox. The launcher starts srt with a scrubbed environment. srt runs bwrap, which gives
   the sandbox its own user, PID, mount and network namespaces; srt's own seccomp filter (the
   `apply-seccomp` helper) blocks AF_UNIX sockets. In weak mode the PID view is not isolated
   unless `procMount: Unmasked` is set. The harness would run in this box. The spike ran a probe
   script there (`curl`, `sh`, `node`), not a real harness.
5. Network. The sandbox has no network interface. The harness reaches the outside through a
   socat bridge on a Unix socket to srt's HTTP and SOCKS proxies, which run outside bwrap in the
   pod network namespace and apply the domain allowlist (RESEARCH for the bridge path;
   consistent with `net-noproxy`, which gave `Could not resolve host`).

## Findings that affect the design

- **The AppArmor profile is unconfined in effect.** `spike-userns` uses `flags=(unconfined)`. It
  passes PSA as a Localhost profile, but it removes the container's default AppArmor confinement
  entirely. That is a privilege the PSA level does not show. A tight profile (containerd default
  plus the mount, `pivot_root` and `userns` rules bwrap needs) was NOT written or tested.
- **The seccomp profile widens the syscall surface for the whole container.** It allows the
  eight syscalls unconditionally, including for nested user namespaces. This widens the kernel
  attack surface for everything in the container, not only srt. srt's own seccomp filter then
  applies inside the sandbox (helper modes).
- **Weak mode exposes the process list and command lines.** Without `procMount: Unmasked`, a
  weak-mode harness can list every process in the container and read its command line, but not
  its environment, and it cannot signal them. No process may carry a secret on its command line.
- **srt inherits the caller's environment.** The launcher must scrub it (for example with
  `env -i PATH HOME` in front, which worked).
- **`privileged` and SYS_ADMIN do not help.** Capabilities never made a failing rung pass, and
  `privileged: true` fails on a host with the Ubuntu userns restriction (rung 11, sysctl=1).
  Dropping privilege is not the obstacle; the seccomp and AppArmor profiles are.
- **kind is not a faithful test bed.** On kind-docker (first run, an older probe with strict and
  weak only, rungs 01 to 11) srt started in no rung, including privileged. Raw bwrap worked only
  in rung 10 (weak form) and 11. All `hostUsers: false` pods (02, 04, 05, 08) never started:
  `runc create failed ... error mounting "sysfs" to rootfs at "/sys" ...
  flags=MS_RDONLY|MS_NOSUID|MS_NODEV|MS_NOEXEC: operation not permitted`. The same pods start on
  k3s, so this is a limit of kind's node-in-a-container nesting. On kind-nerdctl (sysctl=1),
  rungs 13 and 15 never started: `AppArmor: Cannot enforce AppArmor: AppArmor is not enabled on
  the host` (the kind node does not see AppArmor, so Localhost AppArmor profiles cannot be
  used); rungs 01 and 07 failed as on k3s. On kind neither least-privilege route is available:
  no Localhost AppArmor profile and no `hostUsers: false`. A cluster whose nodes are VMs or
  hosts (k3s here) is a faithful test bed.

  kind-nerdctl with sysctl=0 (six rungs, all pods started; the AppArmor label in every pod was
  `unconfined`, because the kind node does not see AppArmor, so pods there get no AppArmor
  profile at all). P = pass, F = fail; raw bwrap is userns / strict / weak.

  | Rung | raw bwrap | srt strict | srt weak | strict-nohelper | weak-nohelper |
  |---|---|---|---|---|---|
  | 01 restricted | F / F / F | F | F | F | F |
  | 03 seccomp-localhost | P / F / P | F | P (10 of 10) | F | P (9 of 10) |
  | 06 seccomp-unconfined | P / F / P | F | P (10 of 10) | F | P (9 of 10) |
  | 07 seccomp-apparmor-unconfined | P / F / P | F | P (10 of 10) | F | P (9 of 10) |
  | 09 root-sysadmin | F / F / F | F | F | F | F |
  | 11 privileged | P / P / P | P (10 of 10) | P (10 of 10) | P (9 of 10) | P (9 of 10) |

  The one failing check in the nohelper modes is `unix-blocked`, as on k3s. Errors: rung 01
  `bwrap: No permissions to create new namespace...`; strict mode on rungs 03, 06 and 07
  `bwrap: Can't mount proc on /newroot/proc: Operation not permitted`; rung 09
  `bwrap: pivot_root: Operation not permitted`.

  Reading: on kind, srt weak mode runs as uid 1000 with no capabilities and only the Localhost
  seccomp profile (rung 03, which PSA `restricted` admits), but only when the host does not
  apply the Ubuntu userns restriction. With the restriction on (the Ubuntu default) nothing
  worked on kind, because kind can use neither a Localhost AppArmor profile nor
  `hostUsers: false`. Strict mode on kind worked only in the privileged pod, with sysctl=0. The
  kind pod has no AppArmor confinement at all, so rung 03 on kind is not "more confined" than
  rung 13 on k3s. Answer for kind: **conditional**, weak mode only, and only on a host without
  the Ubuntu userns restriction; not a faithful test bed for the strict, user-namespaced
  deployment.

- **The host kernel policy decides.** Both VMs were Ubuntu with
  `kernel.apparmor_restrict_unprivileged_userns=1` (the default since 23.10). With it at 1, an
  AppArmor-unconfined pod is not enough (rungs 07, 08); with it at 0, rungs 07 and 08 weak and
  08 strict pass. The AppArmor profile that grants `userns` is what makes rungs 13 to 15 work
  with the sysctl at 1.

## Test beds and limits

| Name | Stack |
|---|---|
| kind-docker | kind v0.33.0, node image kindest/node:v1.37.0, Kubernetes 1.37.0, containerd 2.3.4, runc 1.4.3, node container run by Docker 28.3.3 in an Ubuntu 24.04.2 VM, kernel 6.8.0-64 |
| k3s | k3s v1.35.0+k3s1 directly in an Ubuntu 24.04.4 VM, kernel 6.8.0-117, containerd 2.3.1, runc 1.4.2 (no kind nesting) |
| kind-nerdctl | kind v0.33.0 with the experimental nerdctl provider inside the k3s VM, same node image. Run with the sysctl at 1 (rungs 01, 07, 13, 15) and at 0 (six rungs). Conditional: weak mode only, and only with the sysctl at 0 |

Both VMs: AppArmor enabled, `kernel.apparmor_restrict_unprivileged_userns=1` (Ubuntu default
since 23.10). On k3s the ladder ran twice: with the sysctl at 1 and at 0. Image:
node:22-bookworm-slim, Node v22.24.0, bubblewrap 0.8.0, srt 0.0.83, socat, ripgrep.

Not tested:

- No SELinux host. x86_64 only.
- No gVisor or Kata runtime.
- No real harness (opencode, Claude Code) inside srt; the probe ran curl, sh and node.
- No tight AppArmor profile, only the `flags=(unconfined)` one.
- No Rust-driven bwrap, and no `srt-proxy` built with `bun build --compile`.
- Node's cost with the real harnesses was not measured.
- The kind-docker run used an older probe (strict and weak only, rungs 01 to 11).
- Upstream behaviour marked RESEARCH was read, not run.

## Reproduce

Prerequisites: docker, kind or a k3s cluster, kubectl, jq, curl, bash. Run everything from this
directory. The scripts read these environment variables: `TARGET` (`kind`, the default, or
`colima-k3s`), `COLIMA_PROFILE` (default `spike-a`), `RESULTS_DIR` (default `results`),
`DOCKER` (for example `docker --context colima`), `KIND`, `KUBECTL`, `CLUSTER` (default
`workcell-spike-a`).

`bash run.sh` subcommands: `build`, `seccomp`, `apparmor`, `admission`, `ladder [rung...]`,
`bwrap-only [rung...]`, `all` (build, seccomp, apparmor, admission, then the whole ladder) and
`clean`.

kind (first run; expect the failures described above):

```
kind create cluster --config kind-config.yaml
bash run.sh all
```

On kind, `run.sh apparmor` does nothing: load `apparmor/spike-userns` on the kind host yourself
with `apparmor_parser -r`.

A colima k3s VM (the faithful run), with k3s already running in the VM:

```
TARGET=colima-k3s COLIMA_PROFILE=<profile> bash run.sh all
```

`run.sh` does not toggle the sysctl. For the second run, set it in the VM yourself and send the
results to another directory:

```
colima ssh -p <profile> -- sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0
TARGET=colima-k3s COLIMA_PROFILE=<profile> RESULTS_DIR=results-restrict0 bash run.sh ladder
```

The sysctl and AppArmor steps change host-level settings. Do them only in a disposable VM.

Results land in `results/` (or `RESULTS_DIR`): one `<rung>.log` per rung (tab-separated
`RESULT<TAB>test<TAB>PASS|FAIL|SKIP<TAB>detail` lines, plus `INFO` lines), `admission.tsv`
(rung, namespace, ADMIT or REJECT, first line of the reason) and `summary.tsv`. In
`summary.tsv` each row is a test and each column a rung. `PASS` and `FAIL` are results, `SKIP`
means an earlier step failed (srt did not start), `-` means the log had no such line. Rows
starting `bwrap-` are raw bubblewrap; rows starting `srt-` run through srt, in `strict`, `weak`
and `nohelper` forms. The copies in `evidence/` are the summary and admission files from the
runs reported here.

Cleanup: `bash run.sh clean` deletes the three spike namespaces. Then delete the cluster
(`kind delete cluster --name workcell-spike-a`) or stop the VM.

## Files

```
README.md               this document
ADR-proposal.md         proposed decision
run.sh                  runner: build, seccomp, apparmor, admission, ladder, bwrap-only, all, clean
kind-config.yaml        single-node kind cluster, mounts seccomp/ into the node
image/                  Dockerfile (Node + srt) and Dockerfile.bwrap-only
probe/                  probe.sh (runs in the pod) and the four srt settings files
manifests/              namespaces.yaml (one per PSA level) and rungs/ (19 pod variants)
seccomp/make-profile.sh builds seccomp/spike-bwrap.json (generated, ignored)
apparmor/spike-userns   the AppArmor profile
evidence/               summary and admission tables from the runs reported above
results/                local run output (ignored)
```

## Upstream issues

RESEARCH, in anthropic-experimental/sandbox-runtime; all open on 2026-12-18:

- #180: unprivileged Docker, namespace creation fails.
- #214: pod with SYS_ADMIN and default seccomp, proc mount fails.
- #417: apply-seccomp uid_map write fails.
- #498: secure mode never gives apply-seccomp CAP_SYS_ADMIN.
- #428 and #429: apply-seccomp fails under Ubuntu AppArmor.
- #74: loopback RTM_NEWADDR on Ubuntu 24.04.
- #605: mentions a gVisor backend idea (read from the issue tracker, not verified by the spike).

## Proposed decision

See [ADR-proposal.md](ADR-proposal.md).
