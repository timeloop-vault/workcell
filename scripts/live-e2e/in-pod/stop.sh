#!/bin/bash
# In the pod (as root): stop `workcell serve`, the process start.sh started, by the pid in its pid
# file, and no other. `workcell serve` starts agentgateway and stops it on its way out (TERM, then
# KILL after 5 s), so there is no separate gateway stop. Before the stop, the gateway's pid is
# found as the confirmed child of serve (in-pod/gwpid.sh); after serve exits this script checks that
# pid is gone and reports it if not (exit 1). Root cannot signal another uid, so the `kill` goes
# through a setpriv drop to serve's uid (ADR-0022).
# `stop.sh` and `stop.sh serve` are the same.
STATE=/var/lib/wce2e/state
case "${1:-all}" in all|serve) ;; *) echo "usage: stop.sh [serve]" >&2; exit 2 ;; esac
# shellcheck source=gwpid.sh
. "$(dirname "$0")/gwpid.sh"
rc=0
uid=1002
f=$STATE/workcell.pid
[ -f "$f" ] || { echo "workcell: no pid file"; exit 0; }
pid=$(cat "$f")
# An empty or non-numeric pid file means nothing was started: never look at /proc/ itself.
case "$pid" in
  ""|*[!0-9]*) echo "workcell: pid file holds no pid ('$pid'); removing it"; rm -f "$f"; exit 0 ;;
esac
if [ -d "/proc/$pid" ]; then
  # Only the pid file's own uid is trusted to be signalled: the pid must belong to that uid.
  owner=$(stat -c %u "/proc/$pid" 2>/dev/null)
  if [ "$owner" != "$uid" ]; then echo "workcell: pid $pid belongs to uid ${owner:-?}, not $uid; not touching it" >&2; exit 1; fi
  gwp=$(gw_pid || true)
  echo "workcell: serve pid $pid, agentgateway child pid ${gwp:-none found}"
  if [ -z "$gwp" ]; then
    echo "workcell: serve (pid $pid) is running but has no agentgateway child: abnormal; stopping serve anyway" >&2
    rc=1
  fi
  setpriv --reuid "$uid" --regid "$uid" --clear-groups --inh-caps=-all -- kill "$pid"
  for _ in $(seq 1 20); do [ -d "/proc/$pid" ] || break; sleep 1; done
  if [ -d "/proc/$pid" ]; then echo "workcell: pid $pid still running" >&2; exit 1; fi
  echo "workcell: stopped pid $pid"
  if [ -n "$gwp" ]; then
    for _ in $(seq 1 10); do [ -d "/proc/$gwp" ] || break; sleep 1; done
    if [ -d "/proc/$gwp" ]; then
      echo "agentgateway: pid $gwp (uid 1001) still running after serve exited" >&2; rc=1
    else
      echo "agentgateway: pid $gwp gone"
    fi
  fi
else
  echo "workcell: pid $pid not running"
fi
rm -f "$f"
exit $rc
