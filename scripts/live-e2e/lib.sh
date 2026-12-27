#!/bin/bash
# The shell half of the live end-to-end bed's pod mode. Sourced by run.sh, never run. Container
# mode is in the Rust program `workcell-live-host`.
# No judgement about the unit is made here: `workcell-live-checks` in the image makes them all.
# But this file and its caller do hold host-side safety logic (what may be deleted, the completed
# `up`, the shared AppArmor profile, an interrupted import). That breaks the shell rule of
# AGENTS.md and moves to a Rust host program next. Until then test-drivers.sh tests it.
#
# The sourcing script sets `set -euo pipefail` and `set +x`, then:
#   SELF HERE REPO BED (pod) LABEL_VAL UNIT MODE WORK WORK_MARK STAGE STAGE_MARK IMAGE
#   RUST_IMAGE NODE_IMAGE TOKEN_FILE EGRESS_WAIT CONTROL_URL AA_NAME
#   (opencode mode: UPSTREAM MODEL)
# and reads WORKCELL_E2E_AA_REPLACE from the environment.
# and defines `px <command...>`, which runs a command in the unit and passes stdin through.

LABEL_KEY=workcell-e2e.managed-by
# shellcheck disable=SC2034 # read by cmd_up in run.sh
PLACEHOLDER=workcell-placeholder-not-a-secret
# The credential file of the git route: base64 of the fake x-access-token:sk-test-not-a-real-key
# that the bed's own forge takes (ADR-0026 wants it pre-encoded). Not a secret.
# shellcheck disable=SC2034 # read by run.sh
FORGE_BASIC=eC1hY2Nlc3MtdG9rZW46c2stdGVzdC1ub3QtYS1yZWFsLWtleQ==
AA_FILE=$REPO/spikes/sandbox-in-pod/apparmor/workcell-srt
# shellcheck disable=SC2034 # read by run.sh, which installs the seccomp profile
SECCOMP_FILE=$REPO/spikes/sandbox-in-pod/seccomp/spike-bwrap.json
# Who uses which AppArmor profile, for both modes of this host. /run is emptied at boot, as are the
# loaded profiles.
AA_ROOT=/run/workcell-e2e/apparmor
AA_PROFILES=/sys/kernel/security/apparmor/profiles
AA_POLICY=/sys/kernel/security/apparmor/policy/profiles
# This mode's own buildx builder. Base images and build cache live in it, not in the host's store.
BUILDER=workcell-e2e-$BED
# The program in the image, and in the unit.
IMAGE_BIN=/opt/workcell/bin
LC=/stage/bin/workcell-live-checks

stage() { printf '\n== %s\n' "$*"; }
die() { printf '%s: %s\n' "$SELF" "$*" >&2; exit 1; }

# -- paths and settings ---------------------------------------------------------------------------

# Refuse settings that are not plain, and work dirs where this bed must not write.
guard_common() {
  case "$WORK" in /?*) ;; *) die "WORKCELL_E2E_WORK must be an absolute path, got $WORK" ;; esac
  case "$WORK" in *[!A-Za-z0-9._/-]*|*..*) die "odd characters in work dir $WORK" ;; esac
  case "$WORK" in
    *//*|*/|*/.|*/./*) die "work dir $WORK must be a plain path (no //, ./ or trailing /)" ;;
  esac
  case "$WORK" in /|/root|/etc*|/usr*|/var|/bin*|/boot*|/home) die "refusing work dir $WORK" ;; esac
  # The work dir is removed by `purge`: its name must say what it is.
  case "${WORK##*/}" in workcell-e2e*) ;; *) die "the work dir's name must start with workcell-e2e, got ${WORK##*/}" ;; esac
  local v
  # shellcheck disable=SC2153 # IMAGE is set by the sourcing script, it is not a typo of image
  for v in "$IMAGE" "$RUST_IMAGE" "$NODE_IMAGE"; do
    case "$v" in *[!A-Za-z0-9._/:@-]*|"") die "odd characters in image name $v" ;; esac
  done
  case "$AA_NAME" in
    workcell-srt) ;;
    workcell-srt-*[!a-z0-9-]*|workcell-srt-) die "odd characters in WORKCELL_E2E_AA_NAME $AA_NAME" ;;
    workcell-srt-*) ;;
    *) die "WORKCELL_E2E_AA_NAME must be workcell-srt or workcell-srt-<suffix>, got $AA_NAME" ;;
  esac
  case "${WORKCELL_E2E_AA_REPLACE:-0}" in 0|1) ;; *) die "WORKCELL_E2E_AA_REPLACE: 0 or 1" ;; esac
}

check_egress_wait() {
  case "$EGRESS_WAIT" in *[!0-9]*|"") die "WORKCELL_E2E_EGRESS_WAIT must be a number of seconds" ;; esac
}

# A value that goes to the program as one `name=value` line: a line break would add a line.
one_line() { # setting-name value
  case "$2" in *$'\n'*|*$'\r'*) die "$1 must be one line" ;; esac
}

ensure_work() {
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

remove_work() {
  if [ -f "$WORK/$WORK_MARK" ] && [ -d "$WORK" ] && [ ! -L "$WORK" ]; then
    rm -rf "$WORK"
    echo "removed work dir $WORK (results included)"
  else
    echo "$WORK has no marker from this script; left alone"
  fi
}

# -- secrets --------------------------------------------------------------------------------------

# The token or key file: not empty, not whitespace only, mode 600, owned by root or the caller.
check_secret_file() {
  [ -s "$TOKEN_FILE" ] || die "token file $TOKEN_FILE is empty"
  # Count only: the bytes left after dropping all whitespace. The content is not kept or shown.
  [ "$(tr -d '[:space:]' < "$TOKEN_FILE" | wc -c)" -gt 0 ] \
    || die "token file $TOKEN_FILE holds only whitespace"
  [ "$(stat -c %a "$TOKEN_FILE")" = 600 ] || die "token file $TOKEN_FILE must be mode 600"
  local owner
  owner=$(stat -c %u "$TOKEN_FILE")
  [ "$owner" = 0 ] || [ "$owner" = "${SUDO_UID:-$(id -u)}" ] \
    || die "token file $TOKEN_FILE must be owned by root or the invoking user"
}

# The secret as a stream (CR and LF dropped). Only ever piped: never a variable or an argument.
token_bytes() { tr -d '\r\n' < "$TOKEN_FILE"; }

# The `name=value` lines of the program's stdin. `upstream` leaves the key out, `start` adds it,
# `run` also adds the control URL. In claude mode with nothing to say, stdin is empty.
secrets_stream() { # upstream|start|run
  # shellcheck disable=SC2153 # MODE is set by the sourcing script, it is not a typo of mode
  if [ "$MODE" = opencode ]; then
    printf 'upstream=%s\n' "$UPSTREAM" || return 1
    if [ "$1" != upstream ]; then
      printf 'key=' && token_bytes && echo || return 1
    fi
  fi
  if [ "$1" = run ] && [ -n "$CONTROL_URL" ]; then
    printf 'control-url=%s\n' "$CONTROL_URL" || return 1
  fi
  return 0
}

# -- AppArmor: one profile, shared by both modes --------------------------------------------------

aa_loaded() { grep -q "^$AA_NAME " "$AA_PROFILES"; }

# Identifies the load of $AA_NAME that is in the kernel now: its directory under policy/profiles,
# whose number is new when a profile is unloaded and loaded again, and the kernel's hash of the
# loaded policy. Prints nothing if either cannot be read (a directory name alone says too little);
# then no load is ever taken for the bed's own.
aa_identity() {
  local d h out=
  for d in "$AA_POLICY/$AA_NAME".*; do
    [ -d "$d" ] || continue
    h=$(cat "$d/sha256" "$d/sha1" 2>/dev/null | tr '\n' ' ') || true
    [ -n "${h// /}" ] || return 0
    out+="${d##*/} $h"$'\n'
  done
  printf '%s' "$out"
}

# Succeeds if the loaded profile is still the one the bed recorded in $1/load.
aa_is_our_load() { # record-dir
  local now
  now=$(aa_identity)
  [ -n "$now" ] && [ "$now" = "$(cat "$1/load" 2>/dev/null)" ]
}

# Loads the profile from the repo file and notes that this mode uses it.
aa_acquire() {
  stage "apparmor: profile $AA_NAME (loaded from the repo file)"
  local d=$AA_ROOT/$AA_NAME
  mkdir -p "$d"
  tr -d '\r' < "$AA_FILE" > "$d/profile"
  if [ "$AA_NAME" != workcell-srt ]; then
    sed -E -i "s#^profile workcell-srt #profile $AA_NAME #; s#peer=workcell-srt(,|//)#peer=$AA_NAME\\1#g" "$d/profile"
    grep -q "^profile $AA_NAME " "$d/profile" || die "could not rename the profile to $AA_NAME"
    if grep -Eq 'peer=workcell-srt(,|//)' "$d/profile"; then die "$d/profile still has peer rules for workcell-srt"; fi
  fi
  # A profile that was loaded before the bed touched it is not the bed's to replace or unload.
  if ! aa_loaded; then
    : > "$d/loaded-by-bed"
  elif ! aa_is_our_load "$d"; then
    [ "${WORKCELL_E2E_AA_REPLACE:-0}" = 1 ] \
      || die "the AppArmor profile $AA_NAME is loaded, and not by this bed (or that cannot be checked); load under another name with WORKCELL_E2E_AA_NAME=workcell-srt-<suffix>, or replace it knowingly with WORKCELL_E2E_AA_REPLACE=1"
    rm -f "$d/loaded-by-bed"
  fi
  apparmor_parser -r "$d/profile" || die "apparmor_parser failed"
  aa_loaded || die "$AA_NAME is not loaded"
  aa_identity > "$d/load"
  [ -s "$d/load" ] \
    || echo "WARNING: cannot identify this load under $AA_POLICY; the bed will leave $AA_NAME loaded" >&2
  : > "$d/user-$BED"
  echo "$AA_NAME loaded"
}

# Ends this mode's use. The profile is unloaded only if the bed loaded it, it is still that load and
# no mode uses it.
aa_release() {
  local d=$AA_ROOT/$AA_NAME u
  rm -f "$d/user-$BED"
  if [ ! -f "$d/loaded-by-bed" ]; then
    echo "$AA_NAME was not loaded by the bed (or is already unloaded); left alone"
    return 0
  fi
  for u in "$d"/user-*; do
    [ -e "$u" ] || continue
    echo "$AA_NAME is still used by the ${u##*/user-} mode; left loaded"
    return 0
  done
  if ! aa_loaded; then
    echo "$AA_NAME is not loaded"
  elif ! aa_is_our_load "$d"; then
    echo "$AA_NAME was loaded again since the bed loaded it (or that cannot be checked); left loaded"
  else
    apparmor_parser -R "$d/profile" \
      || { echo "WARNING: apparmor_parser -R failed; $AA_NAME is still loaded" >&2; return 1; }
    echo "unloaded $AA_NAME"
  fi
  rm -f "$d/loaded-by-bed" "$d/load"
}

# Fails, with the way out, if a profile under another name is still marked as used by this mode:
# `down` only handles $AA_NAME, and `purge` never unloads another name.
aa_no_other_names() {
  local mark name rc=0
  for mark in "$AA_ROOT"/*/user-"$BED"; do
    [ -e "$mark" ] || continue
    name=${mark%/*}
    name=${name##*/}
    [ "$name" != "$AA_NAME" ] || continue
    rc=1
    echo "WARNING: the AppArmor profile $name, loaded by an earlier up, is still marked as used." >&2
    echo "WARNING: release it first: WORKCELL_E2E_AA_NAME=$name $SELF down, then purge again." >&2
  done
  return "$rc"
}

# -- the completed `up` ----------------------------------------------------------------------------

# $WORK/completed holds the mode, the image tag and the image id of the last `up`, and is there only
# if that `up` finished. `check` runs on nothing else.
setup_clear() {
  [ -f "$WORK/$WORK_MARK" ] || return 0
  rm -f "$WORK/completed" "$WORK/completed.new"
}

# BUILT_ID is set by `build`.
setup_mark() {
  { printf '%s\n' "$MODE" "$IMAGE" "$BUILT_ID" > "$WORK/completed.new" \
    && mv "$WORK/completed.new" "$WORK/completed"; } || die "could not write $WORK/completed"
}

setup_require() {
  local mode image id now
  [ -f "$WORK/completed" ] \
    || die "no completed up is recorded in $WORK (up did not finish, or down ran); run: $SELF up"
  { read -r mode && read -r image && read -r id; } < "$WORK/completed" \
    || die "$WORK/completed is incomplete; run: $SELF up"
  [ "$mode" = "$MODE" ] || die "up ran in $mode mode, check is in $MODE mode; use the same mode, or run: $SELF up"
  [ "$image" = "$IMAGE" ] || die "up ran with image $image, check has $IMAGE; use the same tag, or run: $SELF up"
  now=$(image_id) || die "cannot read the id of image $IMAGE"
  [ "$now" = "$id" ] || die "the tag $IMAGE names another image than the one up completed with; run: $SELF up"
}

# -- the bed's builder and image -------------------------------------------------------------------

image_id() { docker image inspect -f '{{.Id}}' "$IMAGE"; }

image_label() {
  docker image inspect -f "{{index .Config.Labels \"$LABEL_KEY\"}}" "$IMAGE"
}

# Whose is the builder? Prints absent, ours or foreign; fails if buildx cannot be asked. It is ours
# if it has the node name that $WORK/builder records.
builder_owner() {
  local list info node
  list=$(docker buildx ls) || return 1
  if ! printf '%s\n' "$list" | awk -v b="$BUILDER" '{sub(/\*$/, "", $1)} $1 == b {f=1} END {exit !f}'; then
    echo absent
    return 0
  fi
  info=$(docker buildx inspect "$BUILDER") || return 1
  node=$(cat "$WORK/builder" 2>/dev/null) || node=
  if [ -n "$node" ] && printf '%s\n' "$info" | awk -v n="$node" '$1 == "Name:" && $2 == n {f=1} END {exit !f}'; then
    echo ours
  else
    echo foreign
  fi
}

# Makes the builder if it is not there, and starts it: the proof that buildx can do what the bed
# needs. The node name is recorded first, so an interrupted create is still the bed's.
ensure_builder() {
  local owner node
  owner=$(builder_owner) || die "cannot ask docker buildx about its builders"
  [ "$owner" != foreign ] \
    || die "a buildx builder named $BUILDER exists and $WORK has no record that this bed made it; leaving it alone (another work dir? if it is yours to remove: docker buildx rm $BUILDER)"
  if [ "$owner" = absent ]; then
    node=$BUILDER-$(cut -c1-8 /proc/sys/kernel/random/uuid)
    printf '%s\n' "$node" > "$WORK/builder"
    docker buildx create --name "$BUILDER" --node "$node" --driver docker-container >/dev/null \
      || die "could not create the buildx builder $BUILDER (driver docker-container)"
  fi
  docker buildx inspect --bootstrap "$BUILDER" >/dev/null \
    || die "the buildx builder $BUILDER does not start"
  echo "builder $BUILDER"
}

build() {
  stage "build: image $IMAGE"
  # A tag that someone else built is not overwritten.
  if docker image inspect "$IMAGE" >/dev/null 2>&1; then
    [ "$(image_label)" = "$LABEL_VAL" ] \
      || die "image $IMAGE exists and was not built by this script; set WORKCELL_E2E_IMAGE"
  fi
  local ctx=$WORK/ctx
  rm -rf "$ctx"
  mkdir -p "$ctx"
  local f inputs=()
  for f in Cargo.toml Cargo.lock rust-toolchain rust-toolchain.toml rustfmt.toml crates; do
    [ -e "$REPO/$f" ] && inputs+=("$f")
  done
  tar -C "$REPO" --exclude=target -cf - "${inputs[@]}" | tar -C "$ctx" -xf -
  tr -d '\r' < "$HERE/Dockerfile" > "$WORK/Dockerfile"
  docker buildx build --builder "$BUILDER" --load --provenance=false --progress=plain \
    -t "$IMAGE" -f "$WORK/Dockerfile" \
    --label "$LABEL_KEY=$LABEL_VAL" \
    --build-arg "RUST_IMAGE=$RUST_IMAGE" --build-arg "NODE_IMAGE=$NODE_IMAGE" \
    "$ctx" > "$WORK/build.log" 2>&1 \
    || { tail -n 30 "$WORK/build.log" >&2; die "docker build failed (full log: $WORK/build.log)"; }
  tail -n 3 "$WORK/build.log"
  BUILT_ID=$(image_id) || die "cannot read the id of the built image $IMAGE"
  echo "built $IMAGE ($(printf '%s\n' "$BUILT_ID" | cut -c1-19))"
}

# Removes the image (if this script built it) and the builder (if the bed made it), and with the
# builder its base images and build cache. Sets PURGE_RC=1 if a removal failed, BUILDER_KEPT=1 if
# the record of the builder must be kept.
# shellcheck disable=SC2034 # PURGE_RC and BUILDER_KEPT are read by cmd_purge in the sourcing script
purge_docker() {
  PURGE_RC=0 BUILDER_KEPT=
  if docker image inspect "$IMAGE" >/dev/null 2>&1; then
    if [ "$(image_label)" = "$LABEL_VAL" ]; then
      if docker rmi "$IMAGE" >/dev/null; then echo "removed image $IMAGE"
      else echo "WARNING: could not remove image $IMAGE" >&2; PURGE_RC=1; fi
    else
      echo "image $IMAGE has no label from this script; left alone"
    fi
  else
    echo "no image $IMAGE"
  fi
  local owner
  owner=$(builder_owner) || owner=unknown
  case "$owner" in
    absent) echo "no builder $BUILDER" ;;
    foreign) echo "builder $BUILDER was not made by this bed; left alone" ;;
    ours)
      if docker buildx rm "$BUILDER" >/dev/null; then echo "removed builder $BUILDER (its base images and build cache)"
      else echo "WARNING: could not remove builder $BUILDER" >&2; PURGE_RC=1 BUILDER_KEPT=1; fi ;;
    *) echo "WARNING: cannot ask docker buildx about builder $BUILDER" >&2; PURGE_RC=1 BUILDER_KEPT=1 ;;
  esac
}

purge_notes() {
  echo "May remain in Docker: the BuildKit image the builder ran from (moby/buildkit), which others"
  echo "may use. No base image of the host was removed and no machine-wide prune was run."
}

# -- throwaway containers of the image: bwrap gate and generate -----------------------------------

# `docker run` as uid 1000 with no capability, no network and a read-only root.
in_image() { # [more docker options] <image> [args]
  docker run --rm --user 1000:1000 --cap-drop ALL --security-opt no-new-privileges \
    --network none --read-only --label "$LABEL_KEY=$LABEL_VAL" "$@"
}

bwrap_gate() {
  stage "bubblewrap: version in the image against measured-versions"
  tr -d '\r' < "$HERE/measured-versions" > "$WORK/measured-versions"
  chmod 0644 "$WORK/measured-versions"
  in_image -v "$WORK/measured-versions:/measured-versions:ro" \
    --entrypoint "$IMAGE_BIN/workcell-live-checks" "$IMAGE" \
    bwrap-gate --measured-versions /measured-versions --image "$IMAGE" < /dev/null \
    || die "the bubblewrap gate refused image $IMAGE (ADR-0035)"
}

generate() {
  stage "generate: workcell generate on scripts/live-e2e/config (in a throwaway container)"
  rm -rf "$WORK/config" "$WORK/gen"
  mkdir -p "$WORK/config" "$WORK/gen"
  local harness=claude-code
  if [ "$MODE" = opencode ]; then
    harness=opencode
    # The program checks upstream and model and fills the template, in the work dir only.
    { secrets_stream upstream && echo --- && tr -d '\r' < "$HERE/config/workcell-opencode.yaml"; } \
      | in_image -i --entrypoint "$IMAGE_BIN/workcell-live-checks" "$IMAGE" \
          render-config --model "$MODEL" > "$WORK/config/workcell.yaml" \
      || die "render-config failed"
  else
    tr -d '\r' < "$HERE/config/workcell.yaml" > "$WORK/config/workcell.yaml"
  fi
  chmod -R a+rX "$WORK/config"
  # generate writes into the container; its files come back as a tar stream on stdout.
  # shellcheck disable=SC2016 # "$1" is for the bash in the container, this shell must not expand it
  in_image --tmpfs /tmp:rw,nosuid,nodev,uid=1000,gid=1000 -v "$WORK/config:/cfg:ro" \
    --entrypoint bash "$IMAGE" -c \
    'set -e; /opt/workcell/bin/workcell generate --harness "$1" /cfg /tmp/gen >&2; tar -cf - -C /tmp/gen .' \
    sh "$harness" < /dev/null \
    | tar -C "$WORK/gen" -xf - || die "workcell generate failed"
  (cd "$WORK/gen" && find . -type f | sort)
}

# -- the stage dir (/stage in the unit) -----------------------------------------------------------

stage_is_ours() {
  [ ! -L "$STAGE" ] && [ -d "$STAGE" ] && [ -O "$STAGE" ] && [ -f "$STAGE/$STAGE_MARK" ]
}

remove_stage() {
  if stage_is_ours; then
    rm -rf "$STAGE"
    echo "removed $STAGE"
  elif [ -e "$STAGE" ] || [ -L "$STAGE" ]; then
    echo "$STAGE has no marker from this script; left alone"
  else
    echo "no stage dir $STAGE"
  fi
}

# The files of the stage dir that come straight from the repo.
copy_repo_files() {
  local f
  for f in "$HERE"/workflows/*.yaml; do tr -d '\r' < "$f" > "$STAGE/workflows/${f##*/}"; done
  tr -d '\r' < "$HERE/measured-versions" > "$STAGE/measured-versions"
  chmod -R a+rX "$STAGE/workflows"
  chmod a+r "$STAGE/measured-versions"
}

stage_files() {
  stage "stage: files for /stage at $STAGE"
  if [ -e "$STAGE" ] || [ -L "$STAGE" ]; then
    stage_is_ours || die "$STAGE exists and has no marker from this script; remove it by hand"
    rm -rf "$STAGE"
  fi
  mkdir -p "${STAGE%/*}"
  mkdir -m 0700 "$STAGE" || die "could not create $STAGE"
  : > "$STAGE/$STAGE_MARK"
  mkdir "$STAGE/bin" "$STAGE/workflows"
  # The binaries come out of the image (stdout stream of a throwaway container).
  local f
  for f in workcell agentgateway workcell-live-checks; do
    in_image --entrypoint cat "$IMAGE" "$IMAGE_BIN/$f" < /dev/null > "$STAGE/bin/$f" \
      || die "could not copy $f out of the image"
  done
  cp -R "$WORK/gen" "$STAGE/gen"
  copy_repo_files
  chmod 755 "$STAGE"/bin/*
  # ADR-0022: agentgateway's generated config is for the gateway uid (1001) alone: directories
  # 0700, files 0600, owned by 1001:1001 (a mount keeps its numeric owner). It is closed first
  # and the recursive a+rX skips it, so it is never world-readable (the stage dir itself stays
  # 0700 until then).
  local ag="$STAGE/gen/agentgateway"
  [ -d "$ag" ] || die "workcell generate made no gen/agentgateway"
  chmod 0700 "$STAGE" "$ag" || die "could not close $ag"
  find "$STAGE" -path "$ag" -prune -o -exec chmod a+rX {} + || die "could not open the stage dir"
  { chown -R 1001:1001 "$ag" \
    && find "$ag" -type d -exec chmod 0700 {} + && find "$ag" -type f -exec chmod 0600 {} +; } \
    || die "could not restrict $ag to uid 1001"
  (cd "$STAGE" && find . -maxdepth 2 | sort | sed -n '1,30p')
}

# `check` on a unit that is already up takes the repo's workflows and measured versions as they are
# now. A running serve does not reload workflows.
restage() {
  stage_is_ours || die "no stage dir of this script at $STAGE; run: $SELF up"
  mkdir -p "$STAGE/workflows"
  copy_repo_files
}

# -- the program in the unit ----------------------------------------------------------------------

start_procs() {
  stage "start: workcell serve (it starts agentgateway) in the $BED"
  secrets_stream start | px "$LC" start --mode "$MODE" 2>&1 || die "start failed"
}

stop_procs() { px "$LC" stop < /dev/null 2>&1; }

wait_egress() {
  stage "egress: wait for the $BED to reach the model server (limit ${EGRESS_WAIT}s)"
  check_egress_wait
  if [ "$EGRESS_WAIT" -eq 0 ]; then echo "skipped (WORKCELL_E2E_EGRESS_WAIT=0)"; return 0; fi
  secrets_stream upstream | px "$LC" egress --mode "$MODE" --limit "$EGRESS_WAIT" 2>&1 \
    || die "the egress wait failed"
}

# Runs the ten checks. The output, already redacted by the program, is also saved under results/,
# and the program's exit code is the return code.
run_checks() { # token-state
  mkdir -p "$WORK/results"
  local file
  file=$WORK/results/check-$(date +%Y%m%d-%H%M%S).txt
  local args=(run --bed "$BED" --mode "$MODE" --token-state "${1:-unknown}"
    --measured-versions /stage/measured-versions --image "$IMAGE" --unit "$UNIT"
    --started "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --saved-as "$file"
    --c7-g-workflow "${WCE2E_C7_G_WORKFLOW:-slow}")
  [ "$MODE" != opencode ] || args+=(--model "$MODEL")
  local st=(0 0 0)
  secrets_stream run | px "$LC" "${args[@]}" 2>&1 | tee "$file" || st=("${PIPESTATUS[@]}")
  local rc=${st[1]}
  # A run whose secrets or results file failed is never a pass.
  if [ "$rc" = 0 ] && { [ "${st[0]}" != 0 ] || [ "${st[2]}" != 0 ]; }; then rc=1; fi
  # `kubectl exec` and `docker exec` can return 0 when the stream drops. Only the program's last
  # line says that the run ended.
  if [ "$rc" = 0 ] && [ "$(tail -n 1 "$file")" != "saved: $file" ]; then
    echo "$SELF: the run was cut off: $file does not end with the program's last line" >&2
    rc=1
  fi
  return "$rc"
}

# `all`: up, then (if given) a probe that only reports, then check; down always. The first failure
# of up or check is the exit code, else down's. `die` exits the shell, so each step runs in a
# subshell. Not `( ... ) || rc=$?`: that would switch `set -e` off inside the subshell.
run_all() { # [probe-function]
  local rc=0 drc=0 prc=0
  set +e
  ( set -e; cmd_up ); rc=$?
  if [ "$rc" = 0 ]; then
    if [ -n "${1:-}" ]; then
      ( set -e; "$1" ); prc=$?
      [ "$prc" = 0 ] || echo "probe failed to run (exit $prc); going on" >&2
    fi
    ( set -e; cmd_check ); rc=$?
  fi
  ( set -e; cmd_down ); drc=$?
  [ "$rc" != 0 ] || rc=$drc
  exit "$rc"
}
