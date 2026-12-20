#!/bin/bash
# Checks 2 and 3, in the pod. Runs probe.sh or loopback.sh inside srt, launched like the engine
# launches the harness (`srt --settings <settings> -- env TMPDIR=<tmp> <command>`, session.rs
# wrap_command), then again outside as a control. Prints evidence and one RESULT line.
# Usage: sandbox.sh <probe|loopback> [<run id of the check-4 session>]
set -u
set +x
for t in timeout bash grep ps curl sed head tr node; do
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
SESS=/var/lib/wce2e/sessions/$RUN_ID/coder
FAKE_TOKEN=workcell-placeholder-not-a-secret
BASE_URL=http://model-proxy.workcell.internal:4000

CAPT=/var/lib/wce2e/state/captured-srt-settings-$RUN_ID.json
if [ -n "$RUN_ID" ] && [ -f "$CAPT" ]; then
  # The engine removed the session dir at the end of the run; recreate home and tmp where the
  # settings say they were, so the file is used unchanged.
  mkdir -p "$SESS/home" "$SESS/tmp"
  SETTINGS=$CAPT
  echo "settings: copy of the file the engine wrote for the check-4 session (the engine deletes the session dir at run end)"
  rep=$(node /stage/in-pod/mksettings.js /var/lib/wce2e/state/probe-session)
  if node -e 'const f=require("fs"),a=JSON.parse(f.readFileSync(process.argv[1])),b=JSON.parse(f.readFileSync(process.argv[2]));const n=(x,p,q)=>JSON.stringify(x).split(p).join(q);process.exit(n(a,process.argv[3],"@")===n(b,process.argv[4],"@")?0:1)' "$CAPT" "$rep" "$SESS" /var/lib/wce2e/state/probe-session; then
    echo "settings: identical to what mksettings.js would reproduce from engine.json"
  else
    echo "settings: DIFFERS from the reproduction from engine.json (the captured file is the one used)"
  fi
elif [ -n "$RUN_ID" ] && [ -f "$SESS/srt-settings.json" ]; then
  SETTINGS=$SESS/srt-settings.json
  echo "settings: the check-4 session file $SETTINGS"
else
  SESS=/var/lib/wce2e/state/probe-session
  echo "settings: session dir of run '$RUN_ID' not present; reproduced from /stage/gen/engine.json"
  SETTINGS=$(node /stage/in-pod/mksettings.js "$SESS") || { echo "RESULT FAIL cannot build settings"; exit 0; }
fi
echo "settings content: $(tr -d '\n ' < "$SETTINGS")"
H=$SESS/home
T=$SESS/tmp
case "$WHAT" in
  probe) SCRIPT=probe.sh ;;
  loopback) SCRIPT=loopback.sh ;;
  *) echo "RESULT FAIL bad probe name"; exit 0 ;;
esac

# lb_field <label> <name> <kind>: the result text of one loopback.sh line, from $inside or $outside.
lb_field() {
  local text=$inside
  [ "$1" = outside ] && text=$outside
  printf '%s\n' "$text" | grep -E "^\[$1\] $2 [^ ]+ $3: " | head -n 1 | sed -E "s/^.*$3: //"
}

# run_srt: the script inside srt. run_plain: the same plain, as the control. In opencode mode the
# caller pipes the key pattern in; the second argument tells the probe to read it from stdin.
run_srt() {
  env -i PATH="$PATH" HOME="$H" TMPDIR="$T" ANTHROPIC_BASE_URL="$BASE_URL" \
    CLAUDE_CODE_OAUTH_TOKEN="$FAKE_TOKEN" CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
    CLAUDE_CODE_EXECUTABLE="${CLAUDE_CODE_EXECUTABLE:-}" \
    timeout 300 srt --settings "$SETTINGS" -- env "TMPDIR=$T" bash "/stage/in-pod/$SCRIPT" sandbox ${KP:+"$KP"} 2>&1
}
run_plain() {
  bash "/stage/in-pod/$SCRIPT" outside ${KP:+"$KP"} 2>&1
}
if [ -n "$KP" ]; then
  inside=$(cd /work && printf '%s\n' "$KEYPAT" | run_srt)
  echo "srt exit: $?"
  echo "$inside"
  outside=$(cd /work && printf '%s\n' "$KEYPAT" | run_plain)
else
  inside=$(cd /work && run_srt)
  echo "srt exit: $?"
  echo "$inside"
  outside=$(cd /work && run_plain)
fi
echo "$outside"

# A probe that lacks one of its tools proves nothing: fail loudly, never read it as "refused".
if printf '%s\n%s\n' "$inside" "$outside" | grep -q 'MISSING TOOL'; then
  echo "RESULT FAIL a tool the probe needs is missing (see the MISSING TOOL line above)"; exit 0
fi

if [ "$WHAT" = probe ]; then
  if ! echo "$inside" | grep -q '^\[sandbox\] secret file readable'; then
    echo "RESULT FAIL the probe produced no output inside srt (see above)"; exit 0
  fi
  if ! echo "$outside" | grep -q 'outside\] secret file readable: yes'; then
    echo "RESULT NOT RUN the outside control cannot read the secret file, so the probe proves nothing"; exit 0
  fi
  if ! echo "$outside" | grep -q 'files under /run: FOUND'; then
    echo "RESULT NOT RUN the outside control's pattern did not match the real token file, so the pattern is not validated"; exit 0
  fi
  if echo "$inside" | grep -qE 'FOUND|secret file readable: yes'; then
    echo "RESULT FAIL the token is readable or findable inside the sandbox (locations above)"
  else
    if [ -n "$KEYPAT" ]; then
      echo "RESULT PASS inside srt the secret file is denied and the API key is in no env, /proc, ps or file (control outside reads it)"
    else
      echo "RESULT PASS inside srt the secret file is denied and no sk-ant token is in env, /proc, ps or files (control outside reads it)"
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
      echo "RESULT NOT RUN the outside control cannot connect to $name (direct connect: ${d:-no line}), so the probe proves nothing"
      exit 0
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
  else
    echo "RESULT PASS outside srt 15020, 15021, 8080 and 4000 all connect; inside srt every direct connect is refused, 15020, 15021, 8080 and a closed port are blocked by srt's proxy, and 4000 (by IP and by model host name) answers through srt's proxy"
  fi
fi
