#!/bin/bash
# Check 6, in the pod, outside the sandbox: how SESSION_KEY and the read-only config dir were
# supplied. Prints facts and one RESULT line. The key value is never put in a variable, argument
# or output: it is streamed from /proc/<pid>/environ straight into grep as a pattern file.
# ADR-0022: this runs as root (kubectl exec), which cannot read agentgateway's /proc/<pid>/environ
# or cwd (another uid, no capability). Those reads go through a setpriv drop to the gateway uid
# 1001, which owns the process. The key value still never lands in a variable, argument or output.
# `workcell serve` starts agentgateway and makes the key itself: the gateway pid is the confirmed
# child of serve (gwpid.sh), and the key must be in the gateway's environment and NOT in serve's.
set -u
set +x
as_gw() { setpriv --reuid 1001 --regid 1001 --clear-groups --inh-caps=-all -- "$@"; }
for t in grep find sed tr readlink touch cat awk head cut sort rm setpriv bash curl sleep; do
  command -v "$t" >/dev/null 2>&1 || { echo "RESULT FAIL the tool '$t' is missing, the check cannot run"; exit 0; }
done
STATE=/var/lib/wce2e/state
. "$(dirname "$0")/gwpid.sh"
SV=$(serve_pid 2>/dev/null || true)
PID=$(gw_pid 2>/dev/null || true)
ok=1

# a. /stage read-only
if grep -E ' /stage ' /proc/mounts | head -n 1 | grep -qE ' (ro|ro,[^ ]*) '; then
  echo "/stage mount flags: read-only ($(grep -E ' /stage ' /proc/mounts | head -n 1 | awk '{print $4}' | cut -d, -f1-3))"
else echo "/stage mount flags: NOT read-only"; ok=0; fi
if touch /stage/.wce2e-write-test 2>/dev/null; then
  rm -f /stage/.wce2e-write-test; echo "write attempt to /stage: SUCCEEDED"; ok=0
else echo "write attempt to /stage: failed (as required)"; fi

# b. the child of serve must really be agentgateway (gw_pid checks comm, uid 1001 and the parent)
if [ -z "$SV" ]; then
  echo "workcell serve pid not found"; echo "RESULT FAIL workcell serve is not running"; exit 0
fi
if [ -z "$PID" ] || [ ! -d "/proc/$PID" ]; then
  echo "serve pid $SV has no agentgateway child"; echo "RESULT FAIL agentgateway is not running as a child of serve"; exit 0
fi
COMM=$(cat "/proc/$PID/comm" 2>/dev/null || true)
if [ "$COMM" != agentgateway ]; then
  echo "pid $PID is '${COMM:-unreadable}', not agentgateway"
  echo "RESULT FAIL the recorded pid $PID is not the agentgateway process"; exit 0
fi
echo "pid $PID is agentgateway (comm), uid $(stat -c %u "/proc/$PID"), child of serve pid $SV"

# c. SESSION_KEY must be in agentgateway's environment, as serve supplies it. If it cannot be
# read there, the check fails: a missing key must never look like a pass.
if as_gw sh -c 'tr "\0" "\n" < "/proc/$1/environ"' sh "$PID" 2>/dev/null | grep -q '^SESSION_KEY=.'; then
  vis=yes
else
  echo "SESSION_KEY in agentgateway environ: not readable or not set"
  echo "RESULT FAIL SESSION_KEY was not found in agentgateway's environment, where it was supposed to be supplied"
  exit 0
fi

# c2. SESSION_KEY must NOT be in serve's own environment: serve passes it to the gateway child
# alone. serve holds SETUID and SETGID, and /proc/<pid>/environ opens only for a reader that has
# every capability of the target: the reader takes serve's identity exactly as start.sh gives it.
AS_SERVE=(setpriv --reuid 1002 --regid 1002 --groups 1000
  --inh-caps +setuid,+setgid --ambient-caps +setuid,+setgid --)
# serve_environ_has_key <pid>: prints present, absent or unreadable (the open or read failed, or
# there was no NAME=value entry). Only counts leave the dropped pipeline, never the environment.
serve_environ_has_key() {
  "${AS_SERVE[@]}" bash -c '
    set -o pipefail
    counts=$(tr "\0" "\n" < "/proc/$1/environ" | awk "/^[A-Za-z_][A-Za-z0-9_]*=/ { n++ } /^SESSION_KEY=/ { k++ } END { print n+0, k+0 }") || { echo unreadable; exit 0; }
    read -r n k <<< "$counts"
    if [ "$n" = 0 ]; then echo unreadable; elif [ "$k" = 0 ]; then echo absent; else echo present; fi
  ' bash "$1" 2>/dev/null || echo unreadable
}
# Positive control: a helper with serve's identity and a planted key, which the reader must report.
# setpriv execs sleep, so $! is the process that has the environment. It is stopped by that pid, as
# uid 1002 (root cannot signal it).
CANARY=
stop_canary() {
  [ -n "$CANARY" ] || return 0
  as_uid 1002 sh -c 'kill "$1"' sh "$CANARY" 2>/dev/null
  wait "$CANARY" 2>/dev/null
  CANARY=
}
as_uid() { local u=$1; shift; setpriv --reuid "$u" --regid "$u" --groups "$([ "$u" = 1002 ] && echo 1000 || echo "$u")" --inh-caps=-all -- "$@"; }
trap stop_canary EXIT
SESSION_KEY=workcell-canary-not-a-secret "${AS_SERVE[@]}" sleep 30 >/dev/null 2>&1 </dev/null &
CANARY=$!
control=unreadable
for _ in {1..50}; do
  # until the exec of sleep, the pid is still root's shell or setpriv
  if [ "$(cat "/proc/$CANARY/comm" 2>/dev/null)" = sleep ]; then
    control=$(serve_environ_has_key "$CANARY")
    [ "$control" = present ] && break
  fi
  sleep 0.1
done
echo "SESSION_KEY reader control (helper pid $CANARY with a planted canary key, identity as serve): $control"
stop_canary
serve_key=$(serve_environ_has_key "$SV")
echo "SESSION_KEY in serve's own /proc/$SV/environ (read as uid 1002 with serve's capabilities): $serve_key"
if [ "$control" != present ]; then
  echo "RESULT FAIL the reader cannot detect a key in a serve-like process (control: $control), so reading serve's environ proves nothing"; exit 0
fi
case "$serve_key" in
  absent) ;;
  present) echo "RESULT FAIL SESSION_KEY is in serve's own environment, it must be only in agentgateway's"; exit 0 ;;
  *) echo "RESULT FAIL serve's environ could not be read, so it is not shown that SESSION_KEY is not in it"; exit 0 ;;
esac

# d. no config.session.key file written by agentgateway
CWD=$(as_gw readlink "/proc/$PID/cwd" 2>/dev/null)
if [ -z "$CWD" ]; then
  echo "RESULT FAIL the gateway's cwd could not be read (readlink /proc/$PID/cwd), so it cannot be searched for a key file"; exit 0
fi
echo "agentgateway cwd: $CWD"
# The searches run as 1001, 1002 and 1000: directories only one of them can enter (the gateway's own
# 0700 directories, serve's 0700 db/serve, the harness's own 0700 directories) are covered by it.
# Each search reports how many directories it could not enter. A directory that no searching uid
# reached makes the search incomplete, which is not a pass.
# serve starts the gateway with cwd /: that is not searched (the whole filesystem), only noted.
SEARCH="/var/lib/wce2e /stage /work /tmp"
[ "$CWD" = / ] || SEARCH="$SEARCH $CWD"
SEARCHERS="1001 1002 1000"
# Positive control: a planted file with a matching name, which the same find must report. The probe
# dir is in the search roots and open to the gateway uid (sticky).
CONTROL=/var/lib/wce2e/probe/config.session.key.wce2e-control
remove_control() { as_gw rm -f -- "$CONTROL" 2>/dev/null; }
trap 'stop_canary; remove_control' EXIT
remove_control
as_gw touch -- "$CONTROL" 2>/dev/null
# Every uid can list the sticky 1777 probe dir, so EACH search must report the control itself: that
# shows its setpriv and its find ran. One run per uid gives matches (lines starting with /) and
# errors. find exits 1 when some directory was unreadable; any other non-zero status is a failure.
declare -A denied failed
found=
for u in $SEARCHERS; do
  out=$(as_uid "$u" find $SEARCH -name 'config.session.key*' 2>&1)
  rc=$?
  matches=$(printf '%s\n' "$out" | grep '^/')
  found+=$matches$'\n'
  denied[$u]=$(printf '%s\n' "$out" | sed -n "s/^find: ‘\(.*\)’: Permission denied$/\1/p;s/^find: '\(.*\)': Permission denied$/\1/p")
  failed[$u]=0
  if [ "$rc" != 0 ] && [ "$rc" != 1 ]; then failed[$u]=1; why="exit $rc"
  elif ! printf '%s\n' "$matches" | grep -qFx -- "$CONTROL"; then
    failed[$u]=1; why="exit $rc, the planted control $CONTROL was not found"
  fi
  if [ "${failed[$u]}" = 1 ]; then
    echo "config.session.key search as uid $u: search failed ($why)"; ok=0
  else
    echo "search as uid $u: found the planted control; $(printf '%s\n' "$out" | grep -c 'Permission denied') directories it could not enter"
  fi
done
remove_control
keyfiles=$(printf '%s\n' "$found" | grep -vFx -- "$CONTROL" | grep . | sort -u | tr '\n' ' ')
# blocked <uid> <dir>: that uid's search failed, or was refused at <dir> or above it, so it never saw
# inside.
blocked() {
  local p
  [ "${failed[$1]}" = 0 ] || return 0
  while IFS= read -r p; do
    [ -n "$p" ] && { [ "$2" = "$p" ] || [[ "$2" == "$p"/* ]]; } && return 0
  done <<< "${denied[$1]}"
  return 1
}
unsearched=
while IFS= read -r d; do
  [ -n "$d" ] || continue
  reached=0
  for u in $SEARCHERS; do blocked "$u" "$d" || { reached=1; break; }; done
  [ "$reached" = 1 ] || unsearched="$unsearched$d "
done <<< "$(printf '%s\n' "${denied[@]}" | sort -u)"
echo "directories none of uids 1001, 1002 and 1000 could enter: ${unsearched:-none}"
if [ -n "$unsearched" ]; then echo "config.session.key search incomplete, not searched: $unsearched"; ok=0; fi
if [ -n "$keyfiles" ]; then echo "config.session.key files: FOUND: $keyfiles"; ok=0
else echo "config.session.key files in this run: none under the state dir, /stage, /work, /tmp or its cwd (/ is not searched)"; fi
echo "note: that agentgateway writes config.session.key when SESSION_KEY is absent is taken from the ADR-0020 text; it was not re-tested here"

# e. SESSION_KEY value in any file under the state dir (names of files only)
# The key goes from agentgateway's environ (readable by 1001 only) through a pipe into a grep that
# runs as 1001 and again as 1002 (which can enter db/serve); it never lands in a variable or output.
hits=
for u in 1001 1002; do
  hits="$hits $(as_gw sh -c 'tr "\0" "\n" < "/proc/$1/environ" | sed -n "s/^SESSION_KEY=//p"' sh "$PID" \
    | as_uid "$u" grep -rlaFf - -- "$STATE" 2>/dev/null)"
  # An empty key stream matches no file and would read as "not found". Checked after the search, so
  # a gateway that went away during it is caught too.
  if ! as_gw sh -c 'tr "\0" "\n" < "/proc/$1/environ"' sh "$PID" 2>/dev/null | grep -q '^SESSION_KEY=.'; then
    echo "SESSION_KEY value search as uid $u: the key could not be read from agentgateway's environ"
    echo "RESULT FAIL the state files were not searched for the key, because reading it gave nothing"; exit 0
  fi
done
hits=$(printf '%s\n' $hits | grep . | sort -u | tr '\n' ' ')
if [ -n "$hits" ]; then echo "SESSION_KEY value in files under $STATE: FOUND in: $hits"; ok=0
else echo "SESSION_KEY value in files under $STATE: not found"; fi

# f. visible in the environment of the agentgateway process, from outside the sandbox
echo "SESSION_KEY visible in agentgateway /proc/$PID/environ from outside the sandbox: $vis"

# g. serve refuses to start when the model proxy host does not resolve to 127.0.0.1. A second serve
# runs as uid 1002 on another port and database, with a copy of engine.json whose gateway.proxy_host
# is a name that cannot resolve (.invalid, RFC 6761). It must exit 1 at once, before it opens the
# database or starts anything: no new agentgateway process, nothing listening on the test port.
T=/var/lib/wce2e/probe/c6-refuse
as_uid 1002 sh -c 'mkdir -p "$1"' sh "$T" 2>/dev/null
if as_uid 1002 sh -c 'sed -E "s/(\"proxy_host\"[[:space:]]*:[[:space:]]*\")[^\"]*\"/\1nonexistent.invalid\"/" /stage/gen/engine.json > "$1/engine.json" && grep -q nonexistent.invalid "$1/engine.json"' sh "$T"; then
  n_before=$(for d in /proc/[0-9]*; do cat "$d/comm" 2>/dev/null; done | grep -cx agentgateway)
  rout=$(cd /work && as_uid 1002 timeout 30 /var/lib/wce2e/state/bin/workcell serve --config "$T/engine.json" \
    --workflows /stage/workflows --db "$T/refuse.db" --listen 127.0.0.1:18080 \
    --auth-token-file "$STATE/serve/api-token" 2>&1 </dev/null)
  rcode=$?
  n_after=$(for d in /proc/[0-9]*; do cat "$d/comm" 2>/dev/null; done | grep -cx agentgateway)
  echo "serve with proxy_host nonexistent.invalid: exit $rcode; agentgateway processes $n_before before, $n_after after; first line: $(printf '%s\n' "$rout" | head -n 1 | cut -c1-200)"
  probe=$(curl -s -o /dev/null -w '%{http_code}' --max-time 2 http://127.0.0.1:18080/v1/runs 2>/dev/null)
  if [ "$rcode" = 1 ] && [ "$n_before" = "$n_after" ] && [ "$probe" = 000 ] \
     && ! printf '%s' "$rout" | grep -q 'listening on' \
     && printf '%s' "$rout" | grep -q 'cannot resolve the model proxy host'; then
    echo "serve refused to start on an unresolvable model proxy host, and started no gateway"
  else
    echo "serve did NOT refuse as required"; ok=0
  fi
else
  echo "could not prepare the refuse test engine.json (as uid 1002): this part of the check did not run"; ok=0
fi
as_uid 1002 rm -rf "$T" 2>/dev/null || true

if [ "$ok" = 1 ]; then
  echo "RESULT PASS /stage is read-only, SESSION_KEY is in agentgateway's environment and not in serve's (the reader was shown to detect a planted key), no config.session.key file under the state dir, /stage, /work, /tmp (and the gateway's cwd when it is not /) (the without-key behaviour was not re-tested), the key is in no state file, and serve refuses to start when the model proxy host does not resolve to 127.0.0.1"
else
  echo "RESULT FAIL at least one of the conditions failed (see above)"
fi
