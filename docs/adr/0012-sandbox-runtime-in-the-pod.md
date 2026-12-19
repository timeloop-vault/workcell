# 0012. Sandbox runtime in the pod: srt with custom seccomp and AppArmor profiles

- Status: Accepted
- Date: 2026-12-18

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
- **Follow-ups, done on acceptance.** `docs/architecture.md` and the roadmap were updated, and
  ADR-0006 got a dated pointer to this ADR. Open: investigate narrowing the seccomp profile
  (roadmap item).
