# 0035. bubblewrap 0.12.0: one more AppArmor mount rule, and a version policy

- Status: Accepted
- Date: 2026-12-23

## Context

This ADR amends [ADR-0012](0012-sandbox-runtime-in-the-pod.md) (the AppArmor profile and the
measured versions). It also touches the sessions root mode recorded in
[ADR-0022](0022-separate-uids-for-gateway-serve-and-harness.md) and the cross-session read recorded
in [ADR-0017](0017-harness-environment-contract.md). Those ADRs are not rewritten.

"Sandbox" means the srt instance that wraps a harness, not the container.

### What happened

On 2026-12-23 a fresh build of the live bed image got bubblewrap `0.12.0-1~deb12u1` instead of
`0.8.0-2+deb12u1`, because the Dockerfiles install `bubblewrap` from apt without a version. Every
harness then exited at start with `bwrap: mounting proc: Permission denied`. The kernel log had:

```
apparmor="DENIED" operation="mount" profile="workcell-srt" name="/proc/" comm="bwrap"
srcname="/oldroot/proc/" flags="rw, rbind"
```

### Why we cannot go back to 0.8.0

- `0.12.0-1~deb12u1` is a Debian security update:
  [DLA-4998-1](https://lists.debian.org/debian-lts-announce/2026/12/msg00041.html) (2026-12-21)
  for bookworm. For trixie it is DSA-6472-1 (2026-08-27), as `0.12.0-1~deb13u1`.
- It fixes CVE-2026-87766, upstream advisory GHSA-pxhw-h44j-8pfx (High, CVSS 8.8, all versions
  below 0.12.0). During sandbox setup, creating files or directories for a destination can follow
  a symlink in a parent out of the new root. So bwrap creates or writes paths on the launching
  side, as the launching uid. The attacker needs no control of bwrap's arguments. The attacker
  needs to control filesystem content that bwrap traverses while it resolves a destination.
- bookworm main still carries `0.8.0-2+deb12u1`, next to the fix in bookworm-security.

Reachability in Workcell is a judgment, not reproduced. A harness writes to the workspace and to
its session home and tmp, which the next sandbox start binds again. srt 0.0.83 computes mount
destinations inside writable directories (its deny masks). So a symlink planted by one harness
run could be followed by a later bwrap start. We treat it as reachable, and 0.8.0 is not
acceptable. Here "host side" means the container's filesystem and its volumes, as the uid that
launches the harness.

### Cause of the start failure

The cause was read in the source and confirmed by test. bubblewrap v0.12.0, `bubblewrap.c` line
3291, upstream commit
[01e9432](https://github.com/containers/bubblewrap/commit/01e94325d2e692ea298818854ecea923a8603071)
"Mount /proc during setup", does this right after the first `pivot_root`:

```
mount("oldroot/proc", "proc", NULL, MS_SILENT|MS_BIND|MS_REC, NULL)
```

It is unconditional, has no fallback, and fails with "mounting proc". The security fix resolves
destinations with `openat2(RESOLVE_IN_ROOT)` and mounts through `/proc/self/fd/N` paths, which
needs a `/proc` in the setup root. v0.8.0 has no such mount.

srt 0.0.83 did not change. It passes `--proc /proc` unless `enableWeakerNestedSandbox` is set (the
bed uses strict mode). It has no bubblewrap version check beyond a warning below 0.5.0.

### The mount steps of bubblewrap 0.12.0

All bwrap steps run in the child, in its new mount namespace. Steps 10 and 11 are srt's
`apply-seccomp` helper, which runs inside the sandbox.

```mermaid
flowchart TD
  n1["1. make / slave"] --> n2["2. tmpfs on /tmp (the base)"]
  n2 --> n3["3. self-bind newroot"]
  n3 --> n4["4. pivot_root: base tmpfs becomes root"]
  n4 --> n5["5. NEW in 0.12.0: rbind /oldroot/proc onto /proc"]
  n5 --> n6["6. setup operations onto /newroot"]
  n6 --> n7["7. make oldroot private"]
  n7 --> n8["8. umount oldroot"]
  n8 --> n9["9. pivot_root into newroot: setup root and its /proc discarded"]
  n9 --> n10["10. helper: new user, pid and mount namespace"]
  n10 --> n11["11. helper: make / private, fresh proc on /proc"]
```

*Figure: the mount steps bubblewrap 0.12.0 takes, then srt's helper. Each number is covered by a
profile rule in the list below. Renders the mount sequence described in this section and the rules
in [`spikes/sandbox-in-pod/apparmor/workcell-srt`](../../spikes/sandbox-in-pod/apparmor/workcell-srt);
the text and the profile are authoritative.*

1. Make `/` slave, recursively.
   Rule: `mount options in (rw, silent, rslave) -> /,`
2. Mount a tmpfs on `/tmp`, the base.
   Rule: `mount fstype=tmpfs options in (rw, nosuid, nodev) -> /tmp/,`
3. Bind `newroot` onto itself.
   Rule: `mount options=(rw, rbind) /tmp/newroot/ -> /tmp/newroot/,`
4. `pivot_root` into `/tmp`, old root at `oldroot`. The root is now the base tmpfs, with
   `/oldroot` and `/newroot`.
   Rule: `pivot_root oldroot=/tmp/oldroot/ /tmp/,`
5. New in 0.12.0: rbind `/oldroot/proc` onto `/proc` of the setup root.
   Rule (added by this ADR): `mount options=(rw, rbind) /oldroot/proc/ -> /proc/,`
6. Run the setup operations in command-line order. The paths are now passed as `/proc/self/fd/N`,
   which AppArmor still names by the resolved path.
   - Binds from `/oldroot/...` onto `/newroot/...`:
     `mount options=(rw, rbind) /oldroot/{,**} -> /newroot/{,**},`
   - tmpfs and `--dev`: `mount fstype=tmpfs options in (rw, nosuid, nodev) -> /newroot/**,`
   - devpts: `mount fstype=devpts options in (rw, nosuid, noexec) -> /newroot/dev/pts/,`
   - remounts: `remount /newroot/{,**},`
   - `--proc`, a fresh proc:
     `mount fstype=proc options in (rw, nosuid, nodev, noexec) -> /newroot/proc/,`
7. Make `oldroot` private, recursively.
   Rule: `mount options in (rw, silent, rprivate) -> /oldroot/,`
8. Detach `oldroot`.
   Rule: `umount,`
9. `chdir` to `/newroot`, `pivot_root(".", ".")`, then unmount the old root. The setup root, with
   its `/proc` from step 5, is discarded here.
   Rules: `pivot_root oldroot=/newroot/ /newroot/,` and `umount,`
10. The helper creates another user, pid and mount namespace.
    Rules: `userns create,` and `capability sys_admin net_admin setpcap sys_resource setuid setgid,`
11. The helper makes `/` private and mounts one more fresh proc on `/proc`.
    Rules: `mount options in (rw, rprivate) -> /,` and
    `mount fstype=proc options in (rw, nosuid, nodev, noexec) -> /proc/,`

### A/B test of the cause

Same image except the bubblewrap package, same strict run flags, a Debian 13 Docker host, kernel
6.12, Docker 29.10.2, AppArmor on, srt 0.0.83. Three runs each, with the same result each time.

| bubblewrap | Old profile | Profile with the added rule |
| --- | --- | --- |
| 0.8.0 | bwrap and srt start | both start |
| 0.12.0 | both fail: `bwrap: mounting proc: Permission denied` and the denial above | both start |

### A second fault

With the rule in place, the bed found a second failure:

```
bwrap: Can't mkdir parents for /var/lib/wce2e/sessions/runs/<run>/coder/home: Permission denied
```

bubblewrap 0.12.0 opens each parent directory of a bind destination without `O_PATH`. So it needs
read permission, not only search, on every parent. This matches upstream issue #806, fixed in
0.13.1. The match is inferred from the symptom and the source reading. 0.8.0 was not rerun for it.

Reproduced in isolation: with a parent owned by another uid and mode 0711 it fails 3 of 3 times.
With 0755 it succeeds 3 of 3 times. The bed created `sessions/runs` as uid 1002, mode 0711.
Capabilities do not help, because the owner uid is not mapped in bwrap's user namespace. Debian 12
and 13 do not ship 0.13.1.

## Decision

### 1. The profile gets one mount rule, and its bind rules get the exact form

We will add this rule to `spikes/sandbox-in-pod/apparmor/workcell-srt`:

```
mount options=(rw, rbind) /oldroot/proc/ -> /proc/,
```

We will also write the two older bind rules of the ADR-0012 profile in the same exact form. This
tightens the accepted profile:

```
mount options=(rw, rbind) /tmp/newroot/ -> /tmp/newroot/,
mount options=(rw, rbind) /oldroot/{,**} -> /newroot/{,**},
```

The rules with an `fstype` keep `options in`. So do the three propagation rules (two onto `/`, one
onto `/oldroot/`), which have no `fstype` and no source. They were not measured. By the same
reasoning they may also allow new mounts onto `/` and `/oldroot/`. This is unchanged from the
ADR-0012 profile and is a follow-up.

#### Why the exact form

`options in` without an `fstype` also matches new mounts whose source string is the rule's source.
We measured this on a Debian 13 Docker host (AppArmor parser 4.1.0, kernel 6.12), in a user and
mount namespace built the way bubblewrap builds it, with a fresh namespace for each attempt. The
rule under test was the `/proc` rule.

| Attempt with source `/oldroot/proc/` | Old form, `options in (rw, rbind)` | `options=(rw, rbind)` |
| --- | --- | --- |
| Recursive bind onto `/proc` (intended) | allowed | allowed |
| Non-recursive bind | allowed | denied |
| New tmpfs onto `/proc` | allowed | denied |
| New devpts onto `/proc` | allowed | denied |
| New sysfs | failed, with no AppArmor denial line | denied |

For sysfs under the old form, we infer that AppArmor let it through and the kernel refused it for
another reason. A new procfs with that source is allowed with either form, by the separate
`fstype=proc ... -> /proc/` rule. With both forms, these are denied: binds from `/oldroot/sys` onto
`/proc` or from `/oldroot/proc` onto `/sys`, a remount of `/proc` and a move of `/proc`.
bubblewrap 0.12.0 and srt start under the exact form (3 of 3 each).

That the two older rules also let new mounts through in their old form is inferred from the same
rule shape. Only the `/proc` rule was measured in the old form.

#### What the new rule allows

A confined process that holds CAP_SYS_ADMIN in its own user and mount namespace, and has a
directory `/oldroot/proc`, may bind that tree onto `/proc` of its current root. bwrap has that
directory after its first `pivot_root`.

What a process in the container could do with it. This is reasoning from the rules, not a test:

- A confined process in its own user and mount namespace can put any tree it can already see at
  `/oldroot/proc`. The steps are: a tmpfs on `/tmp`, the self-bind of `newroot`, the first pivot, a
  bind of some `/oldroot/X` onto `/newroot/oldroot/proc`, and the second pivot. The new rule then
  binds that tree onto `/proc`.
- This gives it nothing new. The profile of ADR-0012 already allowed a bind of any `/oldroot/X`
  onto `/newroot/proc` followed by the same pivot, which also puts `X` at `/proc`.
- So "the only mounts onto a path named `/proc/` are a fresh procfs and this bind" holds for direct
  mounts only.
- The `/proc` deny rules restrict writes by path. The `/sys` deny rules could already be
  sidestepped in the same way, by a bind onto `/newroot/sys`.
- No `/proc` of another pid namespace becomes reachable. The source is always something the
  process can already see.

Stated plainly: the path-based mount rules of this profile do not confine what is bound where
inside the process's own namespaces. That is a property of the ADR-0012 design and is not new.

The sandboxed harness itself can do none of this. After srt's helper it has no capabilities and
cannot create user namespaces, so it cannot mount at all. This was measured.

Nothing narrower works. bwrap makes this mount unconditionally and dies if it fails. The rule
names one exact source and one exact target, and a recursive bind only. A bind mount has no
filesystem type, so no `fstype` condition is possible.

Tested forms: the A/B runs used the new rule in the `options in` form, with `silent` in the list.
The first bed runs used `options in (rw, rbind)`, the old form. The committed rules use the exact
form, without `silent` (AppArmor masks bind flags to bind and rec), and passed the final container
and pod runs below.

### 2. The sessions root is group-readable, and srt hides it

We will create `sessions/runs` with owner uid 1002 (`serve`), group gid 1000 (harness) and mode
0751. Before, it was `1002:1002`, mode 0711. We will add the sessions root to `sandbox.deny_read`
in the bed configs. srt then covers it with a tmpfs and binds back only the session's own home and
tmp.

The cost, stated plainly:

- Outside srt, the harness uid can now list run ids. It could already read and write another run's
  directories by id, which ADR-0022 and ADR-0017 accept.
- Inside srt, a harness now sees no other run at all. That is tighter than before. ADR-0017
  recorded the cross-session read as accepted.

Any deployment that uses bubblewrap 0.12.0 needs both halves: group read on every parent of the
session directories, and the `deny_read` entry. Measured: with 0711 plus `deny_read` the failure
remains. So the mode change is what fixes the start.

### 3. apt stays unpinned, with a floor and a measured list

- apt stays unpinned, so security updates arrive. Docker's layer cache keeps the old package until
  the `RUN` line changes or the image is built with `--no-cache`, so a rebuild must not use the
  cache to pick up a fix.
- The image build fails below 0.12.0 (`dpkg --compare-versions "$v" ge '0.12.0~'`).
- `scripts/live-e2e/measured-versions` lists the upstream versions the AppArmor and seccomp
  profiles were measured with. It now lists only `bubblewrap 0.12.0`.
- Both beds (`container.sh` and `run.sh`) refuse any other version, at `up` and again first in
  `check`.
- A line is added only after a live run with that version passed.
- The upstream version from `bwrap --version` is compared, not the Debian revision.

### 4. `workcell serve` does not check the version

This stays open (see [the roadmap](../roadmap.md)).

### 5. The bed checks are hardened in the same change

- The bed configs have a second `deny_read` entry: a canary file that the harness uid can read
  outside srt. File ownership alone already hides the token file from uid 1000, so the old check
  never tested srt's deny rule.
- Check 6 used to pass without reading `serve`'s environment. The reader had no capabilities and
  `serve` holds SETUID and SETGID, so the kernel refused the read. The empty result counted as
  "absent". No earlier PASS of that part is evidence. The check now reads with `serve`'s own
  capabilities and has a planted-key control.
- Checks 2 and 3 now require every probe line and srt exit 0, and name the settings source. The
  line about the canary run in check 2 carries that run's name, and a missing or wrong name fails.
- Check 6's key-file search has a planted control. Each of its three searching uids must find it.
- Check 7 asserts the owner, group, mode and listing rights of the sessions root (item B). It scans
  again for leftover harness-uid processes (item G).

Weaker spots that are left as they are, all open:

- The key-in-state-files search has no positive control and does not cover the db directory.
- In pod mode the user namespace may explain the failed write to `/stage`. The mount flag carries
  the claim.
- A stale `hello.txt` would satisfy check 4 if both removals failed.
- In check 3, "refused" also accepts timeouts. On the model port any HTTP status other than 403,
  407, 502 and 503, without srt's block text, counts as an answer.
- Check 7 item E samples ids and capabilities once per pid.
- Inside srt three file searches report 0 files searched and still count as "not found".
- Check 7 item G was never broken on purpose, so its failure path is unproven.

### Seccomp does not change

bubblewrap 0.12.0 newly calls `openat2`, and Debian builds it without the fallback. The profile
(the moby default resolved for amd64, plus `unshare`, `clone`, `mount`, `umount2` and
`pivot_root`) already allows `openat2`. Seccomp logged nothing in any run.

Looking ahead: 0.13.0 uses `mount_setattr` and falls back only on ENOSYS, so a seccomp EPERM would
be fatal. The profiles must be measured again before 0.13 is listed. That is what the measured
list is for.

## Measured

Runs of 2026-12-23 with the exact-form rules. All used bubblewrap 0.12.0 (package
`0.12.0-1~deb12u1`) and srt 0.0.83. One run per configuration. There were two rounds: one before
the rebase onto the command step change ([ADR-0034](0034-command-step.md)), and one on the rebased
tree, which adds check 8 (command steps).

### Before the rebase

- Container mode: a Debian 13 Docker host (kernel 6.12, Docker 29.10.2, AppArmor on), real Claude
  Code with a subscription token. The profile was loaded under a test name through the new
  `WORKCELL_E2E_AA_NAME` setting.
- Pod mode: a local k3s VM (k3s v1.35.0, containerd v2.3.1, kernel 6.8), in claude mode and in
  opencode mode (opencode v2.6.6, a self-hosted OpenAI-compatible model server). The pod image was
  built from the cache of an earlier build the same day, not from a fresh apt install.

| Check | Container, claude | Pod, claude | Pod, opencode |
| --- | --- | --- | --- |
| 1 | PASS: 200 through the proxy, 401 direct | PASS | PASS |
| 2 | PASS | PASS | PASS |
| 3 | PASS | PASS | PASS |
| 4 | PASS: a real hello run under srt completed | PASS | PASS |
| 5 | NOT RUN: no opencode mode in this bed mode | NOT RUN: opencode mode only | PASS |
| 6 | PASS | PASS | PASS |
| 7 | PASS, items A to H | PASS | PASS |

The container run exited 0.

Check 2 evidence, from the container runs:

- Inside srt the deny-rule canary file and the planted sibling run are not readable, and the
  sibling is not listed.
- Outside srt the harness uid reads both.

Check 7 item B, container run: the sessions root is `1002:1000`, mode 0751. Uid 1001 cannot list
it. Uids 1000 and 1002 can.

The controls were separate container-mode runs, each with a deliberate break in a copy:

| Break | Result |
| --- | --- |
| The new profile rule removed | Checks 2, 3, 4 and 7 fail with `bwrap: mounting proc: Permission denied` and the `/oldroot/proc/` denial |
| The sessions root back at 0711, `deny_read` kept | Checks 2, 3 and 4 fail with `Can't mkdir parents` |
| The sessions root removed from `deny_read`, mode 0751 kept | The harnesses start. The planted sibling run is listed and its file is readable inside srt, and check 2 fails |
| A fake `SESSION_KEY` in `serve`'s own environment | Check 6 fails |
| The canary entry removed from `deny_read` | The canary is readable inside srt and check 2 fails |
| A fake `config.session.key` file planted | Check 6 fails |
| An unlisted version in `measured-versions`, before `up` | `up` is refused right after the image build |
| An unlisted version in `measured-versions`, while the bed is up | `check` refuses with exit 1 and runs no check (also measured in pod mode) |

A denied path that does not exist yet (the canary, during checks 4 and 7) did not stop srt or
bubblewrap.

### On the rebased tree

The same two beds. The pod image was rebuilt with a real apt install, and the build log shows
bubblewrap `0.12.0-1~deb12u1`.

| Check | Container, claude | Pod, claude | Pod, opencode |
| --- | --- | --- | --- |
| 1 to 4, 6 | PASS | PASS | PASS |
| 5 | NOT RUN: no opencode mode in this bed mode | NOT RUN: opencode mode only | PASS |
| 7 | PASS, items A to H | PASS | PASS |
| 8 | PASS, items A to I | NOT RUN | NOT RUN |
| Exit code | 0 | 3, no failure | 3, no failure |

- The command step's sandbox needed no mount beyond what the profile allows. The container kernel
  log has no mount denial and no seccomp line.
- Control, container mode: with the new rule removed, check 8 fails (11 assertions; first error
  `bwrap: mounting proc: Permission denied`), as do checks 2, 3, 4 and 7.
- Check 8 was not run in pod mode because item E's control outside the sandbox must reach
  `https://example.com`. That host could not be reached from the test network, while another
  public host answered. All assertions of check 8 passed in both pod modes, with no
  `bwrap:` error and no mount denial. By the check's rule a failed control means the item proves
  nothing. So check 8 has passed with bubblewrap 0.12.0 in container mode only.

### Inside srt

Direct probes, from the runs before the rebase:

- `/proc` shows only the sandbox's own processes. Pid 1 is srt's helper.
- `/proc/1/environ` and `/proc/1/root` are denied.
- Writes to the home directory, `/etc` and `/usr` fail with "read-only file system", while the
  allowed directory is writable.
- `unshare -U` and `unshare -Ur` fail with "operation not permitted".
- A direct TCP connect is unreachable.
- Neither `/oldroot` nor `/newroot` exists.

Outside srt in the same container the same probes succeed where they should, so the probes
discriminate.

The mount table inside srt has three proc mounts stacked on `/proc`: the container's own procfs,
carried in read-only by the root bind, then bwrap's fresh proc, then the helper's fresh proc on
top. The top one is the visible one, and unmounting it is refused. The stacking is the same with
0.8.0, so the new rule did not cause it. No way to reach the covered mounts was found, and nothing
beyond `umount` was tried.

Under `sessions/runs` the table shows the tmpfs cover, with the session's home and tmp bound back
read-write. The two token files are masked.

### Kernel log

In the runs before the rebase the logs have only capability refusals that the profile makes on
purpose. In container mode these are `dac_override` and `sys_ptrace`, which bwrap requests and
works without. There is no mount, pivot or seccomp line. The AppArmor log of the k3s VM has no
mount denial either. With 0711 a `dac_read_search` refusal also appears. Allowing it would not
help (see Context).

### Not run

- Check 8 in pod mode (its control host was unreachable from that network).
- arm64.
- SELinux hosts.
- A reproduction of the CVE.
- shellcheck on the changed scripts.
- A deliberate break of check 7 item G.

One thing was not shown by a read attempt: that srt denies the REST API token file inside the
sandbox. The mount table inside srt shows it masked, and the deny-rule canary shows that srt
enforces file entries of `deny_read`.

## Alternatives considered

- **Stay on, or pin, 0.8.0.** It has a known escape that we judge reachable.
- **An exact apt pin, `bubblewrap=0.12.0-1~deb12u1`.** The build breaks when Debian supersedes it.
  Or, where the old package stays in the archive, as bookworm main shows with 0.8.0, the build
  keeps using an old version without saying so.
- **A base image by digest plus a dated snapshot archive.** Reproducible, but it opts out of
  automatic security fixes.
- **A wider rule** (any `/oldroot` path onto any path, or all binds). Not needed. The one path is
  enough.
- **Keep `options in` on the bind rules.** It also allows new tmpfs and devpts mounts with that
  source string.
- **Allow `dac_read_search` or `dac_override`.** It does not fix the parent-read failure, and it
  widens the profile.
- **Move to bubblewrap 0.13.1 to keep 0711.** Not packaged for Debian 12 or 13. It needs a seccomp
  change (`mount_setattr`) and a full new measurement.
- **0751 without `deny_read`.** A prompt-injected harness inside srt could list every run id and
  read other runs' transcripts.
- **Make `serve` refuse unmeasured versions now.** That is product behaviour, outside the scope of
  this change. It is recorded as open.

## Consequences

What a deployer must do:

- Load the new profile on every node or host before pods or containers start.
- Make the parents of the session directories group-readable, and add the sessions root to
  `sandbox.deny_read`.
- Add a line to `measured-versions` for each new bubblewrap version, after a passing run.

What follows:

- The bed stops loudly on a new bubblewrap version instead of running with unmeasured profiles.
- An image rebuild after a Debian update can still fail the build floor or the version gate. That
  is the intended signal.
- The profile allows one more bind than before, for every process in the container, not only for
  bwrap. The two older bind rules allow less than before.
- Outside srt, a harness-uid process can list run ids.

Open items:

- A version check in `workcell serve`.
- A new measurement before 0.13 is listed.
