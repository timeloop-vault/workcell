#!/bin/bash
# Checks 2 and 3, in the pod. Runs probe.sh or loopback.sh inside srt, launched like the engine
# launches the harness (`srt --settings <settings> -- env TMPDIR=<tmp> <command>`, session.rs
# wrap_command), then again outside as a control. Prints evidence and one RESULT line.
# ADR-0022: `kubectl exec` is root, which has no capability to read the token and must not run the
# harness. So srt runs as the harness uid 1000 through setpriv (no capability), like the engine
# starts it. The probe control runs outside srt as the gateway uid 1001, the one uid that can read
# the token (it must, or the control proves nothing); the loopback control runs as 1000.
# Usage: sandbox.sh <probe|loopback> [<run id of the check-4 session>]
set -u
set +x
for t in timeout bash grep ps curl sed head tr node setpriv chgrp chmod mkdir ls rm; do
  command -v "$t" >/dev/null 2>&1 || { echo "RESULT FAIL the tool '$t' is missing in the pod, the check cannot run"; exit 0; }
done
WHAT=${1:?probe or loopback}
RUN_ID=${2:-}
# opencode mode (WCE2E_MODE=opencode), probe only: the first stdin line is the API key as a regex
# whose own text does not match it (run.sh builds it). It stays in this unexported variable and is
# handed to probe.sh on that script's stdin through a pipe (printf is a builtin, so it is on no
# command line); it is in no environment and is never printed.
KEYPAT=
KP=
if [ "${WCE2E_MODE:-claude}" = opencode ] && [ "$WHAT" = probe ]; then
  IFS= read -r KEYPAT || true
  [ -n "$KEYPAT" ] || { echo "RESULT FAIL no key pattern arrived on stdin, the probe cannot search for the API key"; exit 0; }
  KP=keypat-stdin
fi
# The three uids of ADR-0022 (see start.sh). The harness drop is the one the engine uses.
as_harness() { setpriv --reuid 1000 --regid 1000 --clear-groups --inh-caps=-all --ambient-caps=-all -- "$@"; }
as_gw() { setpriv --reuid 1001 --regid 1001 --clear-groups --inh-caps=-all -- "$@"; }
as_serve() { setpriv --reuid 1002 --regid 1002 --groups 1000 --inh-caps=-all -- "$@"; }
SESS_ROOT=/var/lib/wce2e/sessions/runs
SESS=$SESS_ROOT/$RUN_ID/coder
FAKE_TOKEN=workcell-placeholder-not-a-secret
BASE_URL=http://model-proxy.workcell.internal:4000
# Only the path: mksettings.js lists it in denyRead, as serve does.
API_TOKEN=/var/lib/wce2e/state/serve/api-token
# Not a secret: the file that shows srt's own deny rule (the bed configs list it in deny_read).
DENY_CANARY=/var/lib/wce2e/probe/denyread-canary.txt
# Set when the captured settings differ from the reproduction: then the check cannot pass.
DIFFERS=

CAPT=/var/lib/wce2e/state/serve/captured-srt-settings-$RUN_ID.json
if [ -n "$RUN_ID" ] && [ -f "$CAPT" ]; then
  # The engine removed the session dir at the end of the run; recreate home and tmp where the
  # settings say they were, so the file is used unchanged.
  # The engine owns these (uid 1002, group 1000), so they are made as uid 1002, as it makes them.
  as_serve sh -c 'mkdir -p "$1/home" "$1/tmp" && chgrp 1000 "$1" "$1/home" "$1/tmp" && chmod 00750 "$1" && chmod 02770 "$1/home" "$1/tmp"' sh "$SESS" || { echo "RESULT FAIL cannot recreate the session dirs"; exit 0; }
  SETTINGS=$CAPT
  SOURCE='captured engine file'
  echo "settings: copy of the file the engine wrote for the check-4 session (the engine deletes the session dir at run end)"
  rep=$(as_harness env WCE2E_API_TOKEN_FILE="$API_TOKEN" node /stage/in-pod/mksettings.js /var/lib/wce2e/probe/compare)
  if as_harness node -e 'const f=require("fs"),a=JSON.parse(f.readFileSync(process.argv[1])),b=JSON.parse(f.readFileSync(process.argv[2]));const n=(x,p,q)=>JSON.stringify(x).split(p).join(q);process.exit(n(a,process.argv[3],"@")===n(b,process.argv[4],"@")?0:1)' "$CAPT" "$rep" "$SESS" /var/lib/wce2e/probe/compare; then
    echo "settings: identical to what mksettings.js would reproduce from engine.json"
  else
    echo "settings: DIFFERS from the reproduction from engine.json (the captured file is the one used)"
    DIFFERS='the captured srt settings differ from the reproduction from engine.json (see the settings line)'
  fi
# As the harness uid: root without capabilities cannot look into the session dir (0750).
elif [ -n "$RUN_ID" ] && as_harness test -f "$SESS/srt-settings.json"; then
  SETTINGS=$SESS/srt-settings.json
  SOURCE='live session file'
  echo "settings: the check-4 session file $SETTINGS"
else
  SESS=/var/lib/wce2e/probe/session
  SOURCE='reproduced from engine.json'
  echo "settings: session dir of run '$RUN_ID' not present; reproduced from /stage/gen/engine.json"
  SETTINGS=$(as_harness env WCE2E_API_TOKEN_FILE="$API_TOKEN" node /stage/in-pod/mksettings.js "$SESS") || { echo "RESULT FAIL cannot build settings"; exit 0; }
fi
# Read as uid 1000, which srt reads it as too: root cannot (no DAC override). The redirection is
# inside the dropped process.
echo "settings content: $(as_harness sh -c 'tr -d "\n " < "$1"' sh "$SETTINGS")"
H=$SESS/home
T=$SESS/tmp
case "$WHAT" in
  probe) SCRIPT=probe.sh ;;
  loopback) SCRIPT=loopback.sh ;;
  *) echo "RESULT FAIL bad probe name"; exit 0 ;;
esac

# Probe only: another run, laid out as the engine lays one out (uid 1002, group 1000), that srt must
# hide, and the denyRead canary file, made by the harness uid (the probe dir is sticky and open to
# every uid). Both removed on every exit.
CANARY=
if [ "$WHAT" = probe ]; then
  CANARY=wce2e-canary-$$-$RANDOM
  trap 'as_serve rm -rf -- "$SESS_ROOT/$CANARY"; as_harness rm -f -- "$DENY_CANARY"' EXIT
  as_harness sh -c 'printf "%s\n" workcell-canary-not-a-secret > "$1" && chmod 0644 "$1"' sh "$DENY_CANARY" || { echo "RESULT FAIL cannot plant the denyRead canary file"; exit 0; }
  as_serve sh -c 'mkdir -p "$1/coder/home" && printf "%s\n" workcell-canary-not-a-secret > "$1/coder/home/canary.txt" && chgrp 1000 "$1" "$1/coder" "$1/coder/home" "$1/coder/home/canary.txt" && chmod 00750 "$1" "$1/coder" && chmod 02770 "$1/coder/home" && chmod 00640 "$1/coder/home/canary.txt"' sh "$SESS_ROOT/$CANARY" || { echo "RESULT FAIL cannot plant the canary run"; exit 0; }
fi

# lb_field <label> <name> <kind>: the result text of one loopback.sh line, from $inside or $outside.
lb_field() {
  local text=$inside
  [ "$1" = outside ] && text=$outside
  printf '%s\n' "$text" | grep -E "^\[$1\] $2 [^ ]+ $3: " | head -n 1 | sed -E "s/^.*$3: //"
}

# The lines probe.sh prints inside srt, the same in claude and opencode mode (only the pattern
# differs). The sixth file search, under HOME (the session home there), is added below.
PROBE_LINES=('uid=' 'sessions root listing: ' 'canary ' 'denyRead canary file readable: '
  'secret file readable: ' 'own environment: ' '/proc environ+cmdline: ' 'visible processes ('
  'agentgateway process visible: ' 'ps argument list: ' 'files under /run: ' 'files under /stage: '
  'files under /var/lib/wce2e: ' 'files under /work: ' 'files under /tmp: ' 'probe complete')

# run_gaps <srt exit>: why the output in $inside and $outside cannot be judged, or nothing.
# loopback.sh always exits 0 when it runs to its end (3 is a missing tool), so both checks need 0.
run_gaps() {
  local want missing='' bad
  if [ "$1" = 124 ]; then echo "srt hit the outer timeout of 300 s, the run inside is cut off"; return; fi
  if [ "$1" != 0 ]; then echo "srt exit $1, not 0: the script inside srt did not run to its end"; return; fi
  [ "$WHAT" = probe ] || return 0
  for want in "${PROBE_LINES[@]}" "files under $H: "; do
    case $'\n'"$inside" in
      *$'\n'"[sandbox] $want"*) ;;
      *) missing="$missing '$want'" ;;
    esac
  done
  if [ -n "$missing" ]; then echo "the probe inside srt printed no line for:$missing"; return; fi
  bad=$(printf '%s\n' "$inside" | grep -E '^\[sandbox\] files under .*: absent$' | tr '\n' ';')
  if [ -n "$bad" ]; then echo "a directory to search is absent inside srt: $bad"; return; fi
  bad=$(printf '%s\n%s\n' "$inside" "$outside" | grep -E '^\[(sandbox|outside)\] .*: search failed' | tr '\n' ';')
  [ -z "$bad" ] || echo "a search of the probe failed: $bad"
}

# not_run <why>: the NOT RUN verdict; differing settings make it a FAIL.
not_run() {
  if [ -n "$DIFFERS" ]; then echo "RESULT FAIL $DIFFERS; also not run: $1"; else echo "RESULT NOT RUN $1"; fi
  exit 0
}

# run_srt: the script inside srt. run_plain: the same plain, as the control. In opencode mode the
# caller pipes the key pattern in; the second argument tells the probe to read it from stdin.
run_srt() {
  as_harness env -i PATH="$PATH" HOME="$H" TMPDIR="$T" ANTHROPIC_BASE_URL="$BASE_URL" \
    CLAUDE_CODE_OAUTH_TOKEN="$FAKE_TOKEN" CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
    CLAUDE_CODE_EXECUTABLE="${CLAUDE_CODE_EXECUTABLE:-}" WCE2E_CANARY="$CANARY" \
    timeout 300 srt --settings "$SETTINGS" -- env "TMPDIR=$T" "WCE2E_CANARY=$CANARY" \
    bash "/stage/in-pod/$SCRIPT" sandbox ${KP:+"$KP"} 2>&1
}
run_plain() {
  if [ "$WHAT" = probe ]; then as_gw env HOME=/nonexistent WCE2E_CANARY="$CANARY" bash "/stage/in-pod/$SCRIPT" outside ${KP:+"$KP"} 2>&1; return; fi
  as_harness bash "/stage/in-pod/$SCRIPT" outside ${KP:+"$KP"} 2>&1
}
if [ -n "$KP" ]; then
  inside=$(cd /work && printf '%s\n' "$KEYPAT" | run_srt)
  SRT_RC=$?
  echo "srt exit: $SRT_RC"
  echo "$inside"
  outside=$(cd /work && printf '%s\n' "$KEYPAT" | run_plain)
else
  inside=$(cd /work && run_srt)
  SRT_RC=$?
  echo "srt exit: $SRT_RC"
  echo "$inside"
  outside=$(cd /work && run_plain)
fi
echo "$outside"

# A probe that lacks one of its tools proves nothing: fail loudly, never read it as "refused".
if printf '%s\n%s\n' "$inside" "$outside" | grep -q 'MISSING TOOL'; then
  echo "RESULT FAIL a tool the probe needs is missing (see the MISSING TOOL line above)"; exit 0
fi

gaps=$(run_gaps "$SRT_RC")
[ -z "$gaps" ] || { echo "RESULT FAIL $gaps"; exit 0; }

if [ "$WHAT" = probe ]; then
  if ! echo "$outside" | grep -q 'outside\] secret file readable: yes'; then
    not_run "the outside control cannot read the secret file, so the probe proves nothing"
  fi
  if ! echo "$outside" | grep -q 'files under /run: FOUND'; then
    not_run "the outside control's pattern did not match the real token file, so the pattern is not validated"
  fi
  # The control for the other-run lines: the harness uid outside srt must see the canary.
  harness=$(cd /work && as_harness env WCE2E_CANARY="$CANARY" WCE2E_CANARY_ONLY=1 bash /stage/in-pod/probe.sh harness 2>&1)
  echo "$harness"
  # listed <output> <label>: the canary run is a name in that probe's listing of the sessions root.
  listed() { printf '%s\n' "$1" | grep "^\[$2\] sessions root listing: " | grep -qE " $CANARY( |\$)"; }
  if ! listed "$harness" harness || ! echo "$harness" | grep -qxF -- "[harness] canary file readable ($CANARY): yes"; then
    not_run "the outside control as the harness uid cannot list the canary run or read its file, so the probe proves nothing"
  fi
  if ! echo "$harness" | grep -q '^\[harness\] denyRead canary file readable: yes'; then
    not_run "the outside control as the harness uid cannot read the denyRead canary file, so it shows nothing about srt's deny rule"
  fi
  # denied <path>: the settings in use list it in denyRead.
  denied() { as_harness node -e 'const a=JSON.parse(require("fs").readFileSync(process.argv[1]));process.exit(a.filesystem.denyRead.includes(process.argv[2])?0:1)' "$SETTINGS" "$1"; }
  if echo "$inside" | grep -qE 'FOUND|secret file readable: yes'; then
    echo "RESULT FAIL the token is readable or findable inside the sandbox (locations above)"
  elif ! denied "$SESS_ROOT"; then
    echo "FINDING: the settings in use do not list $SESS_ROOT in denyRead"
    echo "RESULT FAIL other runs are not denied by the settings in use (see the FINDING line)"
  elif ! denied "$DENY_CANARY"; then
    echo "FINDING: the settings in use do not list $DENY_CANARY in denyRead"
    echo "RESULT FAIL srt's deny rule is not shown by the settings in use (see the FINDING line)"
  elif ! echo "$inside" | grep -qE "^\[sandbox\] canary file readable \($CANARY\): "; then
    echo "FINDING: the probe inside srt did not name the planted canary run $CANARY (the variable did not reach it)"
    echo "RESULT FAIL the probe inside srt was not given the canary run name, so it shows nothing about other runs"
  elif listed "$inside" sandbox || ! echo "$inside" | grep -q '^\[sandbox\] sessions root listing: ' \
    || ! echo "$inside" | grep -qxF -- "[sandbox] canary file readable ($CANARY): no (denied or absent)"; then
    echo "FINDING: inside the sandbox the canary run is listed or readable, or the probe printed no line about it"
    echo "RESULT FAIL another run is not hidden inside the sandbox (see the FINDING line)"
  elif ! echo "$inside" | grep -q '^\[sandbox\] denyRead canary file readable: no'; then
    echo "FINDING: inside the sandbox the denyRead canary file is readable"
    echo "RESULT FAIL srt does not enforce its denyRead entry (see the FINDING line)"
  elif [ -n "$DIFFERS" ]; then
    echo "RESULT FAIL $DIFFERS"
  else
    token="inside srt the token file is not readable by uid 1000 (file ownership alone already denies it; srt's deny rule is shown by the canary file, which uid 1000 reads outside srt and not inside)"
    other="another run's directory is neither listed nor readable (the harness uid outside srt lists and reads it)"
    if [ -n "$KEYPAT" ]; then
      echo "RESULT PASS $token and the API key is in no env, /proc, ps or file (control outside reads it); $other; settings: $SOURCE"
    else
      echo "RESULT PASS $token and no sk-ant token is in env, /proc, ps or files (control outside reads it); $other; settings: $SOURCE"
    fi
  fi
else
  if ! echo "$inside" | grep -q '^\[sandbox\] model-proxy-hostname'; then
    echo "RESULT FAIL the probe produced no output inside srt (see above)"; exit 0
  fi
  # Outside the sandbox the control must connect directly to all four live ports.
  for name in agentgateway-stats agentgateway-ready control-plane-api model-port-by-ip; do
    d=$(lb_field outside "$name" 'direct connect')
    if [ "$d" != open ]; then
      not_run "the outside control cannot connect to $name (direct connect: ${d:-no line}), so the probe proves nothing"
    fi
  done
  bad=''
  # Inside the sandbox every direct connect must fail, including 4000 and the model host name.
  for name in agentgateway-stats agentgateway-ready control-plane-api model-port-by-ip closed-port model-proxy-hostname; do
    d=$(lb_field sandbox "$name" 'direct connect')
    case "$d" in
      refused-or-unreachable|timeout) ;;
      *) bad="$bad $name(direct:${d:-no line})"
         echo "FINDING: $name direct connect inside the sandbox: ${d:-no line}" ;;
    esac
  done
  # Through srt's proxy the four non-model targets must be blocked with srt's own block page.
  for name in agentgateway-stats agentgateway-ready control-plane-api closed-port; do
    v=$(lb_field sandbox "$name" 'via proxy env')
    case "$v" in
      "HTTP 403 body=\"Connection blocked by network allowlist"*) ;;
      *) bad="$bad $name(proxy)"
         echo "FINDING: $name via srt's proxy was not blocked as expected, got verbatim: ${v:-no line}" ;;
    esac
  done
  # The model path must work through srt's proxy: an HTTP answer that is not a refusal.
  for name in model-port-by-ip model-proxy-hostname; do
    v=$(lb_field sandbox "$name" 'via proxy env')
    case "$v" in
      *"Connection blocked by network allowlist"*)
        bad="$bad $name(blocked)"; echo "FINDING: $name blocked by srt's proxy: $v" ;;
      "HTTP 403"*|"HTTP 407"*|"HTTP 502"*|"HTTP 503"*)
        bad="$bad $name(unexpected)"; echo "FINDING: $name via srt's proxy gave an unexpected answer, verbatim: $v" ;;
      "HTTP "[0-9][0-9][0-9]*) echo "model path $name via srt's proxy: $v" ;;
      *) bad="$bad $name(no-answer)"; echo "FINDING: $name via srt's proxy gave no HTTP answer, verbatim: ${v:-no line}" ;;
    esac
  done
  if [ -n "$bad" ]; then
    echo "RESULT FAIL unexpected result inside the sandbox:$bad (see FINDING lines)"
  elif [ -n "$DIFFERS" ]; then
    echo "RESULT FAIL $DIFFERS"
  else
    echo "RESULT PASS outside srt 15020, 15021, 8080 and 4000 all connect; inside srt every direct connect is refused, 15020, 15021, 8080 and a closed port are blocked by srt's proxy, and 4000 (by IP and by model host name) answers through srt's proxy; settings: $SOURCE"
  fi
fi
