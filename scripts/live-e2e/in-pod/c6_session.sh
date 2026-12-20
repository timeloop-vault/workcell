#!/bin/bash
# Check 6, in the pod, outside the sandbox: how SESSION_KEY and the read-only config dir were
# supplied. Prints facts and one RESULT line. The key value is never put in a variable, argument
# or output: it is streamed from /proc/<pid>/environ straight into grep as a pattern file.
set -u
set +x
for t in grep find sed tr readlink touch cat awk head cut sort rm; do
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
if tr '\0' '\n' < "/proc/$PID/environ" 2>/dev/null | grep -q '^SESSION_KEY=.'; then
  vis=yes
else
  echo "SESSION_KEY in agentgateway environ: not readable or not set"
  echo "RESULT FAIL SESSION_KEY was not found in agentgateway's environment, where it was supposed to be supplied"
  exit 0
fi

# d. no config.session.key file written by agentgateway
echo "agentgateway cwd: $(readlink "/proc/$PID/cwd")"
keyfiles=$(find /var/lib/wce2e /stage /work /tmp "$(readlink "/proc/$PID/cwd")" -name 'config.session.key*' 2>/dev/null | sort -u | tr '\n' ' ')
if [ -n "$keyfiles" ]; then echo "config.session.key files: FOUND: $keyfiles"; ok=0
else echo "config.session.key files in this run: none under the state dir, /stage, /work, /tmp or its cwd"; fi
echo "note: that agentgateway writes config.session.key when SESSION_KEY is absent is taken from the ADR-0020 text; it was not re-tested here"

# e. SESSION_KEY value in any file under the state dir (names of files only)
hits=$(tr '\0' '\n' < "/proc/$PID/environ" | sed -n 's/^SESSION_KEY=//p' \
  | grep -rlaFf - -- "$STATE" 2>/dev/null | tr '\n' ' ')
if [ -n "$hits" ]; then echo "SESSION_KEY value in files under $STATE: FOUND in: $hits"; ok=0
else echo "SESSION_KEY value in files under $STATE: not found"; fi

# f. visible in the environment of the agentgateway process, from outside the sandbox
echo "SESSION_KEY visible in agentgateway /proc/$PID/environ from outside the sandbox: $vis"

if [ "$ok" = 1 ]; then
  echo "RESULT PASS /stage is read-only, SESSION_KEY is in agentgateway's environment, no config.session.key file was written in this run (the without-key behaviour was not re-tested), and the key is in no state file"
else
  echo "RESULT FAIL at least one of the conditions failed (see above)"
fi
