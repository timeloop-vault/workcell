#!/bin/bash
# Live end-to-end bed, pod mode: a strict pod (`wce2e`) in the k3s of the Docker host, with
# agentgateway and `workcell serve` running inside it. Run it ON that host (one k3s node), as root,
# from a copy of the repo (not from a Windows checkout).
#
# Usage: run.sh up | check | down | purge | all
#   up     preflight, load the AppArmor profile, install the seccomp profile, build the image and
#          import it into k3s, run `workcell generate`, Secret, stage /stage, pod, start the two
#          processes (`workcell-live-checks start`), wait for egress
#   check  ten live checks in the running pod (`workcell-live-checks run`). Refused unless the last
#          `up` finished, in the same mode and with the same image. Output is also saved
#          under $WORKCELL_E2E_WORK/results/. Exit code:
#            1  any check FAIL, or the run was refused
#            3  no FAIL, but one of checks 1, 2, 3, 4, 6, 7, 8, 9 or 10 is NOT RUN (in opencode mode also 5)
#            0  otherwise (outside opencode mode NOT RUN of check 5 does not change the code)
#   down   stop the processes, delete the pod and the Secret, remove the stage dir, unload the
#          AppArmor profile if the bed loaded it and container mode does not use it. A failing step
#          warns, the rest still runs, the exit code is 1. If the cluster cannot say whether the pod
#          is there, nothing is changed (`purge` then stops too).
#   purge  down, then remove the imported image from k3s, the Docker image, the buildx builder
#          `workcell-e2e-pod` (with its base images and build cache), the seccomp profile if this
#          script installed it and no pod uses it, and the work dir. No machine-wide prune. If `up`
#          loaded a profile under another WORKCELL_E2E_AA_NAME, the work dir is kept and the exit
#          code is non-zero.
#   all    up, check, down (exit code of check; `down` always runs)
#
# Settings (environment variables, defaults in brackets):
#   WORKCELL_E2E_WORK         work dir, mode 0700: build context, generated config, results,
#                             records for purge. Its name must start with workcell-e2e
#                             [$HOME/workcell-e2e-pod-work]
#   WORKCELL_E2E_STAGE        stage dir, hostPath of the pod (written into the pod manifest when
#                             it is applied) [/var/tmp/wce2e]
#   WORKCELL_E2E_IMAGE        image tag; written into the pod manifest when it is applied
#                             [workcell-e2e-pod:dev]
#   WORKCELL_E2E_TOKEN_FILE   file with the Claude subscription token, mode 600. Only ever
#                             streamed (tr) into the Secret
#                             [$HOME/.workcell-e2e/claude-oauth-token]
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
# opencode mode: WORKCELL_E2E_MODE=opencode runs the same ten checks with opencode 2.x as the
# harness and the gateway provider `openai-compatible`, against a real OpenAI-compatible model
# server. Extra settings, all required in that mode:
#   WORKCELL_E2E_MODE      claude (default) or opencode
#   WORKCELL_E2E_UPSTREAM  base URL of the model server, ending in /v1 (http://host:port/v1)
#   WORKCELL_E2E_MODEL     model id the server knows
#   WORKCELL_E2E_TOKEN_FILE  now holds the server's API key (mode 600; a missing file is an error)
# The upstream and the key go to the program on stdin, and it keeps both out of its output.
#
# If the token file is missing, `up` uses the fake value `workcell-placeholder-not-a-secret` and
# marks the Secret with the label workcell-e2e/token=placeholder (real: workcell-e2e/token=real).
# Checks that need a real token report NOT RUN on `placeholder`. The mark is also written to
# $WORKCELL_E2E_WORK/token-state.
set -euo pipefail
set +x
# Only the k3s of this host, whatever the caller's kubectl points at.
unset KUBECONFIG

SELF=run.sh
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
REPO=$(cd "$HERE/../.." && pwd -P)

BED=pod
MODE=${WORKCELL_E2E_MODE:-claude}
UPSTREAM=${WORKCELL_E2E_UPSTREAM:-}
MODEL=${WORKCELL_E2E_MODEL:-}
WORK=${WORKCELL_E2E_WORK:-$HOME/workcell-e2e-pod-work}
STAGE=${WORKCELL_E2E_STAGE:-/var/tmp/wce2e}
IMAGE=${WORKCELL_E2E_IMAGE:-workcell-e2e-pod:dev}
TOKEN_FILE=${WORKCELL_E2E_TOKEN_FILE:-$HOME/.workcell-e2e/claude-oauth-token}
EGRESS_WAIT=${WORKCELL_E2E_EGRESS_WAIT:-360}
CONTROL_URL=${WORKCELL_E2E_CONTROL_URL:-}
RUST_IMAGE=${WORKCELL_E2E_RUST_IMAGE:-rust:1-bookworm}
NODE_IMAGE=${WORKCELL_E2E_NODE_IMAGE:-node:22-bookworm-slim}
AA_NAME=${WORKCELL_E2E_AA_NAME:-workcell-srt}

POD=wce2e
UNIT=$POD
SECRET=wce2e-model-token
LABEL_VAL=run.sh
WORK_MARK=.created-by-wce2e-run-sh
STAGE_MARK=.created-by-wce2e-run-sh
SECCOMP_NODE=/var/lib/kubelet/seccomp/profiles/spike-bwrap.json
# Beside the node's profile: the sha256 of what this script installed there.
SECCOMP_OWNER=$SECCOMP_NODE.wce2e

# shellcheck source=lib.sh
. "$HERE/lib.sh"

case "$MODE" in
  claude|opencode) ;;
  *) die "WORKCELL_E2E_MODE must be claude or opencode, got '$MODE'" ;;
esac

kube() { k3s kubectl "$@"; }
# Run a command in the pod. Stdin is passed through.
px() { kube exec -i "$POD" -- "$@"; }

# Refuse stage dirs that could clash with other work or are not a plain path under /var/tmp.
guard_stage() {
  case "$STAGE" in
    /var/tmp/wclive*|/var/tmp/wcproxy*) die "refusing stage dir $STAGE (belongs to older runs)" ;;
    /var/tmp/?*) ;;
    *) die "stage dir must be under /var/tmp, got $STAGE" ;;
  esac
  case "$STAGE" in *[!A-Za-z0-9._/-]*|*..*) die "odd characters in stage dir $STAGE" ;; esac
  case "$STAGE" in
    *//*|*/|*/.|*/./*) die "stage dir $STAGE must be a plain path (no //, ./ or trailing /)" ;;
  esac
}

guard_paths() {
  guard_common
  guard_stage
  one_line WORKCELL_E2E_CONTROL_URL "$CONTROL_URL"
}

# opencode mode: the two extra settings and the key file. The program checks their form.
mode_setup() {
  [ "$MODE" = opencode ] || return 0
  [ -n "$UPSTREAM" ] || die "opencode mode needs WORKCELL_E2E_UPSTREAM, for example http://models.example.com:8000/v1"
  [ -n "$MODEL" ] || die "opencode mode needs WORKCELL_E2E_MODEL, the model id of the server"
  one_line WORKCELL_E2E_UPSTREAM "$UPSTREAM"
  [ -e "$TOKEN_FILE" ] || die "opencode mode needs the API key file $TOKEN_FILE (WORKCELL_E2E_TOKEN_FILE)"
  check_secret_file
}

# Whose is the object? Prints absent, ours or foreign; fails if the cluster cannot be asked.
kube_owner() { # kind name
  local o
  o=$(kube get "$1" "$2" --ignore-not-found -o name) || return 1
  if [ -z "$o" ]; then echo absent; return 0; fi
  o=$(kube get "$1" "$2" -o 'jsonpath={.metadata.labels.workcell-e2e\.managed-by}') || return 1
  if [ "$o" = "$LABEL_VAL" ]; then echo ours; else echo foreign; fi
}

# Deletes the object if this script made it. Fails if it may still be there.
delete_owned() { # kind name
  local owner
  owner=$(kube_owner "$1" "$2") || { echo "WARNING: cannot ask the cluster about $1 $2" >&2; return 1; }
  case "$owner" in
    absent) echo "no $1 $2" ;;
    foreign) echo "$1 $2 was not made by this script; left alone" >&2 ;;
    ours) kube delete "$1" "$2" --ignore-not-found --wait=true \
      || { echo "WARNING: could not delete $1 $2" >&2; return 1; } ;;
  esac
}

require_not_foreign() { # kind name
  local owner
  owner=$(kube_owner "$1" "$2") || die "cannot ask the cluster about $1 $2"
  [ "$owner" != foreign ] || die "a $1 named $2 exists and was not made by this script; leaving it alone"
}

# -- seccomp profile on the node ------------------------------------------------------------------

sha_of() { sha256sum < "$1" | awk '{print $1}'; }

seccomp_ours() {
  [ -f "$SECCOMP_NODE" ] && [ -f "$SECCOMP_OWNER" ] \
    && [ "$(cat "$SECCOMP_OWNER")" = "$(sha_of "$SECCOMP_NODE")" ]
}

# A profile on the node must equal the repo file. A different one is replaced only if this script
# put it there.
install_seccomp() {
  stage "preflight: seccomp profile on the node"
  [ -f "$SECCOMP_FILE" ] || die "missing $SECCOMP_FILE"
  if [ -e "$SECCOMP_NODE" ]; then
    if tr -d '\r' < "$SECCOMP_FILE" | cmp -s - "$SECCOMP_NODE"; then
      echo "present, equal to the repo file: $SECCOMP_NODE"
      return 0
    fi
    seccomp_ours \
      || die "$SECCOMP_NODE differs from the repo file and was not installed by this script; leaving it alone"
  fi
  mkdir -p "${SECCOMP_NODE%/*}"
  tr -d '\r' < "$SECCOMP_FILE" > "$SECCOMP_NODE.new" || die "could not write the seccomp profile"
  mv "$SECCOMP_NODE.new" "$SECCOMP_NODE" || die "could not install the seccomp profile"
  sha_of "$SECCOMP_NODE" > "$SECCOMP_OWNER"
  echo "installed: $SECCOMP_NODE"
}

remove_seccomp() {
  if ! seccomp_ours; then echo "the seccomp profile was not installed by this script; left alone"; return 0; fi
  local used
  used=$(kube get pods --all-namespaces -o 'jsonpath={..localhostProfile}') \
    || { echo "WARNING: cannot ask which pods use the seccomp profile; left in place" >&2; return 1; }
  case " $used " in
    *" profiles/${SECCOMP_NODE##*/} "*) echo "a pod still uses $SECCOMP_NODE; left in place"; return 0 ;;
  esac
  rm -f "$SECCOMP_NODE" "$SECCOMP_OWNER"
  echo "removed $SECCOMP_NODE"
}

# -- the image in k3s -----------------------------------------------------------------------------

# The name containerd gives an imported Docker image.
containerd_ref() { # image
  local name=$1
  case "${name##*/}" in *[:@]*) ;; *) name=$name:latest ;; esac
  case "$name" in
    */*) case "${name%%/*}" in *.*|*:*|localhost) ;; *) name=docker.io/$name ;; esac ;;
    *) name=docker.io/library/$name ;;
  esac
  printf '%s\n' "$name"
}

ctr_images() { k3s ctr -n k8s.io images "$@"; }

# The digest of a name in containerd, empty if the name is not there.
ref_digest() { # ref
  local list
  list=$(ctr_images ls) || return 1
  printf '%s\n' "$list" | awk -v r="$1" '$1 == r {print $3}'
}

# $WORK/imported holds "<name> <digest>" of every import: only those are this script's.
# $WORK/importing holds "<name> <digest>" while an import runs: the digest the archive being
# imported gives the name. What an interrupted import left under it is ours only with that digest.
adopt_import() {
  [ -f "$WORK/importing" ] || return 0
  local ref='' want='' digest
  read -r ref want < "$WORK/importing" || true
  digest=$(ref_digest "$ref") || return 1
  if [ -n "$digest" ]; then
    if [ "$digest" = "$want" ]; then
      echo "$ref $digest" >> "$WORK/imported" || return 1
    elif ! grep -qxF -- "$ref $digest" "$WORK/imported" 2>/dev/null; then
      echo "WARNING: $ref in k3s is not what the interrupted import was bringing; not taken as this script's" >&2
    fi
  fi
  rm -f "$WORK/importing"
}

# The digest the one manifest of a saved image's index.json names. Prints nothing if the archive has
# no index.json or does not name exactly one: then an interrupted import is not adopted.
archive_digest() { # tar
  local found
  found=$(tar -xOf "$1" index.json 2>/dev/null | tr -d ' \t\r\n' \
    | grep -o '"digest":"sha256:[0-9a-f]*"') || return 0
  [ "$(printf '%s\n' "$found" | wc -l)" -eq 1 ] || return 0
  found=${found#*:}
  printf '%s\n' "${found//\"/}"
}

import_image() {
  stage "image: import $IMAGE into k3s"
  local ref digest
  adopt_import || die "cannot note what an interrupted import left in k3s"
  ref=$(containerd_ref "$IMAGE")
  digest=$(ref_digest "$ref") || die "cannot list the images of k3s"
  if [ -n "$digest" ]; then
    grep -qxF -- "$ref $digest" "$WORK/imported" 2>/dev/null \
      || die "image $ref is already in k3s and was not imported by this script; leaving it alone"
  fi
  local tar=$WORK/image.tar
  docker save -o "$tar" "$IMAGE" || die "could not save image $IMAGE"
  printf '%s %s\n' "$ref" "$(archive_digest "$tar")" > "$WORK/importing"
  ctr_images import - < "$tar" || die "the image import failed"
  rm -f "$tar"
  digest=$(ref_digest "$ref") || die "cannot list the images of k3s"
  [ -n "$digest" ] || die "the import did not make $ref"
  echo "$ref $digest" >> "$WORK/imported"
  rm -f "$WORK/importing"
  echo "imported $ref"
}

purge_imported() {
  adopt_import || return 1
  [ -f "$WORK/imported" ] || { echo "no image imported by this script"; return 0; }
  local ref digest now list others rc=0
  # shellcheck disable=SC2094 # the loop and the grep in it both only read $WORK/imported
  while read -r ref digest <&3; do
    now=$(ref_digest "$ref") || return 1
    if [ "$now" = "$digest" ]; then
      ctr_images rm --sync "$ref" || rc=1
    elif [ -n "$now" ] && ! grep -qxF -- "$ref $now" "$WORK/imported"; then
      echo "image $ref in k3s is not the one this script imported; left alone"
    fi
    # k3s also lists an image by its id (sha256:...). That goes too, unless a name still has it.
    list=$(ctr_images ls) || return 1
    others=$(printf '%s\n' "$list" | awk -v d="$digest" '$3 == d {print $1}')
    [ -n "$others" ] || continue
    if grep -qv '^sha256:' <<< "$others"; then
      echo "another name in k3s holds the content of $ref; left in place"
    else
      for now in $others; do ctr_images rm --sync "$now" || rc=1; done
    fi
  done 3< "$WORK/imported"
  return "$rc"
}

# -- commands -------------------------------------------------------------------------------------

preflight() {
  stage "preflight"
  guard_paths
  check_egress_wait
  mode_setup
  [ "$(id -u)" = 0 ] || die "run as root on the Docker host"
  command -v docker >/dev/null || die "docker not on PATH"
  docker info >/dev/null 2>&1 || die "docker daemon not reachable"
  docker buildx version >/dev/null 2>&1 \
    || die "docker buildx is not available; the bed builds with a buildx builder of its own"
  command -v k3s >/dev/null || die "k3s not on PATH"
  PATH="$PATH:/usr/sbin:/sbin"
  command -v apparmor_parser >/dev/null || die "apparmor_parser not found"
  [ -r "$AA_PROFILES" ] || die "AppArmor is not enabled on this host"
  [ -f "$AA_FILE" ] || die "missing $AA_FILE"
  [ -f "$HERE/Dockerfile" ] || die "missing $HERE/Dockerfile"
  [ -f "$HERE/measured-versions" ] || die "missing $HERE/measured-versions"

  stage "preflight: node Ready"
  kube wait --for=condition=Ready node --all --timeout=180s \
    || { kube describe nodes | tail -n 40; die "node is not Ready"; }
  require_not_foreign pod "$POD"
  require_not_foreign secret "$SECRET"
  ensure_work
  echo "work dir $WORK"
  ensure_builder
}

make_secret() {
  stage "secret: $SECRET"
  delete_owned secret "$SECRET" >/dev/null || die "could not remove the old Secret"
  local state
  if [ -e "$TOKEN_FILE" ]; then
    check_secret_file
    # Only a stream: file -> tr (drops CR and LF) -> kubectl stdin. No variable, no file.
    token_bytes | kube create secret generic "$SECRET" --from-file=token=/dev/stdin \
      --from-literal=forge-basic="$FORGE_BASIC" >/dev/null \
      || die "could not create the Secret from the token file"
    state=real
    echo "created from the token file (value not shown)"
  else
    [ "$MODE" != opencode ] || die "opencode mode needs the API key file $TOKEN_FILE"
    echo "WARNING: no token file at $TOKEN_FILE; using a placeholder value." >&2
    echo "WARNING: token-dependent checks will be reported as \"not run\"." >&2
    printf '%s' "$PLACEHOLDER" \
      | kube create secret generic "$SECRET" --from-file=token=/dev/stdin \
        --from-literal=forge-basic="$FORGE_BASIC" >/dev/null \
      || die "could not create the placeholder Secret"
    state=placeholder
  fi
  # A Secret this script cannot mark would be taken for someone else's: it does not stay.
  kube label secret "$SECRET" "$LABEL_KEY=$LABEL_VAL" "workcell-e2e/token=$state" --overwrite >/dev/null \
    || { kube delete secret "$SECRET" >/dev/null; die "could not label the Secret"; }
  printf '%s\n' "$state" > "$WORK/token-state"
  echo "token state: $state"
}

# The pod manifest with this run's image, stage dir and AppArmor profile name written in. pod.yaml
# carries the defaults; all must hit exactly once, or the substitution is refused.
render_pod() {
  local y
  y=$(tr -d '\r' < "$HERE/pod.yaml")
  [ "$(printf '%s\n' "$y" | grep -c '^      image: workcell-e2e-pod:dev$')" = 1 ] \
    || die "pod.yaml: image line not found"
  [ "$(printf '%s\n' "$y" | grep -c 'hostPath: {path: /var/tmp/wce2e, type: Directory}')" = 1 ] \
    || die "pod.yaml: hostPath line not found"
  [ "$(printf '%s\n' "$y" | grep -c '^      localhostProfile: workcell-srt$')" = 1 ] \
    || die "pod.yaml: AppArmor profile line not found"
  printf '%s\n' "$y" \
    | sed -e "s#^      image: workcell-e2e-pod:dev\$#      image: $IMAGE#" \
          -e "s#hostPath: {path: /var/tmp/wce2e,#hostPath: {path: $STAGE,#" \
          -e "s#^      localhostProfile: workcell-srt\$#      localhostProfile: $AA_NAME#"
}

pod_up() {
  stage "pod: create $POD (strict ADR-0012 settings)"
  local manifest
  manifest=$(render_pod) || die "could not render pod.yaml"
  printf '%s\n' "$manifest" | kube create -f - || die "could not create the pod"
  kube wait --for=condition=Ready "pod/$POD" --timeout=300s \
    || { kube describe pod "$POD" | tail -n 30; die "pod $POD is not Ready"; }
  echo "pod $POD is Ready"
}

cmd_up() {
  guard_paths
  setup_clear || die "could not remove $WORK/completed"
  preflight
  aa_acquire
  install_seccomp
  build
  bwrap_gate
  import_image
  generate
  # An old pod of this script goes before its stage dir is replaced.
  delete_owned pod "$POD" || die "could not remove the old pod"
  stage_files
  make_secret
  pod_up
  start_procs
  wait_egress
  setup_mark
  stage "up: done (pod $POD, token state $(cat "$WORK/token-state"))"
}

cmd_check() {
  guard_paths
  mode_setup
  command -v k3s >/dev/null || die "k3s not on PATH"
  local owner tok
  owner=$(kube_owner pod "$POD") || die "cannot ask the cluster about pod $POD"
  [ "$owner" != absent ] || die "pod $POD does not exist; run: run.sh up"
  [ "$owner" = ours ] || die "pod $POD was not made by this script"
  setup_require
  restage
  # The mark `up` left on the Secret; empty if it cannot be read.
  tok=$(kube get secret "$SECRET" -o 'jsonpath={.metadata.labels.workcell-e2e/token}' 2>/dev/null) || tok=
  run_checks "$tok"
}

cmd_down() {
  guard_paths
  PATH="$PATH:/usr/sbin:/sbin"
  # A step that fails prints a warning and the rest still runs; the exit code is 1 at the end.
  local rc=0 left='' owner
  UNSURE=
  stage "down: stop processes, delete the pod and the Secret"
  command -v k3s >/dev/null || die "k3s not on PATH"
  if ! owner=$(kube_owner pod "$POD"); then
    echo "WARNING: cannot tell whether pod $POD is there; nothing was changed" >&2
    UNSURE=1
    return 1
  fi
  setup_clear || rc=1
  if [ "$owner" = ours ]; then
    stop_procs || echo "stop failed; deleting the pod anyway" >&2
  fi
  delete_owned pod "$POD" || { rc=1; left=1; }
  delete_owned secret "$SECRET" || rc=1
  stage "down: remove the stage dir and release the AppArmor profile $AA_NAME"
  if [ -n "$left" ]; then
    echo "the pod may still run; the stage dir and $AA_NAME stay"
  else
    remove_stage
    rm -f "$WORK/token-state"
    aa_release || rc=1
  fi
  return "$rc"
}

cmd_purge() {
  guard_paths
  local rc=0 down_rc=0 keep=
  cmd_down || down_rc=$?
  [ -z "$UNSURE" ] || { echo "WARNING: purge stops here; nothing was removed" >&2; return 1; }
  [ "$down_rc" = 0 ] || { echo "WARNING: down failed (exit $down_rc); purge goes on and exits non-zero" >&2; rc=1; }
  stage "purge: imported image, Docker image, builder, seccomp, work dir"
  purge_imported || { echo "WARNING: could not remove the imported image from k3s" >&2; rc=1; keep=1; }
  purge_docker
  [ "$PURGE_RC" = 0 ] || rc=1
  remove_seccomp || rc=1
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
  check) cmd_check ;;
  down) cmd_down ;;
  purge) cmd_purge ;;
  all) run_all ;;
  *) echo "usage: run.sh up | check | down | purge | all" >&2; exit 2 ;;
esac
