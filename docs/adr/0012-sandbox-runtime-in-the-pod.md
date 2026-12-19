# 0012. Sandbox runtime in the pod: srt with custom seccomp and AppArmor profiles

- Status: Proposed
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

The spike ran a ladder of 19 pod variants (and a few extra raw-bubblewrap rows) on k3s v1.35.0 in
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
  profile. Admitted by Pod Security `restricted`, but the AppArmor profile used in the spike is
  `flags=(unconfined)`, so it removes the container's default AppArmor confinement, and the
  seccomp profile allows eight extra syscalls for every process in the container. Pod Security
  Admission shows neither. srt started in weak mode with the helper.
- **Rung 15 (strict mode).** Rung 13 plus `hostUsers: false` and `procMount: Unmasked`. Admitted
  by `baseline`, rejected by `restricted` (because of `procMount`). The same two caveats apply:
  the AppArmor profile is `flags=(unconfined)` and the seccomp profile allows eight extra
  syscalls for every process in the container; Pod Security Admission shows neither. srt started
  in strict mode. Needs Kubernetes 1.33 or later (read from the Kubernetes documentation, not
  measured; the spike ran user-namespaced pods only on k3s 1.35) with user-namespace support in
  runtime and kernel.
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

## Decision

We will run srt as the sandbox that wraps each harness, inside the one container
([ADR-0001](0001-one-container.md)), with these rules.

1. **The pod is unprivileged.** It runs as a non-root uid, with `allowPrivilegeEscalation: false`
   and all capabilities dropped. We never use `privileged: true` or added capabilities such as
   SYS_ADMIN. The spike showed they are not needed once the two profiles below are in place, and
   they are not sufficient without them. Caveat: the only AppArmor profile tested is
   `flags=(unconfined)`, which removes the container's default AppArmor confinement, and the
   seccomp profile allows eight extra syscalls for every process in the container. Pod Security
   Admission shows neither, so "admitted by `restricted`" is not a statement of low privilege.
2. **Two node-level profiles ship with Workcell and are installed on the nodes.** A Localhost
   seccomp profile: the runtime default plus unshare, clone, clone3, setns, mount, umount2,
   pivot_root and sethostname. And, on AppArmor hosts, a Localhost AppArmor profile is required.
   The only one tested is `flags=(unconfined)`. A tight profile (the runtime default plus the
   mount, pivot_root and userns rules bubblewrap needs) must be written and tested before this
   ADR can be accepted.
3. **Target deployment: `hostUsers: false` and `procMount: Unmasked`.** srt then runs in its
   strict mode, with its own PID view and a fresh `/proc`. Pod Security `baseline` admits this,
   `restricted` does not. It needs Kubernetes 1.33 or later (read from the Kubernetes
   documentation, not measured; the spike ran user-namespaced pods only on k3s 1.35) with
   user-namespace support in the runtime and the kernel.
4. **Fallback where pod user namespaces are not available: srt's weaker nested mode**
   (`enableWeakerNestedSandbox`). Pod Security `restricted` admits it, with the same caveat as
   item 1: admission does not show the unconfined AppArmor profile or the wider seccomp profile.
   It is a documented downgrade: a sandboxed process can list the container's processes and
   read their command lines.
5. **srt's helper stays on.** We do not set `allowAllUnixSockets`. Without the helper, AF_UNIX
   sockets are not filtered.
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

**Acceptance condition.** This ADR stays Proposed. It may be accepted only once a tight AppArmor
profile (the runtime default plus the mount, pivot_root and userns rules bubblewrap needs) has
been written and tested. Strict mode is the target; weak mode is the documented fallback. Node
stays in the image for now.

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
- **The AppArmor profile used in the spike is `flags=(unconfined)`.** It passes admission as a
  Localhost profile, but it removes the container's default AppArmor confinement. Pod Security
  does not show that. A tight profile (the runtime default plus the mount, pivot_root and userns
  rules bubblewrap needs) was not written or tested. It must be written and tested before this ADR
  can be accepted. Until then this is an open weakening of the container boundary, recorded here
  and not normalised.
- **The seccomp profile allows the eight syscalls for every process in the container,** including
  for nested user namespaces. That widens the kernel attack surface of the container compared with
  the runtime default, not only for srt. srt's own seccomp filter applies inside the sandbox.
- **Host kernel policy matters.** On Ubuntu, `kernel.apparmor_restrict_unprivileged_userns` forces
  the AppArmor profile to grant `userns`. SELinux hosts were not tested.
- **Image cost and attack surface.** About 65 MB of content and 262 MB on disk for Node and srt
  (see Context). The added surface is the Node runtime, npm and srt's four npm dependencies with
  their trees. The OS package count is unchanged. npm (about 18 MB) can be removed from the
  image. Workcell's harnesses may need Node anyway; this was not measured.
- **srt is version 0.0.x and upstream has open issues in exactly this area:** #180, #214, #417,
  #498, #428, #429 and #74 (all open on 2026-12-18; read from the upstream tracker, not run
  here). We pin the srt version and re-run the spike ladder on every upgrade.
- **Scrubbing the environment is on us.** srt does not do it. A launcher that forgets it leaks
  secrets into the sandbox.
- **Not validated by this spike:** a real harness (opencode, Claude Code) inside srt, arm64,
  SELinux, gVisor or Kata, a tight AppArmor profile, and a Rust-driven bubblewrap.
- **Follow-ups, out of scope for the spike.** When this ADR is accepted, update the open
  questions and diagram in `docs/architecture.md` and the Node note in ADR-0006.
