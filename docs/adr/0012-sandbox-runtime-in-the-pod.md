# 0012. Sandbox runtime in the pod: srt with custom seccomp and AppArmor profiles

- Status: Accepted
- Date: 2026-12-18
- Amended: 2026-12-20 (ADR-0022, Accepted: rule 1, the container starts as root with two added
  capabilities; the AppArmor profile gains `setuid setgid`)
- Amended: 2026-12-23 (ADR-0035, Accepted: the AppArmor mount rules and the measured versions, for
  bubblewrap 0.12.0)

## Context

The evidence is in Spike A ([README](../../spikes/sandbox-in-pod/README.md)), with full tables
and reproduction steps.

[ADR-0001](0001-one-container.md) puts everything in one container and leaves one
question open: can the sandbox tool run inside a pod, and with what privileges?
[ADR-0006](0006-implementation-language-rust.md) leaves a second one: does srt (Anthropic
sandbox-runtime) force Node into the image? The architecture doc lists both as open questions. A
third one follows from [ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md): do srt's own
proxies work as the in-sandbox allowlist, under the edge egress?

"Sandbox" here means the srt instance that wraps a harness, not the container.

Update 2026-12-23 (bubblewrap 0.12.0): the measurements in this ADR were made with bubblewrap
0.8.0, which has a known sandbox escape (CVE-2026-87766). bubblewrap 0.12.0 needs one more
AppArmor mount rule and group-readable session parents. See
[ADR-0035](0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md) (Accepted).

Spike A ran a ladder of 19 pod variants (and a few extra raw-bubblewrap rows) on k3s v1.35.0 in
an Ubuntu 24.04 VM, with the host sysctl `kernel.apparmor_restrict_unprivileged_userns` at 1
(the Ubuntu default) and at 0. The image was node:22-bookworm-slim with Node v22.24.0,
bubblewrap 0.8.0 and srt 0.0.83. It was x86_64 only. Measured results:

- **Blockers.** srt did not start under the runtime default seccomp profile, nor under the
  container runtime's default AppArmor profile, nor with a masked `/proc` in strict mode. On
  hosts with the Ubuntu userns restriction, AppArmor must also grant `userns`. Each blocker
  produced its own bubblewrap error.
- **Rung 13 (weak mode).** uid 1000, no capabilities, `allowPrivilegeEscalation: false`, a
  Localhost seccomp profile (the moby v27.3.1 default plus an unconditional allow for unshare,
  clone, clone3, setns, mount, umount2, pivot_root and sethostname) and a Localhost AppArmor
  profile. Admitted by Pod Security `restricted`, but the AppArmor profile used in Spike A was
  `flags=(unconfined)`, so it removed the container's default AppArmor confinement, and the
  seccomp profile allows eight extra syscalls for every process in the container. Pod Security
  Admission shows neither. srt started in weak mode with the helper.
- **Rung 15 (strict mode).** Rung 13 plus `hostUsers: false` and `procMount: Unmasked`. Admitted
  by `baseline`, rejected by `restricted` (because of `procMount`). The same two caveats applied
  in Spike A: the AppArmor profile was `flags=(unconfined)` and the seccomp profile allows eight
  extra syscalls for every process in the container; Pod Security Admission shows neither. srt
  started in strict mode. Needs Kubernetes 1.33 or later (read from the Kubernetes documentation,
  not measured; the spike ran user-namespaced pods only on k3s 1.35) with user-namespace support
  in runtime and kernel.

  Update 2026-12-19 (seccomp narrowing): the profile used in rungs 13 and 15 was wider than
  described above. See [Seccomp narrowing](#seccomp-narrowing-measured-2026-12-19).
- **Capabilities do not help.** Adding SYS_ADMIN, even inside a pod user namespace, never made a
  failing rung pass. With the runtime default seccomp profile, `pivot_root` stays blocked.
  `privileged: true` is not enough on a host with the Ubuntu userns restriction; it passed only
  with the sysctl at 0.
- **Behaviour.** In every rung where srt started with its helper, all ten behaviour checks
  passed: allowed and denied domains, no direct network, no API-server access, write allowed only
  in the allowed dir, writes outside and in deny dirs refused, a denied read path hidden,
  AF_UNIX sockets blocked, and another process's `environ` unreadable. Without the helper
  (`allowAllUnixSockets`), nine passed and the Unix socket check failed.
- **Process visibility.** Strict mode gives the sandbox its own PID view. Weak mode without
  `procMount: Unmasked` shows the pod's `/proc`: a sandboxed process can list every process in
  the container and read its command line, but not its environment, and cannot signal it.
- **Environment.** srt passes the caller's whole environment into the sandbox. With `env -i`
  in front, srt still ran and a canary variable was gone.
- **Node.** srt 0.0.83 needs Node 22.12 or later and publishes no standalone binary (read from
  the npm registry and README, not run). Node plus srt cost about 65 MB of content (101.8 MB
  against 36.5 MB for an image with only bubblewrap, socat and ripgrep) and about 262 MB on disk
  (406 MB against 144 MB). The package count (116) is the same in both images.
- **kind.** On kind, srt started in no rung with the host userns restriction on. With the
  restriction off (sysctl 0, kind v0.33.0 on the nerdctl provider), weak mode started with the
  Localhost seccomp profile alone (10 of 10 checks), and strict mode started only in the
  privileged pod. Pods with `hostUsers: false` did not start on kind-in-Docker, and the kind
  node did not see AppArmor under the nerdctl provider, so Localhost AppArmor profiles could not
  be used and pods there had no AppArmor profile at all. kind provides neither least-privilege
  route.

### Tight AppArmor profile (measured 2026-12-19)

After Spike A, a tight profile `workcell-srt`
([`apparmor/workcell-srt`](../../spikes/sandbox-in-pod/apparmor/workcell-srt)) was written and
tested. Details, tables and reproduction steps are in the
[README](../../spikes/sandbox-in-pod/README.md#tight-apparmor-profile). Raw data is in
[`evidence/`](../../spikes/sandbox-in-pod/evidence/) (`k3s-tight-*`, including the per-rung
probe logs and the kernel denial lines).

- **Test bed.** A fresh disposable VM: Ubuntu 24.04.4, kernel 6.8.0-117, x86_64, k3s v1.35.0+k3s1
  directly in the VM, containerd 2.3.1, runc 1.4.2, apparmor_parser 4.0.1, AppArmor ABI 4.0. The
  image was the spike image plus `@anthropic-ai/claude-code` 2.1.353,
  `@agentclientprotocol/claude-agent-acp` 0.118.1 and `opencode-ai` 1.19.6. Rungs 13, 15, 20 and
  21 ran with `kernel.apparmor_restrict_unprivileged_userns` at 1 and at 0. The two summaries are
  byte-identical.
- **The profile.** Enforce mode, not unconfined. It is the containerd v2.3 default container
  profile (RESEARCH: the template was read from containerd v2.3.8 source; the node ran 2.3.1)
  with these differences. `deny mount,` is replaced by 13 narrow rules for the mount, remount and
  pivot_root steps that bubblewrap 0.8.0 and srt's apply-seccomp make, on bubblewrap's own paths
  only (`/`, `/tmp/`, `/tmp/newroot/`, `/oldroot/`, `/newroot/**`, `/proc/`). `capability,` is
  narrowed to `sys_admin net_admin setpcap sys_resource`; these apply only inside the user
  namespaces bwrap and apply-seccomp create. The pod still has all capabilities dropped: CapEff
  is 0 in the container and inside the sandbox in every mode. bwrap also asks for `sys_ptrace`
  and `dac_override`; they are denied and it works without them. `userns create,` is added, and
  `unix,` (unix sockets of any type and peer; the template has no unix rule and ABI 3.0, and
  under ABI 4.0 it had to be granted). The ABI is 4.0 instead of 3.0, so user namespaces and
  POSIX message queues are mediated; message queues are not allowed (seen as denials from
  `findmnt`; nothing needed them). In `/proc/sys`, only `/proc/sys/user/max_user_*` and, as in
  the template, `/proc/sys/kernel/shm*` are writable. The first is needed because srt's helper
  writes `max_user_namespaces=0` inside the sandbox to forbid nested user namespaces; the value
  is per user namespace. `/sys/firmware` and `/sys/kernel/security` are denied as directories
  too (the template only denies what is below them). Everything else is kept from the template.
- **Rung 20 (rung 13 with `workcell-srt`, weak mode) and rung 21 (rung 15 with `workcell-srt`,
  strict mode).** Rung 20 is admitted by `restricted`. Rung 21 is admitted by `baseline` and
  rejected by `restricted` (`procMount`), as rungs 13 and 15. In rung 21 srt started in strict
  and weak mode, with and without the helper. With the helper all ten behaviour checks passed in
  both modes. Without it nine passed and `unix-blocked` failed, as in rung 15. Rung 20 in weak
  mode matched rung 13 (10 of 10 with helper). Rung 20 in strict mode fails with
  `bwrap: Can't mount proc on /newroot/proc: Operation not permitted`, as rung 13 (masked
  `/proc`; not the profile).
- **Limits inside srt.** New per-mode checks. With the helper, in strict mode and in weak mode
  in rungs 15 and 21, `max_user_namespaces` is 0 inside the sandbox and a nested
  `unshare --user` is refused. In weak mode in rungs 13 and 20 the value stays 2147483647 under
  both profiles (without `procMount: Unmasked` the write does not take effect: environment, not
  the profile); the nested `unshare --user` is still refused there, by seccomp. Without the
  helper the value is 2147483647 wherever srt started, and in weak mode a nested user namespace
  was created (all four rungs). That is one more reason for decision 5. Observed while tuning,
  not in the evidence files: under the template's `/proc/sys` deny, or without `sys_resource`,
  the write failed silently and the value inside the sandbox stayed 2147483647 in rung 21.
- **Denied-operation checks (`aa-*`).** Run in the container outside srt, each inside a fresh
  user and mount namespace holding CAP_SYS_ADMIN. Controls (plain `unshare --user`, a mount and
  a PID namespace) succeeded in all four rungs. With the old unconfined profile (rung 15) these
  succeeded and with `workcell-srt` (rung 21) they were refused: a tmpfs mount elsewhere, a proc
  mount elsewhere and a remount of `/dev/shm` (each with an `apparmor="DENIED"` kernel line,
  `info="failed mntpnt match"`), and, with no kernel line because AppArmor `deny` rules do not
  log, an AF_ALG socket and listing `/sys/firmware` and `/sys/kernel/security`. `pivot_root`
  onto `/dev/shm` was refused with `Permission denied` and an `operation="pivotroot"` kernel line
  in rungs 20 and 21; in rungs 13 and 15 the kernel refused it with `Invalid argument`. So there
  the refusal is shown by the denial line, not by a control that succeeds. The bubblewrap
  `pivot_root` rules are exercised by every passing srt and bwrap row. A bind-mount of `/etc`
  was refused in all four rungs (`wrong fs type` in 13 and 15; a denial line in 20 and 21).
  Refused in all four rungs, so not evidence for the profile: writes to `/proc/sysrq-trigger`,
  `/proc/sys/vm/swappiness` and under `/sys`, and an AF_VSOCK socket. `/proc/kcore` succeeded
  only in rung 13 and was refused in rungs 15, 20 and 21, so it is not evidence either.
  Rungs 13 and 15 logged no AppArmor denial.
- **Real harnesses inside srt, start-up only.** In every mode where srt started, in rungs 13, 15,
  20 and 21, with no credential and no model call: `claude --version` (2.1.353),
  `opencode --version` (1.19.6), the ACP `initialize` handshake of `claude-agent-acp` and of
  `opencode acp` (both answered protocolVersion 1), and a node write, read-back and child spawn
  in the allowed dir. All passed. Not tested: a model round trip, tool use driven by a model, a
  session beyond `initialize`. A launcher must set HOME, the XDG dirs and TMPDIR inside an
  allowed-write dir; srt sets `TMPDIR=/tmp/claude`, and opencode failed with EROFS there until
  TMPDIR was set (observed during the run, not in the evidence files).
- **Tuning history.** The rules are minimal by test, not by reading. The first draft failed at
  bwrap's first mount because the rule lacked the `silent` flag; the bind of `/oldroot/` onto
  `/newroot/` itself then needed `{,**}`; with only `sys_admin` bwrap failed at loopback
  (`net_admin`) and also needed `setpcap`.

### Seccomp narrowing (measured 2026-12-19)

After the tight AppArmor profile, the seccomp profile was narrowed. Details, tables and
reproduction steps are in the [README](../../spikes/sandbox-in-pod/README.md). Raw data is in
[`evidence/`](../../spikes/sandbox-in-pod/evidence/): `k3s-seccomp-restrict0-summary.tsv`,
[`k3s-seccomp-restrict1-summary.tsv`](../../spikes/sandbox-in-pod/evidence/k3s-seccomp-restrict1-summary.tsv),
the matching `-denials.txt` and `-logs/`, `k3s-seccomp-ab-summary.tsv` and
`k3s-seccomp-errno.tsv`.

- **Test bed.** k3s v1.35.0+k3s1 in an Ubuntu 24.04 VM, kernel 6.8.0-117-generic, containerd
  v2.3.1, runc 1.4.2. Image: Debian 12, bubblewrap 0.8.0, srt 0.0.83, Node
  v22.24.0. amd64 only. `kernel.apparmor_restrict_unprivileged_userns` at 1 and at 0. Pod: uid
  1000, all capabilities dropped (CapEff 0), the `workcell-srt` AppArmor profile.
- **The profile in use until now was wider than this ADR stated.** `seccomp/spike-bwrap.json`
  was the moby v27.3.1 `default.json` with eight names moved to an unconditional allow rule. That
  file is in Docker's own format: rules carry `includes` and `excludes` conditions (capabilities,
  architectures, minimum kernel) and the top level has `archMap`. A Kubernetes Localhost profile
  is loaded by containerd as plain OCI runtime-spec seccomp JSON. The Docker-only fields are not
  part of that format and were ignored, so every rule gated on a capability (for example "allow
  only with CAP_SYS_ADMIN") acted as an unconditional allow. The profile was therefore not "the
  runtime default plus eight syscalls". It allowed every syscall in the moby list, including the
  capability-gated ones (for example `mount`, `setns`, `bpf`, `perf_event_open`, `kcmp`,
  `chroot`, `open_tree`, `move_mount`, `fsopen`, `quotactl_fd`, `clock_settime`, `init_module`,
  `reboot`), to every process in the container. The kernel's own capability checks still
  applied. Seccomp did not filter these calls.
- **How it was found.** Earlier on the same day, removing the extra names one at a time from the
  old profile changed nothing for seven of the eight (the eighth, `pivot_root`, is not in the
  moby list at all). Measured proof: raw syscalls from perl in a probe pod, outside srt, uid
  1000, CapEff 0, with harmless invalid arguments chosen so the kernel returns a non-EPERM error
  when it is reached.

  | syscall | old profile | RuntimeDefault | resolved + 8 extras | narrowed (5 extras) |
  |---|---|---|---|---|
  | setns | EBADF | EPERM | EBADF | EPERM |
  | quotactl_fd | EBADF | EPERM | EPERM | EPERM |
  | open_tree | ENOENT | EPERM | EPERM | EPERM |
  | kcmp | EINVAL | EPERM | EPERM | EPERM |
  | clock_settime | EINVAL | EPERM | EPERM | EPERM |
  | chroot | ENOENT | EPERM | EPERM | EPERM |
  | unshare(0) | OK | EPERM | OK | OK |

- **Earlier evidence used the wider profile.** All earlier evidence (the Spike A ladder,
  `evidence/k3s-*` and `k3s-tight-*`) was produced with the old, wider profile. What worked in
  those runs still holds. The description of the profile as "the runtime default plus eight
  syscalls", here in Context (rungs 13 and 15) and in the Decision, was wrong.
- **The generator now resolves the conditions.** `seccomp/make-profile.sh` resolves the moby
  conditions for a container that holds no capabilities, on one architecture (`ARCH=amd64` by
  default, `arm64` accepted), and writes plain OCI JSON. Rules with a capability `includes` are
  dropped. Rules with a capability `excludes` stay. Architecture conditions are applied.
  `minKernel` conditions are assumed satisfied. `archMap` becomes `architectures` (amd64:
  `SCMP_ARCH_X86_64`, `SCMP_ARCH_X86`, `SCMP_ARCH_X32`). Inputs come from the environment:
  `EXTRA_SYSCALLS`, `ARCH`, `OUT`. For amd64 with no extras, 414 allowed names in the raw moby
  file (all architectures) become 360. With the five extras the profile allows 364 distinct
  names. `clone` is one of the five extras, so the generator removes it from moby's arg-filtered
  rule and that rule disappears. The profile allows `clone` with any flags through the
  unconditional extras rule only, so moby's namespace-flag mask on `clone` no longer applies.
  `clone3` answers ENOSYS (errno 38), so libc falls back to `clone`, as in the Docker default for
  a container without CAP_SYS_ADMIN. The generated profile is checked in as
  `seccomp/spike-bwrap.json` (md5 `cbef7a12574324b27eceecf45a1dd4ff`) and is no longer
  git-ignored. The test runs installed the same JSON as written on Windows with CRLF line
  endings (md5 `b03866653cf0035645cad086a1b2a7f6`); the content is identical.
- **The measured minimum is five extras, not eight.** Against the resolved profile, each of the
  eight was removed alone and rungs 20 and 21 were run.

  | removed | result | first error |
  |---|---|---|
  | unshare | fails | `bwrap: unshare user ns: Operation not permitted` |
  | clone (namespace flags) | fails | `bwrap: No permissions to create new namespace` |
  | mount | fails | `bwrap: Failed to make / slave: Operation not permitted` |
  | umount2 | fails | `bwrap: unmount old root: Operation not permitted` |
  | pivot_root | fails | `bwrap: pivot_root: Operation not permitted` |
  | clone3 | passes | |
  | setns | passes | |
  | sethostname | passes | |

  The extras are now `unshare clone mount umount2 pivot_root`. `clone3`, `setns` and
  `sethostname` were dropped. Nothing had to be added back: bubblewrap and srt did not rely on
  any capability-gated syscall the old profile allowed by accident. With the five, rungs 20 and
  21 matched the earlier results in two runs each.
- **Nine refusal checks in the probe.** `probe/probe.sh` has nine new checks that run in the
  container, outside srt: `seccomp-{setns,quotactl_fd,open_tree,kcmp,clock_settime,chroot}-refused`
  (PASS on EPERM), `seccomp-clone3-enosys` (PASS on ENOSYS), `seccomp-sethostname-refused`
  (`unshare -U -r -u hostname probe-x` must fail) and `seccomp-unshare-allowed` (a positive
  control: `unshare(0)` returns 0). The perl checks use x86_64 syscall numbers and SKIP
  elsewhere. An A/B run on rung 21 (measured) shows the checks detect the narrowing:

  | check | narrowed | resolved + 8 extras | old profile | RuntimeDefault |
  |---|---|---|---|---|
  | setns-refused | PASS | FAIL | FAIL | PASS |
  | quotactl_fd, open_tree, kcmp, clock_settime, chroot -refused | PASS | PASS | FAIL | PASS |
  | clone3-enosys | PASS | FAIL | FAIL | PASS |
  | sethostname-refused | PASS | FAIL | FAIL | SKIP (unshare itself refused) |
  | unshare-allowed | PASS | PASS | PASS | FAIL |
  | bwrap-userns, srt-strict-run, srt-weak-run | PASS | PASS | PASS | FAIL |

- **Final run with the narrowed profile.** Rungs 13, 15, 20 and 21 at sysctl 1 and at 0. Every
  rung matches the earlier `k3s-tight-*` evidence except the nine new rows (all PASS on all four
  rungs, both sysctl values). Claude Code and opencode
  start inside srt: `--version`, the ACP `initialize` handshake and the file write check pass in
  weak mode on rungs 13, 15, 20 and 21 and in strict mode on rungs 15 and 21 (strict is SKIP on
  13 and 20, as before).
- **Allowed-network checks: first run failed, final run passes.** In the first run of that day
  the probe's allowed test domain `example.com` resolved to a loopback address through the test
  machine's DNS, so every `*-net-allowed` test failed, and so did the probe's direct control
  connection outside the sandbox. This was the environment, not the profile: the old profile
  failed the same tests in the same hour. The probe's test domains were changed: the allowed
  domain is now `example.org` and the denied domain is now `example.net`. In the final run with
  the narrowed profile (CRLF copy, md5 `b03866653cf0035645cad086a1b2a7f6`) every `net-allowed`,
  `net-denied` and `net-noproxy` test passes, in strict mode on rungs 15 and 21 and in weak mode
  on all four rungs, with and without the helper. The allowed-network checks are verified under
  the narrowed profile. The A/B and errno tables come from the first run.
- **Shorter AppArmor denial log.** The denial log has fewer lines than the `k3s-tight-*`
  evidence (no `pivotroot`, `/dev/shm` remount or `capable` lines). The same lines are also
  missing in runs with the old profile that day. The kernel log shows audit messages being
  suppressed (`kauditd_printk_skb: N callbacks suppressed`), and the tests that trigger those
  denials (`aa-pivot-elsewhere`, `aa-remount-elsewhere`) still PASS. Most likely this is audit
  rate limiting. Not proven.
- **No seccomp log.** The seccomp profile logs nothing (no `SCMP_ACT_LOG`), so there are no
  seccomp audit lines. The evidence for a refusal is the errno and the A/B comparison.
- **Residual privileges and what was not tested** are listed in Consequences, in the dated
  bullet "Residual privileges after seccomp narrowing".

## Decision

We will run srt as the sandbox that wraps each harness, inside the one container
([ADR-0001](0001-one-container.md)), with these rules.

1. **The pod is unprivileged.** It runs as a non-root uid, with `allowPrivilegeEscalation: false`
   and all capabilities dropped. We never use `privileged: true` or added capabilities such as
   SYS_ADMIN. The spike showed they are not needed once the two profiles below are in place, and
   they are not sufficient without them. Caveat: the seccomp profile allows eight extra syscalls
   for every process in the container, and the AppArmor profile grants user-namespace
   capabilities (see Consequences). Pod Security Admission shows neither, so "admitted by
   `restricted`" is not a statement of low privilege.

   Update 2026-12-19 (seccomp narrowing): "eight extra syscalls" is out of date. The profile now
   allows five extras on top of the resolved default. See
   [Seccomp narrowing](#seccomp-narrowing-measured-2026-12-19).

   Update 2026-12-20 (uid split): [ADR-0022](0022-separate-uids-for-gateway-serve-and-harness.md)
   amends this rule. The container starts as root in the pod's user
   namespace with SETUID and SETGID added, and every long-running process is non-root. The
   "non-root uid" and "no added capabilities" statements and the AppArmor `capability` rule
   (which gains `setuid setgid`) change as that ADR says.
2. **Two node-level profiles ship with Workcell and are installed on the nodes.** A Localhost
   seccomp profile: the runtime default plus unshare, clone, clone3, setns, mount, umount2,
   pivot_root and sethostname. And, on AppArmor hosts, a Localhost AppArmor profile is required:
   `workcell-srt` (enforce mode; the containerd default plus narrow mount, capability and
   userns rules, see Context). Spike A itself used an unconfined profile; that is superseded
   by the tight profile. One deliberate deviation from the containerd template, confirmed by the
   project owner: `/proc/sys/user/max_user_*` is writable and `sys_resource` is granted inside
   user namespaces. srt's helper writes `max_user_namespaces=0` there to forbid nested user
   namespaces in the sandbox; with the template's stricter rule the write fails silently and
   only seccomp blocks them.

   Update 2026-12-19 (seccomp narrowing): the seccomp description in this item was wrong about
   the profile in use. It was the full moby list with its Docker-format conditions ignored. The
   shipped profile is now the moby v27.3.1 default resolved for a container with no
   capabilities, plus `unshare`, `clone`, `mount`, `umount2` and `pivot_root`. `clone3`, `setns`
   and `sethostname` are no longer allowed. The decision (a Localhost seccomp profile) is
   unchanged. See [Seccomp narrowing](#seccomp-narrowing-measured-2026-12-19).
3. **Target deployment: `hostUsers: false` and `procMount: Unmasked`.** srt then runs in its
   strict mode, with its own PID view and a fresh `/proc`. Pod Security `baseline` admits this,
   `restricted` does not. It needs Kubernetes 1.33 or later (read from the Kubernetes
   documentation, not measured; the spike ran user-namespaced pods only on k3s 1.35) with
   user-namespace support in the runtime and the kernel.
4. **Fallback where pod user namespaces are not available: srt's weaker nested mode**
   (`enableWeakerNestedSandbox`). Pod Security `restricted` admits it, with the same caveat as
   item 1: admission does not show the AppArmor profile's rules or the wider seccomp profile.
   It is a documented downgrade: a sandboxed process can list the container's processes and
   read their command lines.

   Update 2026-12-19 (seccomp narrowing): the "wider seccomp profile" in this item is now the
   resolved default plus five syscalls, see item 2 and the Seccomp narrowing section.
5. **srt's helper stays on.** We do not set `allowAllUnixSockets`. Without the helper, AF_UNIX
   sockets are not filtered. Without it, `max_user_namespaces` also stays at its host value
   inside the sandbox and, in weak mode, a nested user namespace can be created (measured).
6. **Whatever launches srt starts it with a scrubbed environment.** No process in the container
   carries a secret in its command line. srt passes the caller's environment through, so this is
   how we keep [ADR-0003](0003-no-secrets-in-the-sandbox.md).
7. **Node stays in the image for now.** srt needs Node 22.12 or later and ships no standalone
   binary. We record the cost below. Driving bubblewrap directly from Rust is an alternative to
   revisit, not chosen now.
8. **kind is not the test bed for sandbox behaviour.** With the host userns restriction on, srt
   started in no kind rung. With it off, only weak mode started, with the Localhost seccomp
   profile. The tested kind setups support neither Localhost AppArmor profiles nor
   `hostUsers: false` pods, so they cannot test the strict, user-namespaced deployment. We test
   on a cluster whose nodes are real hosts or VMs (k3s in a VM in the spike).

**Acceptance condition.** The ADR was Proposed until a tight AppArmor profile (the runtime
default plus the mount, pivot_root and userns rules bubblewrap needs) had been written and
tested. `workcell-srt` and the rung 20 and 21 results above met that condition, and the project
owner accepted the ADR on 2026-12-19. Strict mode is the target; weak mode is the documented
fallback. Node stays in the image for now.

## Alternatives considered

- **A privileged pod, or added SYS_ADMIN.** Does not work on hosts with the Ubuntu userns
  restriction (srt's helper fails there even when privileged), and `baseline` rejects it. With
  the runtime default seccomp profile, SYS_ADMIN still leaves `pivot_root` blocked.
- **Seccomp Unconfined plus AppArmor Unconfined.** Works only where the host does not restrict
  user namespaces. It removes both profiles, so the container loses its default confinement, and
  `baseline` rejects it.
- **Weak mode as the default.** `restricted` admits it, but it exposes the container's process
  list and command lines to the sandbox. We keep it as the fallback, not the target.
- **srt without its helper (`allowAllUnixSockets`).** It starts in more rungs, but AF_UNIX
  sockets are no longer filtered. The spike measured this: the Unix socket check failed.
- **Bubblewrap driven directly from Rust, without srt and Node.** Raw bubblewrap passed its
  namespace tests in every rung where srt started. With the host restriction on, it also passed
  in rungs 10 and 11, where srt with its helper failed. So raw bubblewrap is at least as easy to
  run as srt, and the namespace part looks feasible. It does not include the proxies, the helper
  or the deny paths. We would have to re-implement the domain-filtering HTTP and SOCKS
  proxies, the socat bridge, the seccomp helper and the mandatory deny paths. Not built.
- **A compiled single-binary srt.** Upstream publishes none. It mentions `bun build --compile`
  for a proxy-only build only. Not tried.
- **A sandboxed runtime class such as gVisor or Kata instead of srt.** Not tested. It changes
  the cluster requirements. Read from the upstream issue tracker, not run: issue #605 mentions a
  gVisor backend idea. The spike did not verify it.

## Consequences

- **Cluster requirements.** Nodes must carry the two profiles, for example through a DaemonSet or
  a node provisioning step. This ADR does not decide how they are distributed. Strict mode needs
  Kubernetes 1.33 or later with user namespaces (not measured here, see Context). Namespaces
  must allow `baseline` for strict mode; weak mode fits `restricted`.
- **Residual privileges.** `workcell-srt` is tighter than the unconfined profile Spike A used,
  but it is not the runtime default. State these plainly:
  - The seccomp profile is unchanged. It still allows the eight extra syscalls to every process
    in the container.
    - Update 2026-12-19 (seccomp narrowing): this is out of date. The profile was narrowed to
      the resolved default plus five syscalls. See the dated bullet at the end of this section
      and [Seccomp narrowing](#seccomp-narrowing-measured-2026-12-19).
  - Any process in the container, not only srt, can create a user namespace and, inside it, use
    sys_admin, net_admin, setpcap and sys_resource. It can only make the mounts the 13 rules
    allow. Mount rules are path-based and the paths (`/tmp`, `/newroot`, `/oldroot`) can be set up
    by any process, so a process outside srt can build a bubblewrap-style root the same way.
    `umount,` is unrestricted, as in the template.
  - `file,` and `network,` stay as broad as the containerd default. File access is bounded by
    DAC, the read-only mounts and srt, not by AppArmor.
  - `unix,` is unrestricted: unix sockets of any type and peer. The containerd template has no
    unix rule and ABI 3.0; under ABI 4.0 it had to be granted.
  - Pod Security Admission still cannot see what a Localhost profile contains.
- **The seccomp profile allows the eight syscalls for every process in the container,** including
  for nested user namespaces. That widens the kernel attack surface of the container compared with
  the runtime default, not only for srt. srt's own seccomp filter applies inside the sandbox.
  - Update 2026-12-19 (seccomp narrowing): the profile now allows five extra syscalls, not eight,
    and the base is the resolved default, so the capability-gated syscalls are no longer allowed.
    See [Seccomp narrowing](#seccomp-narrowing-measured-2026-12-19).
- **Host kernel policy matters.** On Ubuntu, `kernel.apparmor_restrict_unprivileged_userns` forces
  the AppArmor profile to grant `userns`; `workcell-srt` does, and results were identical with
  the sysctl at 1 and at 0. A host whose AppArmor parser lacks ABI 4.0 cannot load the profile
  as written. SELinux hosts were not tested.
- **Image cost and attack surface.** About 65 MB of content and 262 MB on disk for Node and srt
  (see Context). The added surface is the Node runtime, npm and srt's four npm dependencies with
  their trees. The OS package count is unchanged. npm (about 18 MB) can be removed from the
  image. Workcell's harnesses may need Node anyway; this was not measured.
- **srt is version 0.0.x and upstream has open issues in exactly this area:** #180, #214, #417,
  #498, #428, #429 and #74 (all open on 2026-12-18; read from the upstream tracker, not run
  here). We pin the srt version and re-run the spike ladder on every upgrade.
- **Scrubbing the environment is on us.** srt does not do it. A launcher that forgets it leaks
  secrets into the sandbox.
- **Not validated:** a model round trip or model-driven tool use in a harness inside srt (only
  start-up and `initialize` were tested), arm64, SELinux hosts, other AppArmor versions or ABIs,
  containerd or runc versions other than the ones above, kind, gVisor or Kata, and a Rust-driven
  bubblewrap.
  - Update 2026-12-19 (seccomp narrowing): also not tested is a comparison against containerd's
    own default profile. See the list in the dated Consequences bullet below.
- **Follow-ups, done on acceptance.** `docs/architecture.md` and the roadmap were updated, and
  ADR-0006 got a dated pointer to this ADR. Open: investigate narrowing the seccomp profile
  (roadmap item).
  - Update 2026-12-19 (seccomp narrowing): that item is done, see
    [Seccomp narrowing](#seccomp-narrowing-measured-2026-12-19).
- **Residual privileges after seccomp narrowing (added 2026-12-19).** These replace the seccomp
  statements in the two bullets above for the current profile. Details are in
  [Seccomp narrowing](#seccomp-narrowing-measured-2026-12-19).
  - The five extra syscalls (`unshare`, `clone`, `mount`, `umount2`, `pivot_root`) are allowed to
    every process in the container, not only to srt. Seccomp cannot tell srt from another
    process. Any process can create user and other namespaces (`unshare`, `clone` with any
    flags) and call `mount`, `umount2` and `pivot_root`. What those calls can do is bounded by
    the kernel's capability checks and by the AppArmor profile's mount rules, as described above.
  - The filter is the same inside nested user namespaces. A process that gains capabilities in a
    user namespace it created no longer reaches the capability-gated syscalls at the seccomp
    layer (it did with the old profile).
  - The base is the moby default resolved for no capabilities, not containerd's own default
    profile. The two were not compared rule by rule.
  - It is not a traced minimal allowlist: 364 syscall names stay allowed. Only harness start-up
    was exercised, so a list traced from these runs would break real tool use.
  - A harness tool that needs a dropped syscall will now fail, for example `chroot`, `setns`
    (`nsenter`), `clock_settime`, or `clone3` in a program with no `clone` fallback. Not
    measured beyond harness start-up.
  - `minKernel` conditions are assumed satisfied. The profile is generated per architecture.
  - Pod Security Admission still cannot see what a Localhost profile contains.
  - Not tested: arm64 (the generator accepts `ARCH=arm64`; the output was not run), SELinux
    hosts, runtimes other than containerd (another runtime may read the Docker-format fields
    differently), other containerd, runc or kernel versions, a model round trip or real tool use
    in a harness, and kind.


## Live run in a plain Docker container, 2026-12-20

Added after acceptance. The decision above is unchanged. A live run of the sandbox in one plain
`docker run` container, with no Kubernetes, answered two items this ADR could only assume. The
script, the flags and the full result are in
[`scripts/live-e2e/README.md`](../../scripts/live-e2e/README.md) (container mode).

- Bed: Docker 29.9.2 on kernel 6.12.118 (recorded in the script's saved output). The host's
  owner reported Debian 13, rootful Docker without userns-remap, cgroup v2, unprivileged user
  namespaces allowed and a daemon-wide `no-new-privileges`; this run did not measure those. The
  container ran as uid 1000 with all
  capabilities dropped, `no-new-privileges`, the `workcell-srt` AppArmor profile and the
  `spike-bwrap.json` seccomp profile. Both profiles are the files of this ADR, unchanged. srt
  0.0.83, bubblewrap 0.8.0.
- Does bubblewrap get a user namespace of its own without `hostUsers: false`? Yes, with and
  without the next flag. Unprivileged user namespaces are enough. That setuid bubblewrap could
  not work under `no-new-privileges` is reasoning, not tested.
- Can it mount a fresh `/proc`? Not with Docker's default masked paths: `bwrap: Can't mount proc
  on /newroot/proc: Operation not permitted`. With `--security-opt systempaths=unconfined`, the
  Docker equivalent of `procMount: Unmasked`, it can, and srt runs a command. srt ran only with
  that flag.
- Recorded in the script's saved output: the probe answers for (a), (b) and srt, and the identity
  `uid_map`. The next bullets say where each remaining fact comes from.
- The only AppArmor audit lines (in the probe output) were `sys_ptrace` denials from `bwrap`, which
  the profile already expects. Neither profile was changed.
- `--init` was needed. Observed by hand during the run, not in the saved output: without it, an
  earlier attempt's `down` reported a process still running (zombies), and with it `down` did
  not. The pod has a pause process for this.
- The container has no user namespace of its own. Its `uid_map` is the identity map, so uid 1000 in
  the container is uid 1000 on the host (the `uid_map` is in the saved output). Observed by hand,
  not in the saved output: files written to a bind mount showed up owned by the host's uid-1000
  account in a directory listing on the host. The harness still runs inside srt's own user
  namespace, as a non-root uid with no capabilities and `no-new-privileges`. This is weaker than a
  pod with `hostUsers: false`: a process that escaped the container would be a real host uid, not an
  unmapped one.
- A real Claude Code step through the engine and a real model round trip also worked in this
  container. Five of the six live checks passed and one (opencode 2.x) was not run.
- Not tested: userns-remap and rootless Docker (either would give the container its own user
  namespace; the host's owner ruled out changes to the daemon configuration), a uid that maps to no
  host account, other hosts and kernels, arm64, SELinux. One run, one host.
