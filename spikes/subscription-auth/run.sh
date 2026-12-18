#!/usr/bin/env bash
# Spike D: what does the real Claude Code binary send to a model proxy under each credential
# setting, and can a proxy that injects a fake subscription credential make a credential-less
# harness work? Every claude run uses an EMPTY temp CLAUDE_CONFIG_DIR, a local base URL and
# only the fake values below. The real ~/.claude is never touched.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="$HERE/out"; rm -rf "$OUT"; mkdir -p "$OUT"
W="$(mktemp -d)"                       # work dir outside the repo (config dirs, scratch cwd)
PH=placeholder-not-a-secret
OAT=sk-ant-oat01-fake-not-a-real-token
export FAKE_UPSTREAM_TOKEN=fake-upstream-subscription-token
PIDS=()
# Stop one process we started. The bash builtin has no `kill -f`, so use /usr/bin/kill -f with
# the Windows PID (ps -W) to end native processes; then wait and confirm it is gone.
alive() { ps -W | awk -v p="$1" '$1==p{f=1} END{exit !f}'; }
kill_one() {
  local w
  w="$(ps -W | awk -v p="$1" '$1==p{print $4}')"
  kill "$1" 2>/dev/null
  [ -n "$w" ] && /usr/bin/kill -f -W "$w" 2>/dev/null
  for _ in 1 2 3 4 5 6 7 8 9 10; do alive "$1" || return 0; sleep 0.2; done
  echo "WARNING: process $1 (Windows PID ${w:-unknown}) did not stop; stop it by hand" >&2
  return 1
}
stop_pid() { local p; for p in "$@"; do [ -n "$p" ] && kill_one "$p"; done; }
cleanup() { stop_pid "${PIDS[@]:-}"; rm -rf "$W"; }
trap cleanup EXIT

freeport() { python -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])'; }
waitport() { for _ in $(seq 1 50); do (echo >/dev/tcp/127.0.0.1/$1) 2>/dev/null && return 0; sleep 0.2; done; return 1; }

# run_case NAME PROXYMODE STRICT(0/1) OAUTHBETA|- ENVVAR=VAL...   (harness env, may be empty)
run_case() {
  local name=$1 mode=$2 strict=$3 beta=$4; shift 4
  local d="$OUT/$name" cfg="$W/cfg-$name"; mkdir -p "$d" "$cfg" "$W/cwd"
  : > "$d/proxy.log"; : > "$d/upstream.log"
  local up pr; up=$(freeport); pr=$(freeport)
  local sflag=(); [ "$strict" = 1 ] && sflag=(--strict)
  python "$HERE/stubs/fake_upstream.py" --port "$up" --log "$(cygpath -m "$d/upstream.log")" "${sflag[@]}" & PIDS+=($!); local p1=$!
  local bflag=(); [ "$beta" != - ] && bflag=(--oauth-beta "$beta")
  python "$HERE/stubs/inject_proxy.py" --port "$pr" --upstream "127.0.0.1:$up" \
    --log "$(cygpath -m "$d/proxy.log")" --mode "$mode" --token-env FAKE_UPSTREAM_TOKEN "${bflag[@]}" & PIDS+=($!); local p2=$!
  waitport "$up" && waitport "$pr" || { echo "stubs failed to start" >&2; exit 1; }
  # A denylist, not an allowlist (env -i is out of scope for this spike).
  ( cd "$W/cwd" && env \
      -u ANTHROPIC_API_KEY -u ANTHROPIC_AUTH_TOKEN -u CLAUDE_CODE_OAUTH_TOKEN \
      -u CLAUDE_CODE_OAUTH_REFRESH_TOKEN -u CLAUDE_CODE_USE_BEDROCK -u CLAUDE_CODE_USE_VERTEX \
      -u ANTHROPIC_CUSTOM_HEADERS -u CLAUDE_CODE_USE_FOUNDRY -u ANTHROPIC_MODEL \
      -u ANTHROPIC_PROFILE -u ANTHROPIC_BEDROCK_BASE_URL -u ANTHROPIC_VERTEX_BASE_URL \
      -u HTTP_PROXY -u HTTPS_PROXY -u ALL_PROXY -u NO_PROXY \
      -u http_proxy -u https_proxy -u all_proxy -u no_proxy \
      CLAUDE_CONFIG_DIR="$(cygpath -w "$cfg")" ANTHROPIC_BASE_URL="http://127.0.0.1:$pr" \
      CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 "$@" \
      timeout "${CASE_TIMEOUT:-90}" claude -p "Reply with one word." --output-format json --max-turns 1 \
      < /dev/null > "$d/stdout" 2> "$d/stderr"; echo $? > "$d/exit" )
  stop_pid "$p1" "$p2"; wait "$p1" "$p2" 2>/dev/null
}

run_case A passthrough 0 -
run_case B passthrough 0 - ANTHROPIC_AUTH_TOKEN=$PH
run_case C passthrough 0 - ANTHROPIC_API_KEY=$PH
run_case D passthrough 0 - CLAUDE_CODE_OAUTH_TOKEN=$OAT
BETA="$(python "$HERE/stubs/report.py" beta "$OUT/D/proxy.log")"
[ -n "$BETA" ] || { BETA=oauth-unknown; echo "NOTE: D showed no oauth- beta; using placeholder oauth-unknown"; }
echo "oauth beta observed in D: $BETA"
run_case E inject 1 "$BETA" ANTHROPIC_AUTH_TOKEN=$PH
run_case F inject 1 "$BETA" CLAUDE_CODE_OAUTH_TOKEN=$OAT
run_case G inject 1 "$BETA"
CASE_TIMEOUT=30 run_case H passthrough 1 - ANTHROPIC_AUTH_TOKEN=$PH
python "$HERE/stubs/report.py" table "$OUT"
