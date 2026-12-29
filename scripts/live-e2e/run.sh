#!/bin/bash
# Live end-to-end bed, pod mode: a strict pod (`wce2e`) in the k3s of the Docker host, with
# agentgateway and `workcell serve` running inside it. Run it ON that host (one k3s node), as root,
# from a copy of the repo (not from a Windows checkout). It talks to the k3s of this host only,
# whatever KUBECONFIG says. This script only starts `workcell-live-host pod` with cargo, so it
# needs a Rust toolchain (`cargo` on PATH) and a C linker. The program starts in the repo root, so
# a relative WORKCELL_E2E_TOKEN_FILE is read from there.
#
# Usage: run.sh up | check | down | purge | all    (anything else exits 2)
#   up     preflight, load the AppArmor profile, install the seccomp profile, build the image and
#          import it into k3s, run `workcell generate`, stage /stage, Secret, pod, start the two
#          processes (`workcell-live-checks start`), wait for egress. From the token step on, a
#          failure or a stop signal clears the record of a completed `up`; the Secret and the pod
#          stay for `down`
#   check  twelve live checks in the running pod (`workcell-live-checks run`). Refused unless the last
#          `up` finished, in the same mode and with the same image. Output is also saved
#          under $WORKCELL_E2E_WORK/results/. Exit code:
#            1  any check FAIL, or the run was refused
#            3  no FAIL, but one of checks 1, 2, 3, 4, 6, 7, 8, 9, 10, 11 or 12 is NOT RUN (in opencode mode also 5)
#            0  otherwise (outside opencode mode NOT RUN of check 5 does not change the code)
#   down   stop the processes, delete the pod and the Secret, remove the stage dir and the token
#          state, unload the AppArmor profile if the bed loaded it and container mode does not use
#          it. A failing step warns, the rest still runs, the exit code is 1. A pod that may still
#          run keeps the stage dir, the token state and the profile. If the cluster cannot say
#          whether the pod is there, nothing is changed and the exit code is 1 (`purge` then stops
#          too)
#   purge  down, then remove the imported image from k3s, the Docker image, the buildx builder
#          `workcell-e2e-pod` (with its base images and build cache), the seccomp profile if the
#          bed installed it and no pod uses it, the AppArmor records and the work dir. No
#          machine-wide prune. A failed `down` does not stop purge; the exit code is then
#          non-zero. The work dir is kept and the exit code is non-zero if the pod or the stage
#          dir could not be removed (a foreign one is left alone and does not count), if removing
#          the image from k3s, the Docker image or the builder fails, or if `up` loaded a profile
#          under another WORKCELL_E2E_AA_NAME
#   all    up, check, down (`down` always runs; the exit code is the first failure of `up` or
#          `check`, else that of `down`)
#
# Settings (environment variables, defaults in brackets; an empty value counts as unset):
#   WORKCELL_E2E_WORK         work dir, mode 0700: build context, generated config, results,
#                             records for purge. Its name must start with workcell-e2e
#                             [$HOME/workcell-e2e-pod-work]
#   WORKCELL_E2E_STAGE        stage dir, hostPath of the pod (written into the pod manifest when
#                             it is applied): one plain name directly under /var/tmp
#                             [/var/tmp/wce2e]
#   WORKCELL_E2E_IMAGE        image tag; written into the pod manifest when it is applied
#                             [workcell-e2e-pod:dev]
#   WORKCELL_E2E_TOKEN_FILE   file with the Claude subscription token, mode 600, owned by root or
#                             the invoking user. It goes into the Secret on kubectl's stdin, never
#                             as an argument [$HOME/.workcell-e2e/claude-oauth-token]
#   WORKCELL_E2E_EGRESS_WAIT  seconds `up` waits at the end for the pod to reach the model server
#                             (outside the sandbox). 0 skips the wait. At the limit `up` warns and
#                             goes on [360]
#   WORKCELL_E2E_CONTROL_URL  https URL check 8 uses as its control instead of its default;
#                             goes to the program on stdin only [unset]
#   WORKCELL_E2E_RUST_IMAGE   image for the cargo build stage [rust:1-bookworm]
#   WORKCELL_E2E_NODE_IMAGE   base of the runtime image [node:22-bookworm-slim]
#   WORKCELL_E2E_AA_NAME      name the AppArmor profile is loaded under and the pod asks for:
#                             workcell-srt, or workcell-srt-<suffix> on a host where others use
#                             workcell-srt. Give the same value to every command [workcell-srt]
#   WORKCELL_E2E_AA_REPLACE   1 lets `up` replace a loaded profile of that name that the bed did not
#                             load. It is then not unloaded by `down` [0]
#   WCE2E_C7_G_WORKFLOW       workflow check 7 stops serve under [slow]
#
# opencode mode: WORKCELL_E2E_MODE=opencode runs the same twelve checks with opencode 2.x as the
# harness and the gateway provider `openai-compatible`, against a real OpenAI-compatible model
# server. Its settings; `up`, `check` and `all` need all of them:
#   WORKCELL_E2E_MODE      claude (default) or opencode
#   WORKCELL_E2E_UPSTREAM  base URL of the model server, ending in /v1 (http://host:port/v1)
#   WORKCELL_E2E_MODEL     model id the server knows
#   WORKCELL_E2E_TOKEN_FILE  now holds the server's API key (mode 600; a missing file is an error)
# The upstream and the key go to the program on stdin, and it keeps both out of its output.
#
# Token: if the token file is missing, `up` uses the fake value `workcell-placeholder-not-a-secret`
# and marks the Secret with the label workcell-e2e/token=placeholder (real: workcell-e2e/token=real).
# Checks that need a real token report NOT RUN on `placeholder`. The mark is also written to
# $WORKCELL_E2E_WORK/token-state.
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
REPO=$(cd "$HERE/../.." && pwd -P)

# The program finds apparmor_parser through PATH.
PATH="$PATH:/usr/sbin:/sbin"
# This runs as root, and cargo reads `.cargo/config.toml` from the directory it is started in.
cd "$REPO"
exec cargo run --locked --quiet --manifest-path "$REPO/Cargo.toml" -p workcell-live-host -- \
  pod "$@"
