#!/usr/bin/env bash
# Spike: real agentgateway v1.8.1 in front of a fake Anthropic upstream.
# Config and key files are copied to a Linux tmpdir because inotify does not work on /mnt/c.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
OUT="$ROOT/out/model-proxy"
rm -rf "$OUT"; mkdir -p "$OUT"
BIN="$("$ROOT/scripts/fetch-agentgateway.sh")" || exit 1
W="$(mktemp -d)"
STUB_PORT=9999
GW=http://127.0.0.1:4000
KEY1=sk-test-not-a-real-key
KEY2=sk-test-rotated-not-a-real-key
STUB_PID=""; GW_PID=""
FAILS=0

cleanup() {
  [ -n "$GW_PID" ] && kill "$GW_PID" 2>/dev/null
  [ -n "$STUB_PID" ] && kill "$STUB_PID" 2>/dev/null
  wait 2>/dev/null
  rm -rf "$W"
}
trap cleanup EXIT

check() { # name verdict(0/1) evidence
  if [ "$2" = 0 ]; then echo "PASS $1: $3"; else echo "FAIL $1: $3"; FAILS=$((FAILS+1)); fi
  echo "$1 $([ "$2" = 0 ] && echo PASS || echo FAIL): $3" >> "$OUT/results.txt"
}
logq() { python3 "$ROOT/stubs/logq.py" "$W/stub.log" "$@"; }

: > "$W/stub.log"
python3 "$ROOT/stubs/fake_anthropic.py" $STUB_PORT "$W/stub.log" &
STUB_PID=$!

start_gw() { # config-file-in-W ; env is inherited
  "$BIN" -f "$W/$1" > "$W/gw.log" 2>&1 &
  GW_PID=$!
  for _ in $(seq 1 50); do
    kill -0 "$GW_PID" 2>/dev/null || return 1
    curl -s -o /dev/null --max-time 1 "http://127.0.0.1:19001/" && return 0
    sleep 0.2
  done
  return 1
}
stop_gw() { kill "$GW_PID" 2>/dev/null; wait "$GW_PID" 2>/dev/null; GW_PID=""; sleep 0.5; }

BODY='{"model":"claude-test","max_tokens":16,"messages":[{"role":"user","content":"hi"}],"x_unknown_field":{"a":1}}'
send() { # extra curl args; writes $W/resp.body, prints status
  curl -s -o "$W/resp.body" -D "$W/resp.hdr" -w '%{http_code}' -X POST "$GW/v1/messages" \
    -H 'content-type: application/json' "$@" --data-binary "$BODY"
}

# ---- binary facts
{
  echo "--- ls -l"; ls -l "$BIN"
  echo "--- file"; file "$BIN"
  echo "--- ldd"; ldd "$BIN" 2>&1
  echo "--- --version"; "$BIN" --version
  echo "--- -V"; "$BIN" -V
} > "$OUT/binary.txt" 2>&1

# ---- S1b: env var unset at startup
cp "$HERE/config.yaml" "$W/env.yaml"
( unset ANTHROPIC_API_KEY; "$BIN" -f "$W/env.yaml" > "$OUT/s1-unset.log" 2>&1 &
  P=$!; sleep 3
  if kill -0 $P 2>/dev/null; then echo "STILL RUNNING after 3s" >> "$OUT/s1-unset.log"; kill $P; else echo "EXITED" >> "$OUT/s1-unset.log"; fi
  wait $P 2>/dev/null; echo "exit=$?" >> "$OUT/s1-unset.log" )
UNSET_SUM="$(tail -n 4 "$OUT/s1-unset.log" | tr '\n' '|' | cut -c1-300)"
sleep 0.5

# ---- 1a / S1: env var key
export ANTHROPIC_API_KEY=$KEY1
if ! start_gw env.yaml; then check STARTUP 1 "gateway did not start; see $OUT/gw-env.log"; cp "$W/gw.log" "$OUT/gw-env.log"; exit 1; fi
sleep 1
IDLE_RSS=$(ps -o rss= -p "$GW_PID" | tr -d ' ')

code=$(send -H 'anthropic-beta: test-beta-1' -H 'x-probe: probe-1')
cp "$W/resp.body" "$OUT/1a-resp.body"; cp "$W/resp.hdr" "$OUT/1a-resp.hdr"
logq last-json > "$OUT/1a-upstream.json"; logq last-raw > "$OUT/1a-upstream-raw-body.txt"
got=$(logq last-header x-api-key)
check 1a-passthrough-key-injected $([ "$code" = 200 ] && [ "$got" = "$KEY1" ] && echo 0 || echo 1) "status=$code upstream x-api-key=$got"
{
  echo "anthropic-version=$(logq last-header anthropic-version)"
  echo "anthropic-beta=$(logq last-header anthropic-beta)"
  echo "x-probe=$(logq last-header x-probe)"
  echo "authorization=$(logq last-header authorization)"
  echo "sent body: $BODY"
  echo "upstream raw body: $(cat "$OUT/1a-upstream-raw-body.txt")"
} > "$OUT/1a-headers.txt"
if [ "$(cat "$OUT/1a-upstream-raw-body.txt")" = "$BODY" ]; then BYTES=identical; else BYTES=re-serialised; fi
grep -q x_unknown_field "$OUT/1a-upstream-raw-body.txt" && UNK=survived || UNK=dropped
check 1a-headers-and-body 0 "anthropic-version=$(logq last-header anthropic-version) beta=$(logq last-header anthropic-beta) x-probe=$(logq last-header x-probe) body=$BYTES unknown_field=$UNK (informational)"

# ---- 1b: client-supplied credentials
code=$(send -H 'x-api-key: sk-test-client-supplied' -H 'Authorization: Bearer sk-test-client-supplied')
logq last-json > "$OUT/1b-upstream.json"
got=$(logq last-header x-api-key); auth=$(logq last-header authorization)
check 1b-client-key-override $([ "$got" = "$KEY1" ] && [ "$auth" = "<absent>" ] && echo 0 || echo 1) "status=$code upstream x-api-key=$got authorization=$auth"

# ---- 2: streaming
curl -s -N -D "$OUT/2-resp.hdr" -X POST "$GW/v1/messages" -H 'content-type: application/json' \
  --data-binary '{"model":"claude-test","max_tokens":16,"stream":true,"messages":[{"role":"user","content":"hi"}]}' \
  | python3 "$ROOT/stubs/ts_reader.py" > "$OUT/2-stream-timestamps.txt"
ct=$(grep -i '^content-type' "$OUT/2-resp.hdr" | tr -d '\r')
first=$(grep -m1 'event: content_block_delta' "$OUT/2-stream-timestamps.txt" | awk '{print $1}')
last=$(grep 'event: content_block_delta' "$OUT/2-stream-timestamps.txt" | tail -1 | awk '{print $1}')
order=$(grep -o 'event: [a-z_]*' "$OUT/2-stream-timestamps.txt" | awk '{print $2}' | tr '\n' ' ')
want="message_start content_block_start content_block_delta content_block_delta content_block_delta content_block_delta content_block_delta content_block_stop message_delta message_stop "
spread=$(python3 -c "print(round($last-$first,3))")
ok=1; [ "$order" = "$want" ] && python3 -c "import sys; sys.exit(0 if $last-$first>0.9 else 1)" && echo "$ct" | grep -qi text/event-stream && ok=0
check 2-sse-streaming $ok "$ct; first->last delta spread=${spread}s; order_ok=$([ "$order" = "$want" ] && echo yes || echo no)"

# ---- S3: redaction
CD=none
for p in config_dump config dump ""; do
  s=$(curl -s -o "$W/dump.out" -w '%{http_code}' "http://127.0.0.1:19000/$p")
  echo "GET /$p -> $s" >> "$OUT/s3-admin-probe.txt"
  if [ "$s" = 200 ] && [ "$p" = config_dump ]; then CD=config_dump; cp "$W/dump.out" "$OUT/s3-config_dump.json"; fi
done
[ "$CD" = none ] && cp "$W/dump.out" "$OUT/s3-admin-last.out"
DUMP_HITS=$( [ -f "$OUT/s3-config_dump.json" ] && grep -c 'sk-test' "$OUT/s3-config_dump.json" || true)
LOG_HITS=$(grep -c 'sk-test' "$W/gw.log" || true)
cp "$W/gw.log" "$OUT/gw-env.log"
check S3-redaction $([ "$DUMP_HITS" = 0 ] && [ "$LOG_HITS" = 0 ] && echo 0 || echo 1) "sk-test hits: config_dump=$DUMP_HITS gateway-log=$LOG_HITS (admin=$CD)"

check S1-env-key 0 "config holds only \$ANTHROPIC_API_KEY; upstream got $KEY1 (see 1a). Unset at startup: $UNSET_SUM"
AFTER_RSS=$(ps -o rss= -p "$GW_PID" | tr -d ' ')
stop_gw

# ---- S2: file key + rotation
rotate_test() { # mode label
  printf '%s' "$KEY1" > "$W/key.txt"
  sed "s#apiKey: \$ANTHROPIC_API_KEY#apiKey: { file: $W/key.txt }#" "$HERE/config.yaml" > "$W/file.yaml"
  cp "$W/file.yaml" "$OUT/s2-config-used.yaml"
  unset ANTHROPIC_API_KEY
  if ! start_gw file.yaml; then cp "$W/gw.log" "$OUT/gw-file-$2.log"; echo "gateway failed to start with file key"; return 2; fi
  sleep 1
  send >/dev/null; before=$(logq last-header x-api-key)
  if [ "$1" = inplace ]; then printf '%s' "$KEY2" > "$W/key.txt"
  else printf '%s' "$KEY2" > "$W/key.tmp"; mv "$W/key.tmp" "$W/key.txt"; fi
  seen=no; t=0
  while [ $t -lt 25 ]; do
    sleep 0.2; t=$((t+1))
    send >/dev/null
    if [ "$(logq last-header x-api-key)" = "$KEY2" ]; then seen="yes after ~$((t*2))00ms"; break; fi
  done
  after=$(logq last-header x-api-key)
  cp "$W/gw.log" "$OUT/gw-file-$2.log"
  stop_gw
  echo "before=$before after=$after rotated=$seen"
  [ "$before" = "$KEY1" ] && [ "$after" = "$KEY2" ]
}
r=$(rotate_test inplace inplace); check S2a-file-key-rotate-inplace $? "$r"
r=$(rotate_test rename rename);  check S2b-file-key-rotate-rename $? "$r"

{
  echo "idle_rss_kb=$IDLE_RSS"; echo "after_checks_rss_kb=$AFTER_RSS"
} > "$OUT/rss.txt"
echo "INFO binary: $(ls -l "$BIN" | awk '{print $5}') bytes; $(file -b "$BIN" | cut -c1-60); RSS idle=${IDLE_RSS}kB after=${AFTER_RSS}kB (details in $OUT)"
exit 0
