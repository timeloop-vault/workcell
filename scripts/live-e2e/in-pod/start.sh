#!/bin/bash
# In the pod (as root, with only SETUID and SETGID): start `workcell serve` under its own uid
# (ADR-0022). Layout: see scripts/live-e2e/pod.yaml. `workcell serve` itself starts and supervises
# agentgateway (model_proxy.gateway.launch in the config): it makes the SESSION_KEY, drops to the
# gateway uid, waits for readiness, and only then listens. This script no longer starts it.
#   gateway 1001:1001  agentgateway, a child of serve; no capability
#   serve   1002:1002  `workcell serve`, supplementary group 1000, keeps SETUID and SETGID so the
#                      engine can start each harness as 1000 and the gateway as 1001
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
WC_LOG=$STATE/serve/workcell.log
WC_PID=$STATE/workcell.pid
# The API bearer token and the curl header file that carries it: both 0600, the serve uid alone.
API_TOKEN=$STATE/serve/api-token
API_HEADER=$STATE/serve/api-auth.header
# WCE2E_MODE (claude by default, or opencode) comes from run.sh on the call line.
MODE=${WCE2E_MODE:-claude}
case "$MODE" in claude|opencode) ;; *) echo "start.sh: bad WCE2E_MODE '$MODE'" >&2; exit 1 ;; esac

# fail <message> [<log> <uid> <gid> [<groups>]]: the log is not readable by root (no capability
# over another uid), so the tail is read through a drop to the uid that owns it.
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

# Run a command as one of the uids. No capability stays.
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
# serve's log is 1002:1002 mode 0600 and holds agentgateway's output too (each line prefixed
# "agentgateway: "): nobody but uid 1002 reads it.

# `start.sh restart` starts `workcell serve` again after stop.sh (check 7 stops it on purpose).
# Serve owns the gateway, so this restarts both, and the gateway gets a fresh SESSION_KEY. The
# directories and the binary copy stay as they are.
ONLY=${1:-all}
case "$ONLY" in all|restart) ;; *) fail "usage: start.sh [restart]" ;; esac
if [ -f "$WC_PID" ] && alive "$(cat "$WC_PID")"; then
  fail "already started ($WC_PID holds a live pid); run stop.sh first"
fi
rm -f "$WC_PID"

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
  # serve-side evidence of the checks. 0755, not 0700: the harness uid reads the captured srt settings
  # there (checks 2 and 3). The secrets in it (serve's log, the API token) are 0600. The harness
  # cannot write to it.
  mk_as "$SV_UID" "$SV_GID" 00755 "$STATE/serve"
  mk_as "$SV_UID" "$SV_GID" 00700 "$DB_DIR"            # event log database: the serve uid alone
  # sessions_root: group r-x for the harness group, x for others. bubblewrap 0.12.0 needs read, not
  # just search, on every parent of a bind destination (bubblewrap issue #806), or srt cannot mount
  # the session home. So outside srt uid 1000 can list run ids; inside srt the root is in deny_read
  # (config/), which hides the listing and every other run.
  mk_as "$SV_UID" "$H_GID" 00751 "$SESS_ROOT"
  for d in "$STATE" /var/lib/wce2e/db /var/lib/wce2e/sessions; do chmod 00755 "$d" || fail "cannot chmod $d"; done
  # The scratch dirs of the checks and the work dir stay open to every uid, sticky.
  chmod 001777 /var/lib/wce2e/probe /work || fail "cannot chmod /var/lib/wce2e/probe or /work"

  cp /stage/bin/agentgateway /stage/bin/workcell "$STATE/bin/" || fail "cannot copy binaries"
  chmod 755 "$STATE/bin/agentgateway" "$STATE/bin/workcell"
fi

# A fresh API token on every start: 64 hex characters, so the drivers' redaction filter covers it.
# The serve uid writes both files through pipes and redirections: the value is never an argument, an
# environment variable or output.
as_sv sh -c 'umask 077; rm -f -- "$1" "$2" &&
  head -c 32 /dev/urandom | od -An -v -tx1 | tr -d " \n" > "$1" && [ "$(wc -c < "$1")" -eq 64 ] &&
  echo >> "$1" && { printf "Authorization: Bearer " && cat -- "$1"; } > "$2"' sh "$API_TOKEN" "$API_HEADER" \
  || fail "cannot create the API token files in $STATE/serve as uid $SV_UID"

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
# and ambient. Its PATH needs setpriv (for the harnesses and the gateway), kill, find and srt. It
# starts agentgateway before it listens, so the readiness wait below allows for the gateway's own
# (up to 30 s). The SESSION_KEY never passes through here: serve makes it for the gateway alone.
(cd /work && exec setsid nohup setpriv --reuid "$SV_UID" --regid "$SV_GID" --groups "$H_GID" \
  --inh-caps +setuid,+setgid --ambient-caps +setuid,+setgid -- \
  sh -c 'l=$1; shift; (umask 077; : > "$l") && exec "$@" > "$l" 2>&1' sh "$WC_LOG" \
  "$STATE/bin/workcell" serve --config /stage/gen/engine.json \
  --workflows /stage/workflows --db "$DB" --listen 127.0.0.1:8080 \
  --auth-token-file "$API_TOKEN" \
  < /dev/null) &
echo $! > "$WC_PID"

ready=
for _ in $(seq 1 70); do
  if bash "$(dirname "$0")/apicurl.sh" -fsS -m 2 -o /dev/null http://127.0.0.1:8080/v1/runs 2>/dev/null; then
    ready=1; break
  fi
  alive "$(cat "$WC_PID")" || fail "workcell serve exited" "$WC_LOG" "$SV_UID" "$SV_GID"
  sleep 1
done
[ -n "$ready" ] || fail "workcell serve did not answer GET /v1/runs after 70 s (it starts agentgateway first, 30 s at most)" "$WC_LOG" "$SV_UID" "$SV_GID"

# shellcheck source=gwpid.sh
. "$(dirname "$0")/gwpid.sh"
gwp=$(gw_pid) || fail "serve answers, but it has no agentgateway child (uid $GW_UID)" "$WC_LOG" "$SV_UID" "$SV_GID"
echo "workcell serve pid $(cat "$WC_PID") (uid $SV_UID), its agentgateway child pid $gwp (uid $GW_UID)"
echo "workcell: http://127.0.0.1:8080  log (serve and agentgateway): $WC_LOG"
