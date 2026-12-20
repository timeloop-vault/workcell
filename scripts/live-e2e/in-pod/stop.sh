#!/bin/bash
# In the pod (as root): stop the two processes start.sh started, by the pids in its pid files, and
# no other. Root cannot signal another uid, so each `kill` goes through a setpriv drop to the
# uid of that process (ADR-0022).
STATE=/var/lib/wce2e/state
# `stop.sh serve` stops only `workcell serve` (check 7); no argument stops both.
case "${1:-all}" in
  all) names="workcell agentgateway" ;;
  serve) names=workcell ;;
  *) echo "usage: stop.sh [serve]" >&2; exit 2 ;;
esac
for name in $names; do
  case "$name" in
    workcell) uid=1002 ;;
    agentgateway) uid=1001 ;;
  esac
  f=$STATE/$name.pid
  [ -f "$f" ] || { echo "$name: no pid file"; continue; }
  pid=$(cat "$f")
  # An empty or non-numeric pid file means nothing was started: never look at /proc/ itself.
  case "$pid" in
    ""|*[!0-9]*) echo "$name: pid file holds no pid ('$pid'); removing it"; rm -f "$f"; continue ;;
  esac
  # Only the pid file's own uid is trusted to be signalled: the pid must belong to that uid.
  if [ -d "/proc/$pid" ]; then
    owner=$(stat -c %u "/proc/$pid" 2>/dev/null)
    if [ "$owner" != "$uid" ]; then echo "$name: pid $pid belongs to uid ${owner:-?}, not $uid; not touching it" >&2; continue; fi
    setpriv --reuid "$uid" --regid "$uid" --clear-groups --inh-caps=-all -- kill "$pid"
    for _ in $(seq 1 10); do [ -d "/proc/$pid" ] || break; sleep 1; done
    if [ -d "/proc/$pid" ]; then echo "$name: pid $pid still running" >&2; continue; fi
    echo "$name: stopped pid $pid"
  else
    echo "$name: pid $pid not running"
  fi
  rm -f "$f"
done
