#!/bin/bash
# In the pod: start agentgateway, then `workcell serve`. Layout: see scripts/live-e2e/pod.yaml.
# Stage (read-only): /stage/bin/{workcell,agentgateway} (opencode 2.x is in the image),
# /stage/gen (workcell generate output), /stage/workflows. Writable: /var/lib/wce2e/{state,db,sessions}, /work.
set -u
set +x
STATE=/var/lib/wce2e/state
DB=/var/lib/wce2e/db/workcell.db
AG_LOG=$STATE/agentgateway.log
WC_LOG=$STATE/workcell.log
AG_PID=$STATE/agentgateway.pid
WC_PID=$STATE/workcell.pid
# WCE2E_MODE (claude by default, or opencode) comes from run.sh on the call line.
MODE=${WCE2E_MODE:-claude}
case "$MODE" in claude|opencode) ;; *) echo "start.sh: bad WCE2E_MODE '$MODE'" >&2; exit 1 ;; esac

fail() {
  echo "start.sh: $1" >&2
  if [ -n "${2:-}" ] && [ -f "$2" ]; then echo "--- tail of $2" >&2; tail -n 30 "$2" >&2; fi
  exit 1
}

for p in "$AG_PID" "$WC_PID"; do
  if [ -f "$p" ] && kill -0 "$(cat "$p")" 2>/dev/null; then
    fail "already started ($p holds a live pid); run stop.sh first"
  fi
done
rm -f "$AG_PID" "$WC_PID"

for f in /stage/bin/agentgateway /stage/bin/workcell /stage/gen/agentgateway/config.yaml \
  /stage/gen/engine.json /stage/workflows/hello.yaml; do
  [ -f "$f" ] || fail "missing $f"
done
[ -r /run/secrets/wce2e/token ] || fail "cannot read /run/secrets/wce2e/token"
if [ "$MODE" = opencode ]; then
  [ -x /usr/local/bin/opencode ] || fail "missing or not executable /usr/local/bin/opencode"
fi

mkdir -p "$STATE/bin" || fail "cannot create $STATE/bin"
cp /stage/bin/agentgateway /stage/bin/workcell "$STATE/bin/" || fail "cannot copy binaries"
chmod 755 "$STATE/bin/agentgateway" "$STATE/bin/workcell"

# A fresh random session key, only in this one process's environment: not exported, not written.
KEY=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')
[ "${#KEY}" -eq 64 ] || fail "could not generate a session key"
# `exec` makes the background subshell become the process, so $! is its real pid and no wrapper
# shell is left holding the caller's stdout open.
(cd "$STATE" && SESSION_KEY=$KEY exec setsid nohup "$STATE/bin/agentgateway" \
  -f /stage/gen/agentgateway/config.yaml > "$AG_LOG" 2>&1 < /dev/null) &
echo $! > "$AG_PID"
unset KEY

ready=
for _ in $(seq 1 30); do
  if curl -fsS -m 2 -o /dev/null http://127.0.0.1:15021/healthz/ready 2>/dev/null; then
    ready=1; break
  fi
  kill -0 "$(cat "$AG_PID")" 2>/dev/null || fail "agentgateway exited" "$AG_LOG"
  sleep 1
done
[ -n "$ready" ] || fail "agentgateway not ready on 127.0.0.1:15021 after 30 s" "$AG_LOG"

if [ "$MODE" = opencode ]; then
  # The engine launches /usr/local/bin/opencode (harnesses.opencode.command in the config).
  # These two names are passed through to it (harnesses.opencode.env); no update or model-list
  # fetch.
  export OPENCODE_DISABLE_AUTOUPDATE=1 OPENCODE_DISABLE_MODELS_FETCH=1
else
  CLAUDE_CODE_EXECUTABLE=$(command -v claude) || fail "claude not found on PATH"
  export CLAUDE_CODE_EXECUTABLE
fi
(cd /work && exec setsid nohup "$STATE/bin/workcell" serve --config /stage/gen/engine.json \
  --workflows /stage/workflows --db "$DB" --listen 127.0.0.1:8080 \
  > "$WC_LOG" 2>&1 < /dev/null) &
echo $! > "$WC_PID"

ready=
for _ in $(seq 1 30); do
  if curl -fsS -m 2 -o /dev/null http://127.0.0.1:8080/v1/runs 2>/dev/null; then
    ready=1; break
  fi
  kill -0 "$(cat "$WC_PID")" 2>/dev/null || fail "workcell serve exited" "$WC_LOG"
  sleep 1
done
[ -n "$ready" ] || fail "workcell serve did not answer GET /v1/runs after 30 s" "$WC_LOG"

echo "agentgateway pid $(cat "$AG_PID"), workcell serve pid $(cat "$WC_PID")"
echo "workcell: http://127.0.0.1:8080  logs: $AG_LOG $WC_LOG"
