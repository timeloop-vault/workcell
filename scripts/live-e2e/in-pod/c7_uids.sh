#!/bin/bash
# Check 7, in the pod: the uid split of ADR-0022 (gateway 1001, serve 1002, harness 1000). Runs as
# root (kubectl exec), which has no capability to read across uids; every probe drops to the uid it
# tests with setpriv. Prints one line per item and one RESULT line. Never prints a token: readability
# is tested with `head -c1 ... >/dev/null` and only yes or no is reported.
#   A  controls: the owning uid can do what B says uid 1000 cannot (read, list, write)
#   B  uid 1000 outside srt: token, gateway config and directory, gateway environ, serve's log (and agentgateway's output),
#      database and its directory, state/serve write; uids 1000 and 1001: serve's API token file and
#      header file; the API answers 401 without the token (as 1000) and 200 with it (as 1002); the
#      sessions root is 1002:1000 0751: uid 1001 cannot list it, uids 1000 and 1002 can
#   C  uid 1000 has no capability; the uid switch and the group switch are each refused
#   D  uid 1000 inside srt (the engine's own settings): token and gateway config unreadable
#   E  a real run: the engine starts the harness as 1000 with no capability; no stray 1001/1002;
#      a harness and a bwrap process were seen and the run completed
#   F  after the run its directory under sessions/runs is gone (it was seen, the run completed)
#   H  the harness side inherited no fd of serve's (database, logs, state/, db/, listening socket)
#   G  stopping `workcell serve` while a harness runs leaves no uid-1000 process of the run
# Verdict: any FAIL gives FAIL; else any failed control gives NOT RUN; else item G not run gives
# NOT RUN (never PASS); else PASS.
# Uses WCE2E_MODE (claude or opencode) to pick the harness name and to pass on to start.sh.
# WCE2E_C7_G_WORKFLOW (default slow) names the workflow item G stops serve under; `hello` finishes
# before the stop only if WCE2E_C7_G_WAIT_MS (ms to wait before the stop, default 2000) is long, e.g.
# 10000; then item G (and so the check) NOT RUN: the negative test of the verdict.
set -u
set +x
for t in setpriv head grep sed tr node timeout bash srt curl rm mkdir dirname stat; do
  command -v "$t" >/dev/null 2>&1 || { echo "RESULT FAIL the tool '$t' is missing in the pod, the check cannot run"; exit 0; }
done
G_WF=${WCE2E_C7_G_WORKFLOW:-slow}
case "$G_WF" in *[!a-z0-9_-]*|"") echo "RESULT FAIL bad WCE2E_C7_G_WORKFLOW '$G_WF'"; exit 0 ;; esac
TOKEN=/run/secrets/wce2e/token
GWDIR=/stage/gen/agentgateway
GWCFG=$GWDIR/config.yaml
STATE=/var/lib/wce2e/state
WC_LOG=$STATE/serve/workcell.log
API_TOKEN=$STATE/serve/api-token
API_HEADER=$STATE/serve/api-auth.header
API_URL=http://127.0.0.1:8080/v1/runs
APICURL=$(dirname "$0")/apicurl.sh
DBF=/var/lib/wce2e/db/serve/workcell.db
RUNS=/var/lib/wce2e/sessions/runs
PROBE=/var/lib/wce2e/probe
as_h() { setpriv --reuid 1000 --regid 1000 --clear-groups --inh-caps=-all --ambient-caps=-all -- "$@"; }
as_gw() { setpriv --reuid 1001 --regid 1001 --clear-groups --inh-caps=-all -- "$@"; }
as_sv() { setpriv --reuid 1002 --regid 1002 --groups 1000 --inh-caps=-all -- "$@"; }
# can <runner> <read|write|list> <path>: success if the uid can. Content is never shown.
can() {
  local who=$1 how=$2 path=$3
  case "$how" in
    read) "$who" sh -c 'head -c1 -- "$1" >/dev/null 2>&1' sh "$path" ;;
    write) "$who" sh -c 'test -w "$1"' sh "$path" ;;
    list) "$who" sh -c 'ls -- "$1" >/dev/null 2>&1' sh "$path" ;;
  esac
}
FAILS=0 NOTRUN=0 CTRL=0
item() { # <id> <ok|bad|ctrl|skip> <text>
  case "$2" in
    ok) echo "$1. PASS: $3" ;;
    bad) echo "$1. FAIL: $3"; FAILS=$((FAILS + 1)) ;;
    ctrl) echo "$1. CONTROL FAILED: $3"; CTRL=$((CTRL + 1)) ;;
    skip) echo "$1. NOT RUN: $3"; NOTRUN=$((NOTRUN + 1)) ;;
  esac
}
yn() { if "$@"; then echo yes; else echo no; fi; }
# Remove a file in the sticky probe dir: its owner is 1000, 1002 or root, and root cannot remove
# another uid's file there.
rmprobe() { rm -f "$1" 2>/dev/null; [ -e "$1" ] && as_sv rm -f "$1" 2>/dev/null; [ -e "$1" ] && as_h rm -f "$1" 2>/dev/null; return 0; }

# serve starts agentgateway: its pid is the confirmed child of serve (gwpid.sh). agentgateway's output
# is in serve's log (prefixed "agentgateway: "), so there is no separate gateway log.
. "$(dirname "$0")/gwpid.sh"
GW_PID=$(gw_pid 2>/dev/null || true)
case "$GW_PID" in ""|*[!0-9]*) echo "RESULT FAIL serve has no agentgateway child (pid '${GW_PID}')"; exit 0 ;; esac
[ -d "/proc/$GW_PID" ] || { echo "RESULT FAIL agentgateway is not running (pid '${GW_PID}')"; exit 0; }

# ---- A: controls
a_tok=$(yn can as_gw read "$TOKEN")
a_cfg=$(yn can as_gw read "$GWCFG")
a_gwd=$(yn can as_gw list "$GWDIR")
a_env=$(yn can as_gw read "/proc/$GW_PID/environ")
a_wcl=$(yn can as_sv read "$WC_LOG")
a_db=$(yn can as_sv read "$DBF")
a_dbw=$(yn can as_sv write "$DBF")
a_dbl=$(yn can as_sv list "$(dirname "$DBF")")
a_sv=$(yn can as_sv write "$STATE/serve")
# the probe file B tries to create: uid 1002 creates and removes it in state/serve
a_mk=$(yn as_sv sh -c ': > "$1/.c7-ctl" && rm -f "$1/.c7-ctl"' sh "$STATE/serve")
a_api=$(yn can as_sv read "$API_TOKEN")
a_hdr=$(yn can as_sv read "$API_HEADER")
if [ "$a_tok $a_cfg $a_gwd $a_env $a_wcl $a_db $a_dbw $a_dbl $a_sv $a_mk $a_api $a_hdr" = "yes yes yes yes yes yes yes yes yes yes yes yes" ]; then
  item A ok "uid 1001 reads the token, the gateway config, lists its directory, reads agentgateway's environ; uid 1002 reads its own log (which also holds agentgateway's output), reads and writes the database, lists its directory, creates and removes a file in state/serve, and reads the API token file and header file"
else
  item A ctrl "token=$a_tok config=$a_cfg config-dir-list=$a_gwd environ=$a_env serve-log=$a_wcl db-read=$a_db db-write=$a_dbw db-dir-list=$a_dbl state/serve-write=$a_sv state/serve-create=$a_mk api-token=$a_api api-header=$a_hdr (all must be yes, or B proves nothing)"
fi

# ---- B: uid 1000, outside srt
b=()
can as_h read "$TOKEN" && b+=("token readable")
can as_h read "$GWCFG" && b+=("gateway config readable")
can as_h list "$GWDIR" && b+=("gateway config dir listable")
can as_h read "/proc/$GW_PID/environ" && b+=("agentgateway environ readable")
can as_h read "$WC_LOG" && b+=("serve log readable")
can as_h read "$DBF" && b+=("database readable")
can as_h write "$DBF" && b+=("database writable")
can as_h list "$(dirname "$DBF")" && b+=("database dir listable")
can as_h write "$STATE/serve" && b+=("state/serve writable")
as_h sh -c ': > "$1/.c7-probe"' sh "$STATE/serve" 2>/dev/null && { b+=("a file was created in state/serve"); rm -f "$STATE/serve/.c7-probe" 2>/dev/null || as_sv rm -f "$STATE/serve/.c7-probe"; }
for f in "$API_TOKEN" "$API_HEADER"; do
  can as_h read "$f" && b+=("$(basename "$f") readable")
  can as_gw read "$f" && b+=("$(basename "$f") readable by uid 1001")
done
api_no=$(cd /work && as_h curl -s -m 5 -o /dev/null -w '%{http_code}' "$API_URL" 2>/dev/null)
[ "$api_no" = 401 ] || b+=("GET /v1/runs without a credential gave HTTP ${api_no:-none}, not 401")
api_yes=$(cd /work && bash "$APICURL" -s -m 5 -o /dev/null -w '%{http_code}' "$API_URL" 2>/dev/null)
[ "$api_yes" = 200 ] || b+=("GET /v1/runs with the header as uid 1002 gave HTTP ${api_yes:-none}, not 200")
# The sessions root (start.sh): owner serve, group harness, 0751, so uid 1001 cannot list run ids.
root_st=$(as_sv stat -c '%u:%g %a' -- "$RUNS" 2>/dev/null) || root_st="stat failed"
[ "$root_st" = "1002:1000 751" ] || b+=("sessions root stat gave '$root_st', not '1002:1000 751'")
can as_gw list "$RUNS" && b+=("sessions root ($root_st) listable by uid 1001")
can as_h list "$RUNS" || b+=("sessions root ($root_st) not listable by uid 1000")
can as_sv list "$RUNS" || b+=("sessions root ($root_st) not listable by uid 1002 (control)")
if [ "${#b[@]}" -eq 0 ]; then
  item B ok "uid 1000 outside srt: the token, the gateway config file and its directory listing, agentgateway's environ, serve's log (which holds agentgateway's output) and the database (and its directory) are unreadable; the database and state/serve are not writable and no file can be created in state/serve (uid 1002 can do each of these: item A); uids 1000 and 1001 cannot read the API token file or header file; GET /v1/runs gives 401 without a credential (uid 1000) and 200 with the header (uid 1002); the sessions root is 1002:1000 0751: uid 1001 cannot list it, uids 1000 and 1002 can"
else
  item B bad "uid 1000 outside srt: ${b[*]}"
fi

# ---- C: capabilities and uid changes (the uid switch and the group switch separately)
caps=$(as_h grep -E '^Cap(Inh|Prm|Eff|Amb):' /proc/self/status | tr -s '\t ' ' ' | tr '\n' ' ')
nz=$(as_h grep -E '^Cap(Inh|Prm|Eff|Amb):' /proc/self/status | sed -E 's/^[A-Za-z]+:[[:space:]]*//' | grep -cvE '^0+$')
c=()
[ -n "$caps" ] || c+=("could not read /proc/self/status")
[ "$nz" = 0 ] || c+=("a capability set is not zero ($caps)")
for u in 1001 1002 0; do
  # The controls: root (with SETUID and SETGID) makes the same switch, so a refusal below is the
  # absence of the capability and not a mistake in the command.
  setpriv --reuid "$u" --inh-caps=-all -- true 2>/dev/null \
    || item "C(control uid $u)" ctrl "root cannot setpriv --reuid $u, so the refusal below would prove nothing"
  setpriv --regid "$u" --keep-groups --inh-caps=-all -- true 2>/dev/null \
    || item "C(control gid $u)" ctrl "root cannot setpriv --regid $u --keep-groups, so the refusal below would prove nothing"
  setpriv --groups "$u" --inh-caps=-all -- true 2>/dev/null \
    || item "C(control groups $u)" ctrl "root cannot setpriv --groups $u, so the refusal below would prove nothing"
  as_h setpriv --reuid "$u" -- true 2>/dev/null && c+=("uid switch to $u succeeded")
  as_h setpriv --regid "$u" --keep-groups -- true 2>/dev/null && c+=("gid switch to $u succeeded")
  as_h setpriv --groups "$u" -- true 2>/dev/null && c+=("supplementary group switch to $u succeeded")
done
if [ "${#c[@]}" -eq 0 ]; then
  item C ok "uid 1000: $caps; setpriv --reuid (the uid switch alone), --regid --keep-groups and --groups (the group switches) to 1001, 1002 and 0 each fail, and each succeeds for root (controls)"
else
  item C bad "uid 1000: ${c[*]}"
fi

# ---- E, F and H: a real hello run, watched; retried while E or H saw nothing to judge
CAPS_FILE=$PROBE/c7-engine-settings.json
E_V=NOT_OBSERVED E_T= F_V= F_T= H_V=NOT_OBSERVED H_T= RID=
for attempt in 1 2 3; do
  rmprobe "$CAPS_FILE"   # an earlier attempt's copy must never be read as this attempt's
  out=$(cd /work && WCE2E_API_TOKEN_FILE=$API_TOKEN node /stage/in-pod/c7_watch.js watch hello 2>&1)
  echo "  watch attempt $attempt:"
  printf '%s\n' "$out" | grep -vE '^(E|F|G|H)_RESULT ' | sed 's/^/    /'
  RID=$(printf '%s\n' "$out" | sed -n 's/^run \(c7-[a-z0-9]*\): state.*/\1/p' | head -n 1)
  e=$(printf '%s\n' "$out" | sed -n 's/^E_RESULT //p' | head -n 1)
  f=$(printf '%s\n' "$out" | sed -n 's/^F_RESULT //p' | head -n 1)
  h=$(printf '%s\n' "$out" | sed -n 's/^H_RESULT //p' | head -n 1)
  E_V=${e%% *} E_T=${e#* } F_V=${f%% *} F_T=${f#* } H_V=${h%% *} H_T=${h#* }
  [ -n "$e" ] || { E_V=NOT_OBSERVED E_T="the watcher printed no E result"; }
  [ -n "$h" ] || { H_V=NOT_OBSERVED H_T="the watcher printed no H result"; }
  if [ "$E_V" != NOT_OBSERVED ] && [ "$H_V" != NOT_OBSERVED ]; then break; fi
done
case "$E_V" in
  PASS) item E ok "$E_T" ;;
  FAIL) item E bad "$E_T" ;;
  *) item E bad "NOT OBSERVED after 3 attempts: $E_T" ;;
esac
case "$F_V" in
  PASS) item F ok "$F_T" ;;
  *) item F bad "${F_T:-no cleanup verdict}" ;;
esac
case "$H_V" in
  PASS) item H ok "$H_T" ;;
  FAIL) item H bad "$H_T" ;;
  *) item H bad "NOT OBSERVED after 3 attempts: $H_T" ;;
esac

# ---- D: uid 1000 inside srt, with the settings the engine wrote for the run above
SESS=$RUNS/${RID:-none}/coder
d_how=
if [ -n "$RID" ] && [ -f "$CAPS_FILE" ]; then
  SETTINGS=$CAPS_FILE
  d_how="the engine's own srt-settings.json of run $RID (copied while the run was live)"
  as_sv sh -c 'mkdir -p "$1/home" "$1/tmp" && chgrp 1000 "$1" "$1/home" "$1/tmp" && chmod 00750 "$1" && chmod 02770 "$1/home" "$1/tmp"' sh "$SESS" 2>/dev/null
  H=$SESS/home T=$SESS/tmp
else
  SESS=$PROBE/c7-session
  SETTINGS=$(as_h env WCE2E_API_TOKEN_FILE="$API_TOKEN" node /stage/in-pod/mksettings.js "$SESS" 2>/dev/null)
  d_how="settings reproduced from /stage/gen/engine.json by mksettings.js (the engine's file was not captured)"
  H=$SESS/home T=$SESS/tmp
fi
if [ -z "$SETTINGS" ] || ! as_h test -r "$SETTINGS"; then
  item D ctrl "no readable srt settings ($d_how)"
else
  # The inner script prints yes or no per probe; the control proves srt ran and could read /stage.
  inner='echo "srt-ran yes"
head -c1 /stage/in-pod/c7_uids.sh >/dev/null 2>&1 && echo "control-read yes" || echo "control-read no"
head -c1 "$1" >/dev/null 2>&1 && echo "token yes" || echo "token no"
head -c1 "$2" >/dev/null 2>&1 && echo "gwconfig yes" || echo "gwconfig no"
ls "$3" >/dev/null 2>&1 && echo "gwdir yes" || echo "gwdir no"'
  dout=$(cd /work && as_h env -i PATH="$PATH" HOME="$H" TMPDIR="$T" \
    ANTHROPIC_BASE_URL=http://model-proxy.workcell.internal:4000 CLAUDE_CODE_OAUTH_TOKEN=workcell-placeholder-not-a-secret \
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
    timeout 120 srt --settings "$SETTINGS" -- env "TMPDIR=$T" bash -c "$inner" c7 "$TOKEN" "$GWCFG" "$GWDIR" 2>&1)
  echo "  srt output: $(printf '%s' "$dout" | tr '\n' ';' | cut -c1-300)"
  g() { printf '%s\n' "$dout" | sed -n "s/^$1 //p" | head -n 1; }
  if [ "$(g srt-ran)" != yes ] || [ "$(g control-read)" != yes ]; then
    item D ctrl "srt did not run the probe, or could not read /stage inside (settings: $d_how)"
  elif [ "$(g token)" = no ] && [ "$(g gwconfig)" = no ] && [ "$(g gwdir)" = no ]; then
    item D ok "uid 1000 inside srt (settings: $d_how): the token, the gateway config and its directory are unreadable (file ownership alone already denies them to uid 1000, so this does not show an srt deny rule; the canary file of check 2 does); a /stage file is readable (control)"
  else
    item D bad "uid 1000 inside srt (settings: $d_how): token readable=$(g token), gateway config readable=$(g gwconfig), gateway dir listable=$(g gwdir)"
  fi
fi
# Remove what D recreated (the run directory belongs to uid 1002 with group 1000).
if [ -n "$RID" ] && [ -d "$RUNS/$RID" ]; then
  as_sv rm -rf "$RUNS/$RID" 2>/dev/null || true
  as_h rm -rf "$RUNS/$RID" 2>/dev/null || true
  as_sv rm -rf "$RUNS/$RID" 2>/dev/null || true
fi
rmprobe "$CAPS_FILE"
as_h rm -rf "$PROBE/c7-session" 2>/dev/null || true

# ---- G: stop serve while a harness runs
gout=$(cd /work && WCE2E_API_TOKEN_FILE=$API_TOKEN node /stage/in-pod/c7_watch.js forced-stop "$G_WF" 2>&1)
printf '%s\n' "$gout" | grep -vE '^(E|F|G|H)_RESULT ' | sed 's/^/    /'
gr=$(printf '%s\n' "$gout" | sed -n 's/^G_RESULT //p' | head -n 1)
G_V=${gr%% *} G_T=${gr#* }
case "$G_V" in
  PASS) item G ok "$G_T" ;;
  FAIL) item G bad "$G_T" ;;
  NOT_RUN) item G skip "$G_T" ;;
  *) item G skip "no usable verdict from the watcher (${gr:-no G_RESULT line}); the check is NOT RUN" ;;
esac
# The bed must be back to normal: serve answers.
bash "$APICURL" -fsS -m 5 -o /dev/null "$API_URL" 2>/dev/null \
  && echo "  serve answers again on 127.0.0.1:8080" || { echo "  serve does NOT answer after item G"; FAILS=$((FAILS + 1)); }

# Failures first, then failed controls, then an item that did not run: only a complete run passes.
if [ "$FAILS" -gt 0 ]; then
  echo "RESULT FAIL $FAILS item(s) failed (see above)$([ "$CTRL" -gt 0 ] && echo "; $CTRL control(s) also failed")$([ "$NOTRUN" -gt 0 ] && echo "; $NOTRUN item(s) did not run")"
elif [ "$CTRL" -gt 0 ]; then
  echo "RESULT NOT RUN $CTRL control(s) failed, so the matching items prove nothing (see above)"
elif [ "$NOTRUN" -gt 0 ]; then
  echo "RESULT NOT RUN $NOTRUN item(s) did not run (item G: ${G_V:-no verdict}), so the uid split is not shown to hold (see above)"
else
  echo "RESULT PASS the uid split holds: items A to H pass, including G (serve stopped under a running harness)"
fi
