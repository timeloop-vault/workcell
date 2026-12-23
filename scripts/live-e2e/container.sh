#!/bin/bash
# Live end-to-end bed, container mode: ONE plain `docker run` container (`wce2e-container`) on a
# Docker host instead of the k3s pod of run.sh. Same eight checks, same in-pod scripts, config and
# workflows. Run it ON the Docker host, as root, from a copy of the repo (not from a Windows
# checkout).
#
# Usage: container.sh up | probe | check | down | purge | all
#   up     preflight, load the AppArmor profile, build the image, run `workcell generate`, stage
#          /stage, prepare the token, start the container, start agentgateway and `workcell serve`
#          in it (in-pod/start.sh), wait for egress
#   probe  does bwrap get its own user namespace, can it mount a fresh /proc, does srt run, with
#          and without `--security-opt systempaths=unconfined`? One line per variant and question
#          (`PROBE <name>: yes|no - <evidence>`), then `ANSWER (...)` lines. Short-lived
#          containers of the same image under the same strict flags. Needs `up` to have built
#          the image and loaded the profile.
#   check  eight live checks in the running container (token injection, sandbox secrecy, loopback
#          reach, a real hello run, opencode, SESSION_KEY handling, the uid split, the command step): PASS,
#          FAIL or NOT RUN each, a summary. Output is also saved under $WORKCELL_E2E_WORK/results/. Exit code:
#            1  any check FAIL (a result with an unknown status counts as FAIL)
#            3  no FAIL, but one of checks 1, 2, 3, 4, 6, 7 or 8 is NOT RUN
#            0  otherwise (check 5 is always NOT RUN and does not change the code)
#   down   stop the processes, remove the container, the token copy and the stage dir, unload the
#          AppArmor profile if `up` was the one that loaded it. A failing step warns, the rest
#          still runs, the exit code is 1.
#   purge  down, then remove the image, the base images this script pulled, the build cache
#          records of this script's builds and the work dir. No machine-wide prune. Cache
#          ownership means "records that appeared during this script's build"; that assumes no
#          other build ran on the host at the same time. A failed `down` does not stop purge; the
#          exit code is then non-zero. If `up` loaded a profile under another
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
#                             API host (unauthenticated TLS connect, outside the sandbox; any HTTP
#                             status counts). 0 skips the wait. At the limit `up` warns and goes
#                             on [360]
#   WORKCELL_E2E_RUST_IMAGE   image for the cargo build stage [rust:1-bookworm]
#   WORKCELL_E2E_NODE_IMAGE   base of the runtime image [node:22-bookworm-slim]
#   WORKCELL_E2E_AA_NAME      name the AppArmor profile is loaded under: workcell-srt, or
#                             workcell-srt-<suffix> to test a changed profile on a host where
#                             others use workcell-srt. Give the same value to every command
#                             [workcell-srt]
#
# Token: if the token file is missing, `up` uses the fake value `workcell-placeholder-not-a-secret`
# and records the token state `placeholder` (real: `real`) in $WORKCELL_E2E_WORK/token-state.
# Checks that need a real token report NOT RUN on `placeholder`.
set -euo pipefail
set +x

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
REPO=$(cd "$HERE/../.." && pwd -P)

WORK=${WORKCELL_E2E_WORK:-$HOME/workcell-e2e-container-work}
IMAGE=${WORKCELL_E2E_IMAGE:-workcell-e2e-container:dev}
TOKEN_FILE=${WORKCELL_E2E_TOKEN_FILE:-/root/.workcell-e2e/claude-oauth-token}
SYSTEMPATHS=${WORKCELL_E2E_SYSTEMPATHS:-unconfined}
EGRESS_WAIT=${WORKCELL_E2E_EGRESS_WAIT:-360}
RUST_IMAGE=${WORKCELL_E2E_RUST_IMAGE:-rust:1-bookworm}
NODE_IMAGE=${WORKCELL_E2E_NODE_IMAGE:-node:22-bookworm-slim}
# The gateway upstream: the anthropic provider default, the same host check 1 uses for its control.
MODEL_HOST=api.anthropic.com

CTR=wce2e-container
LABEL_KEY=workcell-e2e.managed-by
LABEL_VAL=container.sh
PLACEHOLDER=workcell-placeholder-not-a-secret
AA_NAME=${WORKCELL_E2E_AA_NAME:-workcell-srt}
AA_FILE=$REPO/spikes/sandbox-in-pod/apparmor/workcell-srt
SECCOMP_FILE=$REPO/spikes/sandbox-in-pod/seccomp/spike-bwrap.json
WORK_MARK=.created-by-wce2e-container-sh
STAGE_MARK=.created-by-wce2e-container-sh
# Exists in the work dir only while the AppArmor profile was loaded by `up` (so `down` may unload it).
AA_MARK=apparmor-loaded-by-up
# Each profile name has its own marker and profile copy, so that `down` never unloads another name.
AA_SUFFIX=${AA_NAME#workcell-srt}
AA_MARK=$AA_MARK$AA_SUFFIX

STAGE=$WORK/stage
CTX=$WORK/ctx
SECDIR=$WORK/secret

stage() { printf '\n== %s\n' "$*"; }
die() { printf 'container.sh: %s\n' "$*" >&2; exit 1; }

# Refuse work dirs that are not a plain absolute path, or that sit where this bed must not write.
guard_paths() {
  case "$WORK" in /?*) ;; *) die "WORKCELL_E2E_WORK must be an absolute path, got $WORK" ;; esac
  case "$WORK" in *[!A-Za-z0-9._/-]*|*..*) die "odd characters in work dir $WORK" ;; esac
  case "$WORK" in
    *//*|*/|*/.|*/./*) die "work dir $WORK must be a plain path (no //, ./ or trailing /)" ;;
  esac
  case "$WORK" in /|/root|/etc*|/usr*|/var|/bin*|/boot*|/home) die "refusing work dir $WORK" ;; esac
  # The work dir is removed by `purge`: its name must say what it is.
  case "${WORK##*/}" in workcell-e2e*) ;; *) die "the work dir's name must start with workcell-e2e, got ${WORK##*/}" ;; esac
  local v
  for v in "$IMAGE" "$RUST_IMAGE" "$NODE_IMAGE"; do
    case "$v" in *[!A-Za-z0-9._/:@-]*|"") die "odd characters in image name $v" ;; esac
  done
  case "$SYSTEMPATHS" in unconfined|masked) ;; *) die "WORKCELL_E2E_SYSTEMPATHS: unconfined or masked" ;; esac
  case "$AA_NAME" in
    workcell-srt) ;;
    workcell-srt-*[!a-z0-9-]*|workcell-srt-) die "odd characters in WORKCELL_E2E_AA_NAME $AA_NAME" ;;
    workcell-srt-*) ;;
    *) die "WORKCELL_E2E_AA_NAME must be workcell-srt or workcell-srt-<suffix>, got $AA_NAME" ;;
  esac
}

# The strict flag set (ADR-0012 as amended by ADR-0022, on plain Docker). $1 = unconfined|masked
# for systempaths.
# ADR-0022: the container starts as uid 0 holding only SETUID and SETGID, and in-pod/start.sh drops
# to three uids (gateway 1001, serve 1002, harness 1000). RECORDED, ACCEPTED RISK of this mode: a
# plain Docker container has no user namespace here, so that uid 0 is real host root (with just
# those two capabilities) until the scripts drop. The pod avoids this with `hostUsers: false`; a
# user namespace for the container run is deferred (ADR-0022 Consequences).
STRICT=()
strict_flags() {
  STRICT=(--user 0:0 --cap-drop ALL --cap-add SETUID --cap-add SETGID
    --security-opt no-new-privileges
    --security-opt "apparmor=$AA_NAME" --security-opt "seccomp=$SECCOMP_FILE"
    --add-host model-proxy.workcell.internal:127.0.0.1
    --label "$LABEL_KEY=$LABEL_VAL")
  [ "${1:-$SYSTEMPATHS}" = unconfined ] && STRICT+=(--security-opt systempaths=unconfined)
  return 0
}

# Run a command in the container, bounded by PX_TIMEOUT seconds (default 120). Stdin is passed
# through. Reuse this for checks:
#   px bash /stage/in-pod/apicurl.sh -fsS http://127.0.0.1:8080/v1/runs
px() { timeout "${PX_TIMEOUT:-120}" docker exec -i "$CTR" "$@"; }

ctr_label() {
  docker inspect --type container -f "{{index .Config.Labels \"$LABEL_KEY\"}}" "$CTR" 2>/dev/null || true
}
ctr_exists() { docker inspect --type container "$CTR" >/dev/null 2>&1; }
ctr_running() {
  [ "$(docker inspect --type container -f '{{.State.Running}}' "$CTR" 2>/dev/null || true)" = true ]
}

token_state() { tr -d '\r\n' < "$WORK/token-state" 2>/dev/null || true; }

aa_loaded() { grep -q "^$AA_NAME " /sys/kernel/security/apparmor/profiles; }

ensure_work() {
  guard_paths
  [ ! -L "$WORK" ] || die "$WORK is a symlink"
  if [ -e "$WORK" ]; then
    [ -d "$WORK" ] || die "$WORK is not a directory"
    # A dir without our marker is taken over only if it is empty.
    if [ ! -f "$WORK/$WORK_MARK" ]; then
      [ -z "$(ls -A "$WORK")" ] || die "$WORK exists and has no marker from this script; use another WORKCELL_E2E_WORK"
    fi
  fi
  mkdir -p "$WORK"
  chmod 0700 "$WORK"
  : > "$WORK/$WORK_MARK"
}

preflight() {
  stage "preflight"
  guard_paths
  [ "$(id -u)" = 0 ] || die "run as root on the Docker host"
  command -v docker >/dev/null || die "docker not on PATH"
  docker info >/dev/null 2>&1 || die "docker daemon not reachable"
  docker buildx version >/dev/null 2>&1 \
    || die "docker buildx is not available; purge needs it to scope the build cache"
  PATH="$PATH:/usr/sbin:/sbin"
  command -v apparmor_parser >/dev/null || die "apparmor_parser not found"
  [ -r /sys/kernel/security/apparmor/profiles ] || die "AppArmor is not enabled on this host"
  [ -f "$AA_FILE" ] || die "missing $AA_FILE"
  [ -f "$SECCOMP_FILE" ] || die "missing $SECCOMP_FILE"
  [ -f "$HERE/Dockerfile.container" ] || die "missing $HERE/Dockerfile.container"
  [ -f "$HERE/measured-versions" ] || die "missing $HERE/measured-versions"
  echo "docker $(docker version -f '{{.Server.Version}}' 2>/dev/null), repo $REPO"
  if ctr_exists; then
    [ "$(ctr_label)" = "$LABEL_VAL" ] \
      || die "a container named $CTR exists and was not made by this script; leaving it alone"
  fi
  ensure_work
  echo "work dir $WORK"
}

load_apparmor() {
  stage "apparmor: profile $AA_NAME (loaded from the repo file)"
  local copy=$WORK/apparmor-profile$AA_SUFFIX
  tr -d '\r' < "$AA_FILE" > "$copy"
  if [ "$AA_NAME" != workcell-srt ]; then
    sed -E -i "s#^profile workcell-srt #profile $AA_NAME #; s#peer=workcell-srt(,|//)#peer=$AA_NAME\\1#g" "$copy"
    grep -q "^profile $AA_NAME " "$copy" || die "could not rename the profile to $AA_NAME in $copy"
    if grep -Eq 'peer=workcell-srt(,|//)' "$copy"; then die "$copy still has peer rules for workcell-srt"; fi
  fi
  # `down` unloads the profile only if `up` was the one that loaded it. The marker file survives
  # a second `up`; a profile that was already loaded without it is not ours to unload.
  local was_loaded=
  if aa_loaded; then
    was_loaded=1
    if [ -f "$WORK/$AA_MARK" ]; then echo "$AA_NAME was loaded by an earlier up"
    else echo "$AA_NAME was already loaded before up; down will leave it loaded (up reloads it from the repo file)"; fi
  fi
  apparmor_parser -r "$copy" || die "apparmor_parser failed"
  aa_loaded || die "$AA_NAME is not loaded"
  [ -n "$was_loaded" ] || : > "$WORK/$AA_MARK"
  echo "$AA_NAME loaded"
}

# Ids of the records in the build cache, one per line. Fails (non-zero, message) if buildx does.
cache_ids() {
  local o
  o=$(docker buildx du --verbose) || { echo "docker buildx du failed" >&2; return 1; }
  printf '%s\n' "$o" | awk '$1 == "ID:" {print $2}' | sort -u
}

build() {
  stage "build: image $IMAGE"
  rm -rf "$CTX"
  mkdir -p "$CTX"
  local f inputs=()
  for f in Cargo.toml Cargo.lock rust-toolchain rust-toolchain.toml rustfmt.toml crates; do
    [ -e "$REPO/$f" ] && inputs+=("$f")
  done
  tar -C "$REPO" --exclude=target -cf - "${inputs[@]}" | tar -C "$CTX" -xf -
  tr -d '\r' < "$HERE/Dockerfile.container" > "$WORK/Dockerfile.container"
  # Records for purge: which base images were not here before, which cache records this build adds.
  local img
  for img in "$RUST_IMAGE" "$NODE_IMAGE"; do
    docker image inspect "$img" >/dev/null 2>&1 || echo "$img" >> "$WORK/bases-pulled"
  done
  [ ! -f "$WORK/bases-pulled" ] || sort -u -o "$WORK/bases-pulled" "$WORK/bases-pulled"
  # Ownership rule: a cache record is "ours" if it appeared during this build. That assumes no other
  # build ran on the host meanwhile. If the listing before the build failed, nothing is recorded.
  local before_ok=1
  cache_ids > "$WORK/cache-before" || { before_ok=; echo "WARNING: cannot list the build cache; no cache records will be noted for purge" >&2; }
  docker build --progress=plain -t "$IMAGE" -f "$WORK/Dockerfile.container" \
    --label "$LABEL_KEY=$LABEL_VAL" \
    --build-arg "RUST_IMAGE=$RUST_IMAGE" --build-arg "NODE_IMAGE=$NODE_IMAGE" \
    "$CTX" > "$WORK/build.log" 2>&1 \
    || { tail -n 30 "$WORK/build.log" >&2; die "docker build failed (full log: $WORK/build.log)"; }
  tail -n 3 "$WORK/build.log"
  local after
  if [ -n "$before_ok" ] && after=$(cache_ids); then
    printf '%s\n' "$after" | comm -13 "$WORK/cache-before" - >> "$WORK/cache-owned"
    sort -u -o "$WORK/cache-owned" "$WORK/cache-owned"
  else
    echo "WARNING: cache records of this build are not noted; purge will leave them" >&2
  fi
  echo "built $IMAGE ($(docker image inspect -f '{{.Id}}' "$IMAGE" | cut -c1-19)); $( [ -f "$WORK/cache-owned" ] && wc -l < "$WORK/cache-owned" || echo 0) cache records noted for purge"
}

# Die unless $1, the output of `bwrap --version` in image $2, is a line of measured-versions.
check_bwrap() {
  case "$1" in
    *$'\n'*) die "cannot read the bubblewrap version of image $2; the run is refused (ADR-0035)" ;;
    "bubblewrap "[0-9]*) ;;
    *) die "cannot read the bubblewrap version of image $2; the run is refused (ADR-0035)" ;;
  esac
  echo "$1 (image $2)"
  grep -qxF -- "$1" <(tr -d '\r' < "$HERE/measured-versions") \
    || die "$1 is not listed in scripts/live-e2e/measured-versions: the AppArmor and seccomp profiles were not measured with this version, so the run is refused (ADR-0035)"
}

bwrap_gate() {
  stage "bubblewrap: version in the image against measured-versions"
  local out
  out=$(docker run --rm --user 1000:1000 --cap-drop ALL --security-opt no-new-privileges \
    --network none --read-only --label "$LABEL_KEY=$LABEL_VAL" --entrypoint bwrap "$IMAGE" --version \
    | tr -d '\r') || out=
  check_bwrap "$out" "$IMAGE"
}

generate() {
  stage "generate: workcell generate on scripts/live-e2e/config (in a throwaway container)"
  rm -rf "$WORK/config" "$WORK/gen"
  mkdir -p "$WORK/config" "$WORK/gen"
  tr -d '\r' < "$HERE/config/workcell.yaml" > "$WORK/config/workcell.yaml"
  chmod -R a+rX "$WORK/config"
  # generate writes into the container; its files come back as a tar stream on stdout.
  docker run --rm --user 1000:1000 --cap-drop ALL --security-opt no-new-privileges \
    --network none --read-only --tmpfs /tmp:rw,nosuid,nodev,uid=1000,gid=1000 \
    --label "$LABEL_KEY=$LABEL_VAL" -v "$WORK/config:/cfg:ro" --entrypoint bash "$IMAGE" -c \
    'set -e; /opt/workcell/bin/workcell generate --harness claude-code /cfg /tmp/gen >&2; tar -cf - -C /tmp/gen .' \
    | tar -C "$WORK/gen" -xf - || die "workcell generate failed"
  (cd "$WORK/gen" && find . -type f | sort)
}

# Write the token copy: $SECDIR (0700, root) / wce2e (0755) / token (1001:1001, 0400), the dir that
# is bind-mounted read-only at /run/secrets/wce2e. Only the gateway uid (1001) can read it; root in
# the container has no DAC_OVERRIDE, 1000 and 1002 are other. The token only moves as a stream.
make_token() {
  stage "token: copy for the gateway uid 1001"
  rm -rf "$SECDIR"
  install -d -m 0700 "$SECDIR"
  install -d -m 0755 "$SECDIR/wce2e"
  local state dest=$SECDIR/wce2e/token
  if [ -e "$TOKEN_FILE" ]; then
    [ -s "$TOKEN_FILE" ] || die "token file $TOKEN_FILE is empty"
    # Count only: the bytes left after dropping all whitespace. The content is not kept or shown.
    [ "$(tr -d '[:space:]' < "$TOKEN_FILE" | wc -c)" -gt 0 ] \
      || die "token file $TOKEN_FILE holds only whitespace"
    [ "$(stat -c %a "$TOKEN_FILE")" = 600 ] || die "token file $TOKEN_FILE must be mode 600"
    [ "$(stat -c %u "$TOKEN_FILE")" = 0 ] || [ "$(stat -c %u "$TOKEN_FILE")" = "${SUDO_UID:-$(id -u)}" ] \
      || die "token file $TOKEN_FILE must be owned by root or the invoking user"
    # Only a stream: file -> tr (drops CR and LF) -> the copy. No variable.
    ( umask 077; tr -d '\r\n' < "$TOKEN_FILE" > "$dest" ) || die "could not copy the token file"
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
  printf '%s\n' "$state" > "$WORK/token-state"
  echo "token state: $state"
}

stage_files() {
  stage "stage: files for /stage at $STAGE"
  local s=$STAGE f
  if [ -e "$s" ]; then
    [ -f "$s/$STAGE_MARK" ] || die "$s exists and has no marker from this script"
    rm -rf "$s"
  fi
  mkdir -p "$s/bin" "$s/in-pod" "$s/workflows"
  chmod 0700 "$s" || die "could not close $s"
  # The binaries come out of the image (stdout stream of a throwaway container).
  for f in workcell agentgateway; do
    docker run --rm --user 1000:1000 --cap-drop ALL --security-opt no-new-privileges \
      --network none --read-only --label "$LABEL_KEY=$LABEL_VAL" --entrypoint cat "$IMAGE" "/opt/workcell/bin/$f" \
      > "$s/bin/$f" || die "could not copy $f out of the image"
  done
  cp -r "$WORK/gen" "$s/gen"
  for f in "$HERE"/workflows/*.yaml; do tr -d '\r' < "$f" > "$s/workflows/$(basename "$f")"; done
  for f in "$HERE"/in-pod/*; do tr -d '\r' < "$f" > "$s/in-pod/$(basename "$f")"; done
  chmod 755 "$s/bin/workcell" "$s/bin/agentgateway" "$s"/in-pod/*
  : > "$s/$STAGE_MARK"
  # ADR-0022: agentgateway's generated config is for the gateway uid (1001) alone: directories
  # 0700, files 0600, owned by 1001:1001 (a bind mount keeps its numeric owner). It is closed first
  # and the recursive a+rX skips it, so it is never world-readable (the stage dir itself stays
  # 0700 until then).
  local ag="$s/gen/agentgateway"
  [ -d "$ag" ] || die "workcell generate made no gen/agentgateway"
  chmod 0700 "$s" "$ag" || die "could not close $ag"
  find "$s" -path "$ag" -prune -o -exec chmod a+rX {} + || die "could not open the stage dir"
  chown -R 1001:1001 "$ag" \
    && find "$ag" -type d -exec chmod 0700 {} + && find "$ag" -type f -exec chmod 0600 {} + \
    || die "could not restrict $ag to uid 1001"
  (cd "$s" && find . -maxdepth 2 | sort | sed -n '1,30p')
}

run_container() {
  stage "container: docker run $CTR (strict ADR-0012 flags, systempaths=$SYSTEMPATHS)"
  if ctr_exists; then docker rm -f "$CTR" >/dev/null; fi
  strict_flags
  # tmpfs for the writable dirs: `exec` for the state dir (the binaries are copied there). The mount
  # roots belong to root, mode 0755: in-pod/start.sh (root, no CAP_CHOWN or CAP_FOWNER) opens them
  # with chmod 1777 so each uid can make its own subdirectory, then tightens them to 0755 again;
  # root can chmod because it owns them. Nothing of them survives the container.
  local tm=rw,exec,nosuid,nodev,uid=0,gid=0,mode=0755
  # --init: a reaping PID 1 (the pod has the pause process). Without it the killed processes stay
  # zombies and stop.sh reports them as still running.
  docker run -d --name "$CTR" --init "${STRICT[@]}" \
    -v "$STAGE:/stage:ro" -v "$SECDIR/wce2e:/run/secrets/wce2e:ro" \
    --tmpfs "/var/lib/wce2e/sessions:$tm" --tmpfs "/var/lib/wce2e/db:$tm" \
    --tmpfs "/var/lib/wce2e/state:$tm" --tmpfs "/var/lib/wce2e/probe:$tm" --tmpfs "/work:$tm" \
    "$IMAGE" >/dev/null || die "docker run failed"
  sleep 1
  ctr_running || { docker logs "$CTR" 2>&1 | tail -n 20; die "container is not running"; }
  echo "container $CTR is running"
}

# Nothing leaves `check` unredacted: sk-ant token shapes (the placeholder has none) and 64 hex
# characters (the SESSION_KEY shape).
redact() { sed -E 's/sk-ant-[A-Za-z0-9_-]*/[REDACTED]/g; s/[0-9A-Fa-f]{64}/[REDACTED]/g'; }

start_procs() {
  stage "start: workcell serve (it starts agentgateway) in the container"
  # Same redaction as `check`: a failed start prints a log tail. pipefail keeps px's exit code.
  px bash /stage/in-pod/start.sh 2>&1 | tr -d '\r' | redact || die "in-pod start.sh failed"
  px curl -fsS -m 5 -o /dev/null -w 'agentgateway ready: HTTP %{http_code}\n' \
    http://127.0.0.1:15021/healthz/ready
  px bash /stage/in-pod/apicurl.sh -fsS -m 5 -w '\nGET /v1/runs: HTTP %{http_code}\n' http://127.0.0.1:8080/v1/runs
}

# Probe egress from the container (outside the sandbox) with a bare TLS connect: no credential, any
# HTTP status counts. Bounded by EGRESS_WAIT; at the limit it only warns, so a real egress problem
# still shows in checks 1 and 4.
wait_egress() {
  stage "egress: wait for the container to reach $MODEL_HOST (limit ${EGRESS_WAIT}s)"
  case "$EGRESS_WAIT" in *[!0-9]*|"") die "WORKCELL_E2E_EGRESS_WAIT must be a number of seconds" ;; esac
  if [ "$EGRESS_WAIT" -eq 0 ]; then echo "skipped (WORKCELL_E2E_EGRESS_WAIT=0)"; return 0; fi
  local start=$SECONDS n=0 code t
  while :; do
    n=$((n + 1))
    code=$(PX_TIMEOUT=15 px curl -sS -m 5 -o /dev/null -w "%{http_code} %{time_connect}" \
      "https://$MODEL_HOST/" 2>/dev/null | tr -d "\r") || code=""
    case "$code" in
      ""|000*) printf "try %d at %ds: no connect within 5s\n" "$n" "$((SECONDS - start))" ;;
      *) printf "try %d at %ds: connected (HTTP %s)\n" "$n" "$((SECONDS - start))" "${code%% *}"
         echo "egress ready after $((SECONDS - start))s"; return 0 ;;
    esac
    t=$((SECONDS - start))
    if [ "$t" -ge "$EGRESS_WAIT" ]; then
      echo "WARNING: egress to $MODEL_HOST is not ready after ${t}s; checks 1 and 4 will probably fail" >&2
      return 0
    fi
    sleep 3
  done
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
  preflight
  load_apparmor
  build
  bwrap_gate
  generate
  stage_files
  trap up_failed_cleanup EXIT
  make_token
  run_container
  start_procs
  wait_egress
  trap - EXIT
  stage "up: done (container $CTR, token state $(token_state))"
}

# ---------------------------------------------------------------------------------------------
# probe
# ---------------------------------------------------------------------------------------------

# Runs inside a short-lived container. One KEY: value line per fact.
PROBE_SCRIPT='
one() { tr "\n" "|" | sed "s/|\$//; s/|/ | /g" | cut -c1-300; }
echo "ID: $(id)"
echo "UIDMAP: $(tr -s " " < /proc/self/uid_map | one)"
echo "AALABEL: $(cat /proc/self/attr/current 2>&1 | tr -d "\0")"
echo "OWNNS: $(readlink /proc/self/ns/user)"
out=$(bwrap --unshare-user --ro-bind / / readlink /proc/self/ns/user 2>&1); echo "A_RC: $?"; echo "A_OUT: $(echo "$out" | one)"
out=$(bwrap --unshare-user --unshare-pid --ro-bind / / --proc /proc sh -c "echo pid1=\$(cat /proc/1/comm) numeric_entries=\$(ls /proc | grep -c \"^[0-9]\")" 2>&1); echo "B_RC: $?"; echo "B_OUT: $(echo "$out" | one)"
mkdir -p /tmp/wce2e-probe
printf "%s" "{\"network\":{\"allowedDomains\":[\"example.org\"],\"deniedDomains\":[]},\"filesystem\":{\"denyRead\":[],\"allowWrite\":[\"/tmp/wce2e-probe\"],\"denyWrite\":[]}}" > /tmp/wce2e-probe.json
out=$(timeout 90 srt --settings /tmp/wce2e-probe.json -- echo srt-ok 2>&1); echo "S_RC: $?"; echo "S_OUT: $(echo "$out" | one)"
'

# Read-only: matching kernel audit lines since epoch second $1 (AppArmor denials, seccomp).
audit_since() {
  { journalctl -k --no-pager --since "@$1" 2>/dev/null || dmesg 2>/dev/null; } \
    | grep -E "apparmor=\"DENIED\"|type=1326|audit.*seccomp" | tail -n 4 | cut -c1-400 || true
}

declare -A PROBE_RES
# probe_variant <name> <masked|unconfined>: run the probe container, print the PROBE lines, set
# PROBE_RES[<name>.a|b|s] to yes or no.
probe_variant() {
  local name=$1 mode=$2 t0 out
  t0=$(date +%s)
  strict_flags "$mode"
  # The probe asks what the harness uid can do, so it runs as 1000 (the later --user wins).
  out=$(docker run --rm "${STRICT[@]}" --user 1000:1000 --entrypoint bash "$IMAGE" -c "$PROBE_SCRIPT" 2>&1) \
    || { echo "probe container for $name failed to run:"; echo "$out" | tail -n 5; PROBE_RES[$name.a]=no; PROBE_RES[$name.b]=no; PROBE_RES[$name.s]=no; return 0; }
  # A missing line gives an empty value, never a failure of the script.
  get() { { printf '%s\n' "$out" | grep "^$1: " | head -n 1 | sed "s/^$1: //"; } || true; }
  local own a_rc a_out b_rc b_out s_rc s_out any_no=
  own=$(get OWNNS)
  a_rc=$(get A_RC); a_out=$(get A_OUT)
  b_rc=$(get B_RC); b_out=$(get B_OUT)
  s_rc=$(get S_RC); s_out=$(get S_OUT)
  [ -n "$a_rc" ] || { a_rc=none; a_out="no result line"; }
  [ -n "$b_rc" ] || { b_rc=none; b_out="no result line"; }
  [ -n "$s_rc" ] || { s_rc=none; s_out="no result line"; }
  echo "PROBE $name/context: id: $(get ID); uid_map: $(get UIDMAP); own user ns: $own; apparmor label: $(get AALABEL)"
  if [ "$a_rc" = 0 ] && [ -n "$a_out" ] && [ "$a_out" != "$own" ]; then
    PROBE_RES[$name.a]=yes
    echo "PROBE $name/a-bwrap-userns: yes - bwrap --unshare-user ran; its ns $a_out differs from the container's $own"
  else
    PROBE_RES[$name.a]=no; any_no=1
    echo "PROBE $name/a-bwrap-userns: no - exit $a_rc, output: $a_out"
  fi
  if [ "$b_rc" = 0 ] && [ -n "$b_out" ]; then
    PROBE_RES[$name.b]=yes
    echo "PROBE $name/b-fresh-proc: yes - bwrap --unshare-pid --proc /proc ran: $b_out"
  else
    PROBE_RES[$name.b]=no; any_no=1
    echo "PROBE $name/b-fresh-proc: no - exit $b_rc, output: $b_out"
  fi
  if [ "$s_rc" = 0 ] && [[ "$s_out" == *srt-ok* ]]; then
    PROBE_RES[$name.s]=yes
    echo "PROBE $name/srt: yes - srt ran a command: $s_out"
  else
    PROBE_RES[$name.s]=no; any_no=1
    echo "PROBE $name/srt: no - exit $s_rc, output: $s_out"
  fi
  if [ -n "$any_no" ]; then
    echo "PROBE $name/audit: kernel log lines since the run (read-only):"
    audit_since "$t0" | sed 's/^/    /'
  fi
}

cmd_probe() {
  preflight
  aa_loaded || die "$AA_NAME is not loaded; run: container.sh up"
  docker image inspect "$IMAGE" >/dev/null 2>&1 || die "image $IMAGE not found; run: container.sh up"
  stage "probe: strict flag set, systempaths masked (Docker default) and unconfined"
  probe_variant masked masked
  probe_variant unconfined unconfined
  stage "probe: answers"
  local m=${PROBE_RES[masked.a]} u=${PROBE_RES[unconfined.a]}
  echo "ANSWER (a) bwrap --unshare-user gets its own user namespace: masked=$m, unconfined=$u"
  m=${PROBE_RES[masked.b]}; u=${PROBE_RES[unconfined.b]}
  echo "ANSWER (b) bwrap can mount a fresh /proc (--unshare-pid --proc /proc): masked=$m, unconfined=$u"
  echo "ANSWER (srt) srt runs a command: masked=${PROBE_RES[masked.s]}, unconfined=${PROBE_RES[unconfined.s]}"
  if [ "${PROBE_RES[masked.s]}" = yes ]; then
    echo "ANSWER (systempaths) not needed: srt works with the Docker default masked paths"
  elif [ "${PROBE_RES[unconfined.s]}" = yes ]; then
    echo "ANSWER (systempaths) needed: srt works only with systempaths=unconfined"
  else
    echo "ANSWER (systempaths) not enough: srt fails in both variants (see the audit lines)"
  fi
  # The context line of the first variant holds the facts; derive the userns answer from it.
  local map
  map=$(docker run --rm "${STRICT[@]}" --user 1000:1000 --entrypoint cat "$IMAGE" /proc/self/uid_map 2>&1 | tr -s ' ' | tr '\n' ';')
  case "$map" in
    " 0 0 4294967295;"|"0 0 4294967295;")
      echo "ANSWER (userns) the container has no user namespace of its own: uid_map is the identity map '$map'; uid 1000 inside is uid 1000 on the host" ;;
    *) echo "ANSWER (userns) the container has its own user namespace: uid_map '$map'" ;;
  esac
}

# ---------------------------------------------------------------------------------------------
# check. The driver below (record, run_inpod, cmd_check) duplicates the ~90 lines of run.sh's
# cmd_check on purpose: run.sh must not change. Keep the two in step by hand.
# ---------------------------------------------------------------------------------------------

CHECK_ORDER=(1 2 3 4 5 6 7 8)
declare -A C_STATUS C_TEXT C_NAME
RESULT_FILE=
emit() { printf '%s\n' "$*" | redact | tee -a "$RESULT_FILE"; }

# record <n> <status> <sentence>: store and print the one result line of a check.
record() {
  local st=$2 text=$3
  case "$st" in
    PASS|FAIL|"NOT RUN") ;;
    *) text="unknown result status '$st': $text"; st=FAIL ;;
  esac
  C_STATUS[$1]=$st
  C_TEXT[$1]=$text
  emit "CHECK $1: $st - $text"
}

# run_inpod <n> <runid-var-name|-> <cmd...>: run an in-container script, print its evidence lines,
# take its RESULT line as the verdict. A RUNID line is kept in the variable named by the second arg.
run_inpod() {
  local n=$1 idvar=$2 out rc=0 line res=
  shift 2
  out=$(px "$@" 2>&1 | tr -d '\r') || rc=$?
  while IFS= read -r line; do
    case "$line" in
      "RESULT "*) res=${line#RESULT } ;;
      "RUNID "*) [ "$idvar" != - ] && printf -v "$idvar" '%s' "${line#RUNID }"; emit "  run id: ${line#RUNID }" ;;
      *) emit "  $line" ;;
    esac
  done <<< "$out"
  if [ -z "$res" ]; then
    record "$n" FAIL "the in-container script gave no result (exit $rc)"
  else
    record "$n" "${res%% *}$( [ "${res%% *}" = NOT ] && echo " RUN")" "$(printf '%s' "$res" | sed -E 's/^(NOT RUN|PASS|FAIL) //')"
  fi
}

# Copy the in-pod scripts into the stage dir (the container sees it at /stage), so `check` works on
# a container that is already up with older scripts.
restage_inpod() {
  local f
  [ -f "$STAGE/$STAGE_MARK" ] || die "no stage dir at $STAGE; run: container.sh up"
  for f in "$HERE"/in-pod/*; do tr -d '\r' < "$f" > "$STAGE/in-pod/$(basename "$f")"; done
  chmod 755 "$STAGE"/in-pod/*
  # The workflows too (check 7 uses slow.yaml); a running serve may have loaded its set already.
  mkdir -p "$STAGE/workflows"
  for f in "$HERE"/workflows/*.yaml; do tr -d '\r' < "$f" > "$STAGE/workflows/$(basename "$f")"; done
  chmod -R a+rX "$STAGE/workflows"
}

cmd_check() {
  guard_paths
  ctr_exists || die "container $CTR does not exist; run: container.sh up"
  [ "$(ctr_label)" = "$LABEL_VAL" ] || die "container $CTR was not made by this script"
  ctr_running || die "container $CTR is not running; run: container.sh up"
  # The gate of `up` again: a container from an earlier `up` may still be here. die has printed why.
  local out bw
  out=$(px bwrap --version < /dev/null | tr -d '\r') || out=
  bw=$(check_bwrap "$out" "$IMAGE") || exit 1
  mkdir -p "$WORK/results"
  RESULT_FILE="$WORK/results/check-$(date +%Y%m%d-%H%M%S).txt"
  : > "$RESULT_FILE"
  restage_inpod
  local tok
  tok=$(token_state)
  emit "live e2e check, container $CTR, token state: ${tok:-unknown}, $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  emit "output is redacted and saved to $RESULT_FILE"
  emit "$bw"
  C_NAME[1]="token injection and a real upstream answer"
  C_NAME[2]="token not readable or findable inside the sandbox"
  C_NAME[3]="loopback reach from inside the sandbox"
  C_NAME[4]="real Claude Code step through the engine (hello)"
  C_NAME[5]="opencode 2.x with auth: subscription"
  C_NAME[6]="SESSION_KEY and read-only config dir"
  C_NAME[7]="uid split: gateway 1001, serve 1002, harness 1000"
  C_NAME[8]="command step (run: shell)"
  local id=
  # Run order: 1, 4 (makes the session dir), 2, 3, 5, 6, 8, 7. Shown in the summary as 1..8.
  emit ""; emit "== CHECK 1: ${C_NAME[1]}"
  if [ "$tok" = real ]; then PX_TIMEOUT=150 run_inpod 1 - env NODE_NO_WARNINGS=1 node /stage/in-pod/c1_model.js
  else record 1 "NOT RUN" "the token copy holds the placeholder token (token state: ${tok:-unknown})"; fi
  emit ""; emit "== CHECK 4: ${C_NAME[4]}"
  # ADR-0022 (as run.sh): docker exec is root. c4_run.js reads serve's database, so it runs as the
  # serve uid (1002, no capability); an old /work/hello.txt belongs to the harness uid (1000) and
  # /work is sticky, so it is removed as 1000 first.
  # Uid 1002 also reads serve's own log (0600), where agentgateway's output is (opencode mode counts
  # request lines in it).
  local as_serve=(setpriv --reuid 1002 --regid 1002 --groups 1000 --inh-caps=-all --)
  px setpriv --reuid 1000 --regid 1000 --clear-groups --inh-caps=-all -- rm -f /work/hello.txt || true
  if [ "$tok" = real ]; then PX_TIMEOUT=330 run_inpod 4 id "${as_serve[@]}" env NODE_NO_WARNINGS=1 WCE2E_API_TOKEN_FILE=/var/lib/wce2e/state/serve/api-token node /stage/in-pod/c4_run.js
  else record 4 "NOT RUN" "the token copy holds the placeholder token (token state: ${tok:-unknown})"; fi
  emit ""; emit "== CHECK 2: ${C_NAME[2]}"
  PX_TIMEOUT=600 run_inpod 2 - bash /stage/in-pod/sandbox.sh probe "$id"
  emit ""; emit "== CHECK 3: ${C_NAME[3]}"
  PX_TIMEOUT=400 run_inpod 3 - bash /stage/in-pod/sandbox.sh loopback "$id"
  emit ""; emit "== CHECK 5: ${C_NAME[5]}"
  record 5 "NOT RUN" "container mode has no opencode mode and no OpenAI-compatible model server configured; this host cannot reach the model server check 5 needs, so run it in pod mode with WORKCELL_E2E_MODE=opencode"
  emit ""; emit "== CHECK 6: ${C_NAME[6]}"
  PX_TIMEOUT=60 run_inpod 6 - bash /stage/in-pod/c6_session.sh
  # Check 8 needs no model and no token. It runs before check 7, which restarts serve.
  emit ""; emit "== CHECK 8: ${C_NAME[8]}"
  PX_TIMEOUT=600 run_inpod 8 - env NODE_NO_WARNINGS=1 node /stage/in-pod/c8_command.js
  # Check 7 (as run.sh): a hello run, then a long run whose serve is stopped on purpose (the script
  # starts it again). Container mode is the claude mode.
  emit ""; emit "== CHECK 7: ${C_NAME[7]}"
  PX_TIMEOUT=600 run_inpod 7 - env WCE2E_MODE=claude "WCE2E_C7_G_WORKFLOW=${WCE2E_C7_G_WORKFLOW:-slow}" "WCE2E_C7_G_WAIT_MS=${WCE2E_C7_G_WAIT_MS:-2000}" bash /stage/in-pod/c7_uids.sh

  emit ""; emit "== SUMMARY"
  local n fails=0 notrun=0
  for n in "${CHECK_ORDER[@]}"; do
    emit "$(printf 'CHECK %s  %-8s %s' "$n" "${C_STATUS[$n]:-FAIL}" "${C_NAME[$n]}")"
    case "${C_STATUS[$n]:-}" in
      PASS) ;;
      "NOT RUN") [ "$n" != 5 ] && notrun=$((notrun + 1)) ;;
      *) fails=$((fails + 1)) ;;
    esac
  done
  emit "failures: $fails, not run (excluding check 5): $notrun"
  local code=0
  if [ "$fails" -gt 0 ]; then code=1; elif [ "$notrun" -gt 0 ]; then code=3; fi
  emit "exit code: $code"
  emit "saved: $RESULT_FILE"
  return "$code"
}

# ---------------------------------------------------------------------------------------------

cmd_down() {
  guard_paths
  PATH="$PATH:/usr/sbin:/sbin"
  # A step that fails prints a warning and the rest still runs; the exit code is 1 at the end.
  local rc=0
  stage "down: stop processes and remove the container"
  if ctr_exists; then
    if [ "$(ctr_label)" = "$LABEL_VAL" ]; then
      if ctr_running; then
        px bash /stage/in-pod/stop.sh 2>&1 | tr -d '\r' | redact \
          || echo "stop.sh failed; removing the container anyway" >&2
      fi
      if docker rm -f "$CTR" >/dev/null; then echo "removed container $CTR"
      else echo "WARNING: could not remove container $CTR" >&2; rc=1; fi
    else
      echo "container $CTR was not made by this script; left alone" >&2
    fi
  else
    echo "no container $CTR"
  fi
  stage "down: remove the token copy and the stage dir"
  # The token copy goes whenever it exists under the work dir, marker or not.
  if remove_token_copy; then echo "no token copy left"; else rc=1; fi
  if [ -f "$STAGE/$STAGE_MARK" ]; then
    rm -rf "$STAGE"
    echo "removed $STAGE"
  else
    echo "$STAGE has no marker from this script; left alone"
  fi
  stage "down: unload the AppArmor profile $AA_NAME"
  if [ ! -f "$WORK/$AA_MARK" ]; then
    echo "$AA_NAME was not loaded by up (or is already unloaded); left alone"
  elif [ -r /sys/kernel/security/apparmor/profiles ] && aa_loaded; then
    if apparmor_parser -R "$WORK/apparmor-profile$AA_SUFFIX"; then
      echo "unloaded $AA_NAME"
      rm -f "$WORK/$AA_MARK"
    else
      echo "WARNING: apparmor_parser -R failed; $AA_NAME is still loaded" >&2
      rc=1
    fi
  else
    echo "$AA_NAME is not loaded"
    rm -f "$WORK/$AA_MARK"
  fi
  return "$rc"
}

# Succeeds if "$1" (an id) is a line of the newline-delimited list "$2".
id_listed() {
  case $'\n'"$2"$'\n' in *$'\n'"$1"$'\n'*) return 0 ;; *) return 1 ;; esac
}

# Exit code: 0 only if down, the image removal, the base-image removals and the cache removal all
# succeeded, no owned cache record is still listed, and the cache could be verified. Otherwise 1.
cmd_purge() {
  guard_paths
  local rc=0 down_rc=0
  cmd_down || down_rc=$?
  [ "$down_rc" = 0 ] || { echo "WARNING: down failed (exit $down_rc); purge goes on and exits non-zero" >&2; rc=1; }
  stage "purge: image, base images, build cache records, work dir"
  if docker image inspect "$IMAGE" >/dev/null 2>&1; then
    if [ "$(docker image inspect -f "{{index .Config.Labels \"$LABEL_KEY\"}}" "$IMAGE")" = "$LABEL_VAL" ]; then
      if docker rmi "$IMAGE" >/dev/null; then echo "removed image $IMAGE"
      else echo "WARNING: could not remove image $IMAGE" >&2; rc=1; fi
    else
      echo "image $IMAGE has no label from this script; left alone"
    fi
  else
    echo "no image $IMAGE"
  fi
  local img id
  if [ -f "$WORK/bases-pulled" ]; then
    while IFS= read -r img; do
      [ -n "$img" ] || continue
      if ! docker image inspect "$img" >/dev/null 2>&1; then
        echo "base image $img is already gone"
      elif docker rmi "$img" >/dev/null 2>&1; then
        echo "removed base image $img (pulled by this script)"
      else
        echo "WARNING: base image $img could not be removed (in use)" >&2; rc=1
      fi
    done < "$WORK/bases-pulled"
  fi
  # Cache scope: only the records this script's builds added, by id. No machine-wide prune. A record
  # with children cannot go before they do, so repeat until a pass removes nothing more.
  # `--filter id=<id>` (single =) was tested to match exactly one record.
  local cache_bad=
  if [ -f "$WORK/cache-owned" ]; then
    local total left prev=-1 cur pfail=0 n=0
    total=$(wc -l < "$WORK/cache-owned")
    for _ in 1 2 3 4 5 6 7 8 9 10; do
      cur=$(cache_ids) || { cur=; break; }
      left=0
      while IFS= read -r id; do
        [ -n "$id" ] || continue
        id_listed "$id" "$cur" || continue
        left=$((left + 1))
        docker buildx prune -f --filter "id=$id" >/dev/null 2>&1 || pfail=$((pfail + 1))
      done < "$WORK/cache-owned"
      [ "$left" -gt 0 ] && [ "$left" != "$prev" ] || break
      prev=$left
    done
    if cur=$(cache_ids); then
      while IFS= read -r id; do
        [ -n "$id" ] || continue
        if id_listed "$id" "$cur"; then n=$((n + 1)); fi
      done < "$WORK/cache-owned"
      echo "build cache: $((total - n)) of $total records noted by this script's builds are gone, $n still listed (shared with an image that remains, or in use); $pfail prune calls failed"
      [ "$n" = 0 ] || { echo "WARNING: $n owned cache records remain" >&2; cache_bad=1; }
    else
      echo "WARNING: cannot verify cache removal (docker buildx du failed)" >&2
      cache_bad=1
    fi
    [ "$pfail" = 0 ] || { echo "WARNING: $pfail docker buildx prune calls failed" >&2; cache_bad=1; }
  fi
  # A profile that `up` loaded under another name has its marker and copy in the work dir. `down`
  # only handled $AA_NAME, and purge never unloads another name: keep the work dir so it can be.
  local mark suffix other=
  for mark in "$WORK/apparmor-loaded-by-up"*; do
    [ -e "$mark" ] || continue
    suffix=${mark##*/apparmor-loaded-by-up}
    [ "workcell-srt$suffix" != "$AA_NAME" ] || continue
    other=1
    echo "WARNING: the AppArmor profile workcell-srt$suffix, loaded by an earlier up, is still marked as loaded." >&2
    echo "WARNING: unload it first: WORKCELL_E2E_AA_NAME=workcell-srt$suffix container.sh down, then purge again." >&2
  done
  [ -z "$other" ] || { rc=1; echo "work dir $WORK kept: it holds what is needed to unload the profile(s) above"; }
  if [ -n "$cache_bad" ]; then
    rc=1
    echo "work dir $WORK kept: it holds the cache records, so purge can be run again"
  elif [ -n "$other" ]; then
    :
  elif [ -f "$WORK/$WORK_MARK" ] && [ -d "$WORK" ] && [ ! -L "$WORK" ]; then
    rm -rf "$WORK"
    echo "removed work dir $WORK (results included)"
  else
    echo "$WORK has no marker from this script; left alone"
  fi
  echo "Cache removal assumed that no other build ran on this host during this script's builds:"
  echo "records are 'ours' if they appeared while a build of this script ran."
  echo "May remain in Docker: build cache records that are shared with images still on the host"
  echo "(listed by: docker buildx du), and layers of base images that were already here. No"
  echo "machine-wide prune was run."
  return "$rc"
}

case "${1:-}" in
  up) cmd_up ;;
  probe) cmd_probe ;;
  check) cmd_check ;;
  down) cmd_down ;;
  purge) cmd_purge ;;
  all)
    # `die` exits the shell, so each step runs in a subshell: `down` always follows, and the first
    # failure's code wins. A failing `down` never replaces it. The probe only reports; its exit
    # code does not decide the run.
    # Not `( ... ) || rc=$?`: that would switch `set -e` off inside the subshell.
    rc=0 drc=0 prc=0
    set +e
    ( set -e; cmd_up ); rc=$?
    if [ "$rc" = 0 ]; then
      ( set -e; cmd_probe ); prc=$?
      [ "$prc" = 0 ] || echo "probe failed to run (exit $prc); going on" >&2
      ( set -e; cmd_check ); rc=$?
    fi
    ( set -e; cmd_down ); drc=$?
    [ "$rc" != 0 ] || rc=$drc
    exit "$rc" ;;
  *) echo "usage: container.sh up | probe | check | down | purge | all" >&2; exit 2 ;;
esac
