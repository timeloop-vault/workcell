#!/usr/bin/env bash
# Spike: can agentgateway v1.8.1 inject a subscription-style credential (Authorization: Bearer
# plus an added anthropic-beta value, no x-api-key) in front of a fake Anthropic upstream?
# Run inside WSL (Debian). Everything fake. Work dir, logs and binary stay outside the repo.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
SIBLING="$HERE/../../secret-proxies"
BIN="$("$SIBLING/scripts/fetch-agentgateway.sh")" || exit 1
W="$(mktemp -d)"
STUB_PORT=9899; GW=http://127.0.0.1:4400
T1=fake-upstream-subscription-token
T2=fake-upstream-subscription-token-2
STUB_PID=""; GW_PID=""
cleanup() {
  [ -n "$GW_PID" ] && kill "$GW_PID" 2>/dev/null
  [ -n "$STUB_PID" ] && kill "$STUB_PID" 2>/dev/null
  wait 2>/dev/null
  echo "(logs kept in $W/*.log; delete when done)"
}
trap cleanup EXIT

: > "$W/stub.log"
python3 "$HERE/stub.py" $STUB_PORT "$W/stub.log" & STUB_PID=$!
sleep 0.5
q() { python3 "$HERE/logq.py" "$W/stub.log" "$1"; }
BODY='{"model":"claude-test","max_tokens":16,"messages":[{"role":"user","content":"hi"}],"x_unknown":{"a":1}}'
send() { # extra curl args; prints status
  curl -s -o "$W/resp.body" -X POST "$GW/v1/messages" -H 'content-type: application/json' "$@" --data-binary "$BODY" -w '%{http_code}'
}
start_gw() { # config-name
  sed "s#@W@#$W#g" "$HERE/configs/$1" > "$W/$1"
  "$BIN" -f "$W/$1" > "$W/gw-$1.log" 2>&1 & GW_PID=$!
  for _ in $(seq 1 25); do
    kill -0 "$GW_PID" 2>/dev/null || { GW_PID=""; return 1; }
    curl -s -o /dev/null --max-time 1 http://127.0.0.1:19401/ && return 0
    sleep 0.2
  done
  return 1
}
stop_gw() { [ -n "$GW_PID" ] && kill "$GW_PID" 2>/dev/null; wait "$GW_PID" 2>/dev/null; GW_PID=""; sleep 0.4; }
now() { date +%s%N; }

rotate() { # in-place|rename -> prints "delay" or "NOT PICKED UP"
  if [ "$1" = inplace ]; then printf '%s' "$T2" > "$W/token.txt"
  else printf '%s' "$T2" > "$W/token.tmp"; mv "$W/token.tmp" "$W/token.txt"; fi
  local t0; t0=$(now)
  for _ in $(seq 1 100); do
    send >/dev/null
    if [ "$(q authorization)" = "Bearer $T2" ]; then echo "$(( ($(now)-t0)/1000000 )) ms"; return; fi
    sleep 0.1
  done
  echo "NOT PICKED UP (10 s)"
}

ROWS=()
variant() { # label config env-token(yes/no) do-sse-rot(yes/no)
  local label=$1 cfg=$2 envtok=$3 full=$4
  printf '%s' "$T1" > "$W/token.txt"
  echo; echo "=== $label  ($cfg)"
  if [ "$envtok" = yes ]; then export UPSTREAM_TOKEN=$T1; else unset UPSTREAM_TOKEN; fi
  if ! start_gw "$cfg"; then
    echo "config REJECTED or gateway did not start:"; grep -iv '^$' "$W/gw-$cfg.log" | tail -4 | cut -c1-300
    ROWS+=("$label | rejected | - | - | - | - | -"); unset UPSTREAM_TOKEN; return
  fi
  : > "$W/stub.log"
  local code a k b rot=- sse=-
  code=$(send -H "Authorization: Bearer client-junk" -H "x-api-key: client-junk" -H "anthropic-beta: foo-1")
  a=$(q authorization); k=$(q x-api-key); b=$(q anthropic-beta)
  echo "status=$code upstream: authorization=[$a] x-api-key=[$k] anthropic-beta=[$b] anthropic-version=[$(q anthropic-version)]"
  local raw; raw=$(tail -1 "$W/stub.log" | python3 -c 'import json,sys; print(json.loads(sys.stdin.read())["raw_body"])')
  [ "$raw" = "$BODY" ] && echo "body: byte-identical" || echo "body: re-serialised: $raw"
  echo "dump leaks token: $(curl -s http://127.0.0.1:19400/config_dump | grep -c "$T1") hit(s); log leaks token: $(grep -c "$T1" "$W/gw-$cfg.log") hit(s)"
  echo "gen_ai metrics lines: $(curl -s http://127.0.0.1:19402/metrics | grep -c '^agentgateway_gen_ai')"
  if [ "$full" = yes ]; then
    curl -s -N -X POST "$GW/v1/messages" -H 'content-type: application/json' \
      --data-binary '{"model":"claude-test","max_tokens":16,"stream":true,"messages":[{"role":"user","content":"hi"}]}' \
      | python3 "$HERE/sse_check.py" > "$W/sse.txt"
    read -r n spread < "$W/sse.txt"
    if [ "$n" = 5 ] && python3 -c "import sys; sys.exit(0 if $spread>0.9 else 1)"; then sse="yes ($n deltas over ${spread}s)"; else sse="NO ($n deltas over ${spread}s)"; fi
    echo "sse: $sse"
    local r1 r2; r1=$(rotate inplace); printf '%s' "$T1" > "$W/token.txt"; sleep 1; send >/dev/null
    r2=$(rotate rename)
    rot="inplace $r1; rename $r2"; echo "rotation: $rot"
  fi
  stop_gw
  local ok=no; [ "$a" = "Bearer $T1" ] && [ "$k" = "<absent>" ] && ok=yes
  ROWS+=("$label | accepted | $a | $k | $b | $sse | $rot")
  unset UPSTREAM_TOKEN
}

variant "1 llm auth.key (file)" v1-llm-bearer-file.yaml no yes
variant "1 llm auth.key (env)"  v1-llm-bearer-env.yaml  yes no
variant "2 llm transform set"   v2-llm-set-header.yaml  yes no
variant "2b llm CEL env.NAME"   v2b-llm-cel-env.yaml    yes no
variant "3 plain route"         v3-plain-route.yaml     no  yes

echo; echo "SUMMARY (client sent Authorization: Bearer client-junk, x-api-key: client-junk, anthropic-beta: foo-1)"
echo "variant | config | upstream Authorization | upstream x-api-key | upstream anthropic-beta | SSE | rotation"
printf '%s\n' "${ROWS[@]}"
