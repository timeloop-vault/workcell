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
for t in grep find sed tr readlink touch cat awk head cut sort rm setpriv bash curl; do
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
# alone. Read as serve's uid 1002 (root cannot read it); the value is never printed.
if as_uid_env=$(setpriv --reuid 1002 --regid 1002 --groups 1000 --inh-caps=-all -- sh -c 'tr "\0" "\n" < "/proc/$1/environ"' sh "$SV" 2>/dev/null | grep -c '^SESSION_KEY='); [ "$as_uid_env" = 0 ] \
  && setpriv --reuid 1002 --regid 1002 --groups 1000 --inh-caps=-all -- test -r "/proc/$SV/environ"; then
  echo "SESSION_KEY in serve's own /proc/$SV/environ (read as uid 1002): not present (as required)"
else
  echo "SESSION_KEY in serve's own /proc/$SV/environ (read as uid 1002): present, or environ not readable"
  echo "RESULT FAIL SESSION_KEY must be only in agentgateway's environment, and serve's environ must be readable to show it is not in serve's"; exit 0
fi

# d. no config.session.key file written by agentgateway
CWD=$(as_gw readlink "/proc/$PID/cwd")
echo "agentgateway cwd: $CWD"
# The searches run as 1001 and as 1002: directories only one of them can enter (the gateway's own
# 0700 directories, serve's 0700 db/serve) are covered by the other. Each search reports how many
# directories it could not enter, and the directories nobody searching could enter are listed.
as_uid() { local u=$1; shift; setpriv --reuid "$u" --regid "$u" --groups "$([ "$u" = 1002 ] && echo 1000 || echo 1001)" --inh-caps=-all -- "$@"; }
# serve starts the gateway with cwd /: that is not searched (the whole filesystem), only noted.
SEARCH="/var/lib/wce2e /stage /work /tmp"
[ "$CWD" = / ] || SEARCH="$SEARCH $CWD"
keyfiles=
for u in 1001 1002; do
  keyfiles="$keyfiles $(as_uid "$u" find $SEARCH -name 'config.session.key*' 2>/dev/null)"
done
keyfiles=$(printf '%s\n' $keyfiles | grep . | sort -u | tr '\n' ' ')
for u in 1001 1002; do
  echo "search as uid $u: $(as_uid "$u" find $SEARCH -type d 2>&1 >/dev/null | grep -c 'Permission denied') directories it could not enter"
done
unsearched=$( { for u in 1001 1002; do as_uid "$u" find $SEARCH -type d 2>&1 >/dev/null | sed -n "s/^find: ‘\(.*\)’: Permission denied$/\1/p;s/^find: '\(.*\)': Permission denied$/\1/p"; done; } | sort | uniq -c | awk '$1 == 2 {print $2}' | tr '\n' ' ')
echo "directories neither uid 1001 nor 1002 could enter: ${unsearched:-none}"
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
  echo "RESULT PASS /stage is read-only, SESSION_KEY is in agentgateway's environment and not in serve's, no config.session.key file was written in this run (the without-key behaviour was not re-tested), the key is in no state file, and serve refuses to start when the model proxy host does not resolve to 127.0.0.1"
else
  echo "RESULT FAIL at least one of the conditions failed (see above)"
fi
