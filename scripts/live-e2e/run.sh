#!/bin/bash
# Live end-to-end bed: a strict pod (`wce2e`) in a local colima VM, with agentgateway and
# `workcell serve` running inside it. Runs on the host side (WSL or Linux), not in the pod.
#
# Usage: run.sh up | check | down | all
#   up     preflight, build, generate, Secret, stage, pod, start the two processes
#   check  eight live checks in the running pod (token injection, sandbox secrecy, loopback reach,
#          a real hello run, opencode, SESSION_KEY handling, the uid split, the command step):
#          PASS, FAIL or NOT RUN each, a summary.
#          Output is also saved under $WORKCELL_E2E_WORK/results/. Exit code:
#            1  any check FAIL (a result with an unknown status counts as FAIL)
#            3  no FAIL, but one of checks 1, 2, 3, 4, 6, 7 or 8 is NOT RUN
#            0  otherwise (NOT RUN of check 5 does not change the code)
#          `all` runs `down` even after a failed `check` and exits with the check's code.
#   down   stop the processes, delete the pod and the Secret, remove the stage dir
#   all    up, check, down (exit code of check)
#
# Settings (environment variables, defaults in brackets):
#   WORKCELL_E2E_PROFILE      colima profile of the test VM [workcell-apparmor]
#   WORKCELL_E2E_WORK         host work dir: source copy, build output, generated config
#                             [$HOME/workcell-e2e-work]
#   WORKCELL_E2E_STAGE        stage dir in the VM, hostPath of the pod (written into the pod
#                             manifest when it is applied) [/var/tmp/wce2e]
#   WORKCELL_E2E_TOKEN_FILE   file with the Claude subscription token, mode 600. Never read by
#                             this script except as a stream into the Secret
#                             [$HOME/.workcell-e2e/claude-oauth-token]
#   WORKCELL_E2E_AGW          agentgateway Linux binary, with a `<binary>.sha256` file beside it
#                             [$HOME/workcell-proxy-probe/dl/agentgateway-linux-amd64]
#   WORKCELL_E2E_KUBECTL_DIR  dir with a `kubectl` stand-in that colima needs on PATH
#                             [$HOME/workcell-proxy-probe/stub]
#   WORKCELL_E2E_IMAGE        pod image, already in the node's k8s.io namespace; written into the
#                             pod manifest when it is applied [workcell-e2e-pod:dev]
#   WORKCELL_E2E_CARGO_SEED   existing cargo target dir copied once to seed the build cache
#                             [$HOME/workcell-linuxcheck/target]
#   WORKCELL_E2E_OFFLINE      1 builds with `cargo --offline` (needs a warm registry cache) [0]
#   WORKCELL_E2E_SKIP_BUILD   1 reuses an existing $WORKCELL_E2E_WORK/target/release/workcell
#                             instead of building again [0]
#   WORKCELL_E2E_STOP_VM      1 stops the VM at the end of `down` [0]
#   WORKCELL_E2E_EGRESS_WAIT  seconds `up` waits at the end for the pod to reach the model API
#                             host (unauthenticated TLS connect from the pod, outside the sandbox;
#                             any HTTP status counts). 0 skips the wait. At the limit `up` warns
#                             and goes on [360]
#
# opencode mode: WORKCELL_E2E_MODE=opencode runs the same eight checks with opencode 2.x as the
# harness and the gateway provider `openai-compatible`, against a real OpenAI-compatible model
# server. Extra settings, all required in that mode:
#   WORKCELL_E2E_MODE      claude (default) or opencode
#   WORKCELL_E2E_UPSTREAM  base URL of the model server, ending in /v1 (http://host:port/v1)
#   WORKCELL_E2E_MODEL     model id the server knows
#   WORKCELL_E2E_TOKEN_FILE  now holds the server's API key (mode 600; a missing file is an error)
# The upstream host is shown as <upstream> in saved results; the API key is redacted.
#
# If the token file is missing, `up` uses the fake value `workcell-placeholder-not-a-secret` and
# marks the Secret with the label workcell-e2e/token=placeholder (real: workcell-e2e/token=real).
# `token_state` prints the mark; checks that need a real token must report "not run" on
# `placeholder`. The mark is also written to $WORKCELL_E2E_WORK/token-state.
set -euo pipefail
set +x

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)

PROFILE=${WORKCELL_E2E_PROFILE:-workcell-apparmor}
WORK=${WORKCELL_E2E_WORK:-$HOME/workcell-e2e-work}
STAGE=${WORKCELL_E2E_STAGE:-/var/tmp/wce2e}
TOKEN_FILE=${WORKCELL_E2E_TOKEN_FILE:-$HOME/.workcell-e2e/claude-oauth-token}
AGW=${WORKCELL_E2E_AGW:-$HOME/workcell-proxy-probe/dl/agentgateway-linux-amd64}
KUBECTL_DIR=${WORKCELL_E2E_KUBECTL_DIR:-$HOME/workcell-proxy-probe/stub}
IMAGE=${WORKCELL_E2E_IMAGE:-workcell-e2e-pod:dev}
CARGO_SEED=${WORKCELL_E2E_CARGO_SEED:-$HOME/workcell-linuxcheck/target}
OFFLINE=${WORKCELL_E2E_OFFLINE:-0}
STOP_VM=${WORKCELL_E2E_STOP_VM:-0}
EGRESS_WAIT=${WORKCELL_E2E_EGRESS_WAIT:-360}
# The gateway upstream: the anthropic provider default, the same host check 1 uses for its control.
MODEL_HOST=api.anthropic.com
MODE=${WORKCELL_E2E_MODE:-claude}
UPSTREAM=${WORKCELL_E2E_UPSTREAM:-}
MODEL=${WORKCELL_E2E_MODEL:-}
# Derived from UPSTREAM by mode_setup (opencode mode only).
UP_SCHEME= UP_HOST= UP_PORT=
# A sed script that redacts the API key (opencode mode); a mode-600 file in $WORK, removed at exit.
REDACT_SED=

POD=wce2e
SECRET=wce2e-model-token
PLACEHOLDER=workcell-placeholder-not-a-secret
SECCOMP_NODE=/var/lib/kubelet/seccomp/profiles/spike-bwrap.json
STAGE_MARK=.created-by-wce2e-run-sh

export PATH="$KUBECTL_DIR:$HOME/.cargo/bin:$PATH"

stage() { printf '\n== %s\n' "$*"; }
die() { printf 'run.sh: %s\n' "$*" >&2; exit 1; }

case "$MODE" in
  claude|opencode) ;;
  *) die "WORKCELL_E2E_MODE must be claude or opencode, got '$MODE'" ;;
esac

# Run a command in the VM. Stdin is passed through.
vm() { colima ssh -p "$PROFILE" -- "$@"; }
# kubectl in the VM (k3s).
kube() { vm sudo k3s kubectl "$@"; }
# Run a command in the pod, bounded by PX_TIMEOUT seconds (default 120). Stdin is passed through.
# Reuse this for checks:
#   px bash /stage/in-pod/apicurl.sh -fsS http://127.0.0.1:8080/v1/runs
px() { timeout "${PX_TIMEOUT:-120}" colima ssh -p "$PROFILE" -- sudo k3s kubectl exec -i "$POD" -- "$@"; }

# Print "real" or "placeholder", from the Secret (the mark `up` left).
token_state() {
  kube get secret "$SECRET" -o 'jsonpath={.metadata.labels.workcell-e2e/token}' 2>/dev/null \
    | tr -d '\r' || true
}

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

# The pod manifest with this run's image and stage dir written in. pod.yaml carries the defaults;
# both patterns must hit exactly once, or the substitution is refused.
check_image_name() {
  case "$IMAGE" in *[!A-Za-z0-9._/:@-]*|"") die "odd characters in image name $IMAGE" ;; esac
}

render_pod() {
  check_image_name
  local y
  y=$(tr -d '\r' < "$HERE/pod.yaml")
  [ "$(printf '%s\n' "$y" | grep -c '^      image: workcell-e2e-pod:dev$')" = 1 ] \
    || die "pod.yaml: image line not found"
  [ "$(printf '%s\n' "$y" | grep -c 'hostPath: {path: /var/tmp/wce2e, type: Directory}')" = 1 ] \
    || die "pod.yaml: hostPath line not found"
  printf '%s\n' "$y" \
    | sed -e "s#^      image: workcell-e2e-pod:dev\$#      image: $IMAGE#" \
          -e "s#hostPath: {path: /var/tmp/wce2e,#hostPath: {path: $STAGE,#"
}

# A setting that goes into a config file or a command line: refuse anything outside a plain set.
# That rules out whitespace, quotes, control characters, backslashes, $ and # in one test.
plain_value() { # name value
  case "$2" in
    ""|*[!A-Za-z0-9._:/@%+~-]*)
      die "$1 has odd characters; allowed: letters, digits and . _ : / @ % + ~ - (no whitespace, quotes or control characters)" ;;
  esac
}

# opencode mode: check the three extra settings and the key file, derive the upstream host and
# port, and prepare the key redaction. Does nothing in claude mode. Called by `up` and `check`.
mode_setup() {
  [ "$MODE" = opencode ] || return 0
  [ -n "$UPSTREAM" ] || die "opencode mode needs WORKCELL_E2E_UPSTREAM, for example http://models.example.com:8000/v1"
  [ -n "$MODEL" ] || die "opencode mode needs WORKCELL_E2E_MODEL, the model id of the server"
  plain_value WORKCELL_E2E_UPSTREAM "$UPSTREAM"
  plain_value WORKCELL_E2E_MODEL "$MODEL"
  # The template substitutions use @ as their marker; keep the two values independent of it.
  case "$UPSTREAM" in *@*) die "WORKCELL_E2E_UPSTREAM must not contain @" ;; esac
  case "$MODEL" in *@*) die "WORKCELL_E2E_MODEL must not contain @" ;; esac
  case "$UPSTREAM" in
    http://*) UP_SCHEME=http ;;
    https://*) UP_SCHEME=https ;;
    *) die "WORKCELL_E2E_UPSTREAM must start with http:// or https://" ;;
  esac
  case "$UPSTREAM" in
    */v1) ;;
    *) die "WORKCELL_E2E_UPSTREAM must end in /v1 (no trailing slash)" ;;
  esac
  local rest=${UPSTREAM#*://} hostport
  hostport=${rest%%/*}
  case "$hostport" in
    *@*|"") die "WORKCELL_E2E_UPSTREAM must be http(s)://host[:port]/v1 with no credentials" ;;
  esac
  UP_HOST=${hostport%%:*}
  if [ "$hostport" = "$UP_HOST" ]; then
    UP_PORT=80; [ "$UP_SCHEME" = https ] && UP_PORT=443
  else
    UP_PORT=${hostport#*:}
  fi
  case "$UP_HOST" in ""|*[!A-Za-z0-9.-]*) die "WORKCELL_E2E_UPSTREAM host must be a plain name or IPv4 address" ;; esac
  case "$UP_PORT" in ""|*[!0-9]*) die "WORKCELL_E2E_UPSTREAM port must be a number" ;; esac
  [ -e "$TOKEN_FILE" ] || die "opencode mode needs the API key file $TOKEN_FILE (WORKCELL_E2E_TOKEN_FILE)"
  [ -s "$TOKEN_FILE" ] || die "key file $TOKEN_FILE is empty"
  [ "$(tr -d '[:space:]' < "$TOKEN_FILE" | wc -c)" -gt 0 ] || die "key file $TOKEN_FILE holds only whitespace"
  [ "$(stat -c %a "$TOKEN_FILE")" = 600 ] || die "key file $TOKEN_FILE must be mode 600"
  mkdir -p "$WORK"
  # The sed script is built from a stream; it holds the key, so it is mode 600 and removed at exit.
  REDACT_SED=$(umask 077 && mktemp "$WORK/.redact.XXXXXX") || die "cannot create the redaction file"
  trap 'rm -f "$REDACT_SED"' EXIT
  tr -d '\r\n' < "$TOKEN_FILE" \
    | sed -E -e 's#[][\\.*^$/+?(){}|]#\\&#g' -e 's#^(.*)$#s/\1/[REDACTED]/g#' > "$REDACT_SED"
  [ -s "$REDACT_SED" ] || die "cannot build the key redaction"
}

# The API key as one regex line for the check-2 probe: each character in its own bracket, so the
# regex matches the key but its own text does not (the probe's environment never matches itself).
# For a key containing a backslash, caret or closing bracket, the bracketed pattern text can match
# itself. This is harmless: the pattern travels on stdin only and is never in a scanned place.
key_pattern() {
  tr -d '\r\n' < "$TOKEN_FILE" \
    | LC_ALL=C sed -e 's/./[&]/g' -e 's/\[\^\]/\\^/g' -e 's/\[\\\]/\\\\/g' -e 's/\[]]/\\]/g'
  echo
}

# The host and port the pod must reach for the egress wait: the model API in claude mode, the
# model server in opencode mode (printed as <upstream>).
egress_target() { # prints "<url> <label>"
  if [ "$MODE" = opencode ]; then
    printf '%s://%s:%s/ <upstream>\n' "$UP_SCHEME" "$UP_HOST" "$UP_PORT"
  else
    printf 'https://%s/ %s\n' "$MODEL_HOST" "$MODEL_HOST"
  fi
}

preflight() {
  check_image_name
  stage "preflight: colima profile $PROFILE"
  command -v colima >/dev/null || die "colima not on PATH"
  [ -x "$KUBECTL_DIR/kubectl" ] || die "no kubectl stand-in at $KUBECTL_DIR/kubectl"
  local row
  row=$(colima list 2>/dev/null | awk -v p="$PROFILE" '$1 == p') || true
  [ -n "$row" ] || die "colima profile $PROFILE does not exist"
  case "$row" in
    *Running*) echo "profile is running" ;;
    *) echo "profile is stopped; starting it"
       colima start --profile "$PROFILE" >/dev/null 2>&1 || die "colima start failed" ;;
  esac

  stage "preflight: node Ready"
  local ready=
  for _ in $(seq 1 60); do
    if kube get nodes --no-headers 2>/dev/null | awk '{print $2}' | grep -qx Ready; then
      ready=1; break
    fi
    sleep 3
  done
  [ -n "$ready" ] || die "node is not Ready"
  kube get nodes --no-headers | tr -d '\r'

  stage "preflight: AppArmor profile workcell-srt (reloaded from the repo file)"
  local aa="$REPO/spikes/sandbox-in-pod/apparmor/workcell-srt"
  [ -f "$aa" ] || die "missing $aa"
  tr -d '\r' < "$aa" | vm sudo apparmor_parser -r || die "apparmor_parser failed"
  vm sudo grep -c '^workcell-srt ' /sys/kernel/security/apparmor/profiles >/dev/null \
    || die "workcell-srt is not loaded"
  echo "workcell-srt loaded"

  stage "preflight: seccomp profile on the node"
  if vm sudo test -f "$SECCOMP_NODE"; then
    echo "present: $SECCOMP_NODE"
  else
    local sc="$REPO/spikes/sandbox-in-pod/seccomp/spike-bwrap.json"
    [ -f "$sc" ] || die "missing $sc"
    tr -d '\r' < "$sc" \
      | vm sudo sh -c "mkdir -p '$(dirname "$SECCOMP_NODE")' && cat > '$SECCOMP_NODE'" \
      || die "could not install the seccomp profile"
    echo "installed: $SECCOMP_NODE"
  fi

  stage "preflight: image $IMAGE"
  [ -f "$HERE/measured-versions" ] || die "missing $HERE/measured-versions"
  # A tag is a ":" after the last "/"; without one the image is <name>:latest.
  local repo=$IMAGE tag=latest
  case "${IMAGE##*/}" in *:*) repo=${IMAGE%:*}; tag=${IMAGE##*:} ;; esac
  vm sudo nerdctl --namespace k8s.io images 2>/dev/null \
    | awk -v r="$repo" -v t="$tag" '$1 == r && $2 == t {f=1} END {exit !f}' \
    || die "image $IMAGE is not on the node. Build it in the VM: sudo nerdctl --namespace k8s.io build -t workcell-e2e-pod:dev -f scripts/live-e2e/Dockerfile.pod scripts/live-e2e"
  echo "image present"

  stage "preflight: agentgateway binary"
  [ -f "$AGW" ] || die "missing agentgateway binary $AGW"
  [ -f "$AGW.sha256" ] || die "missing $AGW.sha256"
  local want have
  want=$(awk '{print $1; exit}' "$AGW.sha256")
  have=$(sha256sum "$AGW" | awk '{print $1}')
  [ "$want" = "$have" ] || die "sha256 mismatch for $AGW"
  echo "sha256 ok: $have"
}

build() {
  if [ "${WORKCELL_E2E_SKIP_BUILD:-0}" = 1 ] && [ -x "$WORK/target/release/workcell" ]; then
    stage "build: skipped (WORKCELL_E2E_SKIP_BUILD=1), reusing $WORK/target/release/workcell"
    return 0
  fi
  stage "build: workcell for Linux (release) from this worktree"
  command -v cargo >/dev/null || die "cargo not found (looked in PATH and ~/.cargo/bin)"
  mkdir -p "$WORK"
  # Tracked build inputs only. The worktree's .git file points at a Windows path, so git cannot
  # list files from WSL; copy the cargo inputs and skip any target dirs.
  rm -rf "$WORK/repo"
  mkdir -p "$WORK/repo"
  local f inputs=()
  for f in Cargo.toml Cargo.lock rust-toolchain rust-toolchain.toml rustfmt.toml crates; do
    [ -e "$REPO/$f" ] && inputs+=("$f")
  done
  tar -C "$REPO" --exclude=target -cf - "${inputs[@]}" | tar -C "$WORK/repo" -xf -
  if [ ! -d "$WORK/target" ] && [ -d "$CARGO_SEED" ]; then
    echo "seeding cargo cache from $CARGO_SEED (copy)"
    cp -r "$CARGO_SEED" "$WORK/target"
  fi
  local flags=(--release -p workcell)
  [ "$OFFLINE" = 1 ] && flags+=(--offline)
  (cd "$WORK/repo" && CARGO_TARGET_DIR="$WORK/target" cargo build "${flags[@]}" 2>&1 | tail -n 5) \
    || die "cargo build failed"
  [ -x "$WORK/target/release/workcell" ] || die "no binary at $WORK/target/release/workcell"
}

generate() {
  stage "generate: workcell generate on scripts/live-e2e/config"
  rm -rf "$WORK/gen"
  if [ "$MODE" = opencode ]; then
    # Render the template into the work dir (never into the repo). Both values passed
    # plain_value, so nothing in them can break the YAML or the substitution.
    local t
    t=$(tr -d '\r' < "$HERE/config/workcell-opencode.yaml")
    [ "$(printf '%s\n' "$t" | grep -c '@UPSTREAM@')" = 1 ] || die "workcell-opencode.yaml: @UPSTREAM@ not found exactly once"
    [ "$(printf '%s\n' "$t" | grep -c '@MODEL@')" = 1 ] || die "workcell-opencode.yaml: @MODEL@ not found exactly once"
    t=${t//@UPSTREAM@/$UPSTREAM}
    t=${t//@MODEL@/$MODEL}
    rm -rf "$WORK/config-opencode"
    mkdir -p "$WORK/config-opencode"
    printf '%s\n' "$t" > "$WORK/config-opencode/workcell.yaml"
    "$WORK/target/release/workcell" generate --harness opencode \
      "$WORK/config-opencode" "$WORK/gen" || die "workcell generate failed"
  else
    "$WORK/target/release/workcell" generate --harness claude-code \
      "$HERE/config" "$WORK/gen" || die "workcell generate failed"
  fi
  (cd "$WORK/gen" && find . -type f | sort)
}

make_secret() {
  stage "secret: $SECRET"
  kube delete secret "$SECRET" --ignore-not-found >/dev/null
  local state
  if [ -e "$TOKEN_FILE" ]; then
    [ -s "$TOKEN_FILE" ] || die "token file $TOKEN_FILE is empty"
    # Count only: the bytes left after dropping all whitespace. The content is not kept or shown.
    [ "$(tr -d '[:space:]' < "$TOKEN_FILE" | wc -c)" -gt 0 ] \
      || die "token file $TOKEN_FILE holds only whitespace"
    [ "$(stat -c %a "$TOKEN_FILE")" = 600 ] || die "token file $TOKEN_FILE must be mode 600"
    # Only a stream: file -> tr (drops CR and LF) -> kubectl stdin. No variable, no file.
    tr -d '\r\n' < "$TOKEN_FILE" \
      | kube create secret generic "$SECRET" --from-file=token=/dev/stdin >/dev/null \
      || die "could not create the Secret from the token file"
    state=real
    echo "created from the token file (value not shown)"
  else
    [ "$MODE" != opencode ] || die "opencode mode needs the API key file $TOKEN_FILE"
    echo "WARNING: no token file at $TOKEN_FILE; using a placeholder value." >&2
    echo "WARNING: token-dependent checks will be reported as \"not run\"." >&2
    printf '%s' "$PLACEHOLDER" \
      | kube create secret generic "$SECRET" --from-file=token=/dev/stdin >/dev/null \
      || die "could not create the placeholder Secret"
    state=placeholder
  fi
  kube label secret "$SECRET" "workcell-e2e/token=$state" --overwrite >/dev/null
  printf '%s\n' "$state" > "$WORK/token-state"
  echo "token state: $state"
}

stage_vm() {
  stage "stage: files into the VM at $STAGE"
  guard_stage
  local s="$WORK/stage"
  rm -rf "$s"
  mkdir -p "$s/bin" "$s/in-pod" "$s/workflows"
  cp "$WORK/target/release/workcell" "$s/bin/workcell"
  cp "$AGW" "$s/bin/agentgateway"
  cp -r "$WORK/gen" "$s/gen"
  local f
  for f in "$HERE"/workflows/*.yaml; do tr -d '\r' < "$f" > "$s/workflows/$(basename "$f")"; done
  for f in "$HERE"/in-pod/*; do tr -d '\r' < "$f" > "$s/in-pod/$(basename "$f")"; done
  chmod 755 "$s/bin/workcell" "$s/bin/agentgateway" "$s"/in-pod/*
  : > "$s/$STAGE_MARK"
  # Replace the stage dir only if it is absent or this script made it.
  if vm sudo test -e "$STAGE"; then
    vm sudo test -f "$STAGE/$STAGE_MARK" \
      || die "$STAGE exists and has no marker from this script; remove it by hand or set WORKCELL_E2E_STAGE"
    vm sudo rm -rf "$STAGE"
  fi
  # ADR-0022: agentgateway's generated config is for the gateway uid (1001) alone: directories 0700,
  # files 0600, owned by 1001:1001 in the VM (a hostPath keeps its numeric owner in the pod).
  # Everything else stays world-readable. The stage dir is created 0700 (root) and opened only
  # after the subtree is closed: the recursive a+rX skips the subtree, so it is never world-readable.
  local ag="$STAGE/gen/agentgateway"
  tar -C "$s" -cf - . \
    | vm sudo sh -c "mkdir -m 0700 -p '$STAGE' && tar xf - -C '$STAGE' && test -d '$ag' && chmod 0700 '$ag' \
      && find '$STAGE' -path '$ag' -prune -o -exec chmod a+rX {} + \
      && chown -R 1001:1001 '$ag' && find '$ag' -type d -exec chmod 0700 {} + && find '$ag' -type f -exec chmod 0600 {} +" \
    || die "staging failed or could not restrict $ag to uid 1001"
  # sed instead of head: head closing the pipe early would end the pipeline with SIGPIPE.
  { vm ls -R "$STAGE" | tr -d '\r' | sed -n '1,30p'; } || true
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

pod_up() {
  stage "pod: apply $POD (strict ADR-0012 settings)"
  kube delete pod "$POD" --ignore-not-found --wait=true >/dev/null
  local manifest
  manifest=$(render_pod) || die "could not render pod.yaml"
  printf '%s\n' "$manifest" | kube apply -f - || die "apply failed"
  local ph=
  for _ in $(seq 1 60); do
    ph=$(kube get pod "$POD" -o 'jsonpath={.status.phase}' 2>/dev/null | tr -d '\r') || true
    [ "$ph" = Running ] && break
    sleep 3
  done
  [ "$ph" = Running ] || { kube describe pod "$POD" | tail -n 20; die "pod not Running (phase=$ph)"; }
  echo "pod $POD is Running"
  local out
  out=$(px bwrap --version < /dev/null | tr -d '\r') || out=
  check_bwrap "$out" "$IMAGE"
}

start_procs() {
  stage "start: workcell serve (it starts agentgateway) in the pod"
  # Same redaction as `check`: a failed start prints a log tail. pipefail keeps px's exit code.
  px env "WCE2E_MODE=$MODE" bash /stage/in-pod/start.sh 2>&1 | tr -d '\r' | redact || die "in-pod start.sh failed"
  px curl -fsS -m 5 -o /dev/null -w 'agentgateway ready: HTTP %{http_code}\n' \
    http://127.0.0.1:15021/healthz/ready
  px bash /stage/in-pod/apicurl.sh -fsS -m 5 -w '\nGET /v1/runs: HTTP %{http_code}\n' http://127.0.0.1:8080/v1/runs
}

# Right after a VM boot the pod's outbound route can be unusable for minutes. Probe it from the pod
# (outside the sandbox) with a bare TLS connect: no credential, any HTTP status counts. Bounded by
# EGRESS_WAIT; at the limit it only warns, so a real egress problem still shows in checks 1 and 4.
wait_pod_egress() {
  local target url label
  target=$(egress_target)
  url=${target%% *}
  label=${target#* }
  stage "egress: wait for the pod to reach $label (limit ${EGRESS_WAIT}s)"
  case "$EGRESS_WAIT" in *[!0-9]*|"") die "WORKCELL_E2E_EGRESS_WAIT must be a number of seconds" ;; esac
  if [ "$EGRESS_WAIT" -eq 0 ]; then echo "skipped (WORKCELL_E2E_EGRESS_WAIT=0)"; return 0; fi
  local start=$SECONDS n=0 code t
  while :; do
    n=$((n + 1))
    code=$(PX_TIMEOUT=15 px curl -sS -m 5 -o /dev/null -w "%{http_code} %{time_connect}" \
      "$url" 2>/dev/null | tr -d "\r") || code=""
    case "$code" in
      ""|000*) printf "try %d at %ds: no connect within 5s\n" "$n" "$((SECONDS - start))" ;;
      *) printf "try %d at %ds: connected (HTTP %s)\n" "$n" "$((SECONDS - start))" "${code%% *}"
         echo "pod egress ready after $((SECONDS - start))s"; return 0 ;;
    esac
    t=$((SECONDS - start))
    if [ "$t" -ge "$EGRESS_WAIT" ]; then
      echo "WARNING: pod egress to $label is not ready after ${t}s; checks 1 and 4 will probably fail" >&2
      return 0
    fi
    sleep 3
  done
}

cmd_up() {
  mode_setup
  preflight
  build
  generate
  make_secret
  stage_vm
  pod_up
  start_procs
  wait_pod_egress
  stage "up: done (pod $POD, token state $(cat "$WORK/token-state"))"
}

# Copy the in-pod scripts into the stage dir (the pod sees it at /stage), so `check` works on a
# pod that is already up with older scripts.
restage_inpod() {
  guard_stage
  local s="$WORK/stage-inpod" f
  rm -rf "$s"
  mkdir -p "$s"
  for f in "$HERE"/in-pod/*; do tr -d '\r' < "$f" > "$s/$(basename "$f")"; done
  chmod 755 "$s"/*
  tar -C "$s" -cf - . \
    | vm sudo sh -c "mkdir -p '$STAGE/in-pod' && tar xf - -C '$STAGE/in-pod' && chmod -R a+rX '$STAGE/in-pod'" \
    || die "could not stage the in-pod scripts"
  # The workflows too (check 7 uses slow.yaml); a running serve may have loaded its set already.
  s="$WORK/stage-workflows"
  rm -rf "$s"
  mkdir -p "$s"
  for f in "$HERE"/workflows/*.yaml; do tr -d '\r' < "$f" > "$s/$(basename "$f")"; done
  tar -C "$s" -cf - . \
    | vm sudo sh -c "mkdir -p '$STAGE/workflows' && tar xf - -C '$STAGE/workflows' && chmod -R a+rX '$STAGE/workflows'" \
    || die "could not stage the workflows"
}

# Nothing leaves `check` unredacted: sk-ant token shapes (the placeholder has none) and 64 hex
# characters (the SESSION_KEY shape). In opencode mode also the API key (the sed script built by
# mode_setup) and the upstream host, which becomes <upstream>.
redact() {
  local a=(-E -e 's/sk-ant-[A-Za-z0-9_-]*/[REDACTED]/g' -e 's/[0-9A-Fa-f]{64}/[REDACTED]/g') re
  if [ -n "$REDACT_SED" ] && [ -f "$REDACT_SED" ]; then a+=(-f "$REDACT_SED"); fi
  if [ -n "$UP_HOST" ]; then re=${UP_HOST//./\\.}; a+=(-e "s/$re/<upstream>/g"); fi
  sed "${a[@]}"
}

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

# run_inpod <n> <runid-var-name|-> <cmd...>: run an in-pod script, print its evidence lines, take
# its RESULT line as the verdict. A RUNID line is kept in the variable named by the second arg.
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
    record "$n" FAIL "the in-pod script gave no result (exit $rc)"
  else
    record "$n" "${res%% *}$( [ "${res%% *}" = NOT ] && echo " RUN")" "$(printf '%s' "$res" | sed -E 's/^(NOT RUN|PASS|FAIL) //')"
  fi
}

cmd_check() {
  mode_setup
  kube get pod "$POD" >/dev/null 2>&1 || die "pod $POD does not exist; run: run.sh up"
  # The gate of `up` again: the pod stays running when `up` refuses it. die has printed why.
  local out bw
  out=$(px bwrap --version < /dev/null | tr -d '\r') || out=
  bw=$(check_bwrap "$out" "$IMAGE") || exit 1
  mkdir -p "$WORK/results"
  RESULT_FILE="$WORK/results/check-$(date +%Y%m%d-%H%M%S).txt"
  : > "$RESULT_FILE"
  restage_inpod
  local tok
  tok=$(token_state)
  emit "live e2e check, pod $POD, token state: ${tok:-unknown}, $(date -u +%Y-%m-%dT%H:%M:%SZ)"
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
  if [ "$MODE" = opencode ]; then
    emit "mode: opencode (upstream shown as <upstream>)"
    C_NAME[1]="key injection and a real upstream answer (openai-compatible)"
    C_NAME[2]="API key not readable or findable inside the sandbox"
    C_NAME[4]="real opencode 2.x step through the engine (hello)"
    C_NAME[5]="opencode 2.x model requests went through agentgateway"
  fi
  local id=
  # Run order: 1, 4 (makes the session dir), 2, 3, 5, 6, 8, 7. Shown in the summary as 1..8.
  emit ""; emit "== CHECK 1: ${C_NAME[1]}"
  if [ "$MODE" = opencode ]; then
    PX_TIMEOUT=200 run_inpod 1 - env NODE_NO_WARNINGS=1 "WCE2E_MODEL=$MODEL" "WCE2E_UPSTREAM=$UPSTREAM" \
      node /stage/in-pod/c1_openai.js
  elif [ "$tok" = real ]; then PX_TIMEOUT=150 run_inpod 1 - env NODE_NO_WARNINGS=1 node /stage/in-pod/c1_model.js
  else record 1 "NOT RUN" "the Secret holds the placeholder token (token state: ${tok:-unknown})"; fi
  emit ""; emit "== CHECK 4: ${C_NAME[4]}"
  # ADR-0022: kubectl exec is root. c4_run.js reads serve's database, so it runs as the serve uid
  # (1002, no capability); an old /work/hello.txt belongs to the harness uid (1000) and /work is
  # sticky, so it is removed as 1000 first.
  # Uid 1002 also reads serve's own log (0600), where agentgateway's output is (opencode mode counts
  # request lines in it).
  local as_serve=(setpriv --reuid 1002 --regid 1002 --groups 1000 --inh-caps=-all --)
  px setpriv --reuid 1000 --regid 1000 --clear-groups --inh-caps=-all -- rm -f /work/hello.txt || true
  if [ "$MODE" = opencode ]; then
    PX_TIMEOUT=330 run_inpod 4 id "${as_serve[@]}" env NODE_NO_WARNINGS=1 WCE2E_MODE=opencode WCE2E_API_TOKEN_FILE=/var/lib/wce2e/state/serve/api-token node /stage/in-pod/c4_run.js
  elif [ "$tok" = real ]; then PX_TIMEOUT=330 run_inpod 4 id "${as_serve[@]}" env NODE_NO_WARNINGS=1 WCE2E_API_TOKEN_FILE=/var/lib/wce2e/state/serve/api-token node /stage/in-pod/c4_run.js
  else record 4 "NOT RUN" "the Secret holds the placeholder token (token state: ${tok:-unknown})"; fi
  emit ""; emit "== CHECK 2: ${C_NAME[2]}"
  if [ "$MODE" = opencode ]; then
    # The key pattern goes in on stdin, never on a command line.
    # (Process substitution, not a pipe: run_inpod must run in this shell to record the result.)
    PX_TIMEOUT=600 run_inpod 2 - env WCE2E_MODE=opencode bash /stage/in-pod/sandbox.sh probe "$id" \
      < <(key_pattern)
  else
    PX_TIMEOUT=600 run_inpod 2 - bash /stage/in-pod/sandbox.sh probe "$id"
  fi
  emit ""; emit "== CHECK 3: ${C_NAME[3]}"
  PX_TIMEOUT=400 run_inpod 3 - bash /stage/in-pod/sandbox.sh loopback "$id"
  emit ""; emit "== CHECK 5: ${C_NAME[5]}"
  if [ "$MODE" != opencode ]; then
    record 5 "NOT RUN" "check 5 runs in opencode mode; run with WORKCELL_E2E_MODE=opencode"
  elif [ "${C_STATUS[4]:-}" = PASS ]; then
    PX_TIMEOUT=60 run_inpod 5 - bash /stage/in-pod/c5_evidence.sh "$id"
  else
    record 5 "NOT RUN" "check 4 (opencode hello run) did not pass, so there is nothing to confirm"
  fi
  emit ""; emit "== CHECK 6: ${C_NAME[6]}"
  PX_TIMEOUT=60 run_inpod 6 - bash /stage/in-pod/c6_session.sh
  # Check 8 needs no model and no token. It runs before check 7, which restarts serve.
  emit ""; emit "== CHECK 8: ${C_NAME[8]}"
  PX_TIMEOUT=600 run_inpod 8 - env NODE_NO_WARNINGS=1 node /stage/in-pod/c8_command.js
  # Check 7 runs a hello run, then a long run whose serve is stopped on purpose (serve is started
  # again by the script). Nothing in it is specific to one harness, so both modes run it.
  emit ""; emit "== CHECK 7: ${C_NAME[7]}"
  PX_TIMEOUT=600 run_inpod 7 - env "WCE2E_MODE=$MODE" "WCE2E_C7_G_WORKFLOW=${WCE2E_C7_G_WORKFLOW:-slow}" "WCE2E_C7_G_WAIT_MS=${WCE2E_C7_G_WAIT_MS:-2000}" bash /stage/in-pod/c7_uids.sh

  emit ""; emit "== SUMMARY"
  local n fails=0 notrun=0
  for n in "${CHECK_ORDER[@]}"; do
    emit "$(printf 'CHECK %s  %-8s %s' "$n" "${C_STATUS[$n]:-FAIL}" "${C_NAME[$n]}")"
    case "${C_STATUS[$n]:-}" in
      PASS) ;;
      "NOT RUN") if [ "$n" != 5 ] || [ "$MODE" = opencode ]; then notrun=$((notrun + 1)); fi ;;
      *) fails=$((fails + 1)) ;;
    esac
  done
  if [ "$MODE" = opencode ]; then
    emit "failures: $fails, not run: $notrun"
  else
    emit "failures: $fails, not run (excluding check 5): $notrun"
  fi
  local code=0
  if [ "$fails" -gt 0 ]; then code=1; elif [ "$notrun" -gt 0 ]; then code=3; fi
  emit "exit code: $code"
  emit "saved: $RESULT_FILE"
  return "$code"
}

cmd_down() {
  stage "down: stop processes"
  if kube get pod "$POD" >/dev/null 2>&1; then
    px bash /stage/in-pod/stop.sh || echo "stop.sh failed; deleting the pod anyway" >&2
  else
    echo "no pod $POD"
  fi
  stage "down: delete pod and Secret"
  kube delete pod "$POD" --ignore-not-found --wait=true
  kube delete secret "$SECRET" --ignore-not-found
  stage "down: remove stage dir"
  guard_stage
  if vm sudo test -f "$STAGE/$STAGE_MARK"; then
    vm sudo rm -rf "$STAGE"
    echo "removed $STAGE"
  else
    echo "$STAGE has no marker from this script; left alone"
  fi
  rm -f "$WORK/token-state"
  if [ "$STOP_VM" = 1 ]; then
    stage "down: stopping the VM (WORKCELL_E2E_STOP_VM=1)"
    colima stop --profile "$PROFILE"
  fi
}

case "${1:-}" in
  up) cmd_up ;;
  check) cmd_check ;;
  down) cmd_down ;;
  all)
    # `die` exits the shell, so each step runs in a subshell: `down` always follows, and the first
    # failure's code wins. A failing `down` never replaces it.
    # Not `( ... ) || rc=$?`: that would switch `set -e` off inside the subshell.
    rc=0 drc=0
    set +e
    ( set -e; cmd_up ); rc=$?
    if [ "$rc" = 0 ]; then ( set -e; cmd_check ); rc=$?; fi
    ( set -e; cmd_down ); drc=$?
    [ "$rc" != 0 ] || rc=$drc
    exit "$rc" ;;
  *) echo "usage: run.sh up | check | down | all" >&2; exit 2 ;;
esac
