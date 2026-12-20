#!/bin/bash
# In the pod (as root, with only SETUID and SETGID): start agentgateway and `workcell serve`, each
# under its own uid (ADR-0022). Layout: see scripts/live-e2e/pod.yaml.
#   gateway 1001:1001  agentgateway; no capability afterwards
#   serve   1002:1002  `workcell serve`, supplementary group 1000, keeps SETUID and SETGID so the
#                      engine can start each harness as 1000 (harness_user in the config)
#   harness 1000:1000  every harness and its srt sandbox
# Stage (read-only): /stage/bin/{workcell,agentgateway} (opencode 2.x is in the image),
# /stage/gen (workcell generate output; gen/agentgateway belongs to 1001, mode 0700),
# /stage/workflows. Writable: /var/lib/wce2e/{state,db,sessions,probe}, /work.
set -u
set +x
umask 022
GW_UID=1001 GW_GID=1001 SV_UID=1002 SV_GID=1002 H_UID=1000 H_GID=1000
STATE=/var/lib/wce2e/state
DB_DIR=/var/lib/wce2e/db/serve
DB=$DB_DIR/workcell.db
SESS_ROOT=/var/lib/wce2e/sessions/runs
AG_LOG=$STATE/logs/agentgateway.log
WC_LOG=$STATE/serve/workcell.log
AG_PID=$STATE/agentgateway.pid
WC_PID=$STATE/workcell.pid
# WCE2E_MODE (claude by default, or opencode) comes from run.sh on the call line.
MODE=${WCE2E_MODE:-claude}
case "$MODE" in claude|opencode) ;; *) echo "start.sh: bad WCE2E_MODE '$MODE'" >&2; exit 1 ;; esac

# fail <message> [<log> <uid> <gid> [<groups>]]: the logs are not readable by root (no capability
# over another uid), so the tail is read through a drop to the uid that owns the log or its group.
fail() {
  echo "start.sh: $1" >&2
  if [ -n "${2:-}" ] && [ -n "${3:-}" ]; then
    echo "--- tail of $2" >&2
    setpriv --reuid "$3" --regid "$4" --groups "${5:-$4}" --inh-caps=-all -- tail -n 30 "$2" >&2 2>&1 || true
  fi
  exit 1
}

[ "$(id -u)" = 0 ] || fail "must run as uid 0 (the pod starts as root and drops from here); got uid $(id -u)"
command -v setpriv >/dev/null 2>&1 || fail "setpriv (util-linux) is missing"

# Run a command as one of the three uids. No capability stays, except in as_serve.
as_gw() { setpriv --reuid "$GW_UID" --regid "$GW_GID" --clear-groups --inh-caps=-all -- "$@"; }
as_sv() { setpriv --reuid "$SV_UID" --regid "$SV_GID" --clear-groups --inh-caps=-all -- "$@"; }
# mk_as <uid> <gid> <mode> <dir>: create <dir> owned by that uid and gid. Root has no CAP_CHOWN, so
# the directory has to be created by its owner. The mount roots are setgid; chgrp and a 5-digit
# mode drop that.
mk_as() {
  setpriv --reuid "$1" --regid "$2" --clear-groups --inh-caps=-all -- \
    sh -c 'mkdir -p -- "$1" && chgrp "$2" -- "$1" && chmod "$3" -- "$1"' sh "$4" "$2" "$3" \
    || fail "cannot create $4 as uid $1"
}
# A process of another uid cannot be signalled with `kill -0` from root (EPERM): use /proc.
alive() { [ -n "${1:-}" ] && [ -d "/proc/$1" ]; }
# Log files are never world-readable. agentgateway's log is 1001:1003 mode 0640: gid 1003 is held by
# the gateway uid and by the check 4 driver (opencode mode counts request lines in it), not by serve,
# the harness or anyone else. serve's log is 1002:1002 mode 0600.
LOG_GID=1003

# `start.sh serve-only` starts just `workcell serve` again (check 7 stops it on purpose); the
# gateway, the directories and the session key stay as they are.
ONLY=${1:-all}
case "$ONLY" in all|serve-only) ;; *) fail "usage: start.sh [serve-only]" ;; esac
pids=("$WC_PID")
[ "$ONLY" = all ] && pids=("$AG_PID" "$WC_PID")
for p in "${pids[@]}"; do
  if [ -f "$p" ] && alive "$(cat "$p")"; then
    fail "already started ($p holds a live pid); run stop.sh first"
  fi
done
rm -f "${pids[@]}"

for f in /stage/bin/agentgateway /stage/bin/workcell /stage/gen/engine.json \
  /stage/workflows/hello.yaml; do
  [ -f "$f" ] || fail "missing $f"
done
as_gw test -f /stage/gen/agentgateway/config.yaml || fail "gateway uid cannot read /stage/gen/agentgateway/config.yaml"
as_gw test -r /run/secrets/wce2e/token || fail "gateway uid cannot read /run/secrets/wce2e/token"
if [ "$MODE" = opencode ]; then
  [ -x /usr/local/bin/opencode ] || fail "missing or not executable /usr/local/bin/opencode"
fi

if [ "$ONLY" = all ]; then
  # Directories. The emptyDir mount roots are root:1001 mode 2777; open them so each owner can make
  # its subdirectory, then tighten them (root owns them, so it can chmod, though it cannot chown).
  for d in "$STATE" /var/lib/wce2e/db /var/lib/wce2e/sessions; do chmod 001777 "$d" || fail "cannot chmod $d"; done
  mkdir -p "$STATE/bin" || fail "cannot create $STATE/bin"
  mk_as "$GW_UID" "$GW_GID" 00700 "$STATE/gw"          # agentgateway's working directory
  # serve-side evidence of the checks. 0755, not 0700: the harness uid reads the captured srt settings
  # there (checks 2 and 3), and nothing in it is secret. The harness cannot write to it.
  mk_as "$SV_UID" "$SV_GID" 00755 "$STATE/serve"
  # agentgateway's log directory: owner 1001, group 1003 (see LOG_GID), no access for anyone else.
  mk_as "$GW_UID" "$LOG_GID" 00750 "$STATE/logs"
  mk_as "$SV_UID" "$SV_GID" 00700 "$DB_DIR"            # event log database: the serve uid alone
  mk_as "$SV_UID" "$SV_GID" 00711 "$SESS_ROOT"         # sessions_root: x for the harness uid only
  for d in "$STATE" /var/lib/wce2e/db /var/lib/wce2e/sessions; do chmod 00755 "$d" || fail "cannot chmod $d"; done
  # The scratch dirs of the checks and the work dir stay open to every uid, sticky.
  chmod 001777 /var/lib/wce2e/probe /work || fail "cannot chmod /var/lib/wce2e/probe or /work"

  cp /stage/bin/agentgateway /stage/bin/workcell "$STATE/bin/" || fail "cannot copy binaries"
  chmod 755 "$STATE/bin/agentgateway" "$STATE/bin/workcell"

  # A fresh random session key, only in this one process's environment: not exported, not written.
  KEY=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')
  [ "${#KEY}" -eq 64 ] || fail "could not generate a session key"
  # `exec` makes the background subshell become the process, so $! is its real pid and no wrapper
  # shell is left holding the caller's stdout open. The chain of execs ends in agentgateway with the
  # same pid. The inner sh enters the gateway's own directory (root cannot) and execs.
  # The log is created by the gateway uid itself (group $LOG_GID, 0640) before the exec.
  (SESSION_KEY=$KEY exec setsid nohup setpriv --reuid "$GW_UID" --regid "$GW_GID" --groups "$LOG_GID" \
    --inh-caps=-all -- sh -c 'l=$1; shift; cd "$1" && shift \
      && (umask 077; : > "$l") && chgrp '"$LOG_GID"' "$l" && chmod 0640 "$l" && exec "$@" > "$l" 2>&1' \
    sh "$AG_LOG" "$STATE/gw" \
    "$STATE/bin/agentgateway" -f /stage/gen/agentgateway/config.yaml < /dev/null) &
  echo $! > "$AG_PID"
  unset KEY

  ready=
  for _ in $(seq 1 30); do
    if curl -fsS -m 2 -o /dev/null http://127.0.0.1:15021/healthz/ready 2>/dev/null; then
      ready=1; break
    fi
    alive "$(cat "$AG_PID")" || fail "agentgateway exited" "$AG_LOG" "$GW_UID" "$GW_GID" "$LOG_GID"
    sleep 1
  done
  [ -n "$ready" ] || fail "agentgateway not ready on 127.0.0.1:15021 after 30 s" "$AG_LOG" "$GW_UID" "$GW_GID" "$LOG_GID"
fi

if [ "$MODE" = opencode ]; then
  # The engine launches /usr/local/bin/opencode (harnesses.opencode.command in the config).
  # These two names are passed through to it (harnesses.opencode.env); no update or model-list
  # fetch.
  export OPENCODE_DISABLE_AUTOUPDATE=1 OPENCODE_DISABLE_MODELS_FETCH=1
else
  CLAUDE_CODE_EXECUTABLE=$(command -v claude) || fail "claude not found on PATH"
  export CLAUDE_CODE_EXECUTABLE
fi
# serve: uid 1002, group 1002 plus 1000 (the harness group), SETUID and SETGID kept as inheritable
# and ambient. Its PATH needs setpriv, kill, find and srt.
(cd /work && exec setsid nohup setpriv --reuid "$SV_UID" --regid "$SV_GID" --groups "$H_GID" \
  --inh-caps +setuid,+setgid --ambient-caps +setuid,+setgid -- \
  sh -c 'l=$1; shift; (umask 077; : > "$l") && exec "$@" > "$l" 2>&1' sh "$WC_LOG" \
  "$STATE/bin/workcell" serve --config /stage/gen/engine.json \
  --workflows /stage/workflows --db "$DB" --listen 127.0.0.1:8080 \
  < /dev/null) &
echo $! > "$WC_PID"

ready=
for _ in $(seq 1 30); do
  if curl -fsS -m 2 -o /dev/null http://127.0.0.1:8080/v1/runs 2>/dev/null; then
    ready=1; break
  fi
  alive "$(cat "$WC_PID")" || fail "workcell serve exited" "$WC_LOG" "$SV_UID" "$SV_GID"
  sleep 1
done
[ -n "$ready" ] || fail "workcell serve did not answer GET /v1/runs after 30 s" "$WC_LOG" "$SV_UID" "$SV_GID"

echo "agentgateway pid $(cat "$AG_PID") (uid $GW_UID), workcell serve pid $(cat "$WC_PID") (uid $SV_UID)"
echo "workcell: http://127.0.0.1:8080  logs: $AG_LOG $WC_LOG"
