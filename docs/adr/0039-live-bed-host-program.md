# 0039. Live bed host program: a Rust crate that runs as root on the host

- Status: Proposed
- Date: 2026-12-24

<!-- Status: Proposed, Accepted, Superseded by ADR-NNNN, or Rejected. -->

## Context

The live end-to-end bed is driven by three shell scripts in `scripts/live-e2e/` (`lib.sh`,
`run.sh`, `container.sh`, 1,376 lines). They run as root on the Docker host. About 850 of their
lines are safety logic: what may be deleted, who owns an image, a builder, a pod or a loaded
AppArmor profile, how a secret travels, and cleanup that must always run. That breaks the shell
rule of [AGENTS.md](../../AGENTS.md), and the logic is tested by rewriting its own source with
`sed` (finding F9 of [the code base review](../codebase-review.md), issue 34).

The checks themselves already run in the unit as the Rust program `workcell-live-checks`. This
ADR is about the host side only. It does not change what the checks prove or the sandbox boundary
of [ADR-0012](0012-sandbox-runtime-in-the-pod.md),
[ADR-0022](0022-separate-uids-for-gateway-serve-and-harness.md),
[ADR-0035](0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md) and
[ADR-0037](0037-per-step-sandbox-profiles-and-git-protection.md).

Constraints: `unsafe` is forbidden, a new dependency needs a reason, and a change must fit the
size rule. The requirements, the figure and the slices are in
[docs/live-bed-host-program.md](../live-bed-host-program.md).

## Decision

We will port the host-side logic to a Rust program in its own workspace crate,
`workcell-live-host`. It is not a line-by-line translation: it keeps the agreed guarantees.

1. **Crate.** `workcell-live-host` is a binary with a library beside it. It does not depend on
   `workcell-engine` or `workcell-live-checks`, so it builds fast and holds no check logic. It
   talks to the unit only by starting `workcell-live-checks` in it.
2. **Bootstrap: cargo on the host.** The host gets a Rust toolchain. `run.sh` and `container.sh`
   stay as wrappers of a line or two that run
   `cargo run --release --locked -p workcell-live-host -- pod|container <command>`. So every
   guard is Rust and runs before the first Docker call, and the binary always matches the
   checkout. The image build still compiles `workcell` and `workcell-live-checks` in the bed's
   own builder.
3. **Command runner seam.** Every external command (`docker`, `k3s`, `apparmor_parser`) goes
   through one trait: program, arguments, optional stdin bytes, and how the output is taken.
   The real runner starts processes. Tests use a fake runner that answers from a script and
   records each call. File system roots that tests must move (the AppArmor kernel files, the
   record directory under `/run`, the kubelet seccomp directory, `/var/tmp`) and the effective
   uid are values of one host description, not constants.
4. **Ownership needs proof.** A claim on a thing is one of absent, ours, foreign or unknown. A
   function that deletes, replaces or unloads takes a proof value that only the claim check can
   make. Foreign (it is there, and no record or label proves it ours) is left alone and named in
   the output; that alone fails no command. Unknown (the tool gave no answer) is left alone too,
   the records are kept, the exit code is not zero and the message names the command to run by
   hand. There is no force setting.
5. **Paths written as root.** Every directory the program writes into is owned by root and not
   writable by group or others, and so is each of its parents. Otherwise the program refuses.
   The one exception is the pod stage directory: a single name directly under `/var/tmp`, which
   the program makes itself and then proves by owner and marker.
6. **Teardown is a list of steps.** `down` and `purge` are data: named steps with the steps they
   depend on. One runner runs every step, turns each result into an outcome (done, nothing to
   do, left alone, failed, skipped because of a failed dependency) and computes the exit code
   from the outcomes. A step cannot end the list early.
7. **Cleanup on every exit.** The program handles SIGINT, SIGTERM and SIGHUP with tokio's signal
   support, ends the running child command and then runs the same cleanup as a failed step. It
   exits with 128 plus the signal number. A change to the host writes its record before it
   acts, the pod's Secret is created with its label in one request, and `down` removes the token
   copy without needing any other fact. So the state after a SIGKILL is one that the next `down`
   or `purge` recovers, with one exception: a kill between the kernel's load of the AppArmor
   profile and the record of that load. The load cannot be identified before it exists, and the
   program adopts no load it cannot prove. The next `up` then refuses and prints the two ways
   out.
8. **Secrets.** A secret is read from its file into a type with no `Debug` or `Display`. It
   leaves only as a child's stdin or as the token copy file. It is never an argument, an
   environment variable or part of any output.
9. **Same interface, same state.** Commands, settings, exit codes, labels, marker names and
   record files stay as they are, so the README holds and state made by the shell drivers is
   recognised. The shell hands over one mode at a time.

Dependencies of the crate: `thiserror` (typed errors), `rustix` (file owner, kill of a child's
process group) and `tokio` with `signal` (the only signal handling without `unsafe` that the
workspace already has). No new third-party crate.

## Alternatives considered

- **Shell keeps the build guards, the program is built in the image.** No toolchain on the
  host. Rejected: the guards on the builder and on a foreign image tag would stay in shell, and
  exist twice.
- **A first small Docker build that extracts the program.** No toolchain on the host and no
  guard in shell. Rejected: the workspace compiles in two caches, and the first build leaves a
  base image and a build cache in the host's default store that `purge` cannot remove without a
  machine-wide prune.
- **Build elsewhere and copy the binary.** Rejected: a manual step before every run, and the
  binary can drift from the checkout it drives.
- **No signal handling, records only.** A plain synchronous program without tokio. Rejected: an
  interrupted `up` would leave the token copy on disk until the next `down`, which the shell
  does not.
- **A drop guard for cleanup.** Rejected: destructors do not run on a signal.
- **Put the host logic into `workcell-live-checks`.** One crate less. Rejected: that program runs
  in the unit with the engine linked in; the host program runs as root and should hold as
  little code as possible.
- **New labels and record layout.** Freer design. Rejected: every host would need a purge with
  the old scripts first, and old leftovers would be invisible to the new program.
- **A force setting for purge.** Easier recovery. Rejected: a root delete without proof is what
  the guards exist to prevent.

## Consequences

- The safety logic gets unit tests and scenario tests in `just check` and CI, without root,
  Docker or k3s. `test-drivers.sh`, `just driver-test` and the shell exception in `AGENTS.md` go
  away with the last slice.
- The host now needs a Rust toolchain and a linker. The first run compiles the host crate, and
  cargo runs as root and writes `target/` in the repo copy.
- Nested stage paths under `/var/tmp` are refused, and so is a work directory with a parent
  that root does not own or that others can write. `container.sh probe` needs a completed `up`
  and no longer makes a builder.
- `purge` also removes the kubelet seccomp profiles directory when the program made it and it
  is empty, and the AppArmor record directory under `/run/workcell-e2e` once no mode uses the
  profile.
- The fake runner proves decisions, order, arguments and stdin. It cannot prove that the real
  tools print what the fake prints. One live run per mode after its cutover covers that, and
  the pod run adds an interrupted import, a foreign pod or Secret and a failing `down`.
- During the handover both the shell and the Rust program read the same records, so their
  formats may not change before the last slice.
- Risk: the wire contract with `workcell-live-checks` (arguments, stdin lines, the last line of
  a run) is written on both sides. A test in `workcell-live-checks` feeds it what the host crate
  writes.
