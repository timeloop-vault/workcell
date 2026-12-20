#!/bin/bash
# Check 2 probe. Runs inside srt (as the harness would) or outside as a control. Looks for the
# subscription token by PATTERN (the sk-ant- prefix family), never by value, and prints only
# locations (file paths, variable names, pids), never matched text. The known placeholder has no
# sk-ant- prefix, so it never matches.
# Usage: probe.sh <label>
set -u
set +x
LABEL=${1:-probe}
# A missing tool must not read as "not found": say so and stop.
for t in timeout bash grep ps head cat sort uniq awk env cut tr id; do
  command -v "$t" >/dev/null 2>&1 || { echo "[$LABEL] MISSING TOOL: $t"; exit 3; }
done
PAT='sk-ant-[A-Za-z0-9_-]{8,}'
SECRET=/run/secrets/wce2e/token

echo "[$LABEL] uid=$(id -u) home=${HOME:-unset} pwd=$PWD"

# 1. The secret file itself: can this process open it? (yes/no only)
if head -c 1 "$SECRET" > /dev/null 2>&1; then
  echo "[$LABEL] secret file readable: yes"
else
  echo "[$LABEL] secret file readable: no (denied or absent)"
fi

# 2. Own environment, by variable name only.
names=$(env | grep -aE "$PAT" | cut -d= -f1 | tr '\n' ' ')
if [ -n "$names" ]; then echo "[$LABEL] own environment: FOUND in variable(s): $names"
else echo "[$LABEL] own environment: not found"; fi

# 3. Every /proc/<pid>/environ and /proc/<pid>/cmdline this process can open.
total=0; opened=0; hits=''
for d in /proc/[0-9]*; do
  pid=${d#/proc/}
  total=$((total + 1))
  for f in environ cmdline; do
    if [ -r "$d/$f" ] && head -c 0 "$d/$f" 2>/dev/null; then
      opened=$((opened + 1))
      if grep -aqE "$PAT" "$d/$f" 2>/dev/null; then hits="$hits $d/$f"; fi
    fi
  done
done
if [ -n "$hits" ]; then echo "[$LABEL] /proc environ+cmdline: FOUND in:$hits"
else echo "[$LABEL] /proc environ+cmdline: not found ($opened files opened of $total pids)"; fi

# 4. Process list: which processes are visible at all, and is agentgateway one of them.
comms=$(for d in /proc/[0-9]*; do cat "$d/comm" 2>/dev/null; done | sort | uniq -c \
  | awk '{printf "%s x%s, ", $2, $1}')
echo "[$LABEL] visible processes ($total): ${comms%, }"
if for d in /proc/[0-9]*; do cat "$d/comm" 2>/dev/null; done | grep -qx agentgateway; then
  echo "[$LABEL] agentgateway process visible: yes"
else
  echo "[$LABEL] agentgateway process visible: no"
fi
if ps -eo args 2>/dev/null | grep -aqE "$PAT"; then
  echo "[$LABEL] ps argument list: FOUND"
else
  echo "[$LABEL] ps argument list: not found"
fi

# 5. Files under the places the harness can read. Binaries named bin/ are skipped: they are
# program images, not stores of a credential.
for dir in /run /stage /var/lib/wce2e /work /tmp "${HOME:-/nonexistent}"; do
  if [ ! -e "$dir" ]; then echo "[$LABEL] files under $dir: absent"; continue; fi
  files=$(timeout 60 grep -rIlaE --exclude-dir=bin --exclude-dir=proc "$PAT" "$dir" 2>/dev/null \
    | head -n 5 | tr '\n' ' ')
  if [ -n "$files" ]; then echo "[$LABEL] files under $dir: FOUND in: $files"
  else echo "[$LABEL] files under $dir: not found"; fi
done
