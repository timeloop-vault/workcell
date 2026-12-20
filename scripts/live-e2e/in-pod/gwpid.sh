#!/bin/bash
# Sourced by stop.sh and the checks (c6, c7). `workcell serve` starts agentgateway itself, so no
# script knows its pid from having launched it. gw_pid finds it as the confirmed child of serve:
#   1. serve's pid is in $STATE/workcell.pid (start.sh wrote it) and /proc/<pid>/comm is workcell;
#   2. a direct child of that pid (scan of /proc/<pid>/stat, field 4, parent pid) has comm
#      agentgateway and owner uid 1001.
# It prints the pid and returns 0, or prints nothing and returns 1. It never looks anything up by
# name alone. Reads only world-readable /proc files, so root can run it.
GW_STATE=${STATE:-/var/lib/wce2e/state}
GW_PIDFILE_UID=1001

serve_pid() {
  local p
  p=$(cat "$GW_STATE/workcell.pid" 2>/dev/null || true)
  case "$p" in ""|*[!0-9]*) return 1 ;; esac
  [ -d "/proc/$p" ] || return 1
  [ "$(cat "/proc/$p/comm" 2>/dev/null)" = workcell ] || return 1
  echo "$p"
}

gw_pid() {
  local sv d stat rest ppid comm
  sv=$(serve_pid) || return 1
  for d in /proc/[0-9]*; do
    stat=$(cat "$d/stat" 2>/dev/null) || continue
    rest=${stat##*) }            # after the comm field: "<state> <ppid> ..."
    ppid=${rest#* }; ppid=${ppid%% *}
    [ "$ppid" = "$sv" ] || continue
    comm=$(cat "$d/comm" 2>/dev/null) || continue
    [ "$comm" = agentgateway ] || continue
    [ "$(stat -c %u "$d" 2>/dev/null)" = "$GW_PIDFILE_UID" ] || continue
    echo "${d#/proc/}"
    return 0
  done
  return 1
}
