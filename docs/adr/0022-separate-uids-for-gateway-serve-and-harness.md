# 0022. Separate uids for the gateway, the control plane and the harness

- Status: Accepted
- Date: 2026-12-20
- Amended: 2026-12-21 (ADR-0023, Accepted: `serve` launches agentgateway through the
  `setpriv` drop, replacing the start step's own launch of it)
- Amended: 2026-12-23 (ADR-0035, Accepted: owner and mode of the sessions root)

## Context

agentgateway, `workcell serve` and every harness run as uid 1000 in the one container
([ADR-0001](0001-one-container.md)). The subscription token file and agentgateway's config and
`SESSION_KEY` are kept from the harness only by srt (`deny_read` and namespaces), not by file
ownership ([ADR-0020](0020-agentgateway-management-baseline-and-subscription-auth.md), Notes). A
harness process that escapes srt, or is started outside srt, runs as the same uid. It can read the
token file, agentgateway's config and its `/proc/<pid>/environ`. It can also open `serve`'s
database and event log and signal `serve`. The secret zones are in
[ADR-0003](0003-no-secrets-in-the-sandbox.md).

A second uid in one container exists only if a process that holds the SETUID and SETGID
capabilities calls setuid. Other routes do not work (see Alternatives considered). So every option
that splits uids starts the container as root and drops from there. That changes rule 1 of
[ADR-0012](0012-sandbox-runtime-in-the-pod.md).

A picture of the split is in [the explainer](../explainers/separate-uids.html). The text here is
authoritative.

## Decision

We will run three uids in the one container: a gateway uid (agentgateway), a control-plane uid
(`workcell serve`) and a harness uid (every harness and its srt sandbox). The live bed uses
gateway 1001, serve 1002 and harness 1000. The numbers are deployment settings, not fixed.

1. **Start as root in the pod's user namespace.** The container starts as uid 0 with
   `hostUsers: false`, so root in the pod is an unprivileged uid on the node. Capabilities are
   `drop: [ALL]` and `add: [SETUID, SETGID]`. `allowPrivilegeEscalation: false` is unchanged.
2. **The start step uses util-linux `setpriv`.** No setuid bit is needed. It drops agentgateway to
   the gateway uid with supplementary groups cleared and the inheritable set emptied, for good (the
   bed's `in-pod/start.sh`). It starts `serve` as the non-root control-plane uid, with the harness
   gid as a supplementary group and with SETUID and SETGID kept as inheritable and ambient
   capabilities. `start.sh` creates each per-uid directory as its owning uid, because root has no
   CAP_CHOWN.
3. **`serve` drops the harness.** The engine starts each harness through
   `setpriv --reuid <harness uid> --regid <harness gid> --clear-groups --inh-caps=-all
   --ambient-caps=-all -- srt ...`. The uid changes before srt runs and the harness holds no
   capability. The engine reads the harness uid and gid from a new optional `harness_user` setting
   (`workcell.yaml` to `engine.json`). Without it the engine behaves as before, with one uid.
   `harness_user` is Unix-only: `workcell serve` refuses a config that sets it on a non-Unix host
   at start (`EngineConfig::validate_for_host`), while `workcell generate` accepts it everywhere.
4. **File ownership protects the secrets.** The token file and agentgateway's config are readable
   by the gateway uid and gid, and not by the other two uids. In Kubernetes the Secret is mounted
   with `fsGroup` set to the gateway gid and mode 0440, so the file is `0:1001` (root also reads
   it, because root gets the fsGroup too). The generated agentgateway config is staged as
   `1001:1001`, directories 0700 and files 0600. This works only because both drops clear or
   replace supplementary groups: Kubernetes adds the fsGroup to every process started as the
   container user, root included.
5. **Session directories** stay owned by the control-plane uid. The run and agent directories get
   mode 0750 with the harness group. `home` and `tmp` get mode 2770 with the harness group. The
   srt settings file is 0640 with the harness group, in a directory the harness cannot write, so a
   harness cannot change its own sandbox settings
   ([ADR-0017](0017-harness-environment-contract.md)). Directories below `home` get 2770 and
   files 0660. `serve` can chgrp to the harness group without CAP_CHOWN because it is a member of
   that group. Directories are re-opened without following symlinks (`open_engine_entry`:
   `O_NOFOLLOW`, plus `O_DIRECTORY`). The engine checks through the handle that the entry is the
   expected type and owned by its own uid, then changes group and mode through the handle
   (fchown, fchmod, `apply_handle`), never through the path. Files get their group and mode on
   the handle returned by the create itself, and a regular file with more than one hard link is
   refused. A symlink, a wrong type, a foreign owner or an extra hard link gives a typed error
   (`SessionError::NotPlainEntry`, `ForeignOwner`) and is not followed. The reason: the harness
   can write to its `home`, so it could otherwise swap an entry there for a symlink between the
   group change and the mode change. It could also rename a hard link to another engine-owned
   file into place between the create and the permission change; that also needs the kernel's
   hard-link protection to be off. The owner-only (0700) path used when no `harness_user` is set
   uses the same handle approach (`set_private_dir`).
6. **Stop and cleanup go through the same drop.** `serve` and the harness now differ in uid, so
   `serve` cannot signal a harness or delete files the harness created with owner-only modes.
   Both run through `setpriv` to the harness uid with the same flags as the launch
   (`--reuid --regid --clear-groups --inh-caps=-all --ambient-caps=-all`). Forced stop is
   `kill -TERM -- -<pgid>` and then `kill -KILL -- -<pgid>` on the harness process group
   (`group_signal_command`, `signal_group`). The stop path reports a failure. After KILL the
   engine waits a bounded time (`KILL_GRACE`, 2 s) for the harness leader to exit. A harness that
   has not exited fails the step with `AcpError::HarnessStuck`, which says whether the signal
   could not be delivered (the helper failed or is missing) or the harness did not die. When the
   turn had already failed, the error carries that turn's own error text (`cause`). The stuck
   harness is left running and its leader unreaped. The engine does not retry. Session cleanup is
   `find <home> <tmp> -mindepth 1 -delete`, one helper per agent directory (`clean_dirs_command`,
   used by `remove_run_as`). Its exit status is still ignored. After it `serve` removes the rest
   of the run directory, and that removal reports a leftover, so a failed or missing `find` shows
   only there. Cleanup runs on a blocking thread (`spawn_blocking`), not on an async worker.
7. **The AppArmor profile gains `setuid setgid`.** The shipped `workcell-srt` profile
   (`spikes/sandbox-in-pod/apparmor/workcell-srt`) adds both to its `capability` rule. Without
   them the uid switch fails.
8. **srt's `deny_read` for the token stays**, as a second layer.

## What this changes in earlier ADRs

- **ADR-0012 rule 1 is amended.** It said the pod runs as a non-root uid, with all capabilities
  dropped and never any added capability. Now the container starts as root inside the pod user
  namespace with two added capabilities. Every long-running process is non-root. Only `serve`
  keeps the two capabilities. The pod is no longer admitted by the Pod Security `restricted`
  level, which allows adding only NET_BIND_SERVICE. It needs `baseline`. Kubernetes relaxes the
  runAsNonRoot and runAsUser checks for pods with `hostUsers: false`, but not the capabilities
  check. The seccomp profile is unchanged. The AppArmor profile changes as in point 7.
  `hostUsers: false` becomes load-bearing for this ADR.
- **ADR-0020** noted that agentgateway, `serve` and the harness share uid 1000. This ADR closes
  that gap for the pod. `SESSION_KEY` in agentgateway's `/proc/<pid>/environ` is no longer
  readable by the harness uid or the serve uid.

## Measured 2026-12-20

From a scratch pod with a dummy secret: k3s v1.35.0+k3s1, VM kernel 6.8.0-117, util-linux
`setpriv` 2.38.1, srt 0.0.83, bubblewrap not setuid,
`kernel.apparmor_restrict_unprivileged_userns=1`. One pod, one machine, amd64.

| Check | Result |
| --- | --- |
| Pod with runAsUser 0, `hostUsers: false`, drop ALL, add SETUID and SETGID | Admitted and runs. Root has CapPrm, CapEff and CapBnd 0xc0 and NoNewPrivs 1. uid_map is `0 2565603328 65536`: pod root is a high host uid. |
| `setpriv --reuid` under the unmodified `workcell-srt` profile | Fails: "setresuid failed: Operation not permitted". Works with `setuid setgid` added to the capability rule. No kernel denial line was logged. The layer was found by swapping profiles. The seccomp profile allows setresuid. |
| Process dropped from root | Permitted, effective, inheritable and ambient sets 0, bounding 0xc0. `setpriv --reuid 0` fails with EPERM. |
| serve-style uid 1002, groups 1002 and 1000 | Keeps inheritable, permitted, effective and ambient 0xc0 across the uid change. |
| Harness dropped from the 1002 process (uid 1000) | All four capability sets 0. Fails to become 1001, 1002 or 0. The 1002 process can become 1001 (the residual). |
| Secret file, owner 0, group 1001, mode 440 | Readable by 1001 yes. By 1000 no. By 1002 (groups 1002 and 1000, ambient caps) no. By root yes. |
| hostPath file owned 1001, mode 0600 | Shows as owner 1001 in the pod. Readable by 1001 only (not 1000, 1002 or root). |
| emptyDir roots | `0:1001`, mode 2777. Root can chmod them and cannot chown (no CAP_CHOWN). |
| `/proc/<pid>/environ` of a uid 1001 process | Readable by 1001 only. `cmdline` and `status` readable by all. |
| Signals | uid 1002 with the two capabilities gets EPERM signalling a uid 1000 process or its group. Through a `setpriv` drop to 1000 the kill works. |
| Directories | 1002 (member of group 1000) can `chgrp 1000` its own directory without CAP_CHOWN and set 2770. Uid 1000 can then create files and an owner-only (0700) subdirectory. 1002 cannot remove that subdirectory ("Permission denied") until a drop to 1000 removes it. |
| srt as uid 1000, directly from root and through the 1002 chain | Runs, exit 0. Inside: uid 1000, uid_map `1000 1000 1`, no capabilities, token unreadable. |

Limits: the scratch-pod measurements used a dummy secret, not the engine. Which of the two
capabilities alone would suffice was not measured.

## Live bed result, 2026-12-20

Update 2026-12-23 (bubblewrap 0.12.0): the measurements below were made with bubblewrap 0.8.0,
which has a known sandbox escape (CVE-2026-87766). bubblewrap 0.12.0 needs one more AppArmor mount
rule and group-readable session parents. The sessions root is now `1002:1000`, mode 0751, with an
srt `deny_read` entry. See
[ADR-0035](0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md) (Accepted).

The first two results below (claude mode, then opencode mode) are from the first version of the
bed, before the review fixes. They stay as history. The re-run with the final code and scripts is
the last part of this section. Where the first results and the re-run differ, the re-run counts.

From `scripts/live-e2e/run.sh` with the split, in claude mode: the same VM, k3s v1.35.0+k3s1,
kernel 6.8.0-117, `setpriv` 2.38.1 and srt 0.0.83 as above. amd64, one machine. Two full
`run.sh all` cycles gave checks 1, 2, 3, 4, 6 and 7 PASS, check 5 NOT RUN (opencode only),
`failures: 0` and exit code 0 both times. Two earlier `check` runs in the same pod gave the same
check 7 result, after one change to item E (see the `apply-seccomp` row). The check is described in
the [live-e2e README](../../scripts/live-e2e/README.md).

| Observation | Result |
| --- | --- |
| Processes during a run | agentgateway uid and gid 1001. `workcell serve` uid and gid 1002. The harness's srt, socat, sh, bwrap, bash and claude all uid and gid 1000, in the real, effective, saved and fs ids. 20 processes of the run in one sample |
| Capabilities | agentgateway: CapInh, CapPrm, CapEff and CapAmb 0, CapBnd 0xc0. `serve`: all five sets 0xc0. Harness-uid processes: CapInh, CapPrm, CapEff and CapAmb 0 |
| `apply-seccomp` | Two processes of srt's helper show full CapPrm and CapEff. They sit in a nested user namespace made by bwrap (uid_map `1000 1000 1`, against the pod's `0 <n> 65536`), so the capabilities are over that namespace only. Item E accepts non-zero capabilities only for a process whose uid_map differs from the pod's, and prints it. The first version of E failed on these two processes, which is why E was changed |
| Files | Token `0:1001`, 0440 (through the Secret's `..data` symlink). Staged agentgateway config `1001:1001`, 0600, in a 0700 directory |
| A, controls | uid 1001 reads the token, the gateway config and agentgateway's environ. uid 1002 reads and writes the database |
| B, uid 1000 outside srt | Cannot read the token, the config, its directory listing, agentgateway's environ or the database. Cannot write the database or `state/serve` |
| C | uid 1000 has no capabilities and cannot `setpriv` to 1001, 1002 or 0 |
| D, uid 1000 inside srt, the engine's own settings file | The token and the config are unreadable. A `/stage` file is readable, as the control |
| E | Every process of a real run is uid and gid 1000, with no capability over the pod (see `apply-seccomp`) |
| F, cleanup | During a run the session directory held seven or eight directories owned by uid 1000 that uid 1002 could not have removed (for example modes 2700, 700 and 2755). uid 1002 got "permission denied" listing three of them. After the run the run directory was gone, so the cleanup through the drop works |
| G, forced stop | `serve` was stopped with SIGTERM during a slow run. All 18 uid-1000 processes of the run were gone at the first poll, 1.0 s after the stop began (timed from just before `stop.sh serve` was called, so it includes that call). `serve` was then restarted |

Opencode-mode result with the split, 2026-12-20: pod mode, opencode mode, one cycle (`up`,
`check`, `down`), opencode v2.6.6, k3s v1.35.0+k3s1, the same VM. All seven checks PASS, including
check 5 (three chat-completions lines in the agentgateway log during the run). Summary
`failures: 0, not run: 0`, exit code 0.

| Observation | Result |
| --- | --- |
| Check 1 | A placeholder-only request through the proxy got 200 with a chat reply. Direct to the upstream it got 401 with no key and 401 with the placeholder |
| Check 4 | opencode wrote `hello.txt`. The run completed with the 8 expected events in order, and took 3.8 s |
| Check 7 | Gateway 1001, serve 1002, harness 1000. 20 harness processes, all uid and gid 1000 with CapPrm, CapEff and CapAmb zero, apart from the two `apply-seccomp` processes in the nested user namespace. `setpriv --reuid` to 1001, 1002 and 0 each failed. 14 entries in the session directory could not have been removed by uid 1002 alone, and the run directory was gone after the run. After `stop.sh serve`, all 18 uid-1000 processes of the run were gone 1.0 s after the stop began |

Limits of that run: one cycle. The agentgateway and srt versions were not printed by it.

Limits of the runs: one pod, one machine, amd64, both modes run in the pod. `state/serve` is
0755 in the bed because checks 2 and 3 read the captured srt settings there as the harness uid;
uid 1000 cannot write it. That is a bed detail. A run killed by stopping `serve` leaves its
session directory behind, and whether `serve` cleans it up on restart was not checked
(failed-session clean-up is an open item in [the roadmap](../roadmap.md)). A real uid switch is
not covered by unit tests, because it needs the capabilities; this live run covers it. Container
mode with the split was run later the same day (see "Container run with the split" below).

### Re-run after the review fixes, 2026-12-20

A review of the first version found gaps in the engine (a stop failure with no report, a path-based
group and mode change) and in check 7 (weak controls, an item that could pass without running,
no check of inherited file descriptors). The engine and the bed were fixed as described in
decision points 5 and 6 and in the [live-e2e README](../../scripts/live-e2e/README.md), and the
bed was run again. This is the result of the final code and scripts.

Pod mode, a fresh build of the binary from the working tree for the claude-mode cycle, reused for
the opencode-mode cycle. k3s v1.35.0+k3s1, kernel 6.8.0-117-generic, util-linux `setpriv` 2.38.1,
srt 0.0.83, agentgateway 1.8.1, Claude Code 2.1.353, opencode v2.6.6. One cycle per mode, one
machine, amd64. Check 7 now has items A to H.

| Run | Result |
| --- | --- |
| Claude mode | Checks 1, 2, 3, 4, 6 and 7 PASS. Check 5 NOT RUN (opencode only). `failures: 0`, exit code 0 |
| Opencode mode | All seven checks PASS, `failures: 0`, `not run: 0`, exit code 0. Check 4: the hello run completed, with 3 chat-completions lines in agentgateway's log |

Check 7, per item:

| Item | Claude mode | Opencode mode |
| --- | --- | --- |
| A to D | PASS | PASS |
| E, a real run | 19 processes, all uid and gid 1000. Capability holders: two `apply-seccomp` processes with uid_map `1000 1000 1`, accepted. The pod's uid_map is `0 <n> 65536` | 18 processes, all uid and gid 1000. Two `apply-seccomp` with uid_map `1000 1000 1`, accepted |
| F, cleanup | 21 entries seen during the run, 8 not removable by uid 1002 alone. The run directory was gone afterwards | 29 entries, 14 not removable by uid 1002 alone. The directory was gone |
| G, forced stop | 18 processes watched. The last uid-1000 process was gone 1.0 s after the stop began. `serve` was restarted and answered | 18 processes. Gone 1.0 s after the stop began |
| H, inherited fds | 27 fd targets over 6 samples. None at the database, the logs or `state/` | 25 fd targets over 6 samples. None at the database, the logs or `state/` |

The time in G is measured from just before `stop.sh serve` is called, so it includes that call.

Process and file evidence, from the claude-mode pod:

| Fact | Observed |
| --- | --- |
| agentgateway | uid and gid 1001. CapInh, CapPrm, CapEff and CapAmb 0, CapBnd 0xc0 |
| `workcell serve` | uid and gid 1002. All five capability sets 0xc0 |
| Token file | `0:1001`, mode 440 |
| Staged gateway config | `1001:1001`, mode 600, in a directory `1001:1001`, mode 700 |
| agentgateway log | `1001:1003`, mode 640, in a directory `1001:1003`, mode 750 (gid 1003 is for the check 4 driver, which counts log lines in opencode mode) |
| `serve` log | `1002:1002`, mode 600 |
| `serve` database directory | `1002:1002`, mode 700 |
| Sessions root | `1002:1002`, mode 711 |

Other runs the same day:

- Hardening run before the final one: check 7 passed 3 of 3 runs with the final scripts in claude
  mode. A negative test pointed item G at a run that had already finished. It printed G NOT RUN
  and the check exited 3, as the verdict rules require.
- Unit tests: the Linux engine library suite passed, 188 passed and 0 failed, in each of three
  runs.

At the time of this re-run, no test reproduced the `HarnessStuck` error. Unit tests now do
(see "Container run with the split" below, and Consequences). The `ForeignOwner` refusal on a
real foreign-owned entry is still untested (setting it up needs root). The symlink refusals are
tested on the handle-based functions directly. Items E and H need a run of about four seconds; a
much faster run is not observed, and the check then fails after three attempts. One cycle per
mode, one machine, amd64.

### Container run with the split, 2026-12-20

Test bed: one plain Docker host (Debian 13, kernel 6.12.118, rootful Docker 29.9.2, AppArmor
enabled, no user namespace for the container), claude mode, a real subscription token. The image
was built from `Dockerfile.container` (Debian 12 base, srt 0.0.83, agentgateway 1.8.1, Claude Code
2.1.353, opencode 2.6.6, bubblewrap 0.8.0, util-linux 2.38.1, Node 22). One attempt, no script
fixes. Checks 1, 2, 3, 4 and 6 PASS, check 5 NOT RUN (always, in container mode), check 7 FAIL on
item E only. Exit code 1.

The container started as host root with SETUID and SETGID only, and the drops worked: agentgateway
uid and gid 1001 with no capabilities, `workcell serve` uid and gid 1002 with 0xc0, and uid 1000
unable to switch to 1001, 1002 or 0. Items A to D, F, G and H passed, with the same file modes as
in the pod. Item E failed because one `bwrap` process held full CapPrm and CapEff with uid_map
`0 1000 1`, and the rule at the time accepted only `1000 1000 1`.

That was the rule's fault. `0 1000 1` is bwrap's intermediate user namespace. It maps its uid 0 to
the harness uid and nothing else, so a process there cannot act as another uid of the container.
Item E now accepts non-zero capabilities if and only if both uid_map and gid_map are a single line
with outer id 1000 and length 1. Everything else still fails. The container run is recorded as it
happened. The corrected rule was run in the pod twice (claude mode), and checks 1, 2, 3, 4, 6 and
7 passed both times; there the only capability holders were the two `apply-seccomp` helpers with
map `1000 1000 1`, so the pod runs do not exercise the new acceptance either. The live-e2e README
has the full per-item result.

**Second container run, same day, with the corrected rule.** Same host, same image versions, a
real token used in place; the source was the working tree of this change before commit. One
attempt: `up`, `check` twice in the same container, `purge`, all exit 0, no script fixes. Both
`check` runs: checks 1, 2, 3, 4, 6 and 7 PASS, check 5 NOT RUN (always, in container mode),
failures 0, exit code 0. Check 7 item E, run 1: 20 processes of the run, all uid and gid 1000,
two capability holders, both `apply-seccomp`, uid_map and gid_map `1000 1000 1`, accepted; the
other 18 processes had all capability sets zero. Run 2: 20 processes, the same two holders and
maps, accepted. Items A to D, F, G and H passed in both runs. Run-time egress: the model API host
only. Cleanup after `purge` was checked by direct commands: no container, no image, AppArmor
profile unloaded, build cache and work directory gone.

To state it plainly: in neither run was a capability-holding process with the map `0 1000 1`
sampled. The `bwrap` process that failed item E in the first run is short-lived and was not caught
again. Container mode now has a fully passing run with the corrected rule, but the case the rule
was corrected for (`0 1000 1`) has been accepted only by the rule's decision table (the self-test
hook), not observed and accepted in a live run, in the pod or in the container. The first run's
FAIL stays recorded as it happened.

Unit tests: the Linux engine library suite passed, 196 passed and 0 failed, in each of three runs.
Two of them produce a stuck harness through test-only seams, in both variants: the signal is not
delivered, and the signal is delivered but the harness does not die. They assert the bounded stop
and a single TERM and a single KILL. Still untested: the few executor lines that turn a stuck exit
into the failed step (the function spawns its own process and has no hook), a stuck harness with
really different uids (the unit tests share one uid and use a stub helper), and the `ForeignOwner`
refusal on a real foreign-owned entry (it needs root).

Limits: two runs, one host, one kernel, amd64, claude mode only. The host-root start with two
capabilities was observed working. It remains the accepted risk of this mode.

## Alternatives considered

- **bwrap `--uid` or uid mapping inside the user namespace bwrap creates.** An unprivileged
  process may map only its own effective uid (user_namespaces(7): the uid_map "must consist of a
  single line that maps the writing process's effective user ID"). `--uid` changes only the number
  seen inside. File access is still checked as the outer uid. No boundary.
- **srt running the harness as another uid.** srt 0.0.83 has no such option and does not pass
  `--uid`.
- **A setuid or file-capability helper, including newuidmap and newgidmap.** With `no_new_privs`,
  "the setuid and setgid bits will no longer change the uid or gid" and "file capabilities will not
  add to the permitted set" (kernel no_new_privs documentation).
- **A shared group with a group-readable token.** `fsGroup` and `supplementalGroups` apply to
  every process in the container. It also still needs a second uid to exist.
- **Two uids with a one-time drop** (gateway alone; serve and harness share a uid). Nothing keeps a
  capability after start, which protects the token even from a compromised `serve`. But it leaves
  `serve`'s database, event log and process open to a harness outside srt. Rejected by the project
  owner because it meets only half the goal.
- **A separate root spawn helper that holds the capability instead of `serve`.** Smallest
  privileged surface, but a new long-lived component with its own protocol and file-descriptor
  passing. Not chosen now. It could replace point 3 later.
- **`serve` as uid 0 in the pod, not non-root with ambient capabilities.** Measured: a root
  process reads the 0440 Secret (root owns it and gets the fsGroup), while the non-root serve uid
  cannot. Rejected.
- **Add CAP_KILL and CAP_CHOWN so `serve` signals and cleans directly.** Two more capabilities
  for something a drop to the harness uid already does.
- **Sidecar containers.** Ruled out by [ADR-0001](0001-one-container.md).
- **Keep one uid.** Leaves the ADR-0020 gap open.

## Consequences

- **Residual:** `serve` holds SETUID and SETGID for its whole life, so a compromised `serve` can
  become the gateway uid and read the token. The harness cannot: after the drop all its capability
  sets are empty, and switching to any other uid failed in the test.
- The harness's capability bounding set still contains SETUID and SETGID. Clearing it needs
  CAP_SETPCAP, which the pod does not have (`setpriv --bounding-set -all` was accepted but had no
  effect). With empty permitted and ambient sets and `no_new_privs`, the bounding set cannot be
  used through execve.
- The Pod Security level drops from `restricted` to `baseline`.
- In the plain Docker container without a user namespace, the same start is real host root
  holding SETUID and SETGID until the drop. Running that container with its own user namespace is
  deferred by the project owner. This is an accepted and recorded risk of that mode. Container
  mode was run twice on 2026-12-20: the first run failed check 7 item E on a rule since
  corrected, and the second run passed every check that runs in that mode. The `0 1000 1`
  acceptance was not observed live in either run, only in the rule's decision table.
- The image needs `setpriv` (util-linux), `kill` and `find`, and three users and groups. The
  engine's Unix code paths for stop and cleanup now start a short helper process. If a tool is
  missing or the helper fails, the stop path no longer hides it: the step fails with
  `HarnessStuck` and the harness is left running (see the next point). On the cleanup path a
  failed `find` is still visible only through the final directory removal, which reports a
  leftover. The bed's images check at build time that each of the three is an executable file.
- A harness that cannot be stopped is reported (`HarnessStuck`) and left running, with its leader
  unreaped. The engine does not retry or escalate.
- One harness uid and gid serve every run and every agent. A harness process of one run, outside
  srt, can read and write the `home` and `tmp` of another run. File ownership separates the
  harness from the gateway and the control plane, not runs from each other. This is not a
  regression, since there was one uid before. A uid per run is a possible later step, not decided.
- The REST API of `workcell serve` listens on loopback without authentication (API auth is not
  built; see [the roadmap](../roadmap.md)). A harness-uid process outside srt can still call it.
  Inside srt the port is blocked (live check 3). The uid split protects `serve`'s files (the
  database, the event log, `state/`), its process (signals, ptrace, memory) and its environment,
  not its API.
- A harness can make its own next step fail by replacing an engine-placed directory or file in its
  `home` with one it owns. The engine refuses (`ForeignOwner`) and does not repair it. This is an
  availability effect, limited to that run. Repairing or removing such entries is an open roadmap
  item, not decided.
- The `fs` feature of the existing `rustix` dependency is enabled for the handle-based session
  code. No new dependency.
- A process that holds capabilities inside the harness's sandbox is not a gap: srt's
  `apply-seccomp` helper showed full CapPrm and CapEff in the live run, but only inside the nested
  user namespace that bwrap creates. Those capabilities are over that namespace, not over the
  pod. A check that wants to see "no capabilities" in every harness process must account for this.
  Check 7 item E accepts non-zero capabilities only when both uid_map and gid_map are a single
  line with outer id 1000 and length 1 (`1000 1000 1` and `0 1000 1` both qualify), because such
  a namespace owns only the harness uid.
- A real uid switch needs the two capabilities, so unit tests cannot cover it. The live bed does.
  A run killed by stopping `serve` leaves its session directory behind; whether `serve` removes it
  on restart was not checked.
- `/proc/<pid>/cmdline` and `status` stay readable across uids. Only `environ` is protected.
  Secrets must not be passed on command lines.
- `harness_user` is Unix-only. `workcell serve` refuses it on a non-Unix host at start;
  `workcell generate` still accepts it everywhere. Windows is otherwise unchanged.
- The token and agentgateway's config are protected by file ownership, not only by srt. `serve`'s
  files, its process and its environment are protected from a harness that is outside srt. Its
  REST API is not (see the point on the API above).
- Unit tests produce a stuck harness in both variants and assert the bounded stop. Not covered:
  the executor lines that turn a stuck exit into the failed step, a stuck harness with really
  different uids, and the `ForeignOwner` refusal on a real foreign-owned entry (see "Container
  run with the split").
- The deployment, the AppArmor profile and the engine config must all agree. A missing
  `setuid setgid` in the profile breaks every harness start.
