#!/bin/bash
# In the pod: stop the two processes start.sh started, by the pids in its pid files, and no other.
STATE=/var/lib/wce2e/state
for name in workcell agentgateway; do
  f=$STATE/$name.pid
  [ -f "$f" ] || { echo "$name: no pid file"; continue; }
  pid=$(cat "$f")
  if kill -0 "$pid" 2>/dev/null; then
    kill "$pid"
    for _ in $(seq 1 10); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
    if kill -0 "$pid" 2>/dev/null; then echo "$name: pid $pid still running" >&2; continue; fi
    echo "$name: stopped pid $pid"
  else
    echo "$name: pid $pid not running"
  fi
  rm -f "$f"
done
