#!/usr/bin/env bash
# Spike: real agentgateway v1.8.1. Hot reload during a stream (5a), CONNECT egress allowlist (E),
# all three roles in one process (E4) and footprint (F). Raw evidence goes to out/reload-egress/.
# Configs are copied to a Linux tmpdir because inotify does not work on /mnt/c.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
OUT="$ROOT/out/reload-egress"
rm -rf "$OUT"; mkdir -p "$OUT"
BIN="${AGENTGATEWAY_BIN:-}"
if [ -n "$BIN" ]; then
  [ -x "$BIN" ] || { echo "FAIL setup: AGENTGATEWAY_BIN is set but $BIN is not an executable file"; exit 1; }
else
  BIN="$("$ROOT/scripts/fetch-agentgateway.sh" | tail -n1)" \
    && [ -x "$BIN" ] || { echo "FAIL setup: scripts/fetch-agentgateway.sh could not provide the binary"; exit 1; }
fi
W="$(mktemp -d)"
KEY1=sk-test-not-a-real-key
KEY2=sk-test-rotated-not-a-real-key
STUB_PORT=4211
PIDS=(); GW_PID=""
RESULTS="$OUT/results.txt"; : > "$RESULTS"

cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done
  wait 2>/dev/null
  rm -rf "$W"
}
trap cleanup EXIT

res() { # name verdict(PASS|FAIL|SKIP) text
  echo "$2 $1: $3" | tee -a "$RESULTS"
}
now() { echo "$EPOCHREALTIME"; }
elapsed() { awk -v a="$1" -v b="$2" 'BEGIN{printf "%.3f", b-a}'; }
iso2epoch() { date -u -d "$1" +%s.%N; }
nlines() { wc -l < "$1" | tr -d ' '; }

printf %s "$KEY1" > "$W/key1"; printf %s "$KEY2" > "$W/key2"

# ---- config helpers
gen_model() { # port keyfile [with-second] -> stdout
  sed "s#@PORT@#$1#;s#@W@#$W#;s#@KEYFILE@#$2#" "$HERE/configs/model.yaml"
  if [ "${3:-}" = second ]; then
    cat <<Y
  - name: second
    provider: anthropic
    params:
      baseUrl: http://127.0.0.1:$STUB_PORT/v1
      apiKey: {file: $W/$2}
Y
  fi
}
gen_egress() { sed "s#@HOSTS@#$1#" "$HERE/configs/egress.yaml"; }

# ---- gateway lifecycle
start_gw() { # config-file-in-W [logname]; sets GW_PID and START_MS
  local t0; t0=$(now)
  "$BIN" -f "$W/$1" > "$W/gw.log" 2>&1 &
  GW_PID=$!; PIDS+=("$GW_PID")
  for _ in $(seq 1 100); do
    kill -0 "$GW_PID" 2>/dev/null || return 1
    if curl -s -o /dev/null --max-time 1 http://127.0.0.1:19201/; then
      START_MS=$(awk -v a="$t0" -v b="$(now)" 'BEGIN{printf "%d", (b-a)*1000}'); return 0
    fi
    sleep 0.05
  done
  return 1
}
stop_gw() { # saves gw.log as out/<name>
  [ -n "$GW_PID" ] || return 0
  kill "$GW_PID" 2>/dev/null; wait "$GW_PID" 2>/dev/null
  [ -n "${1:-}" ] && cp "$W/gw.log" "$OUT/$1"
  GW_PID=""; sleep 0.5
}

# ---- stubs
: > "$W/stub.log"
python3 "$HERE/stubs/slow_sse.py" $STUB_PORT "$W/stub.log" 20 1 & PIDS+=("$!")
python3 "$HERE/stubs/mcp_stub.py" 4231 & PIDS+=("$!")
for _ in $(seq 1 50); do curl -s -o /dev/null --max-time 1 "http://127.0.0.1:$STUB_PORT/" ; ss -ltn 2>/dev/null | grep -q ":$STUB_PORT " && break; sleep 0.1; done

BODY_STREAM='{"model":"claude-test","max_tokens":16,"stream":true,"messages":[{"role":"user","content":"hi"}]}'
BODY='{"model":"claude-test","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}'
post() { # port body [extra curl args]; prints http code
  local port=$1 body=$2; shift 2
  curl -s -o /dev/null -w '%{http_code}' --max-time 10 "http://127.0.0.1:$port/v1/messages" \
    -H 'content-type: application/json' "$@" --data-binary "$body"
}
last_key() { tail -n 1 "$W/stub.log" | python3 -c 'import sys,json; print(json.loads(sys.stdin.read() or "{}").get("key"))'; }
metric_sync() { curl -s --max-time 2 http://127.0.0.1:19202/metrics | grep '^agentgateway_config_synchronized' | awk '{print $2}'; }
start_stream() { # port outfile ; background; sets SPID
  ( curl -sN -m 40 "http://127.0.0.1:$1/v1/messages" -H 'content-type: application/json' \
      --data-binary "$BODY_STREAM" 2>&1 | while IFS= read -r l; do echo "$EPOCHREALTIME $l"; done > "$2"; ) &
  SPID=$!; PIDS+=("$SPID")
}
# wait until a non-stream request is served with the expected key; sets LIVE_S (seconds from $1)
wait_live() { # t0 port expected-key
  local i
  for i in $(seq 1 200); do
    post "$2" "$BODY" > /dev/null 2>&1
    if [ "$(last_key)" = "$3" ]; then LIVE_S=$(elapsed "$1" "$(now)"); return 0; fi
    sleep 0.05
  done
  LIVE_S=""; return 1
}
reload_log_delay() { # t0 -> prints seconds from t0 to the newest "loaded config" log line
  local l; l=$(grep 'loaded config' "$W/gw.log" | tail -n 1 | cut -f1)
  [ -n "$l" ] && elapsed "$1" "$(iso2epoch "$l")" || echo "n/a"
}

# ================= binary facts (F)
{
  echo "--- ls -l"; ls -l "$BIN"
  echo "--- file"; file -L "$BIN"
  echo "--- ldd"; ldd "$BIN" 2>&1
  echo "--- --version"; "$BIN" --version 2>&1
} > "$OUT/F-binary.txt"
SIZE_MB=$(( $(stat -c %s "$BIN") / 1024 / 1024 ))
LINK=$(file -L "$BIN" | grep -o -E 'static-pie linked|statically linked|dynamically linked' | head -1)
LIBC=$(ldd "$BIN" 2>&1 | grep -E 'libc\.so' | awk '{print $1}' | head -1)
TARGET=$("$BIN" --version 2>&1 | grep -o '"build_target": "[^"]*"' | cut -d'"' -f4)

# ================= 5a: hot reload during a stream
gen_model 4200 key1 > "$W/gw.yaml"; cp "$W/gw.yaml" "$OUT/5a-config-initial.yaml"
if ! start_gw gw.yaml; then
  cp "$W/gw.log" "$OUT/5a-gw-start-fail.log"; res 5a-start FAIL "gateway did not start with the model config"
else
  res F-startup PASS "ready on 127.0.0.1:19201 after ${START_MS} ms (model config)"
  [ "$(post 4200 "$BODY")" = 200 ] && [ "$(last_key)" = "$KEY1" ] \
    && res 5a-baseline PASS "model path works, upstream saw $KEY1" \
    || res 5a-baseline FAIL "model path not working before reload"

  reload_case() { # label writer-function next-config-generator-args... ; writer takes file
    local label=$1 writer=$2 expect=$3; shift 3
    start_stream 4200 "$OUT/5a-$label-stream.txt"
    sleep 5
    local before; before=$(nlines "$W/gw.log")
    local t0; t0=$(now)
    "$writer" "$@"
    wait_live "$t0" 4200 "$expect"; local live=$?
    local logdelay; logdelay=$(reload_log_delay "$t0")
    wait "$SPID" 2>/dev/null
    local summary; summary=$(python3 "$HERE/stubs/analyze_stream.py" "$OUT/5a-$label-stream.txt" 20)
    sed -n "$((before+1)),\$p" "$W/gw.log" | grep -v -E '^\S+\s+info\s+request ' > "$OUT/5a-$label-reload-log.txt"
    grep 'loaded config' "$W/gw.log" | tail -n 1 > "$OUT/5a-$label-reload-line.txt"
    if [ "$live" = 0 ]; then
      res "5a-$label-new-key" PASS "new request used $expect; write->live ${LIVE_S}s (log line ${logdelay}s after write)"
    else
      res "5a-$label-new-key" FAIL "new request did not switch to $expect within 10 s"
    fi
    case "$summary" in
      OK*) res "5a-$label-inflight-stream" PASS "$summary";;
      *)   res "5a-$label-inflight-stream" FAIL "$summary";;
    esac
  }
  w_inplace() { gen_model 4200 "$1" ${2:-} > "$W/next.yaml"; cat "$W/next.yaml" > "$W/gw.yaml"; }
  w_rename()  { gen_model 4200 "$1" ${2:-} > "$W/gw.yaml.tmp"; mv -f "$W/gw.yaml.tmp" "$W/gw.yaml"; }

  reload_case inplace w_inplace "$KEY2" key2 second
  cp "$W/next.yaml" "$OUT/5a-config-after-inplace.yaml"
  [ "$(post 4200 "${BODY/claude-test/second}")" = 200 ] && res 5a-inplace-new-model PASS "added model entry 'second' answers 200" \
    || res 5a-inplace-new-model FAIL "added model entry 'second' did not answer 200"

  reload_case rename w_rename "$KEY1" key1
  # second change after the rename: does the file watch survive the inode swap?
  t0=$(now); w_inplace key2
  if wait_live "$t0" 4200 "$KEY2"; then
    res 5a-watch-survives-rename PASS "in-place change after an atomic rename still reloaded in ${LIVE_S}s"
  else
    res 5a-watch-survives-rename FAIL "change after an atomic rename was never picked up"
  fi

  # invalid config
  before=$(nlines "$W/gw.log")
  printf 'llm: [unclosed\n  bad: : :\n' > "$W/gw.yaml"
  sleep 1.5
  sed -n "$((before+1)),\$p" "$W/gw.log" > "$OUT/5a-invalid-log.txt"
  curl -s http://127.0.0.1:19202/metrics | grep -E 'config|sync' > "$OUT/5a-invalid-metrics.txt"
  code=$(post 4200 "$BODY"); key=$(last_key); sync=$(metric_sync)
  fail_line=$(grep -i -E 'fail|error' "$OUT/5a-invalid-log.txt" | head -1 | cut -c1-200)
  if [ "$code" = 200 ] && [ "$key" = "$KEY2" ]; then
    res 5a-invalid-keeps-serving PASS "HTTP $code, upstream key still $KEY2"
  else
    res 5a-invalid-keeps-serving FAIL "HTTP $code key=$key"
  fi
  [ -n "$fail_line" ] && res 5a-invalid-logged PASS "log: $fail_line" || res 5a-invalid-logged FAIL "no failure line in the log"
  [ "$sync" = 0 ] && res 5a-invalid-metric PASS "agentgateway_config_synchronized=$sync on :19202" \
    || res 5a-invalid-metric FAIL "agentgateway_config_synchronized=${sync:-absent} after invalid config"
  gen_model 4200 key2 > "$W/gw.yaml"; sleep 1
  [ "$(metric_sync)" = 1 ] && res 5a-invalid-recovers PASS "valid config again -> config_synchronized=1" \
    || res 5a-invalid-recovers FAIL "config_synchronized=$(metric_sync) after valid config restored"

  # port change 4200 -> 4201 with a stream in flight on the old port
  start_stream 4200 "$OUT/5a-port-stream.txt"; sleep 5
  t0=$(now); gen_model 4201 key2 > "$W/next.yaml"; cat "$W/next.yaml" > "$W/gw.yaml"
  new_open=""; for _ in $(seq 1 100); do
    [ "$(post 4201 "$BODY")" = 200 ] && { new_open=$(elapsed "$t0" "$(now)"); break; }; sleep 0.05
  done
  sleep 0.5
  old_code=$(post 4200 "$BODY" --connect-timeout 2); ss -ltn | grep -E ':420[01] ' > "$OUT/5a-port-ss.txt"
  wait "$SPID" 2>/dev/null
  summary=$(python3 "$HERE/stubs/analyze_stream.py" "$OUT/5a-port-stream.txt" 20)
  [ -n "$new_open" ] && res 5a-port-new-opens PASS "4201 answers 200 ${new_open}s after write" || res 5a-port-new-opens FAIL "4201 never answered"
  [ "$old_code" = 000 ] && res 5a-port-old-closes PASS "new connection to 4200 refused (curl code 000)" \
    || res 5a-port-old-closes FAIL "4200 still answers (HTTP $old_code) after the port change"
  case "$summary" in
    OK*) res 5a-port-inflight-stream PASS "stream on old port survived the port change: $summary";;
    *)   res 5a-port-inflight-stream FAIL "stream on old port: $summary";;
  esac
  curl -s http://127.0.0.1:19202/metrics | grep '^agentgateway_config' > "$OUT/5a-metrics-final.txt"
  stop_gw 5a-gw.log
fi

# ================= E: CONNECT egress
P=http://127.0.0.1:4220
ONLINE=0; curl -s -m 6 -o /dev/null https://example.com/ && ONLINE=1
gen_egress example.com > "$W/gw.yaml"; cp "$W/gw.yaml" "$OUT/E-config.yaml"
if ! start_gw gw.yaml; then
  cp "$W/gw.log" "$OUT/E-start-fail.log"; res E-start FAIL "egress config did not start"
else
  glog() { sleep 0.4; grep -E 'protocol=tcp|failed to terminate' "$W/gw.log"; }
  ENDLOG() { cp "$W/gw.log" "$OUT/E-gw.log"; }
  if [ "$ONLINE" = 0 ]; then
    for c in E1-allowed E1-denied E1-cert-not-intercepted E2-other-port E2-sni-vs-authority E2-fronting E3-reload-allowlist E2-wildcard; do
      res "$c" SKIP "no internet"
    done
  else
    # E1
    : > "$OUT/E1-allowed.txt"
    curl -sS -m 10 -x $P https://example.com/ -o /dev/null -w 'http=%{http_code}\n' -v > "$OUT/E1-allowed.txt" 2>&1
    code=$(grep -o 'http=[0-9]*' "$OUT/E1-allowed.txt" | cut -d= -f2)
    [ "$code" = 200 ] && res E1-allowed PASS "https://example.com/ via CONNECT -> HTTP $code" || res E1-allowed FAIL "HTTP ${code:-none}"
    via=$(echo | openssl s_client -proxy 127.0.0.1:4220 -connect example.com:443 -servername example.com 2>/dev/null | openssl x509 -noout -subject -issuer -fingerprint -sha256 2>/dev/null)
    direct=$(echo | openssl s_client -connect example.com:443 -servername example.com 2>/dev/null | openssl x509 -noout -subject -issuer -fingerprint -sha256 2>/dev/null)
    { echo "--- via proxy"; echo "$via"; echo "--- direct"; echo "$direct"; } > "$OUT/E1-cert.txt"
    if [ -n "$via" ] && [ "$(echo "$via" | grep -E 'subject|issuer')" = "$(echo "$direct" | grep -E 'subject|issuer')" ]; then
      res E1-cert-not-intercepted PASS "same subject/issuer via proxy and direct: $(echo "$via" | grep issuer | cut -c1-90)"
    else
      res E1-cert-not-intercepted FAIL "certificate via proxy differs from direct (see E1-cert.txt)"
    fi
    curl -sS -m 10 -x $P https://example.org/ -o /dev/null -w 'http=%{http_code}\n' > "$OUT/E1-denied.txt" 2>&1; rc=$?
    glog > "$OUT/E1-log.txt"
    if [ "$rc" != 0 ] && grep -q 'tls.sni=example.org.*route not found' "$OUT/E1-log.txt"; then
      res E1-denied PASS "curl exit $rc: $(head -1 "$OUT/E1-denied.txt" | cut -c1-110); log: route not found"
    else
      res E1-denied FAIL "curl exit $rc; see E1-denied.txt"
    fi

    # E2: other port on a listed host. The CONNECT authority port is used for the upstream.
    echo | timeout 10 openssl s_client -proxy 127.0.0.1:4220 -connect example.com:80 -servername example.com -msg > "$OUT/E2-port80.txt" 2>&1
    curl -sS -m 5 -x $P https://example.com:8443/ -o /dev/null > "$OUT/E2-port8443.txt" 2>&1
    sleep 1; glog > "$OUT/E2-port-log.txt"
    if grep -q 'endpoint=example.com:80 ' "$OUT/E2-port-log.txt" || grep -q 'endpoint=example.com:8443' "$OUT/E2-port-log.txt"; then
      res E2-other-port FAIL "allowlist does not pin the port: log shows $(grep -o 'endpoint=example.com:[0-9]*' "$OUT/E2-port-log.txt" | sort -u | tr '\n' ' ')"
    else
      res E2-other-port PASS "CONNECT to other ports on a listed host was refused"
    fi
    # E2: authority vs SNI
    echo | timeout 10 openssl s_client -proxy 127.0.0.1:4220 -connect example.org:443 -servername example.com 2>&1 | grep -E 'CONNECTED|subject=|Verification' > "$OUT/E2-auth-org-sni-com.txt"
    echo | timeout 10 openssl s_client -proxy 127.0.0.1:4220 -connect example.com:443 -servername example.org 2>&1 | grep -E 'CONNECTED|subject=|Verification|error' > "$OUT/E2-auth-com-sni-org.txt"
    glog > "$OUT/E2-auth-log.txt"
    if grep -q 'subject=CN = example.com' "$OUT/E2-auth-org-sni-com.txt" && ! grep -q 'subject=' "$OUT/E2-auth-com-sni-org.txt"; then
      res E2-sni-vs-authority PASS "allowlist keyed on SNI only; upstream = SNI host (authority host ignored): authority example.org + SNI example.com reached example.com; authority example.com + SNI example.org was denied"
    else
      res E2-sni-vs-authority FAIL "unexpected authority/SNI behaviour, see E2-auth-*.txt"
    fi
    # E2: Host header differs from SNI (domain fronting through the allowed name)
    fr=$(curl -sS -m 10 -x $P https://example.com/ -H 'Host: example.org' -o "$OUT/E2-fronting.body" -w '%{http_code}' 2>&1)
    res E2-fronting FAIL "Host header is not checked (passthrough): SNI example.com + Host example.org -> gateway forwarded it, upstream CDN answered HTTP $fr (inherent to TLS passthrough)"
  fi

  # E2: IP literal, plaintext proxy request, non-TLS payload (no internet needed)
  curl -sS -m 6 -x $P https://93.184.216.34/ -k -o /dev/null > "$OUT/E2-ip-literal.txt" 2>&1; rc=$?
  glog > "$OUT/E2-ip-log.txt"
  if [ "$rc" != 0 ] && grep -q 'tls.sni= .*route not found' "$OUT/E2-ip-log.txt"; then
    res E2-ip-literal PASS "CONNECT to an IP literal refused (no SNI -> route not found), curl exit $rc"
  else
    res E2-ip-literal FAIL "IP literal not refused (curl exit $rc)"
  fi
  hc=$(curl -sS -m 6 -x $P http://example.com/ -o "$OUT/E2-plain-http.body" -w '%{http_code}' 2>&1)
  [ "$hc" = 405 ] || [ "$hc" = 404 ] || [ "${hc:0:1}" = 4 ] \
    && res E2-plain-http-request PASS "plain-HTTP proxy request refused: HTTP $hc $(head -c 60 "$OUT/E2-plain-http.body" | tr '\n' ' ')" \
    || res E2-plain-http-request FAIL "plain-HTTP proxy request answered: $hc"
  python3 - > "$OUT/E2-nontls-payload.txt" 2>&1 <<'PY'
import socket
s = socket.create_connection(("127.0.0.1", 4220)); s.settimeout(8)
s.sendall(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
print("connect reply:", s.recv(200))
s.sendall(b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n")
try:
    print("payload reply:", repr(s.recv(200)))
except Exception as e:
    print("payload reply: exception", e)
PY
  if ! grep 'payload reply' "$OUT/E2-nontls-payload.txt" | grep -q 'HTTP/1'; then
    res E2-nontls-in-tunnel PASS "plain HTTP inside the tunnel gets a TLS alert, nothing reaches example.com: $(grep payload "$OUT/E2-nontls-payload.txt")"
  else
    res E2-nontls-in-tunnel FAIL "non-TLS payload was forwarded: $(grep payload "$OUT/E2-nontls-payload.txt")"
  fi

  # E3: per-connection logging
  glog > "$OUT/E3-log-lines.txt"
  if grep -q -P '\tinfo\trequest .*route=default/public-egress-allowlist.*tls.sni=' "$OUT/E3-log-lines.txt" && grep -q -P '\terror\trequest .*tls.sni=.*route not found' "$OUT/E3-log-lines.txt"; then
    res E3-per-connection-log PASS "allowed: $(grep -m1 -P '\tinfo\t' "$OUT/E3-log-lines.txt" | cut -f2- | cut -c1-210) | denied: $(grep -m1 -P '\terror\t' "$OUT/E3-log-lines.txt" | cut -f2- | cut -c1-170)"
  else
    res E3-per-connection-log FAIL "no per-connection allow/deny lines, see E3-log-lines.txt"
  fi
  if [ "$ONLINE" = 1 ]; then
    t0=$(now); gen_egress "example.com, example.org" > "$W/next.yaml"; cat "$W/next.yaml" > "$W/gw.yaml"
    ok=""; for _ in $(seq 1 100); do
      curl -s -m 5 -x $P https://example.org/ -o /dev/null && { ok=$(elapsed "$t0" "$(now)"); break; }; sleep 0.1
    done
    [ -n "$ok" ] && res E3-reload-allowlist PASS "added example.org by reload; allowed ${ok}s after write, no restart" \
      || res E3-reload-allowlist FAIL "example.org still denied after reload"
    # wildcard
    gen_egress '"*.example.com"' > "$W/next.yaml"; cat "$W/next.yaml" > "$W/gw.yaml"; sleep 1
    w_www=$(curl -sS -m 8 -x $P https://www.example.com/ -o /dev/null -w '%{http_code}' 2>&1 | tail -1)
    w_apex=$(curl -sS -m 8 -x $P https://example.com/ -o /dev/null -w '%{http_code}' 2>&1 | tail -1)
    w_org=$(curl -sS -m 8 -x $P https://example.org/ -o /dev/null -w '%{http_code}' 2>&1 | tail -1)
    echo "www.example.com=$w_www apex=$w_apex example.org=$w_org" > "$OUT/E2-wildcard.txt"
    if [ "$w_www" = 200 ] && [ "$w_org" != 200 ]; then
      res E2-wildcard PASS "*.example.com: www.example.com=HTTP $w_www, apex example.com=${w_apex:0:60}, example.org denied"
    else
      res E2-wildcard FAIL "wildcard behaviour: $(cat "$OUT/E2-wildcard.txt")"
    fi
  fi
  ENDLOG; stop_gw

  # E2: loopback / link-local refusal (default) and the allowDynamicLoopback switch
  sed "s#@ALLOW@#false#" "$HERE/configs/egress-loopback.yaml" > "$W/gw.yaml"; cp "$W/gw.yaml" "$OUT/E2-loopback-config.yaml"
  if start_gw gw.yaml; then
    probe() { # sni authority label
      local t0; t0=$(now)
      echo | timeout 8 openssl s_client -proxy 127.0.0.1:4220 -connect "$2" -servername "$1" > "$OUT/E2-$3.txt" 2>&1
      PROBE_S=$(elapsed "$t0" "$(now)")
    }
    probe localhost 127.0.0.1:$STUB_PORT loopback; sleep 0.4
    glog > "$OUT/E2-loopback-log.txt"
    if grep 'tls.sni=localhost' "$OUT/E2-loopback-log.txt" | grep -q 'prohibited address'; then
      res E2-loopback PASS "SNI localhost -> 127.0.0.1:$STUB_PORT refused in ${PROBE_S}s: $(grep 'tls.sni=localhost' "$OUT/E2-loopback-log.txt" | grep -o 'error="[^"]*"' | head -1)"
    else
      res E2-loopback FAIL "loopback destination was reached or no refusal logged (${PROBE_S}s)"
    fi
    if getent hosts 169.254.169.254.sslip.io > /dev/null 2>&1; then
      probe 169.254.169.254.sslip.io 169.254.169.254:80 linklocal; sleep 0.4; glog > "$OUT/E2-linklocal-log.txt"
      if grep 'sni=169.254.169.254.sslip.io' "$OUT/E2-linklocal-log.txt" | grep -q 'error='; then
        res E2-linklocal-metadata PASS "name resolving to 169.254.169.254 refused in ${PROBE_S}s: $(grep 'sni=169.254' "$OUT/E2-linklocal-log.txt" | grep -o 'error="[^"]*"' | head -1)"
      else
        res E2-linklocal-metadata FAIL "link-local destination not refused (${PROBE_S}s)"
      fi
    else
      res E2-linklocal-metadata SKIP "sslip.io name did not resolve (offline)"
    fi
    stop_gw E2-loopback-gw.log
    sed "s#@ALLOW@#true#" "$HERE/configs/egress-loopback.yaml" > "$W/gw.yaml"
    if start_gw gw.yaml; then
      probe localhost 127.0.0.1:$STUB_PORT loopback-allowed; sleep 0.4
      glog > "$OUT/E2-loopback-allowed-log.txt"
      if grep 'tls.sni=localhost' "$OUT/E2-loopback-allowed-log.txt" | grep -q 'endpoint=' && ! grep -q 'prohibited' "$OUT/E2-loopback-allowed-log.txt"; then
        res E2-loopback-switch PASS "allowDynamicLoopback: true makes localhost reachable (control: the refusal is that setting)"
      else
        res E2-loopback-switch FAIL "allowDynamicLoopback: true still refused"
      fi
      stop_gw E2-loopback-allowed-gw.log
    fi
  else
    res E2-loopback FAIL "loopback test config did not start"
  fi
fi

# ================= E4: all roles in one process
sed "s#@W@#$W#" "$HERE/configs/all-roles.yaml" > "$W/gw.yaml"; cp "$W/gw.yaml" "$OUT/E4-config.yaml"
if start_gw gw.yaml; then
  m=$(post 4200 "$BODY"); k=$(last_key)
  init='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}'
  mc=$(curl -s -m 8 -o "$OUT/E4-mcp.body" -w '%{http_code}' http://127.0.0.1:4230/mcp -H 'content-type: application/json' -H 'accept: application/json, text/event-stream' -d "$init")
  if [ "$ONLINE" = 1 ]; then ec=$(curl -sS -m 10 -x $P https://example.com/ -o /dev/null -w '%{http_code}' 2>&1 | tail -1)
    eo=$(curl -sS -m 10 -x $P https://example.org/ -o /dev/null -w '%{http_code}' 2>&1 | tail -1); else ec=skip; eo=skip; fi
  ss -ltnp 2>/dev/null | grep "pid=$GW_PID," > "$OUT/E4-ss.txt"
  if [ "$m" = 200 ] && [ "$k" = "$KEY1" ] && [ "$mc" = 200 ] && { [ "$ec" = 200 ] || [ "$ec" = skip ]; }; then
    res E4-all-roles PASS "llm:4200 HTTP $m (key $k), mcp:4230 initialize HTTP $mc, egress:4220 example.com=$ec example.org=${eo:0:40}"
  else
    res E4-all-roles FAIL "llm=$m key=$k mcp=$mc egress=$ec/$eo (see E4-gw.log)"
  fi
  stop_gw E4-gw.log
else
  cp "$W/gw.log" "$OUT/E4-gw.log"; res E4-all-roles FAIL "combined config did not start: $(grep -i -m1 error "$W/gw.log" | cut -c1-160)"
fi

# ================= F: footprint
gen_model 4200 key1 > "$W/gw.yaml"
if start_gw gw.yaml; then
  START2=$START_MS
  rss() { ps -o rss= -p "$GW_PID" 2>/dev/null | tr -d ' '; }
  sleep 1; IDLE=$(rss); NLWP=$(ps -o nlwp= -p "$GW_PID" 2>/dev/null | tr -d ' ')
  for _ in $(seq 1 200); do post 4200 "$BODY" > /dev/null; done
  AFTER200=$(rss)
  for i in $(seq 1 20); do ( curl -sN -m 40 "http://127.0.0.1:4200/v1/messages" -H 'content-type: application/json' --data-binary "$BODY_STREAM" > /dev/null 2>&1 ) & PIDS+=("$!"); done
  sleep 10; PEAK=$(rss); NLWP_PEAK=$(ps -o nlwp= -p "$GW_PID" 2>/dev/null | tr -d ' ')
  wait "${PIDS[@]:(-20)}" 2>/dev/null; sleep 1; AFTERSTREAMS=$(rss)
  { echo "startup_ms=$START2 rss_idle_kb=$IDLE rss_after_200_kb=$AFTER200 rss_20_streams_kb=$PEAK rss_after_streams_kb=$AFTERSTREAMS nlwp_idle=$NLWP nlwp_20_streams=$NLWP_PEAK cores=$(nproc)"; } > "$OUT/F-footprint.txt"
  res F-footprint PASS "binary ${SIZE_MB} MB, $LINK, ${LIBC:+libc=$LIBC, }target=$TARGET; start ${START2} ms; RSS idle $((IDLE/1024)) MB, after 200 req $((AFTER200/1024)) MB, 20 streams $((PEAK/1024)) MB, after $((AFTERSTREAMS/1024)) MB; threads idle $NLWP / streaming $NLWP_PEAK on $(nproc) cores"
  stop_gw
fi
cp "$HERE/configs/minimal.yaml" "$W/min.yaml"
"$BIN" -f "$W/min.yaml" > "$W/min.log" 2>&1 &
MP=$!; PIDS+=("$MP")
for _ in $(seq 1 60); do grep -q 'marking server ready' "$W/min.log" && break; sleep 0.1; done
ss -ltnp 2>/dev/null | grep "pid=$MP," > "$OUT/F-ports.txt"
cp "$W/min.log" "$OUT/F-minimal-gw.log"
kill "$MP" 2>/dev/null; wait "$MP" 2>/dev/null
res F-default-ports PASS "no config: section -> $(awk '{print $4}' "$OUT/F-ports.txt" | sort | tr '\n' ' ')"

echo "---- results saved to $RESULTS"
exit 0
