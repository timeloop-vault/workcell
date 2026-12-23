# Spike: srt inside a Kubernetes pod

Asked: can the sandbox runtime (srt, `@anthropic-ai/sandbox-runtime`) run inside a k8s pod and
with what privileges; does it force Node into the image; do its proxies work as the allowlist.
Answers: (1) conditional yes, without root, capabilities or `privileged`, but only with a node
seccomp profile that allows five extra syscalls (`unshare`, `clone`, `mount`, `umount2`,
`pivot_root`) on top of the resolved runtime default for every process in the container, and a
node AppArmor profile. (The runs reported below were made with an older seccomp profile that was
wider than described; see [Seccomp narrowing](#seccomp-narrowing).) The first runs used an
unconfined AppArmor profile (it removed the container's default confinement). A tight profile,
`workcell-srt`, was then written and tested (rungs 20 and 21, see
[Tight AppArmor profile](#tight-apparmor-profile)); it still grants user-namespace capabilities
to every process in the container. Pod Security Admission shows neither profile's rules. On
kind: conditional, weak mode only, and only on a host without the Ubuntu userns restriction.
(2) yes, Node 22.12 or later; (3) yes, wherever srt started with its helper.
Proposed decision: [ADR-proposal.md](ADR-proposal.md). This spike is throwaway code.

"Sandbox" here means the srt instance that wraps a harness, not the container. The probe in the
pod ran `curl`, `sh` and `node` inside srt. In the tight-profile run, the real harnesses
(Claude Code, opencode and their ACP adapters) were started inside srt with no credential. No
model call was made.

Facts are marked as one of: measured (run in this spike), RESEARCH (read from upstream docs or
source, not run), or UNTESTED.

## Answers

### 1. Can srt run in a pod, and with what privileges?

**Conditional yes.** Not privileged, not root, no added capabilities. It needs a Localhost
seccomp profile and a non-default AppArmor profile (`workcell-srt`, enforce mode). On a cluster
whose nodes are VMs or hosts (k3s here) that gives weak mode under Pod Security Admission (PSA)
`restricted`. Strict mode also
needs `hostUsers: false` and `procMount: Unmasked`, and then PSA `baseline`. Caveat for every
"admitted by PSA" statement below: PSA shows neither the seccomp profile (five extra syscalls
for every process in the container) nor what the AppArmor profile allows. Rungs 01 to 19 used
`spike-userns`, which is `flags=(unconfined)` and removed the container's default AppArmor
confinement; rungs 20 and 21 use the tight `workcell-srt`. On kind: **conditional**,
weak mode only, and only on a host without the Ubuntu userns restriction; kind is not a faithful
test bed for the strict, user-namespaced deployment (see
[kind is not a faithful test bed](#findings-that-affect-the-design)).

Definitions used in the ladder:

- Base: uid/gid 1000, `runAsNonRoot`, `allowPrivilegeEscalation: false`, capabilities drop ALL,
  seccomp `RuntimeDefault`, default AppArmor.
- Localhost seccomp: `seccomp/spike-bwrap.json`, the moby v27.3.1 default profile resolved for a
  container with no capabilities, plus an unconditional allow for `unshare`, `clone`, `mount`,
  `umount2` and `pivot_root`. The ladder below was run with an older version of this file, the
  raw moby profile plus eight names (`clone3`, `setns` and `sethostname` as well); see
  [Seccomp narrowing](#seccomp-narrowing).
- AppArmor userns: Localhost profile `apparmor/spike-userns`,
  `profile spike-userns flags=(unconfined) { userns, }`.
- AppArmor tight: Localhost profile `apparmor/workcell-srt`, enforce mode (rungs 20 and 21).
- Modes: strict (default; bwrap `--proc /proc`), weak (`enableWeakerNestedSandbox: true`; bwrap
  `--bind /proc /proc`), and "nohelper" variants of each (`network.allowAllUnixSockets: true`,
  which makes srt skip its vendored `apply-seccomp` helper).

Note, 2026-12-19: every ladder run reported below (and the results at the end of this document)
used the old seccomp profile, which was wider than described as "default plus eight syscalls".
The results stand as a record of those runs. The text that says "eight" below is that record.
See [Seccomp narrowing](#seccomp-narrowing) for what the profile really was, the narrowed
profile and its re-test.

Note, 2026-12-23: the measurements in this document were made with bubblewrap 0.8.0, which has a
known sandbox escape (CVE-2026-87766). bubblewrap 0.12.0 needs one more AppArmor mount rule and
group-readable session parents; see
[ADR-0035](../../docs/adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md).

The ladder: 21 pod variants in `manifests/rungs/`, run on k3s with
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
| 20 tight-apparmor | 13 with `workcell-srt` instead of `spike-userns` | R | F | P | F | P |
| 21 userns-tight-apparmor | 15 with `workcell-srt` instead of `spike-userns` | B | P | P | P | P |

Raw data: [k3s, sysctl=1](evidence/k3s-restrict1-summary.tsv),
[k3s, sysctl=0](evidence/k3s-restrict0-summary.tsv),
[admission](evidence/k3s-admission.tsv),
[tight profile, sysctl=1](evidence/k3s-tight-restrict1-summary.tsv),
[tight profile, sysctl=0](evidence/k3s-tight-restrict0-summary.tsv),
[tight profile admission](evidence/k3s-tight-admission.tsv),
[AppArmor denials, sysctl=1](evidence/k3s-tight-restrict1-denials.txt),
[AppArmor denials, sysctl=0](evidence/k3s-tight-restrict0-denials.txt),
[tight profile probe logs, sysctl=1](evidence/k3s-tight-restrict1-logs/),
[tight profile probe logs, sysctl=0](evidence/k3s-tight-restrict0-logs/),
[kind-nerdctl, sysctl=1](evidence/kind-nerdctl-restrict1-summary.tsv) (rungs 13 and 15 never
started, shown as a `pod-start` row),
[kind-nerdctl, sysctl=0](evidence/kind-nerdctl-restrict0-summary.tsv),
[kind-docker](evidence/kind-docker-summary.tsv) and
[admission on kind-docker](evidence/kind-docker-admission.tsv).

The two least-privilege rungs that work (rungs 13 and 15 with the Spike A profile; rungs 20 and
21 swap in the tight profile, see below):

- **Rung 13, weak mode.** uid 1000, no capabilities, `no_new_privs`, Localhost seccomp,
  Localhost AppArmor. Admitted by PSA `restricted`, but the AppArmor profile used here is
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
  the AppArmor profile used here is `flags=(unconfined)` and the seccomp profile allows eight extra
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

Note (2026-12-19): the probe now uses `example.org` as the allowed domain and `example.net` as the
denied domain. The rows above record the original run.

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

## Tight AppArmor profile

Measured 2026-12-19 on a fresh disposable VM (see [Test beds](#test-beds-and-limits)). Profile:
[`apparmor/workcell-srt`](apparmor/workcell-srt); its comments explain each rule. Rung 20 is
rung 13 with `workcell-srt` (weak-mode fallback). Rung 21 is rung 15 with `workcell-srt`
(strict-mode target). Rungs 13, 15, 20 and 21 ran with
`kernel.apparmor_restrict_unprivileged_userns` at 1 and at 0. The two summaries are
byte-identical (93 lines each, including the header). The probe logs of each rung are in
[sysctl=1](evidence/k3s-tight-restrict1-logs/) and [sysctl=0](evidence/k3s-tight-restrict0-logs/)
(detail text of every check, plus INFO lines such as CapEff and the AppArmor label).

**What the profile is.** Enforce mode, not unconfined. It is the containerd v2.3 default
container profile (RESEARCH: template read from containerd v2.3.8 source; the node ran 2.3.1)
with these differences:

- `deny mount,` is replaced by 13 narrow rules: the mount, remount and pivot_root steps
  bubblewrap 0.8.0 and srt's apply-seccomp make, on bubblewrap's own paths only (`/`, `/tmp/`,
  `/tmp/newroot/`, `/oldroot/`, `/newroot/**`, `/proc/`).
- `capability,` (all) is narrowed to `sys_admin net_admin setpcap sys_resource`. These apply
  only inside the user namespaces bwrap and apply-seccomp create. The pod still has all
  capabilities dropped (CapEff 0 in the container and inside the sandbox in every mode). bwrap
  also asks for `sys_ptrace` and `dac_override`; they are denied and it works without them.
- `userns create,` is added, and `unix,` (unix sockets of any type and peer).
- ABI 4.0 instead of the template's 3.0, so user namespaces and POSIX message queues are
  mediated. Message queues are not allowed (seen as denials from `findmnt`; nothing needed them).
- In `/proc/sys`, only `/proc/sys/user/max_user_*` and, as in the template,
  `/proc/sys/kernel/shm*` are writable. The first is needed because srt's helper writes
  `max_user_namespaces=0` inside the sandbox to forbid nested user namespaces. The value is per
  user namespace.
- `/sys/firmware` and `/sys/kernel/security`: the directories themselves are denied too (the
  template only denies what is below them, so listing them worked).

Kept from the template: `file,`, `network,` (minus AF_ALG and AF_VSOCK), `umount,`, the signal
and ptrace peer rules, and the /proc and /sys denies.

**Results.**

- PSA: rung 20 admitted by `restricted`; rung 21 admitted by `baseline`, rejected by
  `restricted` (procMount), same as 13 and 15.
- Rung 21: srt started in strict and weak mode, with and without the helper. With the helper all
  ten behaviour checks passed in both modes. Without it nine passed and `unix-blocked` failed,
  as in rung 15.
- Rung 20: weak mode as rung 13 (10 of 10 with helper). Strict mode fails with
  `bwrap: Can't mount proc on /newroot/proc: Operation not permitted`, exactly as in rung 13
  (masked /proc; not the profile).

**Limits inside srt.** New per-mode checks (`srt-<mode>-userns-limit`, `srt-<mode>-nested-userns`).
Columns are rungs 13 | 15 | 20 | 21; SKIP means srt did not start.

| Mode | `max_user_namespaces` is 0 | nested `unshare --user` refused |
|---|---|---|
| strict, helper | SKIP / pass / SKIP / pass | SKIP / pass / SKIP / pass |
| weak, helper | fail / pass / fail / pass | pass / pass / pass / pass |
| without helper | fail wherever srt started | weak: created (fail) in all four rungs |

In weak mode in rungs 13 and 20 the value stays 2147483647 under both profiles: without
`procMount: Unmasked` the write does not take effect (environment, not the profile). A nested
`unshare --user` is refused by seccomp. Without the helper the limit is never applied and a
nested user namespace can be created in weak mode; this is one more reason to keep the helper on.
Observed while tuning, not in the evidence files: under the template's `/proc/sys` deny, or
without `sys_resource`, the write failed silently and the value inside the sandbox stayed
2147483647 in rung 21. Each mode also logs CapEff 0, NoNewPrivs 1, Seccomp 2 and the AppArmor
label (`workcell-srt (enforce)` in rungs 20 and 21).

**Denied-operation checks (`aa-*`).** Run in the container outside srt, each inside a fresh user
and mount namespace where the process holds CAP_SYS_ADMIN. Controls `aa-control-userns` (plain
`unshare --user`), `aa-control-userns-mount` and `aa-control-userns-pid` succeeded in all four
rungs. Rung 15 uses the old unconfined profile.

| Check | Rung 15 (unconfined) | Rung 21 (tight) | Kernel denial line |
|---|---|---|---|
| tmpfs mount elsewhere | succeeded | refused | yes |
| proc mount elsewhere | succeeded | refused | yes |
| remount of /dev/shm | succeeded | refused | yes |
| AF_ALG socket | succeeded | refused | no |
| list /sys/firmware | succeeded | refused | no |
| list /sys/kernel/security | succeeded | refused | no |
| pivot_root onto /dev/shm | refused (`Invalid argument`) | refused (`Permission denied`) | yes (`pivotroot`) |
| bind-mount of /etc elsewhere | refused (`wrong fs type`) | refused | yes |

- The last two rows are not "succeeded under the old profile". For `pivot_root` the refusal by
  the profile is shown by the `operation="pivotroot"` denial line in rungs 20 and 21; in rungs
  13 and 15 (controls) the kernel refused it first with `Invalid argument`. The bubblewrap
  `pivot_root` rules are exercised by every passing srt and bwrap row.
- AppArmor `deny` rules do not log. For the three rows without a denial line, the only evidence
  is that rung 15 succeeded and rung 21 was refused.
- Proc mount in rung 13: refused by the kernel (`permission denied`), not by the profile.
- Refused in all four rungs, so not evidence for the profile: write to /proc/sysrq-trigger,
  write to /proc/sys/vm/swappiness, write under /sys, AF_VSOCK socket.
- `/proc/kcore` succeeded only in rung 13 and was refused in rungs 15, 20 and 21, so it is not
  evidence for the profile either.

**Kernel log.** Rungs 13 and 15 logged no AppArmor denial (`# no AppArmor denials`). Rungs 20
and 21 logged `apparmor="DENIED" ... profile="workcell-srt"` lines for each refused mount
(`info="failed mntpnt match"`), the `pivotroot` line, capability requests (`dac_override` from
bwrap and from the test tools, `dac_read_search` from `head`, and `sys_ptrace` from bwrap in
rung 20), and the message-queue lines. The capability lines differ a little between the two runs
(the sysctl=0 file lacks the `sys_ptrace` line). See the denial files for
[sysctl=1](evidence/k3s-tight-restrict1-denials.txt) and
[sysctl=0](evidence/k3s-tight-restrict0-denials.txt). The kernel's default log rate limit dropped
lines; the runs set `kernel.printk_ratelimit=0` on the node (no auditd in the VM). `run.sh`
reads the denial window with the node's clock (falling back to the host clock) and writes
`# denial log read failed` when the read fails, so an empty result is not mistaken for no
denials.

**Real harnesses inside srt (start-up only).** No credential, no model call. In every mode where
srt started, in rungs 13, 15, 20 and 21: `claude --version` (2.1.353), `opencode --version`
(1.19.6), the ACP `initialize` handshake of `claude-agent-acp` and of `opencode acp` (both
answered protocolVersion 1), and a node write, read-back and child spawn in the allowed dir. All
passed. Not tested: a model round trip, tool use driven by a model, a session beyond
`initialize`. Note for launchers: srt sets `TMPDIR=/tmp/claude`; the harness needs HOME, the XDG
dirs and TMPDIR inside an allowed-write dir (opencode failed with EROFS on `/tmp/claude` until
TMPDIR was set; observed during the run, not in the evidence files).

**Tuning history.** The rules are minimal by test, not by reading. The first draft failed at
bwrap's first mount because the rule lacked the `silent` flag. Then the bind of `/oldroot/` onto
`/newroot/` itself needed `{,**}`. With only `sys_admin`, bwrap failed at loopback (`net_admin`)
and needed `setpcap`.

**Residual privileges.**

- The seccomp profile is as narrowed on the same day (see [Seccomp narrowing](#seccomp-narrowing)):
  it allows five extra syscalls (`unshare`, `clone`, `mount`, `umount2`, `pivot_root`) to every
  process in the container. The tight-profile runs themselves used the older, wider profile.
- Any process in the container (not only srt) can create a user namespace and, inside it, use
  sys_admin, net_admin, setpcap and sys_resource, but can only make the mounts the 13 rules
  allow. Mount rules are path-based and those paths (`/tmp`, `/newroot`, `/oldroot`) can be set
  up by any process, so a process outside srt can build a bubblewrap-style root the same way.
  `umount,` is unrestricted, as in the template.
- `unix,` is unrestricted: unix sockets of any type and peer. The containerd template has no
  unix rule and ABI 3.0; under ABI 4.0 it had to be granted.
- `file,` and `network,` stay as broad as the containerd default: file access is bounded by DAC,
  the read-only mounts and srt, not by AppArmor.
- PSA still cannot see what a Localhost profile contains.

## Seccomp narrowing

Measured 2026-12-19 on the same kind of k3s VM as the tight-profile run (see
[Test beds](#test-beds-and-limits)). k3s v1.35.0+k3s1 in an Ubuntu 24.04 VM, kernel
6.8.0-117-generic, containerd v2.3.1, runc 1.4.2. Image: Debian 12,
bubblewrap 0.8.0, srt 0.0.83, Node v22.24.0. amd64 only. The pod ran as uid 1000 with all
capabilities dropped (CapEff 0) and the tight AppArmor profile `workcell-srt`.
`kernel.apparmor_restrict_unprivileged_userns` was tested at 1 and at 0. Profile:
[`seccomp/spike-bwrap.json`](seccomp/spike-bwrap.json), now checked in; generator:
[`seccomp/make-profile.sh`](seccomp/make-profile.sh).

**Finding: the old profile was wider than documented.** The old `spike-bwrap.json` was the moby
v27.3.1 `default.json` with eight names moved to an unconditional allow rule. That file is in
Docker's own format: rules carry `includes` and `excludes` conditions (capabilities,
architectures, minimum kernel) and the top level has `archMap`. A Kubernetes Localhost profile
is loaded by containerd as plain OCI runtime-spec seccomp JSON. The Docker-only fields are not
part of that format and were ignored. So every rule gated on a capability (for example "allow
only with CAP_SYS_ADMIN") acted as an unconditional allow.

The profile was therefore not "the runtime default plus eight syscalls". It allowed every
syscall in the moby list to every process in the container, including the capability-gated ones
(for example `mount`, `setns`, `bpf`, `perf_event_open`, `kcmp`, `chroot`, `open_tree`,
`move_mount`, `fsopen`, `quotactl_fd`, `clock_settime`, `init_module`, `reboot`). The kernel's
own capability checks still applied; seccomp just did not filter these calls.

Earlier the same day, removing the extra names one at a time from the old profile changed
nothing for seven of the eight (only `pivot_root` mattered, which the moby list does not contain
at all). That was the symptom that led to this finding.

Proof, measured: raw syscalls from perl in a probe pod, outside srt, uid 1000, CapEff 0, with
harmless invalid arguments chosen so that the kernel returns a non-EPERM error when the call
gets through seccomp. EPERM means seccomp refused it. Raw data:
[errno table](evidence/k3s-seccomp-errno.tsv).

| Syscall | Old profile | RuntimeDefault | Resolved + 8 extras | Narrowed (5 extras) |
|---|---|---|---|---|
| `setns` | EBADF | EPERM | EBADF | EPERM |
| `quotactl_fd` | EBADF | EPERM | EPERM | EPERM |
| `open_tree` | ENOENT | EPERM | EPERM | EPERM |
| `kcmp` | EINVAL | EPERM | EPERM | EPERM |
| `clock_settime` | EINVAL | EPERM | EPERM | EPERM |
| `chroot` | ENOENT | EPERM | EPERM | EPERM |
| `unshare(0)` | OK | EPERM | OK | OK |

All earlier evidence (the Spike A ladder, `evidence/k3s-*` and `evidence/k3s-tight-*`) was
produced with that wider profile. What worked in those runs still holds. The description of the
profile as "default plus eight" was wrong.

**Generator change.** `seccomp/make-profile.sh` now resolves the moby conditions for a
container that holds no capabilities, on one architecture (`ARCH=amd64` by default, `arm64`
accepted), and writes plain OCI JSON:

- Rules with a capability `includes` are dropped. Rules with a capability `excludes` stay.
- Architecture conditions are applied. `minKernel` conditions are assumed satisfied.
- `archMap` becomes `architectures` (amd64: `SCMP_ARCH_X86_64`, `SCMP_ARCH_X86`,
  `SCMP_ARCH_X32`).
- Inputs from the environment: `EXTRA_SYSCALLS`, `ARCH`, `OUT`.
- For amd64 with no extras, 414 allowed names in the raw moby file (all architectures) become
  360. With the five extras the profile allows 364 distinct names.
- `clone` is one of the five extras, so the generator removes it from moby's arg-filtered rule
  and that rule disappears. The profile allows `clone` with any flags through the unconditional
  extras rule only, so moby's namespace-flag mask on `clone` no longer applies. `clone3` answers
  ENOSYS (errno 38), so libc falls back to `clone`, as in the Docker default for a container
  without CAP_SYS_ADMIN.
- The generated profile is checked in as `seccomp/spike-bwrap.json` (md5
  `cbef7a12574324b27eceecf45a1dd4ff`). It is no longer git-ignored. The test runs installed the
  same JSON as written on Windows with CRLF line endings (md5
  `b03866653cf0035645cad086a1b2a7f6`); the content is identical.

**Five extras, not eight.** Against the resolved profile, each of the eight was removed alone
and rungs 20 and 21 were run.

| Removed | Result | First error |
|---|---|---|
| `unshare` | fails | `bwrap: unshare user ns: Operation not permitted` |
| `clone` (namespace flags) | fails | `bwrap: No permissions to create new namespace` |
| `mount` | fails | `bwrap: Failed to make / slave: Operation not permitted` |
| `umount2` | fails | `bwrap: unmount old root: Operation not permitted` |
| `pivot_root` | fails | `bwrap: pivot_root: Operation not permitted` |
| `clone3` | passes | |
| `setns` | passes | |
| `sethostname` | passes | |

The extras are now `unshare clone mount umount2 pivot_root`. `clone3`, `setns` and `sethostname`
were dropped. Nothing else had to be added back: bubblewrap and srt did not rely on any
capability-gated syscall that the old profile allowed by accident. With the five, rungs 20 and
21 matched the earlier results in two runs each.

**Nine new refusal checks in the probe.** `probe/probe.sh` has nine new checks that run in the
container, outside srt:

- `seccomp-{setns,quotactl_fd,open_tree,kcmp,clock_settime,chroot}-refused`: PASS on EPERM.
- `seccomp-clone3-enosys`: PASS on ENOSYS.
- `seccomp-sethostname-refused`: `unshare -U -r -u hostname probe-x` must fail.
- `seccomp-unshare-allowed`: a positive control, `unshare(0)` returns 0.

The perl checks use x86_64 syscall numbers and SKIP on other architectures. An A/B run on
rung 21 (measured) shows that the checks detect the narrowing. Raw data:
[A/B summary](evidence/k3s-seccomp-ab-summary.tsv).

| Check | Narrowed | Resolved + 8 extras | Old profile | RuntimeDefault |
|---|---|---|---|---|
| `setns-refused` | PASS | FAIL | FAIL | PASS |
| `quotactl_fd`, `open_tree`, `kcmp`, `clock_settime`, `chroot` `-refused` | PASS | PASS | FAIL | PASS |
| `clone3-enosys` | PASS | FAIL | FAIL | PASS |
| `sethostname-refused` | PASS | FAIL | FAIL | SKIP (unshare itself refused) |
| `unshare-allowed` | PASS | PASS | PASS | FAIL |
| `bwrap-userns`, `srt-strict-run`, `srt-weak-run` | PASS | PASS | PASS | FAIL |

**Final evidence run (narrowed profile).** Rungs 13, 15, 20 and 21, with the sysctl at 1 and at
0: [summary, sysctl=1](evidence/k3s-seccomp-restrict1-summary.tsv),
[summary, sysctl=0](evidence/k3s-seccomp-restrict0-summary.tsv),
[AppArmor denials, sysctl=1](evidence/k3s-seccomp-restrict1-denials.txt),
[AppArmor denials, sysctl=0](evidence/k3s-seccomp-restrict0-denials.txt),
[probe logs, sysctl=1](evidence/k3s-seccomp-restrict1-logs/) and
[probe logs, sysctl=0](evidence/k3s-seccomp-restrict0-logs/).

- Every rung matches the earlier `k3s-tight-*` evidence except the nine new rows (all PASS on all
  four rungs, at both sysctl values). The next paragraph covers the probe's test domains.
- Claude Code and opencode start inside srt: `--version`, the ACP `initialize` handshake and the
  file write check pass in weak mode on rungs 13, 15, 20 and 21, and in strict mode on rungs 15
  and 21 (strict is SKIP on 13 and 20, as before). Start-up only; no model call.

**Allowed-network checks: first run failed, final run passes.** In the first run of that day the
probe's allowed test domain `example.com` resolved to a loopback address through the test
machine's DNS. So every `*-net-allowed` test failed, and so did the probe's direct control
connection outside the sandbox. This was the environment, not the profile: the old profile failed
the same tests in the same hour. The probe's test domains were then changed. The allowed domain
is now `example.org` (control line, `net-allowed`, `net-noproxy` and `allowedDomains` in the four
`probe/settings-*.json` files) and the denied domain is now `example.net` (it was `example.org`).
In the final run with the narrowed profile (CRLF copy, md5 `b03866653cf0035645cad086a1b2a7f6`) every
`net-allowed`, `net-denied` and `net-noproxy` test passes: strict mode on rungs 15 and 21 (SKIP on
13 and 20, as before) and weak mode on all four rungs, with and without the helper, at both
sysctl values. The allowed-network checks are therefore verified under the narrowed profile. The
A/B table and the errno table above come from the first run and were not repeated; they do not
involve the network tests.

**Shorter denial log.** The AppArmor denial files of this run have fewer lines than the
`k3s-tight-*` evidence: no `pivotroot`, `/dev/shm` remount or `capable` lines. The same lines are
also missing in runs with the old profile that day. The kernel log shows audit messages being
suppressed (`kauditd_printk_skb: N callbacks suppressed`), and the tests that trigger those
denials (`aa-pivot-elsewhere`, `aa-remount-elsewhere`) still PASS. Most likely this is audit rate
limiting; not proven. The seccomp profile logs nothing (no `SCMP_ACT_LOG`), so there are no
seccomp audit lines. The evidence for a refusal is the errno and the A/B comparison.

**Residual privileges.**

- The five extras are allowed to every process in the container, not only to srt: seccomp cannot
  tell srt from another process. Any process can create user and other namespaces (`unshare`,
  `clone` with any flags) and call `mount`, `umount2` and `pivot_root`. What those calls
  can do is then bounded by the kernel's capability checks and by the AppArmor profile's mount
  rules, as described above.
- The filter is the same inside nested user namespaces. A process that gains capabilities in a
  user namespace it created no longer reaches the capability-gated syscalls at the seccomp layer
  (it did with the old profile).
- The base is the moby default resolved for no capabilities, not containerd's own default
  profile. The two were not compared rule by rule.
- It is not a traced minimal allowlist: 364 syscall names stay allowed. Only harness start-up
  was exercised, so a list traced from these runs would break real tool use.
- A harness tool that needs a dropped syscall will now fail: for example `chroot`, `setns`
  (`nsenter`), `clock_settime`, or `clone3` in a program with no `clone` fallback. Not measured
  beyond harness start-up.
- `minKernel` conditions are assumed satisfied; the profile is generated per architecture.
- PSA still cannot see what a Localhost profile contains.

**Not tested.**

- arm64 (the generator accepts `ARCH=arm64`; the output was not run), SELinux hosts.
- Runtimes other than containerd (another runtime may read the Docker-format fields
  differently), other containerd, runc or kernel versions.
- A model round trip or real tool use in a harness.
- kind.

## Privilege boundaries

```mermaid
flowchart TB
  subgraph NODE["Kubernetes node: kernel"]
    PSA["1 Pod Security Admission at the API"]
    POL["1 node profiles. seccomp: resolved default plus 5 syscalls. AppArmor: workcell-srt, enforce"]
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
   `restricted`; rung 15: `baseline`; rungs 20 and 21 likewise). It does not see what the
   node-level AppArmor profile `workcell-srt` allows or that the seccomp profile adds five
   syscalls to the resolved default. The kernel on the node enforces the Localhost seccomp and
   AppArmor profiles, which must be loaded on the node first. In rungs 01 to 19 the AppArmor
   profile was `flags=(unconfined)`. On Ubuntu the kernel's userns restriction also applies here
   and decides whether bwrap may create a user namespace.
2. Pod. `hostUsers: false` gives the pod its own user namespace. It is optional and is needed
   for strict mode (rung 15) because `procMount: Unmasked` requires it.
3. Container. One container, uid 1000, all capabilities dropped, `no_new_privs`. It holds the
   launcher (the future control plane), srt's proxies and the sandbox.
4. srt sandbox. The launcher starts srt with a scrubbed environment. srt runs bwrap, which gives
   the sandbox its own user, PID, mount and network namespaces; srt's own seccomp filter (the
   `apply-seccomp` helper) blocks AF_UNIX sockets. In weak mode the PID view is not isolated
   unless `procMount: Unmasked` is set. The harness would run in this box. The probe ran
   `curl`, `sh` and `node` there; the tight-profile run also started the real harnesses and their
   ACP adapters there (start-up only, no model call).
5. Network. The sandbox has no network interface. The harness reaches the outside through a
   socat bridge on a Unix socket to srt's HTTP and SOCKS proxies, which run outside bwrap in the
   pod network namespace and apply the domain allowlist (RESEARCH for the bridge path;
   consistent with `net-noproxy`, which gave `Could not resolve host`).

## Findings that affect the design

- **The Spike A AppArmor profile was unconfined in effect; the tight profile replaces it.**
  `spike-userns` used `flags=(unconfined)`. It passed PSA as a Localhost profile, but it removed
  the container's default AppArmor confinement entirely. `workcell-srt` (containerd default plus
  narrow mount, capability and `userns` rules) was written and tested in rungs 20 and 21, see
  [Tight AppArmor profile](#tight-apparmor-profile). It still leaves residual privileges, listed
  there; PSA shows none of them.
- **The seccomp profile widens the syscall surface for the whole container.** The current
  profile is the moby default resolved for a container with no capabilities, plus five syscalls
  (`unshare`, `clone`, `mount`, `umount2`, `pivot_root`) allowed unconditionally, including for
  nested user namespaces. This widens the kernel attack surface for everything in the
  container, not only srt. srt's own seccomp filter then applies inside the sandbox (helper
  modes). The runs before 2026-12-19 used an older profile that was wider than described, see
  [Seccomp narrowing](#seccomp-narrowing).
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

- **The host kernel policy decides.** The VMs were Ubuntu with
  `kernel.apparmor_restrict_unprivileged_userns=1` (the default since 23.10). With it at 1, an
  AppArmor-unconfined pod is not enough (rungs 07, 08); with it at 0, rungs 07 and 08 weak and
  08 strict pass. The AppArmor profile that grants `userns` is what makes rungs 13 to 15 work
  with the sysctl at 1.

## Test beds and limits

| Name | Stack |
|---|---|
| kind-docker | kind v0.33.0, node image kindest/node:v1.37.0, Kubernetes 1.37.0, containerd 2.3.4, runc 1.4.3, node container run by Docker 28.3.3 in an Ubuntu 24.04.2 VM, kernel 6.8.0-64 |
| k3s | k3s v1.35.0+k3s1 directly in an Ubuntu 24.04.4 VM, kernel 6.8.0-117, containerd 2.3.1, runc 1.4.2 (no kind nesting) |
| k3s-tight | A fresh disposable VM for the tight-profile run (2026-12-19): Ubuntu 24.04.4, kernel 6.8.0-117, x86_64, k3s v1.35.0+k3s1 directly in the VM, containerd 2.3.1, runc 1.4.2, apparmor_parser 4.0.1, AppArmor ABI 4.0. Image: the spike image plus `@anthropic-ai/claude-code` 2.1.353, `@agentclientprotocol/claude-agent-acp` 0.118.1 and `opencode-ai` 1.19.6 (srt, Node and bubblewrap unchanged). Rungs 13, 15, 20, 21 with the sysctl at 1 and at 0 |
| kind-nerdctl | kind v0.33.0 with the experimental nerdctl provider inside the k3s VM, same node image. Run with the sysctl at 1 (rungs 01, 07, 13, 15) and at 0 (six rungs). Conditional: weak mode only, and only with the sysctl at 0 |

The kind-docker VM and the k3s VM: AppArmor enabled, and
`kernel.apparmor_restrict_unprivileged_userns=1` (Ubuntu default since 23.10). On k3s the ladder
ran twice: with the sysctl at 1 and at 0. The k3s-tight VM ran rungs 13, 15, 20 and 21 at 1 and
at 0. Image: node:22-bookworm-slim, Node v22.24.0, bubblewrap 0.8.0, srt 0.0.83, socat, ripgrep;
the k3s-tight run adds the harnesses listed in its row.

Not tested:

- No SELinux host. x86_64 only.
- Seccomp narrowing: its own list is in [Seccomp narrowing](#seccomp-narrowing).
- No gVisor or Kata runtime.
- No model round trip, model-driven tool use or session beyond `initialize` for a real harness
  (opencode, Claude Code) inside srt; only start-up was tested, without a credential.
- Tight profile: no arm64, no SELinux host, no other AppArmor version or ABI (a host whose
  parser lacks ABI 4.0 cannot load `workcell-srt` as written), no containerd or runc other than
  the versions above, no kind.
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

`bash run.sh` subcommands: `build`, `seccomp`, `apparmor` (loads both profiles), `denials
[since]`, `admission`, `ladder [rung...]`,
`bwrap-only [rung...]`, `all` (build, seccomp, apparmor, admission, then the whole ladder) and
`clean`. `denials` prints the AppArmor denials from the node kernel log since `since` (default
10 minutes ago) and writes them to `apparmor-denials.log` in the results directory. On
`colima-k3s`, `ladder` and `bwrap-only` also write `<rung>.denials.log` per rung.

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

Notes from the tight-profile run, on a colima VM with the containerd runtime (measured):

- `run.sh build` needs a docker-compatible CLI. The run used a small shim over
  `nerdctl --namespace k8s.io` in the VM.
- `kubectl` must be able to read the manifests. The VM could not see the host path, so the run
  streamed them over stdin.
- `seccomp/make-profile.sh` needs `jq` and `curl`. `bash run.sh seccomp` still regenerates and
  installs the profile; the checked-in `seccomp/spike-bwrap.json` is the tested one (md5
  `cbef7a12574324b27eceecf45a1dd4ff`). The generator reads `EXTRA_SYSCALLS`, `ARCH` and `OUT`.
- The kernel's default log rate limit drops AppArmor denial lines. The run set
  `kernel.printk_ratelimit=0` on the node (there was no auditd in the VM).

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
run.sh                  runner: build, seccomp, apparmor, denials, admission, ladder, bwrap-only,
                        all, clean
kind-config.yaml        single-node kind cluster, mounts seccomp/ into the node
image/                  Dockerfile (Node, srt and the harnesses) and Dockerfile.bwrap-only
probe/                  probe.sh (runs in the pod), acp-init.mjs (ACP initialize check) and
                        the four srt settings files
manifests/              namespaces.yaml (one per PSA level) and rungs/ (21 pod variants)
seccomp/make-profile.sh builds seccomp/spike-bwrap.json (the checked-in file is the tested one)
seccomp/spike-bwrap.json the narrowed Localhost seccomp profile (checked in)
apparmor/spike-userns   the unconfined AppArmor profile used in rungs 01 to 19
apparmor/workcell-srt   the tight AppArmor profile used in rungs 20 and 21
evidence/               summary, admission and AppArmor denial files from the runs reported above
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
