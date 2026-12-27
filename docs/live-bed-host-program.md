# Live bed host program: requirements and slices

The plan for porting the live bed's shell drivers to the Rust program `workcell-live-host`
(issue 34, [ADR-0039](adr/0039-live-bed-host-program.md)). The owner agreed the requirements on
2026-12-24. Rooms that build a slice work from this document and update it when a slice lands.

It lives here and not in the ADR or the issue because an accepted ADR is not rewritten while a
plan changes with every slice, and an issue cannot be reviewed and signed off with the change.

## Parts, and who owns what

```mermaid
flowchart TB
  op["Operator, root shell"]
  subgraph host["Docker host (root)"]
    wrap["run.sh, container.sh: wrappers"]
    prog["workcell-live-host"]
    seam["command runner"]
    files["work dir, stage dir, token copy, records"]
    tools["docker, k3s, apparmor_parser"]
    things["builder, image, k3s image, AppArmor load, seccomp file"]
  end
  subgraph unit["Unit: container or pod"]
    lc["workcell-live-checks (start: uid 0, then drops)"]
    gw["agentgateway, uid 1001"]
    serve["workcell serve, uid 1002"]
    harness["harness in srt, uid 1000"]
  end
  op -->|"1 command"| wrap
  wrap -->|"2 cargo run"| prog
  prog -->|"3 guards, records"| files
  prog -->|"4 every command"| seam
  seam --> tools
  tools -->|"5 make, delete"| things
  tools -->|"6 exec, stdin"| lc
  lc --> gw
  lc --> serve
  serve --> harness
  files -.->|"7 /stage, token: read-only"| unit
```

*Figure: the host program is the only part that decides and deletes; it reaches everything else
through one command runner.* Renders this document and ADR-0039; the text is authoritative.

1. The operator runs `run.sh <command>` (pod mode) or `container.sh <command>` as root.
2. The wrapper starts `workcell-live-host pod|container <command>` with cargo. It holds no logic.
3. The program checks its settings and paths, then writes its records in the work dir and under
   `/run/workcell-e2e` before it changes anything.
4. Every external command goes through the command runner. Tests replace it with a fake.
5. The tools make and delete the things the program owns. Each delete needs proof (table O).
6. The program starts `workcell-live-checks` in the unit with `docker exec` or `kubectl exec`.
   Plain settings are arguments; secrets and private hosts go to it on stdin (S3). It starts the
   processes and judges every check. After a stop signal during a check run, the program also
   execs `stop-check` in the unit (E8).
7. The unit mounts the stage dir and the token (container mode: the token copy; pod mode: the
   Secret) read-only. The uids in the unit are those of ADR-0022 and do not change.

## Requirements

"Today" points at the shell (`lib` is `scripts/live-e2e/lib.sh`, `run` is `run.sh`, `ctr` is
`container.sh`, at commit 9f8c5d6; `lib.sh` is deleted and the wrappers
hold no logic now). Decision: keep, simplify, drop, fix or new.

### R. What it refuses

| # | Guarantee | Today | Decision |
|---|---|---|---|
| R1 | A wrong command line exits 2. A refused setting exits 1. Path, name and image settings are refused before anything changes; a later refusal in `up` finds the completed-`up` record already cleared (E2). | run:478-485, ctr:355-363, run:391-394 | keep |
| R2 | The work dir is an absolute plain path (no `..`, `//`, `./`, trailing `/`, odd characters), not a system directory, and its name starts with `workcell-e2e`. | lib:42-50 | keep |
| R3 | Image names (bed image, Rust image, Node image) hold plain characters only. | lib:53-55 | keep |
| R4 | The AppArmor name is `workcell-srt` or `workcell-srt-<a-z0-9->`. `WORKCELL_E2E_AA_REPLACE` is 0 or 1. | lib:56-62 | keep |
| R5 | The egress wait is a number. Mode is `claude` or `opencode`. Systempaths is `unconfined` or `masked`. Control URL and upstream are one line. Opencode mode needs upstream, model and key file. | lib:65-72, run:101-137, ctr:96 | keep |
| R6 | The pod stage dir is a plain path under `/var/tmp`. | run:111-121 | simplify: one name directly under `/var/tmp`. Drop the refusal of the old names `wclive*` and `wcproxy*`; O2 covers them |
| R8 | It runs as root only, and needs docker with buildx, `apparmor_parser`, AppArmor enabled, the repo files, and in pod mode k3s with a Ready node. | run:307-333, ctr:138-162 | keep |
| R9 | Pod mode talks to the k3s of this host only, whatever `KUBECONFIG` says. | run:68, run:106 | keep |
| R10 | `up` refuses when a container, pod, Secret, image tag, builder, k3s image, stage dir, differing seccomp file or loaded AppArmor profile exists and is not its own. | see table O | keep |
| R11 | `check` runs only after an `up` that finished, in the same mode, with the same tag naming the same image id, on a unit that is its own (container: and running). It writes the repo's workflows into the stage dir only after proving that dir its own. | lib:231-252, lib:461-467, run:412-425, ctr:281-291 | keep |
| R12 | The image is refused unless its bubblewrap version is in `measured-versions` (ADR-0035). | lib:366-374 | keep |
| R13 | Under another AppArmor name the profile and its peer rules are renamed. `up` refuses if the rename did not take or a rule for the old name remains. | lib:162-167 | keep |
| R14 | Container mode is always claude mode, whatever `WORKCELL_E2E_MODE` says. | ctr:71 | keep |

### O. What it owns, and the proof

| # | Thing | Proof that it is ours | Today | Decision |
|---|---|---|---|---|
| O1 | Work dir (mode 0700) | Marker file in a real directory that root owns and that group and others cannot write, and the same for each parent. A directory without the marker is taken only when empty. | lib:74-95 | keep |
| O2 | Stage dir | Not a link, a directory, owned by the caller, marker file. The program makes it itself, under a parent that root owns. An empty one without the marker, as a kill can leave it, is ours only if the record `staging` in the work dir names it. | lib:404-436 | keep |
| O3 | Image tag | Label `workcell-e2e.managed-by` with this mode's value. | lib:256-260, lib:298-304 | keep |
| O4 | buildx builder, one per mode | Its node name, recorded in the work dir before the builder is made. | lib:262-296 | keep |
| O5 | Container | The label. The list of containers tells "absent" from "cannot tell". | ctr:123-131 | keep |
| O6 | Pod and Secret | The label. A Secret that cannot be labelled is deleted at once. | run:139-164, run:357-359 | keep; fix: the Secret is sent as one manifest that already carries the label (E5) |
| O7 | Image in k3s | Name and digest in `imported`. `importing` is written before an import, and what an interrupted import left is adopted only with that digest. | run:229-278 | keep, plus: after an import, the digest k3s lists is recorded only if it is the one the archive names. If no single digest can be read from the archive, the listed one is recorded |
| O8 | Seccomp file on the node | A file equal to the repo's is used, not owned. Ours is the file whose sha256 the record beside it holds. | run:168-193 | keep |
| O9 | AppArmor load, shared by both modes | It was not loaded before, and the kernel's policy directory and hash still equal the record. With `AA_REPLACE=1` it loads without owning. No hash: never ours. | lib:133-183 | keep |
| O10 | Token copy (container mode) | It is under the work dir. No other proof is needed. | ctr:164-193, ctr:219-226 | keep; fix (owner, 2026-12-27): a copy in a foreign work dir stays and `down` fails |
| O11 | Kubelet seccomp profiles directory | A record that the program made it. | run:188 | new |

A claim has four answers. Absent: nothing to do. Ours: the proof holds. Foreign: the thing is
there and no record or label proves it ours; it is left alone, the output says so, and that alone
does not fail a command, except for a token copy (O10). Unknown: the tool gave no answer; it is
left alone, the records are kept and the exit code is not zero. A work dir that fails the path rule of O1 counts as unknown:
its marker proves nothing. Stale AppArmor records of a load that is no longer the
bed's are dropped (lib:199-208).

Also kept as they are, because the checks and the sandbox boundary rest on them: the flags of the
throwaway containers (uid 1000, no capability, no network, read-only root; lib:361-364), the
strict flags and tmpfs mounts of the container (ctr:107-118, ctr:206-213), the pod manifest with
its three substitutions that must each hit once (run:366-379), and the owners and modes in the
stage dir, where the gateway's config is for uid 1001 alone (lib:428-459). The build context
holds only the cargo inputs and `crates/` (lib:308-312), and the rendered opencode config is
written only inside the work dir (lib:381-387).

The generated files come out of their container as a tar stream. The program reads it in memory
and takes only regular files and directories with plain relative names. It ignores the modes and
owners in the stream and sets its own, so container output cannot write outside the stage dir.

### D. What it deletes

| # | Guarantee | Today | Decision |
|---|---|---|---|
| D1 | `down` stops the processes, removes the unit, the Secret or the token copy, the stage dir, the completed-`up` record and the token state, and releases the AppArmor profile. | run:427-455, ctr:293-332 | keep |
| D2 | A failing step warns, the rest runs, and the exit code is 1. | run:440-454, ctr:309-331 | keep, as a step list (ADR-0039) |
| D3 | If the unit could not be removed and may still run: pod mode keeps the stage dir, the token state and the profile; container mode still removes the token copy and the stage dir and keeps only the profile. | run:447-453, ctr:320-330 | keep, per mode |
| D4 | If it cannot tell whether the unit is there: pod mode changes nothing, container mode removes only the token copy, and `purge` stops. | run:435-439, run:461, ctr:300-308, ctr:340 | keep |
| D5 | The profile is unloaded only if the bed loaded it, it is still that load and no mode uses it. A load that is no longer the bed's is foreign: left loaded, exit 0. | lib:187-209 | keep |
| D6 | `purge` runs `down`, then removes what O3, O4, O7 and O8 prove (the seccomp file only when no pod uses it), then the work dir. A k3s entry by image id goes only when no other name holds that content. A failed `down` does not stop it. | run:457-476, ctr:336-353, lib:329-351, run:195-205, run:280-303 | keep |
| D7 | `purge` keeps the work dir while a record is still needed: a failed removal, or a profile loaded under another name. | lib:213-225, run:464-473, ctr:345-350 | keep |
| D8 | No machine-wide prune, and no base image of the host is removed. | lib:353-356 | keep |
| D9 | `purge` removes the directory of O11 when empty, and the AppArmor record directory with its profile copy once no mode uses the profile. It prints what it leaves. | not done | fix |

### E. What runs on every exit

| # | Guarantee | Today | Decision |
|---|---|---|---|
| E1 | An `up` that fails or is interrupted once it has reached the token step removes the token copy. An `up` that fails earlier leaves an existing copy alone. | ctr:228-235, ctr:246 | keep, for SIGINT, SIGTERM and SIGHUP. A SIGHUP that is ignored at start, as under `nohup`, stays ignored (owner, 2026-12-24) |
| E2 | The completed-`up` record is cleared when `up` starts and written only when it ends. | lib:231-240 | keep |
| E3 | `all` always runs `down`. Its exit code is the first failure of `up` or `check`, else `down`'s. A failing probe is only reported. | lib:511-528 | keep |
| E4 | A check run is saved under `results/`. It is never a pass when the stream was cut off, or when its settings or its saved file failed. The exit code 0, 1 or 3 is the program's. | lib:486-509 | keep |
| E5 | After a kill, the next `up`, `down` or `purge` recovers: a change writes its record first. | run:232-245 (import), lib:288-290 (builder) | keep, extended to every change that can record first. Two windows stay. The first: a kill between the kernel's load of the profile and the record of that load. The next `up` then refuses and prints the two ways out (`WORKCELL_E2E_AA_REPLACE=1`, or unload by hand). The second: the program is killed outright (SIGKILL) during an import, `k3s ctr` finishes later, and the next run looked before that. The image then counts as foreign: `up` refuses it, `purge` leaves it, and the way out is to remove it from k3s by hand |
| E7 | In pod mode an old pod of the bed is deleted before its stage dir is replaced, and `up` stops if that fails. | run:401-403 | keep |
| E6 | `container.sh probe` runs the full preflight and makes a builder. | ctr:262-279 | simplify: it needs a completed `up` (R11's record) and makes nothing |
| E8 | A stop signal during a check run also ends the run in the unit, with `stop-check --saved-as` for that run alone. A failure only warns, and the exit code stays the signal's. `stop-check` then starts `serve` again if it is down, ends what `serve` runs for the check run, and only then clears the record (issue 77). A new check refuses while a run is still going, or after one that was cut off and not cleaned up, and prints the command that ends it (owner, 2026-12-27). A new run first removes leftovers that would fail a check falsely. Limits: see the bed's README. Live runs: [the result](../scripts/live-e2e/README.md#result-of-stopping-a-check-run-2026-12-27). | not done | new |

### S. How secrets travel

| # | Guarantee | Today | Decision |
|---|---|---|---|
| S1 | The token or key file is not empty, not only whitespace, mode 600, owned by root or the invoking user. | lib:99-110 | keep |
| S2 | The secret is only ever a stream, never a variable or an argument. CR and LF are dropped. | lib:112-113, run:342 | simplify: held in a type with no `Debug` or `Display`; leaves only as a child's stdin or the token copy |
| S3 | Upstream, key and control URL reach the unit's program as `name=value` lines on stdin, never as arguments. Each step gets only what it needs: the key goes to `start` and `run` only, never to `egress` or `render-config`; the control URL goes to `run` only. | lib:115-129, lib:384, lib:473, lib:482, lib:498 | keep |
| S4 | Token copy: directory 0700 root, inner directory 0755, files owned by 1001, mode 0400. | ctr:164-193 | keep |
| S5 | The Secret is made from stdin and labelled with the token state, which is also recorded. | run:335-362 | keep |
| S6 | Without a token file, claude mode uses the placeholder and opencode mode fails. | run:347-355, ctr:179-184 | keep |
| S7 | Shell tracing is off (`set +x`). | run:66, ctr:64 | drop: the program has no tracing, and prints no stdin |

Guards against something that can no longer happen: the old stage names (R6), `set +x` (S7), and
the subshell and `PIPESTATUS` handling of lib:498-501 and lib:511-527, whose behaviour stays
(E3, E4) while the mechanism goes. Line ends are still normalised when a repo file is read, in
one function.

Small points decided in design: the crate name; no shared crate with `workcell-live-checks`
(the host crate writes arguments and stdin lines, and a test in `workcell-live-checks`, with the
host crate as a dev-dependency, reads them); the fake runner lives in the host crate's tests;
exit code 128 plus the signal number.

## Tests

The fake runner proves: which commands run, in which order, with which arguments and stdin; that
a secret is in no argument and no output; each decision on absent, ours, foreign and "cannot
tell"; that teardown goes on after each failing step; and the records, in a temp directory.

Only a live run proves: the real output and exit codes of docker, buildx, k3s and
`apparmor_parser`; real root ownership and `chown`; the kernel's AppArmor files; the mounts in the
unit. The tests of the real runner prove, with processes of their own, that a signal ends a running
child and its process group.

Every scenario of `test-drivers.sh` (numbered by its line) moved to a named test. A slice deleted
a scenario from the shell file only when its Rust test existed. The file is deleted; the line
numbers can be read with `git show 9f8c5d6:scripts/live-e2e/test-drivers.sh`.

| `test-drivers.sh` lines | Scenarios | New tests | Slice |
|---|---|---|---|
| 178-189 | usage, refused settings (line 189, the old stage name, is removed with R6) | unit: settings; `tests/flows/cli.rs` | 1a |
| 190-199 | opencode settings, key file | unit: settings, secrets; `tests/flows/cli.rs` | 1a, 2a |
| 203-221 | container flow, exit codes 0, 1, 3, `probe`, `purge`, `all` | scenario: container | 4b; `probe`, `purge`, `all`: 4c |
| 223-239 | failed start removes the token copy; foreign container and image; token not in output | scenario: container | 4b; foreign image at `purge`: 4c |
| 244-266 | pod flow in opencode mode, stdin lines, manifest, `purge` | scenario: pod | 6a |
| 270-303 | foreign pod and k3s image; seccomp cases; node not Ready; foreign stage dir | `tests/flows/kube.rs`; unit: seccomp, import; scenario: pod | 5a, 5b, 5c, 6a |
| 307-322, 389-428, 544-554 | shared profile, whose load, replace, other name, no hash | `tests/flows/apparmor.rs`; `tests/flows/manifest.rs`; scenario: both modes | 2b, 5a, 6a |
| 326-336, 565 | cut-off run, failed save | `tests/flows/check_run.rs` | 4a |
| 341-383 | builder: own, foreign, failed create, failed removal | unit: docker | 3a |
| 432-443, 526-540 | interrupted import, foreign image under our name | unit: import; scenario: pod | 5c, 6a |
| 446-482 | completed-`up` record, mode mismatch | unit: work dir; scenario: both modes | 1a, 4b, 6a |
| 486-523 | docker or cluster gives no answer | scenario: container, pod | 4b, 6a; `purge`, `all`: 4c |
| 559-562 | containerd names | unit: import | 5c |
| 567-572 | `all` exit codes | `tests/flows/teardown.rs` | 1b |

A kill of the program (lines 432-443) is tested by ending a flow at a chosen command without
its cleanup, then running the next command on the same directories.

## Slices

Sizes are estimates of added lines against the limits (800 code, 1,200 tests, 500 docs, 12 code
files, 2 crates). Each slice measures itself and splits again if it reaches 75%. Files are under
`crates/workcell-live-host/`. Sizes of slices that have not landed are guesses, raised after 1a was
measured.

| # | Scope | Code files | Code / tests / docs | Verified by | Live run |
|---|---|---|---|---|---|
| 1a | Crate, settings and guards (R1-R6), work dir and completed-`up` record (O1, E2) | `Cargo.toml`, `main`, `lib`, `settings`, `paths`, `work` | 741 / 519 / 24 (measured) | `just check` | no |
| 1b | Command runner and fake, step list, `all` and signals (D2, E1, E3) | `runner`, `system`, `signal`, `teardown` | 740 / 1043 / 41 (measured) | `just check`, `just stress` | no |
| 2a | Secrets (S1, S2, S3, S6) | `secrets` | 245 / 337 / 1 (measured) | `just check` | no |
| 2b | AppArmor (O9, D5, R13, and its halves of D7, a profile loaded under another name, and D9, the record directory with its profile copy) | `apparmor`, `paths` | 594 / 744 / 4 (measured) | `just check` | no |
| 3a | Builder and image (O3, O4, D8, the build context rule below table O, and the image and builder parts of D6 and D7) | `docker` | 383 / 640 / 6 (measured) | `just check` | no |
| 3b | Throwaway containers with their flags, bubblewrap gate (R12), `generate` with the rendered opencode config, stage dir (O2) with its owners and modes | `image_run`, `archive`, `files`, `stage` | 809 / 1059 / 11 (measured, 10 of the code lines a review fix) | `just check` | no |
| 4a | Check run (E4), token copy (O10, S4) and token state, a limit on captured output, output that is shown and saved (also the image build's) | `check_run`, `token_copy`, `runner`, `system`, `system/output`, `docker`, `image_run`, `settings`, and small parts of `files`, `secrets`, `stage`, `kube`, `lib` | 599 / 862 / 36 (measured) | `just check`, `just stress` | no |
| 4b | Container mode, not wired: `up`, `check` and `down` with R8, R10, R11, D1-D4, the strict container and when `up` removes the token copy (E1) | `container`, `commands`, `token_copy`, `lib` | 669 / 857 / 35 (measured) | `just check` | no |
| 4c | Container mode: `probe` (E6), `purge` and `all`, and the commands wired into `main`. `container.sh` becomes a wrapper, and `test-drivers.sh` loses its container scenarios and its rewrite of `container.sh`. Contract test in `workcell-live-checks` | `commands`, `container`, `main`, `container.sh`, `test-drivers.sh`, and `cli` of `workcell-live-checks` | 322 / 712 / 154 (measured) | `just check`, `just shellcheck`, remaining stub tests | container mode, with an interrupted `up` |
| 5a | Pod parts, not wired: this host's k3s only (R9), the Ready node query (R8), cluster ownership (O6), Secret (S5, E5), manifest | `kube`, `manifest` | 304 / 440 / 12 (measured) | `just check` | no |
| 5b | Pod parts, not wired: seccomp (O8, O11, and D9's removal of the profiles directory), with the query whether a pod still uses the file in `kube` | `kube`, `seccomp` | 304 / 345 / 9 (measured) | `just check` | no |
| 5c | Pod parts, not wired: import (O7) and its part of D6 and D7 | `import`, `archive` | 563 / 750 / 9 (measured) | `just check` | no |
| 6a | Pod mode, not wired: `up`, `check`, `down`, `purge` and `all` with R8, R10, R11, D1-D4, D6, D7, D9, E2-E5 and E7. What both modes do alike moves to `shared` | `pod`, `pod_commands`, `shared`, `commands`, `container`, `kube`, `lib` | 738 / 1220 / 27 (measured, about 210 of the code lines moved within the crate) | `just check` | no |
| 6b | The pod commands wired into `main`. `run.sh` becomes a wrapper. Delete `lib.sh`, `test-drivers.sh`, `just driver-test`, its CI step and the shell exception in `AGENTS.md` | `main`, `pod_commands`, `kube`, `run.sh`, `justfile`, `ci.yml` | 98 / 432 / 220 (measured) | `just check`, `just shellcheck` | pod mode, with an interrupted import, a foreign pod or Secret and a failing `down` |

- **Order.** 1a, then 1b. Then 2a, 2b and 3a need only 1b and are independent of each other. 3b
  needs 2a (it renders the opencode config with 2a's stdin lines) and 3a (the image). Slice 4a needs
  all of those, 4b needs 4a, and 4c needs 4b. Slice 5 needs 1a to 3b and may run beside 4a, 4b and
  4c. Slice 6a needs 4c and 5, and 6b needs 6a. Slices that run beside each other all touch
  `lib.rs`, so the later one rebases.
- **Slice 1 was split** on 2026-12-24, because the whole of it would pass the 800 line limit. 1b
  starts from `Claim` in `lib.rs` and `WorkDir` in `work.rs`.
- **Slices 2 and 3 were split** on 2026-12-24, because 1a alone took 741 code lines against 450
  planned for all of slice 1.
- **Slice 4 was split** on 2026-12-27: 4a is the parts that need no live run and are not wired in,
  4b the commands with the wrapper and the live run. 4b was split again on 2026-12-27: its
  commands alone added 853 code lines, over the 800 line limit, before the wrapper and the contract
  test. 4b is now `up`, `check` and `down`, and 4c is the rest.
- **Slice 6 was split** on 2026-12-27: 6a is the pod commands with their tests, not wired in, 6b
  the switch of `run.sh`, the deletions and the live run.
- **Slice 5 was split** on 2026-12-27, because it was over the limit as guessed: 5a is `kube`, the
  Secret and the manifest, 5b is `seccomp` and `import`. 5b needs 5a. 5b was split again the same
  day, at 751 code lines for both modules: 5b is `seccomp`, 5c is `import` and needs 5b.
- **Done in slice 4b:** `up`, `check` and `down`, built and tested; `main` did not call them until
  4c. All three refuse a user who is not root before they run a command. `down` looks up the
  container in a teardown of its own, and a second time if it cannot tell, so that a stop signal
  does not leave the container running.
- **Done in slice 4c:** `probe`, `purge` and `all`, and `main` calls all the commands.
  `container.sh` is a wrapper, the stub tests cover pod mode only, and the contract test is in
  `workcell-live-checks`. Its live run is recorded in the
  [bed's README](../scripts/live-e2e/README.md#result-of-container-mode-from-the-rust-host-program-2026-12-27).
- **Done in slice 6a:** pod mode's `up`, `check`, `down`, `purge` and `all`, built and tested with
  the fake runner; `main` did not call them until 6b. `up` reads the
  key file and `pod.yaml` before it makes anything. A failed `up` clears its record and leaves the
  Secret and the pod for `down`. `purge` also keeps the work dir when `down` could not remove the
  pod or the stage dir: the token state (D3) and the record of the stage dir (O2) are in it.
- **Done in slice 6b:** `main` calls the pod commands, and `run.sh` is a wrapper. `lib.sh`,
  `test-drivers.sh`, `just driver-test`, its CI step and the shell exception are gone.
  The live run is in the
  [bed's README](../scripts/live-e2e/README.md#result-of-pod-mode-from-the-rust-host-program-2026-12-27).
- **Decided in slice 4a** (owner, 2026-12-27): captured output over the limit ends the command and is
  an error, never a shortened result: 16 MiB, and 512 MiB for a binary read out of the image. The
  image build is shown and saved in `<work>/build.log`. Throwaway containers run with `--init`, so
  that SIGTERM ends them, and with `--log-driver none`, so that docker keeps no copy of endless
  output on the disk.
  Accepted: output that is shown and saved has no size limit, so an endless check run or build
  fills the disk until it is stopped; and while the terminal is paused, a stop signal ends the
  command, but the program waits until the terminal takes output again.
- **Digest:** k3s lists the digest that the `index.json` of `docker save` names. Proven with the
  program's import code in the pod mode runs of 2026-12-27, with the containerd image store and one
  manifest. Docker's classic image store and archives with several manifests were not tested. If the
  digests ever differ, `up` fails at the import, and the image must be removed from k3s by hand.
- **The bed stays usable after every slice.** Before slice 4c the shell drove both modes and the
  crate was built and tested but not called. From slice 4c to 6a container mode was Rust and pod
  mode shell. Since slice 6b no driver logic is shell.
- **From slice 4c the host needs a Rust toolchain** for container mode, since slice 6b for both.
  Slices 4c and 6b changed the prerequisites in `scripts/live-e2e/README.md`.
- **Shared state.** Labels, marker names and the files under the work dir and
  `/run/workcell-e2e` kept their names and formats until slice 6b had landed, so one mode in
  shell and one in Rust shared the AppArmor profile correctly.
- **Docs.** Each slice updates this document, slice 1a adds the crate to the layout in
  `AGENTS.md`, and slices 4c and 6b record their live run in the bed's README.
