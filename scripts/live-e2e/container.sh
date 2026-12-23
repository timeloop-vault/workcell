#!/bin/bash
# Live end-to-end bed, container mode: ONE plain `docker run` container (`wce2e-container`) on a
# Docker host instead of the k3s pod of run.sh. Same ten checks, same image, config and
# workflows. Run it ON the Docker host, as root, from a copy of the repo (not from a Windows
# checkout).
#
# Usage: container.sh up | probe | check | down | purge | all
#   up     preflight, load the AppArmor profile, build the image, run `workcell generate`, stage
#          /stage, prepare the token, start the container, start agentgateway and `workcell serve`
#          in it (`workcell-live-checks start`), wait for egress
#   probe  does bwrap get its own user namespace, can it mount a fresh /proc, does srt run, with
#          and without `--security-opt systempaths=unconfined`? `workcell-live-checks
#          isolation-probe` in short-lived containers of the same image under the same strict
#          flags, followed by the kernel audit lines since each run. Needs `up` to have built the
#          image and loaded the profile.
#   check  ten live checks in the running container (`workcell-live-checks run`). Refused unless
#          the last `up` finished, with the same image. Output is also
#          saved under $WORKCELL_E2E_WORK/results/. Exit code:
#            1  any check FAIL, or the run was refused
#            3  no FAIL, but one of checks 1, 2, 3, 4, 6, 7, 8, 9 or 10 is NOT RUN
#            0  otherwise (check 5 is always NOT RUN here and does not change the code)
#   down   stop the processes, remove the container, the token copy and the stage dir, unload the
#          AppArmor profile if the bed loaded it and pod mode does not use it. A failing step
#          warns, the rest still runs, the exit code is 1. If docker cannot say whether the
#          container is there, only the token copy is removed; the container, the stage dir and
#          the profile stay, the exit code is 1 (`purge` then stops too).
#   purge  down, then remove the image, the buildx builder `workcell-e2e-container` (with its base
#          images and build cache) and the work dir. No machine-wide prune. A failed `down` does not
#          stop purge; the exit code is then non-zero. If `up` loaded a profile under another
#          WORKCELL_E2E_AA_NAME, the work dir is kept and the exit code is non-zero.
#   all    up, probe, check, down (exit code of check; `down` always runs)
#
# Settings (environment variables, defaults in brackets):
#   WORKCELL_E2E_WORK         work dir, mode 0700: build context, stage dir, token copy, results,
#                             records for purge. The default is under $HOME; set this to move it.
#                             Its name must start with workcell-e2e
#                             [$HOME/workcell-e2e-container-work]
#   WORKCELL_E2E_IMAGE        image tag [workcell-e2e-container:dev]
#   WORKCELL_E2E_TOKEN_FILE   file with the Claude subscription token, mode 600. Only ever
#                             streamed (tr) into the token copy; never held in a variable
#                             [/root/.workcell-e2e/claude-oauth-token]
#   WORKCELL_E2E_SYSTEMPATHS  `unconfined` adds `--security-opt systempaths=unconfined` to the
#                             container (the pod's `procMount: Unmasked`); `masked` leaves the
#                             Docker default. See `probe` [unconfined]
#   WORKCELL_E2E_EGRESS_WAIT  seconds `up` waits at the end for the container to reach the model
#                             API host (outside the sandbox). 0 skips the wait. At the limit `up`
#                             warns and goes on [360]
#   WORKCELL_E2E_CONTROL_URL  https URL check 8 uses as its control instead of its default;
#                             goes to the program on stdin only [unset]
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
set +x

SELF=container.sh
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
REPO=$(cd "$HERE/../.." && pwd -P)

BED=container
MODE=claude
WORK=${WORKCELL_E2E_WORK:-$HOME/workcell-e2e-container-work}
IMAGE=${WORKCELL_E2E_IMAGE:-workcell-e2e-container:dev}
TOKEN_FILE=${WORKCELL_E2E_TOKEN_FILE:-/root/.workcell-e2e/claude-oauth-token}
SYSTEMPATHS=${WORKCELL_E2E_SYSTEMPATHS:-unconfined}
EGRESS_WAIT=${WORKCELL_E2E_EGRESS_WAIT:-360}
CONTROL_URL=${WORKCELL_E2E_CONTROL_URL:-}
RUST_IMAGE=${WORKCELL_E2E_RUST_IMAGE:-rust:1-bookworm}
NODE_IMAGE=${WORKCELL_E2E_NODE_IMAGE:-node:22-bookworm-slim}
AA_NAME=${WORKCELL_E2E_AA_NAME:-workcell-srt}

CTR=wce2e-container
UNIT=$CTR
LABEL_VAL=container.sh
WORK_MARK=.created-by-wce2e-container-sh
STAGE_MARK=.created-by-wce2e-container-sh
STAGE=$WORK/stage
SECDIR=$WORK/secret

# shellcheck source=lib.sh
. "$HERE/lib.sh"

guard_paths() {
  guard_common
  one_line WORKCELL_E2E_CONTROL_URL "$CONTROL_URL"
  case "$SYSTEMPATHS" in unconfined|masked) ;; *) die "WORKCELL_E2E_SYSTEMPATHS: unconfined or masked" ;; esac
}

# The strict flag set (ADR-0012 as amended by ADR-0022, on plain Docker). $1 = unconfined|masked
# for systempaths.
# ADR-0022: the container starts as uid 0 holding only SETUID and SETGID, and `workcell-live-checks
# start` drops to three uids (gateway 1001, serve 1002, harness 1000), and 1003 for the bed's git
# forge. RECORDED, ACCEPTED RISK of
# this mode: a plain Docker container has no user namespace here, so that uid 0 is real host root
# (with just those two capabilities) until the program drops. The pod avoids this with
# `hostUsers: false`; a user namespace for the container run is deferred (ADR-0022 Consequences).
STRICT=()
strict_flags() {
  STRICT=(--user 0:0 --cap-drop ALL --cap-add SETUID --cap-add SETGID
    --security-opt no-new-privileges
    --security-opt "apparmor=$AA_NAME" --security-opt "seccomp=$SECCOMP_FILE"
    --add-host model-proxy.workcell.internal:127.0.0.1
    --add-host git-route.workcell.internal:127.0.0.1
    --add-host forge.workcell.internal:127.0.0.1
    --label "$LABEL_KEY=$LABEL_VAL")
  [ "${1:-$SYSTEMPATHS}" = unconfined ] && STRICT+=(--security-opt systempaths=unconfined)
  return 0
}

# Run a command in the container. Stdin is passed through.
px() { docker exec -i "$CTR" "$@"; }

# Whose is the container? Prints absent, ours or foreign; fails if docker cannot be asked. The list
# tells "not there" from "cannot tell", which a failing `inspect` does not.
ctr_owner() {
  local names label
  names=$(docker ps -a --format '{{.Names}}') || return 1
  if ! grep -qxF -- "$CTR" <<< "$names"; then echo absent; return 0; fi
  label=$(docker inspect --type container -f "{{index .Config.Labels \"$LABEL_KEY\"}}" "$CTR") || return 1
  if [ "$label" = "$LABEL_VAL" ]; then echo ours; else echo foreign; fi
}
ctr_running() {
  [ "$(docker inspect --type container -f '{{.State.Running}}' "$CTR" 2>/dev/null || true)" = true ]
}

token_state() { tr -d '\r\n' < "$WORK/token-state" 2>/dev/null || true; }

preflight() {
  stage "preflight"
  guard_paths
  check_egress_wait
  [ "$(id -u)" = 0 ] || die "run as root on the Docker host"
  command -v docker >/dev/null || die "docker not on PATH"
  docker info >/dev/null 2>&1 || die "docker daemon not reachable"
  docker buildx version >/dev/null 2>&1 \
    || die "docker buildx is not available; the bed builds with a buildx builder of its own"
  PATH="$PATH:/usr/sbin:/sbin"
  command -v apparmor_parser >/dev/null || die "apparmor_parser not found"
  [ -r "$AA_PROFILES" ] || die "AppArmor is not enabled on this host"
  [ -f "$AA_FILE" ] || die "missing $AA_FILE"
  [ -f "$SECCOMP_FILE" ] || die "missing $SECCOMP_FILE"
  [ -f "$HERE/Dockerfile" ] || die "missing $HERE/Dockerfile"
  [ -f "$HERE/measured-versions" ] || die "missing $HERE/measured-versions"
  echo "docker $(docker version -f '{{.Server.Version}}' 2>/dev/null), repo $REPO"
  local owner
  owner=$(ctr_owner) || die "cannot ask docker about container $CTR"
  [ "$owner" != foreign ] \
    || die "a container named $CTR exists and was not made by this script; leaving it alone"
  ensure_work
  echo "work dir $WORK"
  ensure_builder
}

# Write the token copy: $SECDIR (0700, root) / wce2e (0755) / token (1001:1001, 0400), the dir that
# also holds the fake forge credential `forge-basic` (same owner and mode) and
# is bind-mounted read-only at /run/secrets/wce2e. Only the gateway uid (1001) can read it; root in
# the container has no DAC_OVERRIDE, 1000 and 1002 are other. The token only moves as a stream.
make_token() {
  stage "token: copy for the gateway uid 1001"
  rm -rf "$SECDIR"
  install -d -m 0700 "$SECDIR"
  install -d -m 0755 "$SECDIR/wce2e"
  local state dest=$SECDIR/wce2e/token
  if [ -e "$TOKEN_FILE" ]; then
    check_secret_file
    ( umask 077; token_bytes > "$dest" ) || die "could not copy the token file"
    state=real
    echo "copied from the token file (value not shown)"
  else
    echo "WARNING: no token file at $TOKEN_FILE; using a placeholder value." >&2
    echo "WARNING: token-dependent checks will be reported as \"not run\"." >&2
    ( umask 077; printf '%s' "$PLACEHOLDER" > "$dest" ) || die "could not write the placeholder"
    state=placeholder
  fi
  chown 1001:1001 "$dest"
  chmod 0400 "$dest"
  local forge=$SECDIR/wce2e/forge-basic
  ( umask 077; printf '%s' "$FORGE_BASIC" > "$forge" ) || die "could not write the forge credential file"
  chown 1001:1001 "$forge"
  chmod 0400 "$forge"
  printf '%s\n' "$state" > "$WORK/token-state"
  echo "token state: $state"
}

run_container() {
  stage "container: docker run $CTR (strict ADR-0012 flags, systempaths=$SYSTEMPATHS)"
  local owner
  owner=$(ctr_owner) || die "cannot ask docker about container $CTR"
  [ "$owner" != foreign ] || die "a container named $CTR was not made by this script; leaving it alone"
  if [ "$owner" = ours ]; then docker rm -f "$CTR" >/dev/null; fi
  strict_flags
  # tmpfs for the writable dirs: `exec` for the state dir (the binaries are copied there). The mount
  # roots belong to root, mode 0755: `workcell-live-checks start` (root, no CAP_CHOWN or
  # CAP_FOWNER) opens them with chmod 1777 so each uid can make its own subdirectory, then tightens
  # them to 0755 again; root can chmod because it owns them. Nothing of them survives the container.
  local tm=rw,exec,nosuid,nodev,uid=0,gid=0,mode=0755
  # --init: a reaping PID 1 (the pod has the pause process). Without it the killed processes stay
  # zombies and `stop` reports them as still running.
  docker run -d --name "$CTR" --init "${STRICT[@]}" \
    -v "$STAGE:/stage:ro" -v "$SECDIR/wce2e:/run/secrets/wce2e:ro" \
    --tmpfs "/var/lib/wce2e/sessions:$tm" --tmpfs "/var/lib/wce2e/db:$tm" \
    --tmpfs "/var/lib/wce2e/state:$tm" --tmpfs "/var/lib/wce2e/probe:$tm" --tmpfs "/work:$tm" \
    "$IMAGE" >/dev/null || die "docker run failed"
  ctr_running || { docker logs "$CTR" 2>&1 | tail -n 20; die "container is not running"; }
  echo "container $CTR is running"
}

# Remove the token copy and its state file. Returns non-zero, with a loud warning, if it cannot.
remove_token_copy() {
  rm -rf "$SECDIR" "$WORK/token-state" 2>/dev/null
  if [ -e "$SECDIR" ]; then
    echo "WARNING: COULD NOT REMOVE THE TOKEN COPY $SECDIR; remove it by hand" >&2
    return 1
  fi
  return 0
}

# EXIT trap of `up` once the token copy exists: a failed `up` does not leave the copy behind.
up_failed_cleanup() {
  local rc=$?
  if [ "$rc" != 0 ]; then
    echo "up failed (exit $rc); removing the token copy" >&2
    remove_token_copy || true
  fi
}

cmd_up() {
  guard_paths
  setup_clear || die "could not remove $WORK/completed"
  preflight
  aa_acquire
  build
  bwrap_gate
  generate
  stage_files
  trap up_failed_cleanup EXIT
  make_token
  run_container
  start_procs
  wait_egress
  setup_mark
  trap - EXIT
  stage "up: done (container $CTR, token state $(token_state))"
}

# Read-only: matching kernel audit lines since epoch second $1 (AppArmor denials, seccomp).
audit_since() {
  { journalctl -k --no-pager --since "@$1" 2>/dev/null || dmesg 2>/dev/null; } \
    | grep -E "apparmor=\"DENIED\"|type=1326|audit.*seccomp" | tail -n 4 | cut -c1-400 || true
}

cmd_probe() {
  preflight
  aa_loaded || die "$AA_NAME is not loaded; run: container.sh up"
  docker image inspect "$IMAGE" >/dev/null 2>&1 || die "image $IMAGE not found; run: container.sh up"
  local variant since
  for variant in masked unconfined; do
    stage "probe: strict flag set, systempaths $variant"
    since=$(date +%s)
    strict_flags "$variant"
    # The probe asks what the harness uid can do, so it runs as 1000 (the later --user wins).
    docker run --rm "${STRICT[@]}" --user 1000:1000 \
      --entrypoint "$IMAGE_BIN/workcell-live-checks" "$IMAGE" \
      isolation-probe --systempaths "$variant" < /dev/null 2>&1 \
      || echo "the probe of the $variant variant failed (exit $?)"
    echo "kernel audit lines since that run (read-only):"
    audit_since "$since" | sed 's/^/    /'
  done
}

cmd_check() {
  guard_paths
  local owner
  owner=$(ctr_owner) || die "cannot ask docker about container $CTR"
  [ "$owner" != absent ] || die "container $CTR does not exist; run: container.sh up"
  [ "$owner" = ours ] || die "container $CTR was not made by this script"
  ctr_running || die "container $CTR is not running; run: container.sh up"
  setup_require
  restage
  run_checks "$(token_state)"
}

cmd_down() {
  guard_paths
  PATH="$PATH:/usr/sbin:/sbin"
  # A step that fails prints a warning and the rest still runs; the exit code is 1 at the end.
  local rc=0 left='' owner
  UNSURE=
  stage "down: stop processes and remove the container"
  if ! owner=$(ctr_owner); then
    UNSURE=1
    echo "WARNING: cannot tell whether container $CTR is there" >&2
    # The token does not wait for docker: a container that may still run needs no token copy to be
    # stopped safely later.
    if remove_token_copy; then echo "removed: the token copy $SECDIR and $WORK/token-state, if present"; fi
    echo "left: container $CTR (if it exists), stage dir $STAGE, AppArmor profile $AA_NAME"
    return 1
  fi
  setup_clear || rc=1
  case "$owner" in
    ours)
      if ctr_running; then
        stop_procs || echo "stop failed; removing the container anyway" >&2
      fi
      if docker rm -f "$CTR" >/dev/null; then echo "removed container $CTR"
      else echo "WARNING: could not remove container $CTR" >&2; rc=1; left=1; fi ;;
    foreign) echo "container $CTR was not made by this script; left alone" >&2 ;;
    absent) echo "no container $CTR" ;;
  esac
  stage "down: remove the token copy and the stage dir"
  # The token copy goes whenever it exists under the work dir, marker or not. The path above for
  # a docker that gives no answer removes it too.
  if remove_token_copy; then echo "no token copy left"; else rc=1; fi
  remove_stage
  stage "down: release the AppArmor profile $AA_NAME"
  if [ -n "$left" ]; then
    echo "the container may still run; $AA_NAME stays loaded"
  else
    aa_release || rc=1
  fi
  return "$rc"
}

# Exit code: 0 only if down, the image removal and the builder removal all succeeded and no profile
# under another name is left marked. Otherwise 1.
cmd_purge() {
  guard_paths
  local rc=0 down_rc=0 keep=
  cmd_down || down_rc=$?
  [ -z "$UNSURE" ] || { echo "WARNING: purge stops here; nothing more was removed" >&2; return 1; }
  [ "$down_rc" = 0 ] || { echo "WARNING: down failed (exit $down_rc); purge goes on and exits non-zero" >&2; rc=1; }
  stage "purge: image, builder, work dir"
  purge_docker
  [ "$PURGE_RC" = 0 ] || rc=1
  aa_no_other_names || { rc=1; keep=1; }
  if [ -n "$keep" ] || [ -n "$BUILDER_KEPT" ]; then
    echo "work dir $WORK kept: it holds the records, so purge can be run again"
  else
    remove_work
  fi
  purge_notes
  return "$rc"
}

case "${1:-}" in
  up) cmd_up ;;
  probe) cmd_probe ;;
  check) cmd_check ;;
  down) cmd_down ;;
  purge) cmd_purge ;;
  all) run_all cmd_probe ;;
  *) echo "usage: container.sh up | probe | check | down | purge | all" >&2; exit 2 ;;
esac
