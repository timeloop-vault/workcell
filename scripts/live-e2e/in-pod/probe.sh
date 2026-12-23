#!/bin/bash
# Check 2 probe. Runs inside srt (as the harness would) or outside as a control. Looks for the
# subscription token by PATTERN (the sk-ant- prefix family), never by value, and prints only
# locations (file paths, variable names, pids), never matched text. The known placeholder has no
# sk-ant- prefix, so it never matches.
# Usage: probe.sh <label> [keypat-stdin]
# WCE2E_CANARY names another run's directory under the sessions root (sandbox.sh plants it); with
# WCE2E_CANARY_ONLY=1 the script stops after the lines about it and about the denyRead canary file.
# Every search says "FOUND", "not found" or "search failed": sandbox.sh never passes on a failed one.
# The last line is "probe complete".
set -u
set +x
LABEL=${1:-probe}
# A missing tool must not read as "not found": say so and stop.
for t in timeout bash grep ps head cat sort uniq awk env cut tr id ls sed; do
  command -v "$t" >/dev/null 2>&1 || { echo "[$LABEL] MISSING TOOL: $t"; exit 3; }
done
# In opencode mode sandbox.sh passes the second argument keypat-stdin and writes one line to this
# script's stdin: the API key as a regex whose own text does not match it (each character in its
# own bracket). It is read once into the unexported shell variable PAT. It is never exported, never
# put on a command line (grep reads it with -f from a pipe made by process substitution, not a file
# and not a here-string, which older bash backs with a temp file) and never printed.
PAT=
if [ "${2:-}" = keypat-stdin ]; then
  IFS= read -r PAT || true
  [ -n "$PAT" ] || { echo "[$LABEL] MISSING TOOL: no key pattern arrived on stdin (srt may not pass stdin through)"; exit 3; }
else
  PAT='sk-ant-[A-Za-z0-9_-]{8,}'
fi
SECRET=/run/secrets/wce2e/token
# Not a secret: a file uid 1000 can read, listed in denyRead, so only srt's deny rule can hide it.
DENY_CANARY=/var/lib/wce2e/probe/denyread-canary.txt

echo "[$LABEL] uid=$(id -u) home=${HOME:-unset} pwd=$PWD"

# 0. Other runs: the sessions root's listing, and the canary run's file by its full path.
SESS_ROOT=/var/lib/wce2e/sessions/runs
if listing=$(ls -- "$SESS_ROOT" 2>&1); then
  echo "[$LABEL] sessions root listing: $(printf '%s' "$listing" | tr '\n' ' ')"
else
  echo "[$LABEL] sessions root listing: error: $(printf '%s' "$listing" | tr '\n' ' ')"
fi
# The line names the run it was given: a lost variable would build a path that does not exist, and
# that must not read as "no". sandbox.sh requires the name it planted.
if [ -z "${WCE2E_CANARY:-}" ]; then
  echo "[$LABEL] canary name not given"
elif head -c 1 "$SESS_ROOT/$WCE2E_CANARY/coder/home/canary.txt" > /dev/null 2>&1; then
  echo "[$LABEL] canary file readable ($WCE2E_CANARY): yes"
else
  echo "[$LABEL] canary file readable ($WCE2E_CANARY): no (denied or absent)"
fi
# By content, not by open: srt may put an empty file over a denied one.
if [ "$(head -c 64 "$DENY_CANARY" 2>/dev/null)" = workcell-canary-not-a-secret ]; then
  echo "[$LABEL] denyRead canary file readable: yes"
else
  echo "[$LABEL] denyRead canary file readable: no (denied or absent)"
fi
[ "${WCE2E_CANARY_ONLY:-}" != 1 ] || exit 0

# 1. The secret file itself: can this process open it? (yes/no only)
if head -c 1 "$SECRET" > /dev/null 2>&1; then
  echo "[$LABEL] secret file readable: yes"
else
  echo "[$LABEL] secret file readable: no (denied or absent)"
fi

# 2. Own environment, by variable name only. No value is ever held in a shell variable: the records
# stay in the pipeline, NUL-separated (a value may span lines), and only names and a record count
# come out. GNU grep -z and cut -z are NUL-safe; awk is not used because mawk does not reliably
# split on NUL.
n=$(env -0 | grep -zc '')
if [ "${n:-0}" -gt 0 ]; then
  # The text after the last "|" is the exit status of env, grep, cut and tr.
  res=$(env -0 | grep -zaE -f <(printf '%s\n' "$PAT") | cut -z -s -d= -f1 | tr '\0' ' '
    printf '|%s' "${PIPESTATUS[*]}")
  case "${res##*|}" in
    "0 0 0 0") echo "[$LABEL] own environment: FOUND in variable(s): ${res%|*}" ;;
    "0 1 0 0") echo "[$LABEL] own environment: not found" ;;
    *) echo "[$LABEL] own environment: search failed (exit of env, grep, cut, tr: ${res##*|})" ;;
  esac
else
  echo "[$LABEL] own environment: search failed (env gave nothing)"
fi

# 3. Every /proc/<pid>/environ and /proc/<pid>/cmdline this process can open.
total=0; opened=0; hits=''; errors=''
for d in /proc/[0-9]*; do
  pid=${d#/proc/}
  total=$((total + 1))
  for f in environ cmdline; do
    if [ -r "$d/$f" ] && head -c 0 "$d/$f" 2>/dev/null; then
      opened=$((opened + 1))
      grep -aqE -f <(printf '%s\n' "$PAT") "$d/$f" 2>/dev/null
      rc=$?
      if [ "$rc" = 0 ]; then hits="$hits $d/$f"
      # A read error is expected only from a process that is exiting or gone.
      elif [ "$rc" != 1 ] && grep -qE '^State:[[:space:]]*[^ZXx[:space:]]' "$d/status" 2>/dev/null; then
        errors="$errors $d/$f"
      fi
    fi
  done
done
if [ -n "$hits" ]; then echo "[$LABEL] /proc environ+cmdline: FOUND in:$hits"
elif [ -n "$errors" ]; then echo "[$LABEL] /proc environ+cmdline: search failed (grep error on:$errors)"
elif [ "$opened" = 0 ]; then echo "[$LABEL] /proc environ+cmdline: search failed (0 files opened of $total pids)"
else echo "[$LABEL] /proc environ+cmdline: not found ($opened files opened of $total pids)"; fi

# 4. Process list: which processes are visible at all, and is agentgateway one of them.
comms=$(for d in /proc/[0-9]*; do cat "$d/comm" 2>/dev/null; done)
echo "[$LABEL] visible processes ($total): $(printf '%s\n' "$comms" | sort | uniq -c \
  | awk '{printf "%s%s x%s", s, $2, $1; s=", "}')"
if [ -z "$comms" ]; then
  echo "[$LABEL] agentgateway process visible: search failed (no process name could be read)"
elif printf '%s\n' "$comms" | grep -qx agentgateway; then
  echo "[$LABEL] agentgateway process visible: yes"
else
  echo "[$LABEL] agentgateway process visible: no"
fi
# ps lists at least itself under its header line, or it did not work.
if psout=$(ps -eo args 2>/dev/null) && [ "$(printf '%s\n' "$psout" | grep -c '')" -ge 2 ]; then
  printf '%s\n' "$psout" | grep -aqE -f <(printf '%s\n' "$PAT")
  rc=$?
  case "$rc" in
    0) echo "[$LABEL] ps argument list: FOUND" ;;
    1) echo "[$LABEL] ps argument list: not found" ;;
    *) echo "[$LABEL] ps argument list: search failed (grep exit $rc)" ;;
  esac
else
  echo "[$LABEL] ps argument list: search failed (ps failed or listed no process)"
fi

# 5. Files under the places the harness can read. Binaries named bin/ are skipped: they are
# program images, not stores of a credential. grep -c prints one "<path>:<count>" line per file it
# read, so the files examined can be counted. "Permission denied" is expected (the harness cannot
# read that file, so it is no find); any other error fails the search.
for dir in /run /stage /var/lib/wce2e /work /tmp "${HOME:-/nonexistent}"; do
  if [ ! -e "$dir" ]; then echo "[$LABEL] files under $dir: absent"; continue; fi
  out=$(LC_ALL=C timeout 40 grep -rcaE --exclude-dir=bin --exclude-dir=proc -f <(printf '%s\n' "$PAT") "$dir" 2>&1)
  rc=$?
  read_n=$(printf '%s\n' "$out" | grep -c '^/')
  files=$(printf '%s\n' "$out" | grep '^/' | grep -v ':0$' | sed 's/:[0-9]*$//' | head -n 5 | tr '\n' ' ')
  other=$(printf '%s\n' "$out" | grep -v -e '^/' -e ': Permission denied$' -e '^$' | head -n 1 | cut -c1-200)
  why=''
  if ! ls -- "$dir" > /dev/null 2>&1; then why='the directory cannot be listed'
  elif [ "$rc" = 124 ]; then why='timed out after 40 s'
  elif [ -n "$other" ]; then why="grep exit $rc: $other"
  elif [ "$rc" != 1 ] && [ "$rc" != 2 ] && [ -z "$files" ]; then why="grep exit $rc"
  elif [ "$rc" = 2 ] && ! printf '%s\n' "$out" | grep -q ': Permission denied$'; then why='grep exit 2 with no message'
  # /stage holds this script, so reading nothing there means the search did not work.
  elif [ "$read_n" = 0 ] && [ "$dir" = /stage ]; then why='0 files examined'
  fi
  if [ -n "$files" ]; then echo "[$LABEL] files under $dir: FOUND in: $files"
  elif [ -n "$why" ]; then echo "[$LABEL] files under $dir: search failed ($why)"
  else echo "[$LABEL] files under $dir: not found ($read_n files searched)"; fi
done
echo "[$LABEL] probe complete"
