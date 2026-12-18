#!/usr/bin/env bash
# Spike D live check: does Anthropic's real API accept a subscription token that a proxy attaches
# for a Claude Code that only holds a placeholder?
#
# What it does: starts stubs/inject_proxy.py on localhost with upstream https://api.anthropic.com
# and your real token (read from a file, handed to the proxy process only, through one
# environment variable). Then it runs ONE small `claude -p` request in an isolated empty config
# dir, with Claude Code holding only a fake placeholder and pointed at the proxy. It prints a
# summary that is safe to paste (statuses, error type/message, request-id; never any token).
#
# This is for the token's owner to run by hand in their own terminal. It is never run by
# automation, agents or CI. One run sends one real request billed to your subscription.
#
# Create the token in a normal terminal, outside this repo:
#   claude setup-token        # prints a long-lived subscription token; save it to a file
# The file must hold only the token and live OUTSIDE the git repository (the script refuses
# otherwise).
#
# usage:   bash spikes/subscription-auth/live-check.sh <path-to-token-file>
#          (Git Bash only, not WSL bash: claude, cygpath and python must be the Windows ones)
# options: MODE=F (default; harness CLAUDE_CODE_OAUTH_TOKEN placeholder) or MODE=E (harness
#          ANTHROPIC_AUTH_TOKEN placeholder, proxy adds the oauth beta header)
#          UPSTREAM_URL=...   override the upstream (testing against the local stub only)
#          LIVE_CHECK_YES=1   skip the typed confirmation (stub tests only)
set -uo pipefail
case $- in *x*) echo "refusing to run with xtrace enabled (it could print the token)" >&2; exit 2;; esac
HERE="$(cd "$(dirname "$0")" && pwd)"
MODE="${MODE:-F}"
UPSTREAM_URL="${UPSTREAM_URL:-https://api.anthropic.com}"
die() { echo "refused: $*" >&2; exit 2; }
# The real token goes to UPSTREAM_URL, so it must be the real API. A loopback http upstream is
# allowed only together with LIVE_CHECK_YES=1 (the stub-test mode).
if [ "$UPSTREAM_URL" != "https://api.anthropic.com" ]; then
  if [ "${LIVE_CHECK_YES:-}" = 1 ] && [[ "$UPSTREAM_URL" =~ ^http://(127\.0\.0\.1|localhost):[0-9]+$ ]]; then :
  else die "UPSTREAM_URL must be https://api.anthropic.com (loopback http only with LIVE_CHECK_YES=1)"; fi
fi

[ $# -eq 1 ] || die "usage: bash spikes/subscription-auth/live-check.sh <path-to-token-file>"
[ "$MODE" = F ] || [ "$MODE" = E ] || die "MODE must be F or E"
TF="$1"
[ -f "$TF" ] || die "token file not found: $TF"
command -v claude >/dev/null 2>&1 || die "claude is not on PATH"
command -v python >/dev/null 2>&1 || die "python is not on PATH"
# In-repo check: resolve the file itself (Windows-style arg, symlinks), find the repo root from
# this script's own location, and refuse if either cannot be determined.
TFU="$(cygpath -u "$TF" 2>/dev/null || printf '%s' "$TF")"
TFABS="$(realpath "$TFU" 2>/dev/null || readlink -f "$TFU" 2>/dev/null)"
[ -n "$TFABS" ] && [ -f "$TFABS" ] || die "cannot resolve the token file path"
ROOT="$(cd "$HERE" && git rev-parse --show-toplevel 2>/dev/null || true)"
[ -n "$ROOT" ] || die "cannot determine the git repository root; refusing without the in-repo check"
ROOT="$(cygpath -u "$ROOT" 2>/dev/null || echo "$ROOT")"; ROOT="$(cd "$ROOT" 2>/dev/null && pwd -P)"
[ -n "$ROOT" ] || die "cannot determine the git repository root; refusing without the in-repo check"
lc() { printf '%s' "$1" | tr 'A-Z' 'a-z'; }
case "$(lc "$TFABS")/" in "$(lc "$ROOT")"/*) die "the token file is inside the git repository; move it elsewhere";; esac
TOK="$(cat "$TFABS")"; TOK="${TOK//[$'\r\n\t ']/}"
[ -n "$TOK" ] || die "token file is empty"

cat <<NOTICE
Live check, mode $MODE. This will:
  - start a local proxy that attaches the token from your file and forwards to $UPSTREAM_URL
  - run Claude Code ONCE (isolated empty config, placeholder credential only), one tiny request
  - bill that one real request to your subscription; the token is never printed or stored
NOTICE
if [ "${LIVE_CHECK_YES:-}" != 1 ]; then
  read -r -p "Type yes to continue: " ans
  [ "$ans" = yes ] || { echo "aborted"; exit 1; }
fi

W="$(mktemp -d)"; mkdir -p "$W/cfg" "$W/cwd"
PROXY_PID=""; HARNESS_PID=""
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
# Stop the harness we started and its descendants (a plain kill leaves claude.exe running on
# Windows). Walks the process tree (ps -W) from the PID we captured; touches nothing else.
stop_harness() {
  local k
  for k in $(ps -W | awk -v p="$1" 'NR>1 && $2==p {print $1}'); do stop_harness "$k"; done
  kill_one "$1"
}
cleanup() {
  [ -n "$HARNESS_PID" ] && stop_harness "$HARNESS_PID"
  # the proxy holds your real token in its environment: stop it, verify, warn with its PID if not
  [ -n "$PROXY_PID" ] && { kill_one "$PROXY_PID" || echo "WARNING: the proxy (PID $PROXY_PID) still holds your token" >&2; }
  cd "$HERE" 2>/dev/null
  rm -rf "$W" 2>/dev/null || { sleep 2; rm -rf "$W"; }  # Windows may hold the dir briefly
}
trap cleanup EXIT
trap 'exit 130' INT TERM
: > "$W/proxy.log"; : > "$W/upstream.log"

PORT=$(python -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')
# The token goes into the environment of this one process only, never argv, never exported.
LIVE_UPSTREAM_TOKEN="$TOK" python "$HERE/stubs/inject_proxy.py" --port "$PORT" \
  --upstream "$UPSTREAM_URL" --log "$(cygpath -m "$W/proxy.log")" \
  --upstream-log "$(cygpath -m "$W/upstream.log")" --mode inject --token-env LIVE_UPSTREAM_TOKEN \
  --oauth-beta oauth-2025-04-20 --max-requests 3 --stop-on-error 2> "$W/proxy.err" &
PROXY_PID=$!
unset TOK
for _ in $(seq 1 50); do (echo >/dev/tcp/127.0.0.1/"$PORT") 2>/dev/null && break; sleep 0.2; done
(echo >/dev/tcp/127.0.0.1/"$PORT") 2>/dev/null || die "proxy did not start"

if [ "$MODE" = F ]; then CRED=(CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-fake-not-a-real-token)
else CRED=(ANTHROPIC_AUTH_TOKEN=placeholder-not-a-secret); fi
# Denylist, not an allowlist (env -i is out of scope for this spike).
harness_env() {
  env -u HTTP_PROXY -u HTTPS_PROXY -u ALL_PROXY -u NO_PROXY -u http_proxy -u https_proxy \
    -u all_proxy -u no_proxy -u ANTHROPIC_MODEL -u ANTHROPIC_PROFILE \
    -u ANTHROPIC_BEDROCK_BASE_URL -u ANTHROPIC_VERTEX_BASE_URL -u ANTHROPIC_API_KEY -u ANTHROPIC_AUTH_TOKEN -u CLAUDE_CODE_OAUTH_TOKEN \
    -u CLAUDE_CODE_OAUTH_REFRESH_TOKEN -u ANTHROPIC_CUSTOM_HEADERS -u CLAUDE_CODE_USE_BEDROCK \
    -u CLAUDE_CODE_USE_VERTEX -u CLAUDE_CODE_USE_FOUNDRY \
    CLAUDE_CONFIG_DIR="$(cygpath -w "$W/cfg")" ANTHROPIC_BASE_URL="http://127.0.0.1:$PORT" \
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 "${CRED[@]}" "$@"
}
# Bounded: run in the background, wait up to 20 s, then stop it the same way as the harness.
( cd "$W/cwd" && harness_env claude --version < /dev/null > "$W/version" 2>/dev/null ) &
VPID=$!
for _ in $(seq 1 40); do kill -0 "$VPID" 2>/dev/null || break; sleep 0.5; done
if kill -0 "$VPID" 2>/dev/null; then stop_harness "$VPID"; echo "(claude --version timed out after 20 s)"; fi
wait "$VPID" 2>/dev/null
VERSION="$(head -1 "$W/version" 2>/dev/null)"

cd "$W/cwd" || exit 1
harness_env claude -p "Reply with the single word: ok" \
  --output-format json --max-turns 1 < /dev/null > "$W/stdout" 2> "$W/stderr" &
HARNESS_PID=$!
cd "$HERE" || exit 1
# One attempt: when upstream answers non-2xx, stop the harness instead of letting it retry.
START=$SECONDS
while kill -0 "$HARNESS_PID" 2>/dev/null; do
  if [ $((SECONDS - START)) -ge 60 ]; then
    stop_harness "$HARNESS_PID"; echo "(harness timed out after 60 s and was stopped)"; break
  fi
  if grep -q '"ok": false' "$W/upstream.log"; then
    sleep 1; stop_harness "$HARNESS_PID"
    echo "(upstream answered non-2xx; stopped the harness after the first attempt)"
    break
  fi
  sleep 0.5
done
wait "$HARNESS_PID" 2>/dev/null; CODE=$?; HARNESS_PID=""

echo "----- live check result -----"
python "$HERE/stubs/report.py" live "$MODE" "${VERSION:-unknown}" "$CODE" "$W"
