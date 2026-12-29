#!/bin/bash
# Live end-to-end bed, container mode: ONE plain `docker run` container (`wce2e-container`) on a
# Docker host instead of the k3s pod of run.sh. Same twelve checks, same image, config and
# workflows. Run it ON the Docker host, as root, from a copy of the repo (not from a Windows
# checkout). This script only starts `workcell-live-host container` with cargo, so it needs a Rust
# toolchain (`cargo` on PATH) and a C linker. The program starts in the repo root, so a relative
# WORKCELL_E2E_TOKEN_FILE is read from there.
#
# Usage: container.sh up | probe | check | down | purge | all    (anything else exits 2)
#   up     preflight, load the AppArmor profile, build the image, run `workcell generate`, stage
#          /stage, prepare the token, start the container, start agentgateway and `workcell serve`
#          in it, wait for egress. From the token step on, a failure or a stop signal removes the
#          token copy
#   probe  does bwrap get its own user namespace, can it mount a fresh /proc, does srt run, with
#          and without `--security-opt systempaths=unconfined`? Short-lived containers under the
#          same strict flags, each followed by the kernel audit lines since it ran. Needs a
#          completed `up` and a loaded profile, and makes nothing
#   check  twelve live checks in the running container. Refused unless the last `up` finished, with
#          the same image. Output is also saved under $WORKCELL_E2E_WORK/results/. Exit code:
#            1  any check FAIL, or the run was refused
#            3  no FAIL, but one of checks 1, 2, 3, 4, 6, 7, 8, 9, 10, 11 or 12 is NOT RUN
#            0  otherwise (check 5 is always NOT RUN here and does not change the code)
#   down   stop the processes, remove the container, the token copy and the stage dir, unload the
#          AppArmor profile if the bed loaded it and pod mode does not use it. A failing step
#          warns, the rest still runs, the exit code is 1. A token copy in a work dir that is not
#          the bed's stays, and `down` fails. If docker cannot say whether the container is there,
#          only the token copy is removed and the exit code is 1 (`purge` then stops too)
#   purge  down, then remove the image, the buildx builder `workcell-e2e-container` (with its base
#          images and build cache), the AppArmor records and the work dir. No machine-wide prune.
#          A failed `down` does not stop purge; the exit code is then non-zero. If `up` loaded a
#          profile under another WORKCELL_E2E_AA_NAME, or removing the image or the builder
#          fails, the work dir is kept and the exit code is non-zero
#   all    up, probe, check, down (`down` always runs; the exit code is the first failure of `up`
#          or `check`, else that of `down`; a failing probe is only reported)
#
# Settings (environment variables, defaults in brackets; an empty value counts as unset):
#   WORKCELL_E2E_WORK         work dir, mode 0700: build context, stage dir, token copy, results,
#                             records for purge. The default is under $HOME; set this to move it.
#                             Its name must start with workcell-e2e
#                             [$HOME/workcell-e2e-container-work]
#   WORKCELL_E2E_IMAGE        image tag [workcell-e2e-container:dev]
#   WORKCELL_E2E_TOKEN_FILE   file with the Claude subscription token, mode 600
#                             [/root/.workcell-e2e/claude-oauth-token]
#   WORKCELL_E2E_SYSTEMPATHS  `unconfined` adds `--security-opt systempaths=unconfined` to the
#                             container (the pod's `procMount: Unmasked`); `masked` leaves the
#                             Docker default. See `probe` [unconfined]
#   WORKCELL_E2E_EGRESS_WAIT  seconds `up` waits at the end for the container to reach the model
#                             API host (outside the sandbox). 0 skips the wait. At the limit `up`
#                             warns and goes on [360]
#   WORKCELL_E2E_CONTROL_URL  https URL check 8 uses as its control instead of its default;
#                             goes to the program in the container on stdin only [unset]
#   WORKCELL_E2E_RUST_IMAGE   image for the cargo build stage [rust:1-bookworm]
#   WORKCELL_E2E_NODE_IMAGE   base of the runtime image [node:22-bookworm-slim]
#   WORKCELL_E2E_AA_NAME      name the AppArmor profile is loaded under: workcell-srt, or
#                             workcell-srt-<suffix> to test a changed profile on a host where
#                             others use workcell-srt. Give the same value to every command
#                             [workcell-srt]
#   WORKCELL_E2E_AA_REPLACE   1 lets `up` replace a loaded profile of that name that the bed did not
#                             load. It is then not unloaded by `down` [0]
#   WCE2E_C7_G_WORKFLOW       workflow check 7 stops serve under [slow]
#
# Token: if the token file is missing, `up` uses the fake value `workcell-placeholder-not-a-secret`
# and records the token state `placeholder` (real: `real`) in $WORKCELL_E2E_WORK/token-state.
# Checks that need a real token report NOT RUN on `placeholder`.
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
REPO=$(cd "$HERE/../.." && pwd -P)

# The program finds apparmor_parser through PATH.
PATH="$PATH:/usr/sbin:/sbin"
# This runs as root, and cargo reads `.cargo/config.toml` from the directory it is started in.
cd "$REPO"
exec cargo run --locked --quiet --manifest-path "$REPO/Cargo.toml" -p workcell-live-host -- \
  container "$@"
