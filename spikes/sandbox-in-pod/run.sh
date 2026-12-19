#!/usr/bin/env bash
# Runner for the sandbox-in-pod spike. Run from spikes/sandbox-in-pod/ with: bash run.sh <cmd>
# Commands: build, seccomp, apparmor, denials [since], admission, ladder [rung...],
#   bwrap-only [rung...], all, clean
# On TARGET=colima-k3s, ladder and bwrap-only also write <rung>.denials.log (AppArmor denials per rung).
set -euo pipefail

KIND="${KIND:-kind}"
KUBECTL="${KUBECTL:-kubectl}"
CLUSTER="${CLUSTER:-workcell-spike-a}"
SECCOMP_COPY="${SECCOMP_COPY:-1}"
TARGET="${TARGET:-kind}"                    # kind | colima-k3s
COLIMA_PROFILE="${COLIMA_PROFILE:-spike-a}"
RESULTS="${RESULTS_DIR:-results}"
DOCKER="${DOCKER:-docker}"                  # for example: DOCKER="docker --context colima"

cd "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

IMG="workcell-spike-a:dev"
IMG_BWRAP="workcell-spike-a-bwrap-only:dev"
RUN_NS="spike-privileged"
NAMESPACES="spike-restricted spike-baseline spike-privileged"
TAB="$(printf '\t')"

oneline() { tr '\t\r\n' '   ' | cut -c1-200; }

all_rungs() {
  local f
  for f in manifests/rungs/*.yaml; do basename "$f" .yaml; done
}

unknown_target() {
  echo "run.sh: unknown TARGET '$TARGET' (use kind or colima-k3s)" >&2
  exit 2
}

# --- cluster-specific parts: everything that differs between targets lives here ---

# load_image IMAGE: make a local docker image available to the cluster's container runtime.
load_image() {
  case "$TARGET" in
    kind) "$KIND" load docker-image "$1" --name "$CLUSTER" ;;
    colima-k3s)
      # shellcheck disable=SC2086
      $DOCKER save "$1" | colima ssh -p "$COLIMA_PROFILE" -- sudo k3s ctr \
        -a /run/containerd/containerd.sock -n k8s.io images import - ;;
    *) unknown_target ;;
  esac
}

# install_seccomp FILE: put the profile where the kubelet looks (profiles/spike-bwrap.json).
install_seccomp() {
  case "$TARGET" in
    kind)
      if [ "$SECCOMP_COPY" = 1 ]; then
        local node="${CLUSTER}-control-plane"
        $DOCKER exec "$node" mkdir -p /var/lib/kubelet/seccomp/profiles
        $DOCKER cp "$1" "$node:/var/lib/kubelet/seccomp/profiles/spike-bwrap.json"
        echo "copied profile into $node"
      fi ;;
    colima-k3s)
      colima ssh -p "$COLIMA_PROFILE" -- sudo mkdir -p /var/lib/kubelet/seccomp/profiles
      colima ssh -p "$COLIMA_PROFILE" -- sudo tee /var/lib/kubelet/seccomp/profiles/spike-bwrap.json \
        < "$1" >/dev/null
      echo "installed profile on colima profile $COLIMA_PROFILE" ;;
    *) unknown_target ;;
  esac
}

# install_apparmor FILE: load the AppArmor profile on the node.
install_apparmor() {
  case "$TARGET" in
    kind)
      echo "install_apparmor: not supported for TARGET=kind, load $1 on the kind host yourself" \
        "(apparmor_parser -r)" ;;
    colima-k3s)
      local name
      name="$(basename "$1")"
      colima ssh -p "$COLIMA_PROFILE" -- tee "/tmp/$name" < "$1" >/dev/null
      colima ssh -p "$COLIMA_PROFILE" -- sudo apparmor_parser -r "/tmp/$name"
      echo "loaded apparmor profile on colima profile $COLIMA_PROFILE" ;;
    *) unknown_target ;;
  esac
}

cmd_build() {
  # shellcheck disable=SC2086
  $DOCKER build -f image/Dockerfile -t "$IMG" .
  # shellcheck disable=SC2086
  $DOCKER build -f image/Dockerfile.bwrap-only -t "$IMG_BWRAP" .
  load_image "$IMG"
  load_image "$IMG_BWRAP"
  local i bytes
  for i in "$IMG" "$IMG_BWRAP"; do
    # shellcheck disable=SC2086
    bytes="$($DOCKER image inspect "$i" --format '{{.Size}}')"
    echo "size ${i}: ${bytes} bytes, $((bytes / 1000000)) MB"
  done
}

cmd_seccomp() {
  bash seccomp/make-profile.sh
  install_seccomp seccomp/spike-bwrap.json
}

cmd_apparmor() {
  install_apparmor apparmor/spike-userns
  install_apparmor apparmor/workcell-srt
}

# node_denials SINCE: print the node kernel log lines with AppArmor denials since SINCE.
# Never fails. A failed read prints "# denial log read failed"; no denials prints
# "# no AppArmor denials".
node_denials() {
  local log hits
  case "$TARGET" in
    colima-k3s)
      if ! log="$(colima ssh -p "$COLIMA_PROFILE" -- sudo journalctl -k --no-pager --since "$1" 2>/dev/null)"; then
        echo "# denial log read failed"
        return 0
      fi
      hits="$(printf '%s\n' "$log" | grep 'apparmor="DENIED"' || true)"
      if [ -n "$hits" ]; then printf '%s\n' "$hits"; else echo "# no AppArmor denials"; fi ;;
    *) ;;
  esac
}

# node_now: the current time on the node, in the format journalctl --since takes. The VM clock
# and timezone can differ from this host, so ask the VM.
node_now() {
  case "$TARGET" in
    colima-k3s) colima ssh -p "$COLIMA_PROFILE" -- date '+%Y-%m-%d %H:%M:%S' 2>/dev/null | tr -d '\r' ;;
    *) date '+%Y-%m-%d %H:%M:%S' ;;
  esac
}

cmd_denials() {
  local since="${1:-10 minutes ago}"
  case "$TARGET" in
    kind)
      echo "denials: not supported for TARGET=kind, read the kind host kernel log yourself" \
        "(journalctl -k | grep apparmor)" ;;
    colima-k3s)
      mkdir -p "$RESULTS"
      node_denials "$since" | tee "$RESULTS/apparmor-denials.log" ;;
    *) unknown_target ;;
  esac
}

cmd_admission() {
  mkdir -p "$RESULTS"
  "$KUBECTL" apply -f manifests/namespaces.yaml
  local out="$RESULTS/admission.tsv" rung ns msg
  printf 'rung\tnamespace\tverdict\tdetail\n' > "$out"
  for rung in $(all_rungs); do
    for ns in $NAMESPACES; do
      if msg="$("$KUBECTL" apply --dry-run=server -n "$ns" -f "manifests/rungs/$rung.yaml" 2>&1)"; then
        printf '%s\t%s\tADMIT\t\n' "$rung" "$ns" >> "$out"
      else
        printf '%s\t%s\tREJECT\t%s\n' "$rung" "$ns" "$(printf '%s' "$msg" | head -n 1 | oneline)" >> "$out"
      fi
    done
  done
  cat "$out"
}

# Describe why a pod did not become Ready, in one short line.
pod_failure() {
  local phase reason events
  phase="$("$KUBECTL" get pod probe -n "$RUN_NS" -o jsonpath='{.status.phase}' 2>&1 || true)"
  reason="$("$KUBECTL" get pod probe -n "$RUN_NS" \
    -o jsonpath='{.status.containerStatuses[0].state.waiting.reason}{" "}{.status.reason}' 2>&1 || true)"
  events="$("$KUBECTL" get events -n "$RUN_NS" --field-selector involvedObject.name=probe \
    -o jsonpath='{range .items[*]}{.reason}: {.message}{" | "}{end}' 2>&1 || true)"
  printf 'phase=%s reason=%s events=%s' "$phase" "$reason" "$events" | oneline
}

# run_rungs PREFIX IMAGE_SED_MODE [rung...]
run_rungs() {
  local prefix="$1" use_bwrap="$2"
  shift 2
  local rungs=("$@") rung log manifest since
  [ ${#rungs[@]} -gt 0 ] || read -r -a rungs <<< "$(all_rungs | tr '\n' ' ')"
  mkdir -p "$RESULTS"
  "$KUBECTL" apply -f manifests/namespaces.yaml >/dev/null || true
  for rung in "${rungs[@]}"; do
    log="$RESULTS/${prefix}${rung}.log"
    manifest="manifests/rungs/$rung.yaml"
    echo "== $prefix$rung"
    : > "$log"
    "$KUBECTL" delete pod probe -n "$RUN_NS" --ignore-not-found --wait=true >/dev/null 2>&1 || true
    since="$(node_now || true)"
    [ -n "$since" ] || since="$(date '+%Y-%m-%d %H:%M:%S')"
    if [ ! -f "$manifest" ]; then
      printf 'RESULT\tpod-start\tFAIL\tno such rung\n' >> "$log"
      continue
    fi
    if [ "$use_bwrap" = 1 ]; then
      sed "s#${IMG}#${IMG_BWRAP}#" "$manifest" | "$KUBECTL" apply -n "$RUN_NS" -f - >> "$log.apply" 2>&1 \
        || true
    else
      "$KUBECTL" apply -n "$RUN_NS" -f "$manifest" >> "$log.apply" 2>&1 || true
    fi
    if "$KUBECTL" wait --for=condition=Ready pod/probe -n "$RUN_NS" --timeout=120s >/dev/null 2>&1; then
      "$KUBECTL" exec -n "$RUN_NS" probe -- bash /opt/spike/probe.sh > "$log" 2>&1 || true
    else
      printf 'RESULT\tpod-start\tFAIL\t%s\n' "$(pod_failure)" > "$log"
    fi
    if [ "$TARGET" = colima-k3s ]; then
      node_denials "$since" > "$RESULTS/${prefix}${rung}.denials.log" || true
    fi
    "$KUBECTL" delete pod probe -n "$RUN_NS" --ignore-not-found --wait=false >/dev/null 2>&1 || true
  done
  summarize "$prefix"
}

# Write results/<prefix>summary.tsv: rows = test ids, columns = rungs.
summarize() {
  local prefix="$1" out="$RESULTS/${1}summary.tsv" f rung
  : > "$out.raw"
  for f in "$RESULTS/${prefix}"[0-9]*.log; do
    [ -f "$f" ] || continue
    rung="$(basename "$f" .log)"
    rung="${rung#"$prefix"}"
    awk -F '\t' -v r="$rung" '$1 == "RESULT" { print r "\t" $2 "\t" $3 }' "$f" >> "$out.raw"
  done
  awk -F '\t' '
    { if (!($1 in seenr)) { seenr[$1] = 1; rungs[++nr] = $1 }
      if (!($2 in seent)) { seent[$2] = 1; tests[++nt] = $2 }
      cell[$2 SUBSEP $1] = $3 }
    END {
      printf "test"
      for (i = 1; i <= nr; i++) printf "\t%s", rungs[i]
      printf "\n"
      for (j = 1; j <= nt; j++) {
        printf "%s", tests[j]
        for (i = 1; i <= nr; i++) {
          v = cell[tests[j] SUBSEP rungs[i]]
          printf "\t%s", (v == "" ? "-" : v)
        }
        printf "\n"
      }
    }' "$out.raw" > "$out"
  rm -f "$out.raw"
  cat "$out"
}

cmd_clean() {
  # shellcheck disable=SC2086
  "$KUBECTL" delete namespace $NAMESPACES --ignore-not-found
}

usage() {
  echo "usage: bash run.sh build|seccomp|apparmor|denials [since]|admission|ladder [rung...]|bwrap-only [rung...]|all|clean" >&2
  exit 2
}

sub="${1:-}"
[ $# -gt 0 ] && shift
case "$sub" in
  build) cmd_build ;;
  seccomp) cmd_seccomp ;;
  apparmor) cmd_apparmor ;;
  denials) cmd_denials "$@" ;;
  admission) cmd_admission ;;
  ladder) run_rungs "" 0 "$@" ;;
  bwrap-only) run_rungs "bwrap-only-" 1 "$@" ;;
  all) cmd_build; cmd_seccomp; cmd_apparmor; cmd_admission; run_rungs "" 0 ;;
  clean) cmd_clean ;;
  *) usage ;;
esac
