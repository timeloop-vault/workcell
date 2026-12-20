#!/bin/bash
# Check 6, in the pod, outside the sandbox: how SESSION_KEY and the read-only config dir were
# supplied. Prints facts and one RESULT line. The key value is never put in a variable, argument
# or output: it is streamed from /proc/<pid>/environ straight into grep as a pattern file.
# ADR-0022: this runs as root (kubectl exec), which cannot read agentgateway's /proc/<pid>/environ
# or cwd (another uid, no capability). Those reads go through a setpriv drop to the gateway uid
# 1001, which owns the process. The key value still never lands in a variable, argument or output.
set -u
set +x
as_gw() { setpriv --reuid 1001 --regid 1001 --clear-groups --inh-caps=-all -- "$@"; }
for t in grep find sed tr readlink touch cat awk head cut sort rm setpriv bash; do
  command -v "$t" >/dev/null 2>&1 || { echo "RESULT FAIL the tool '$t' is missing, the check cannot run"; exit 0; }
done
STATE=/var/lib/wce2e/state
PID=$(cat "$STATE/agentgateway.pid" 2>/dev/null || true)
ok=1

# a. /stage read-only
if grep -E ' /stage ' /proc/mounts | head -n 1 | grep -qE ' (ro|ro,[^ ]*) '; then
  echo "/stage mount flags: read-only ($(grep -E ' /stage ' /proc/mounts | head -n 1 | awk '{print $4}' | cut -d, -f1-3))"
else echo "/stage mount flags: NOT read-only"; ok=0; fi
if touch /stage/.wce2e-write-test 2>/dev/null; then
  rm -f /stage/.wce2e-write-test; echo "write attempt to /stage: SUCCEEDED"; ok=0
else echo "write attempt to /stage: failed (as required)"; fi

# b. the recorded pid must really be agentgateway
if [ -z "$PID" ] || [ ! -d "/proc/$PID" ]; then
  echo "agentgateway pid '$PID' is not running"; echo "RESULT FAIL agentgateway is not running"; exit 0
fi
COMM=$(cat "/proc/$PID/comm" 2>/dev/null || true)
if [ "$COMM" != agentgateway ]; then
  echo "pid $PID is '${COMM:-unreadable}', not agentgateway"
  echo "RESULT FAIL the recorded pid $PID is not the agentgateway process"; exit 0
fi
echo "pid $PID is agentgateway (comm)"

# c. SESSION_KEY must be in agentgateway's environment, as start.sh supplies it. If it cannot be
# read there, the check fails: a missing key must never look like a pass.
if as_gw sh -c 'tr "\0" "\n" < "/proc/$1/environ"' sh "$PID" 2>/dev/null | grep -q '^SESSION_KEY=.'; then
  vis=yes
else
  echo "SESSION_KEY in agentgateway environ: not readable or not set"
  echo "RESULT FAIL SESSION_KEY was not found in agentgateway's environment, where it was supposed to be supplied"
  exit 0
fi

# d. no config.session.key file written by agentgateway
CWD=$(as_gw readlink "/proc/$PID/cwd")
echo "agentgateway cwd: $CWD"
# The searches run as 1001 and as 1002: directories only one of them can enter (the gateway's own
# 0700 directories, serve's 0700 db/serve) are covered by the other. Each search reports how many
# directories it could not enter, and the directories nobody searching could enter are listed.
as_uid() { local u=$1; shift; setpriv --reuid "$u" --regid "$u" --groups "$([ "$u" = 1002 ] && echo 1000 || echo 1001)" --inh-caps=-all -- "$@"; }
SEARCH="/var/lib/wce2e /stage /work /tmp $CWD"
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
else echo "config.session.key files in this run: none under the state dir, /stage, /work, /tmp or its cwd"; fi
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

if [ "$ok" = 1 ]; then
  echo "RESULT PASS /stage is read-only, SESSION_KEY is in agentgateway's environment, no config.session.key file was written in this run (the without-key behaviour was not re-tested), and the key is in no state file"
else
  echo "RESULT FAIL at least one of the conditions failed (see above)"
fi
