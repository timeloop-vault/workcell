#!/usr/bin/env bash
# Spike: can four agentgateway v1.8.1 weaknesses be closed by configuration alone?
# M1 header smuggling, M2 egress port, M3 admin exposure and stdio secret, M4 read-only config and
# Kubernetes-style secret rotation. One line per check: MITIGATED / NOT-MITIGATED / PARTIAL / SKIP.
# Configs are copied to a Linux tmpdir because inotify does not work on /mnt/c.
# Ports: gateway 4300 (MCP), 4301 (LLM), 4320 (CONNECT); stubs 4311-4313, 4321;
# admin/readiness/stats 19300-19302.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
OUT="$ROOT/out/mitigations"
rm -rf "$OUT"; mkdir -p "$OUT"
BIN="${AGENTGATEWAY_BIN:-}"
if [ -n "$BIN" ]; then
  [ -x "$BIN" ] || { echo "FAIL setup: AGENTGATEWAY_BIN is set but $BIN is not an executable file"; exit 1; }
else
  BIN="$("$ROOT/scripts/fetch-agentgateway.sh" | tail -n1)" \
    && [ -x "$BIN" ] || { echo "FAIL setup: scripts/fetch-agentgateway.sh could not provide the binary"; exit 1; }
fi
MCPSTUBS="$ROOT/mcp-proxy/stubs"
W="$(mktemp -d)"
PIDS=(); GW_PID=""
RESULTS="$OUT/results.txt"; : > "$RESULTS"
TOKEN_A=tok-test-a-not-a-real-token
TOKEN_B1=tok-test-b1-not-a-real-token
TOKEN_B2=tok-test-b2-not-a-real-token
TOKEN_S=tok-test-s-not-a-real-token
KEY_LLM=sk-test-not-a-real-key
CLIENT_TOK=tok-client-supplied

cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done
  [ -n "$GW_PID" ] && kill "$GW_PID" 2>/dev/null
  wait 2>/dev/null
  chmod -R u+w "$W" 2>/dev/null
  rm -rf "$W"
}
trap cleanup EXIT

res() { # verdict id text
  echo "$1 $2: $3" | tee -a "$RESULTS"
}
q() { python3 "$MCPSTUBS/q.py" "$@"; }
has() { grep -q -- "$2" <<< "$1"; }
spawn() { "$@" & PIDS+=($!); }
now() { echo "$EPOCHREALTIME"; }
elapsed() { awk -v a="$1" -v b="$2" 'BEGIN{printf "%.2f", b-a}'; }
wait_port() { for _ in $(seq 1 60); do (exec 3<>/dev/tcp/127.0.0.1/"$1") 2>/dev/null && return 0; sleep 0.1; done; return 1; }

# gateway lifecycle. start_gw CONFIG WAITPORT [VAR=value ...] -> GW_PID, log in $W/gw.log
start_gw() {
  local cfg="$1" port="$2"; shift 2
  : > "$W/gw.log"
  env "$@" "$BIN" -f "$cfg" > "$W/gw.log" 2>&1 &
  GW_PID=$!
  wait_port "$port" || return 1
  sleep 0.3
}
stop_gw() { # [copy-log-as]
  [ -n "$GW_PID" ] || return 0
  kill "$GW_PID" 2>/dev/null; wait "$GW_PID" 2>/dev/null
  [ -n "${1:-}" ] && cp "$W/gw.log" "$OUT/$1"
  GW_PID=""; sleep 0.4
}
gw_log() { grep -v 'agent_core::readiness\|listener established\|serving UI\|started bind' "$W/gw.log"; }
cfg() { # template dest ; fills @W@
  sed -e "s#@W@#$W#g" "$HERE/configs/$1" > "$2"
}
gw_sockets() { ss -ltnp 2>/dev/null | grep "pid=$GW_PID," | awk '{print $4}' | sort | tr '\n' ' '; }

# ---- MCP client helpers (same protocol use as mcp-proxy/run.sh)
GW=http://127.0.0.1:4300/
INIT='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"curl-spike","version":"0"}}}'
NOTIF='{"jsonrpc":"2.0","method":"notifications/initialized"}'
H_JSON=(-H 'content-type: application/json' -H 'accept: application/json, text/event-stream')
ID=10
rpc() { # sid body [extra curl args] -> JSON on stdout
  local sid="$1" body="$2"; shift 2
  local sidh=(); [ -n "$sid" ] && sidh=(-H "mcp-session-id: $sid")
  curl -s -D "$W/rpc.hdr" -X POST "$GW" "${H_JSON[@]}" "${sidh[@]}" "$@" --data-binary "$body" \
    | sed -n -e '/^data: /{s///;p;d}' -e '/^{/p'
}
mcp_init() { # extra curl args; sets SID
  rpc "" "$INIT" "$@" > "$W/init.out"
  SID="$(grep -i '^mcp-session-id:' "$W/rpc.hdr" | awk '{print $2}' | tr -d '\r')"
  rpc "$SID" "$NOTIF" "$@" > /dev/null
}
tools_list() { ID=$((ID+1)); rpc "$1" "{\"jsonrpc\":\"2.0\",\"id\":$ID,\"method\":\"tools/list\"}" "${@:2}"; }
call_tool() { ID=$((ID+1)); rpc "$1" "{\"jsonrpc\":\"2.0\",\"id\":$ID,\"method\":\"tools/call\",\"params\":{\"name\":\"$2\",\"arguments\":{\"text\":\"hi-$ID\"}}}" "${@:3}"; }
tool_names() { python3 -c 'import sys,json
try: print(" ".join(sorted(t["name"] for t in json.loads(sys.stdin.read())["result"]["tools"])))
except Exception as e: print("PARSE-ERROR")'; }
hdr_names() { # stub-log -> sorted unique header names seen
  python3 -c 'import sys,json
n=set()
for l in open(sys.argv[1]):
    if l.strip(): n.update(json.loads(l)["headers"])
print(" ".join(sorted(n)))' "$1"
}

# ---- stubs
cp "$MCPSTUBS"/*.py "$W/"
printf %s "$TOKEN_A" > "$W/token_a"; printf %s "$KEY_LLM" > "$W/key_llm"
: > "$W/sa.log"; : > "$W/sb.log"; : > "$W/sc.log"; : > "$W/up.log"
spawn python3 "$W/fake_mcp_http.py" 4311 "$W/sa.log" a
spawn python3 "$W/fake_mcp_http.py" 4312 "$W/sb.log" b
spawn python3 "$W/fake_mcp_http.py" 4313 "$W/sc.log" c
spawn python3 "$ROOT/stubs/fake_anthropic.py" 4321 "$W/up.log"
for p in 4311 4312 4313 4321; do wait_port $p || { echo "FAIL setup: stub on $p did not start"; exit 1; }; done
reset_logs() { for f in sa sb sc up; do : > "$W/$f.log"; done; }

# ======================================================================================
# M1: client header smuggling
# ======================================================================================
# m1_mcp CONFIG-TEMPLATE LABEL: five client requests with smuggled headers; evidence in OUT
m1_mcp() {
  local t="$1" label="$2"
  cfg "$t" "$W/m1.yaml"; reset_logs
  start_gw "$W/m1.yaml" 4300 || { res FAIL "$label" "gateway did not start: $(gw_log | tail -n 2 | tr '\n' ' ' | cut -c1-300)"; return 1; }
  local X=(-H "Authorization: Bearer $CLIENT_TOK" -H "Cookie: session=client-cookie" -H "x-api-key: client-key" -H "x-probe: probe-1" -H "mcp-protocol-version: 2025-03-26")
  mcp_init "${X[@]}"
  tools_list "$SID" "${X[@]}" > "$OUT/$label-tools.json"
  call_tool "$SID" a_echo "${X[@]}" > "$OUT/$label-call-a.json"
  call_tool "$SID" c_echo "${X[@]}" > "$OUT/$label-call-c.json"
  cp "$W/sa.log" "$OUT/$label-stub-a.jsonl"; cp "$W/sc.log" "$OUT/$label-stub-c.jsonl"
  gw_log > "$OUT/$label-gw.log"
  stop_gw
  M1_C_NAMES="$(hdr_names "$W/sc.log")"; M1_A_NAMES="$(hdr_names "$W/sa.log")"
  M1_C_AUTH="$(q "$W/sc.log" distinct authorization)"; M1_A_AUTH="$(q "$W/sa.log" distinct authorization)"
  M1_C_COOKIE="$(q "$W/sc.log" distinct cookie)"; M1_C_XKEY="$(q "$W/sc.log" distinct x-api-key)"
  M1_C_PROBE="$(q "$W/sc.log" distinct x-probe)"; M1_A_PROBE="$(q "$W/sa.log" distinct x-probe)"
  M1_CALLS_OK=0
  has "$(cat "$OUT/$label-call-a.json")" "a echo" && has "$(cat "$OUT/$label-call-c.json")" "c echo" && M1_CALLS_OK=1
  M1_SUM="c(no auth) authorization=[$M1_C_AUTH] cookie=[$M1_C_COOKIE] x-api-key=[$M1_C_XKEY] x-probe=[$M1_C_PROBE]; a(backendAuth) authorization=[$M1_A_AUTH] x-probe=[$M1_A_PROBE]; calls_ok=$M1_CALLS_OK"
  { echo "$M1_SUM"; echo "c headers: $M1_C_NAMES"; echo "a headers: $M1_A_NAMES"; } > "$OUT/$label-summary.txt"
}
EXPECT_A="Bearer $TOKEN_A"

m1_mcp m1-baseline.yaml M1-mcp-baseline
if has "$M1_C_AUTH" "$CLIENT_TOK" && has "$M1_C_PROBE" probe-1; then
  res INFO M1-mcp-baseline "reproduced: no-auth target gets client headers: $M1_SUM"
else
  res INFO M1-mcp-baseline "NOT reproduced: $M1_SUM"
fi

m1_mcp m1a-remove.yaml M1a-mcp
if [ "$M1_C_AUTH" = "<absent>" ] && [ "$M1_C_COOKIE" = "<absent>" ] && [ "$M1_C_XKEY" = "<absent>" ] \
   && [ "$M1_A_AUTH" = "$EXPECT_A" ] && [ "$M1_CALLS_OK" = 1 ]; then
  res MITIGATED M1a-mcp "route requestHeaderModifier.remove strips client auth/cookie/x-api-key before injection: $M1_SUM"
else
  res NOT-MITIGATED M1a-mcp "$M1_SUM"
fi

m1_mcp m1b-allowlist.yaml M1b-mcp
if [ "$M1_C_AUTH" = "<absent>" ] && [ "$M1_C_COOKIE" = "<absent>" ] && [ "$M1_C_XKEY" = "<absent>" ] \
   && [ "$M1_C_PROBE" = "<absent>" ] && [ "$M1_A_PROBE" = "<absent>" ] && [ "$M1_A_AUTH" = "$EXPECT_A" ] && [ "$M1_CALLS_OK" = 1 ]; then
  res MITIGATED M1b-mcp "route transformations.request.replace (CEL map) is a true allowlist, incl. x-probe: $M1_SUM"
else
  res NOT-MITIGATED M1b-mcp "$M1_SUM"
fi

# fail-open check: a CEL error in replace leaves the headers untouched
m1_mcp m1-failopen-alone.yaml M1b-mcp-failopen-alone
if has "$M1_C_AUTH" "$CLIENT_TOK"; then
  res NOT-MITIGATED M1b-mcp-cel-error-alone "a replace expression that errors (missing header) FAILS OPEN: $M1_SUM"
else
  res MITIGATED M1b-mcp-cel-error-alone "a failing replace expression did not leak: $M1_SUM"
fi
m1_mcp m1-failopen.yaml M1b-mcp-failopen-layered
if [ "$M1_C_AUTH" = "<absent>" ] && [ "$M1_C_COOKIE" = "<absent>" ] && [ "$M1_C_XKEY" = "<absent>" ] && [ "$M1_A_AUTH" = "$EXPECT_A" ]; then
  if [ "$M1_C_PROBE" = "<absent>" ]; then
    res MITIGATED M1b-mcp-cel-error-layered "remove list still applies when replace errors, nothing else leaked: $M1_SUM"
  else
    res PARTIAL M1b-mcp-cel-error-layered "remove list still applies when replace errors, but other headers leak: $M1_SUM"
  fi
else
  res NOT-MITIGATED M1b-mcp-cel-error-layered "$M1_SUM"
fi
m1_mcp m1-layered.yaml M1-mcp-layered
if [ "$M1_C_AUTH" = "<absent>" ] && [ "$M1_C_PROBE" = "<absent>" ] && [ "$M1_A_AUTH" = "$EXPECT_A" ] && [ "$M1_CALLS_OK" = 1 ]; then
  res MITIGATED M1-mcp-layered "remove + replace together both apply: $M1_SUM"
else
  res NOT-MITIGATED M1-mcp-layered "$M1_SUM"
fi

# ---- LLM route
llm_probe() { # template label [extra curl args]
  local t="$1" label="$2"; shift 2
  cfg "$t" "$W/llm.yaml"; reset_logs
  start_gw "$W/llm.yaml" 4301 || { res FAIL "$label" "gateway did not start: $(gw_log | tail -n 2 | tr '\n' ' ' | cut -c1-300)"; return 1; }
  LLM_CODE="$(curl -s -o "$OUT/$label-response.json" -w '%{http_code}' --max-time 10 http://127.0.0.1:4301/v1/messages \
    -H 'content-type: application/json' -H 'anthropic-version: 2023-06-01' -H 'x-api-key: client-key' \
    -H "Authorization: Bearer $CLIENT_TOK" -H 'Cookie: session=client-cookie' -H 'x-probe: probe-1' "$@" \
    --data-binary '{"model":"claude-test","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}')"
  stop_gw
  cp "$W/up.log" "$OUT/$label-upstream.jsonl"
  LLM_NAMES="$(hdr_names "$W/up.log")"
  LLM_KEY="$(q "$W/up.log" distinct x-api-key)"; LLM_COOKIE="$(q "$W/up.log" distinct cookie)"
  LLM_PROBE="$(q "$W/up.log" distinct x-probe)"; LLM_AUTH="$(q "$W/up.log" distinct authorization)"
  LLM_BETA="$(q "$W/up.log" distinct anthropic-beta)"
  LLM_SUM="http=$LLM_CODE upstream x-api-key=[$LLM_KEY] authorization=[$LLM_AUTH] cookie=[$LLM_COOKIE] x-probe=[$LLM_PROBE] anthropic-beta=[$LLM_BETA]"
  { echo "$LLM_SUM"; echo "upstream headers: $LLM_NAMES"; } > "$OUT/$label-summary.txt"
}
llm_probe m1-llm-baseline.yaml M1-llm-baseline
res INFO M1-llm-baseline "$LLM_SUM"
llm_probe m1a-llm-remove.yaml M1a-llm
if [ "$LLM_CODE" = 200 ] && [ "$LLM_KEY" = "$KEY_LLM" ] && [ "$LLM_COOKIE" = "<absent>" ] && [ "$LLM_PROBE" = "<absent>" ] && [ "$LLM_AUTH" = "<absent>" ]; then
  res MITIGATED M1a-llm "llm.policies.transformations.request.remove works, injected key kept: $LLM_SUM"
else
  res NOT-MITIGATED M1a-llm "$LLM_SUM"
fi
llm_probe m1b-llm-allowlist.yaml M1b-llm
S1="$LLM_SUM"; OK1=0
[ "$LLM_CODE" = 200 ] && [ "$LLM_KEY" = "$KEY_LLM" ] && [ "$LLM_COOKIE" = "<absent>" ] && [ "$LLM_PROBE" = "<absent>" ] && [ "$LLM_AUTH" = "<absent>" ] && [ "$LLM_BETA" = "<absent>" ] && OK1=1
llm_probe m1b-llm-allowlist.yaml M1b-llm-optional -H 'anthropic-beta: beta-test'
OK2=0
[ "$LLM_CODE" = 200 ] && [ "$LLM_KEY" = "$KEY_LLM" ] && [ "$LLM_PROBE" = "<absent>" ] && [ "$LLM_BETA" = "beta-test" ] && OK2=1
if [ "$OK1" = 1 ] && [ "$OK2" = 1 ]; then
  res MITIGATED M1b-llm "llm.policies.transformations.conditional + replace allowlist; optional anthropic-beta passes only when sent. Without: $S1 | with: $LLM_SUM"
else
  res NOT-MITIGATED M1b-llm "without beta ok=$OK1: $S1 | with beta ok=$OK2: $LLM_SUM"
fi

# ======================================================================================
# M2: egress port pinning
# ======================================================================================
P=http://127.0.0.1:4320
ONLINE=0
curl -s -o /dev/null --max-time 6 https://example.com/ && ONLINE=1
egress_cfg() { # template dest hosts allow
  sed -e "s#@HOSTS@#$3#" -e "s#@ALLOW@#${4:-false}#" "$1" > "$2"
}
s_client_port() { # connect-host:port sni -> one-line outcome
  echo | timeout 8 openssl s_client -proxy 127.0.0.1:4320 -connect "$1" -servername "$2" 2>&1 \
    | grep -E 'CONNECTED|subject=|Verification|error|unexpected eof|wrong version' | head -n 3 | tr '\n' ' '
}
if [ "$ONLINE" = 1 ]; then
  # baseline (unpinned config from reload-egress): port 80 is dialled
  egress_cfg "$ROOT/reload-egress/configs/egress.yaml" "$W/eg-base.yaml" example.com
  sed -i -e 's/19200/19300/;s/19201/19301/;s/19202/19302/;s/4220/4320/' "$W/eg-base.yaml"
  if start_gw "$W/eg-base.yaml" 4320; then
    s_client_port example.com:80 example.com > "$OUT/M2-baseline-port80.txt"
    sleep 0.3; stop_gw M2-baseline-gw.log
    if grep -q 'endpoint=example.com:80 ' "$OUT/M2-baseline-gw.log"; then
      res INFO M2-baseline "reproduced: unpinned config dials example.com:80"
    else
      res INFO M2-baseline "NOT reproduced: $(tail -n 2 "$OUT/M2-baseline-gw.log" | cut -c1-200 | tr '\n' ' ')"
    fi
  else
    res INFO M2-baseline "gateway did not start"
  fi
fi

egress_cfg "$HERE/configs/egress-pinned.yaml" "$W/eg-pin.yaml" "example.com" false
if ! start_gw "$W/eg-pin.yaml" 4320; then
  res FAIL M2 "pinned gateway did not start: $(gw_log | tail -n 3 | tr '\n' ' ' | cut -c1-300)"
else
  cp "$W/eg-pin.yaml" "$OUT/M2-config.yaml"
  curl -sS -m 8 -x $P https://example.com:8443/ -o /dev/null > "$OUT/M2-port8443.txt" 2>&1; RC8443=$?
  s_client_port example.com:80 example.com > "$OUT/M2-port80.txt"
  curl -sS -m 8 -x $P https://example.com:22/ -o /dev/null > "$OUT/M2-port22.txt" 2>&1; RC22=$?
  curl -sS -m 8 -x $P https://example.org/ -o /dev/null > "$OUT/M2-other-host.txt" 2>&1; RCORG=$?
  if [ "$ONLINE" = 1 ]; then
    CODE443="$(curl -s -m 10 -x $P https://example.com/ -o /dev/null -w '%{http_code}')"
  else
    CODE443=offline
  fi
  sleep 0.3; gw_log > "$OUT/M2-gw.log"; stop_gw
  DIAL_BAD="$(grep -c 'endpoint=example.com:\(80\|8443\|22\) ' "$OUT/M2-gw.log")"
  REFUSED="$(grep -c 'invalid host:port' "$OUT/M2-gw.log")"
  EVID="curl :8443 rc=$RC8443 ($(head -c 90 "$OUT/M2-port8443.txt" | tr '\n' ' ')); curl :22 rc=$RC22; s_client :80 [$(cat "$OUT/M2-port80.txt")]; non-443 dials=$DIAL_BAD; gateway refusals 'invalid host:port' x$REFUSED; example.org rc=$RCORG; https://example.com/ http=$CODE443"
  if [ "$RC8443" != 0 ] && [ "$RC22" != 0 ] && [ "$DIAL_BAD" = 0 ] && [ "$REFUSED" -ge 3 ] && [ "$RCORG" != 0 ] && { [ "$CODE443" = 200 ] || [ "$CODE443" = offline ]; }; then
    if [ "$CODE443" = offline ]; then
      res PARTIAL M2 "refusal works offline; the https://example.com/ success check SKIPPED (offline): $EVID"
    else
      res MITIGATED M2 "dynamic.target CEL on destination.port refuses non-443, allowed host still 200: $EVID"
    fi
  else
    res NOT-MITIGATED M2 "$EVID"
  fi
fi

# alternative: explicit host backend (pins, does not refuse)
if [ "$ONLINE" = 1 ]; then
  cp "$HERE/configs/egress-pinned-host.yaml" "$W/eg-host.yaml"
  if start_gw "$W/eg-host.yaml" 4320; then
    curl -sS -m 10 -x $P https://example.com:8443/ -o /dev/null -w '%{http_code}' > "$OUT/M2-alt-port8443.txt" 2>&1
    sleep 0.3; gw_log > "$OUT/M2-alt-gw.log"; stop_gw
    if grep -q 'endpoint=example.com:443 ' "$OUT/M2-alt-gw.log" && ! grep -q 'endpoint=example.com:8443' "$OUT/M2-alt-gw.log"; then
      res PARTIAL M2-alt-host-backend "'host: example.com:443' backend dials 443 whatever port the client asked (CONNECT :8443 -> http=$(cat "$OUT/M2-alt-port8443.txt")): pins, does not refuse"
    else
      res NOT-MITIGATED M2-alt-host-backend "$(tail -n 2 "$OUT/M2-alt-gw.log" | cut -c1-250 | tr '\n' ' ')"
    fi
  else
    res FAIL M2-alt-host-backend "gateway did not start"
  fi
fi

# loopback / link-local refusal in the pinned config
LB_HOSTS="localhost"
[ "$ONLINE" = 1 ] && LB_HOSTS="localhost, 127.0.0.1.sslip.io, 169.254.169.254.sslip.io"
lb_run() { # allow label
  egress_cfg "$HERE/configs/egress-pinned.yaml" "$W/eg-lb.yaml" "$LB_HOSTS" "$1"
  start_gw "$W/eg-lb.yaml" 4320 || { res FAIL "$2" "gateway did not start"; return 1; }
  for h in $(echo "$LB_HOSTS" | tr -d ','); do
    s_client_port "$h:443" "$h" > "$OUT/$2-$h.txt"
  done
  sleep 0.3; gw_log > "$OUT/$2-gw.log"; stop_gw
}
lb_run false M2-loopback
PROH="$(grep -c 'prohibited address' "$OUT/M2-loopback-gw.log")"
NHOSTS="$(echo "$LB_HOSTS" | tr ',' '\n' | wc -l)"
lb_run true M2-loopback-control
CTRL="$(grep -c 'prohibited address' "$OUT/M2-loopback-control-gw.log")"
if [ "$PROH" -ge "$NHOSTS" ] && [ "$CTRL" = 0 ]; then
  res MITIGATED M2-loopback "pinned config still refuses names resolving to loopback/link-local ($PROH of $NHOSTS 'prohibited address'); control with allowDynamicLoopback=true: 0 refusals (hosts: $LB_HOSTS)"
else
  res NOT-MITIGATED M2-loopback "prohibited=$PROH of $NHOSTS, control prohibited=$CTRL; $(grep -h 'error' "$OUT/M2-loopback-gw.log" | head -n 2 | cut -c1-250 | tr '\n' ' ')"
fi

# ======================================================================================
# M3: admin exposure
# ======================================================================================
# baseline: no config block at all (defaults)
printf '%s\n' 'binds:' '- port: 4300' '  listeners:' '  - routes:' '    - backends:' '      - mcp:' '          targets:' '          - name: c' '            mcp: {host: 127.0.0.1, port: 4313, path: /mcp}' > "$W/m3-default.yaml"
if start_gw "$W/m3-default.yaml" 4300; then
  SOCK="$(gw_sockets)"; ss -ltnp 2>/dev/null | grep "pid=$GW_PID," > "$OUT/M3-default-ss.txt"
  res INFO M3-baseline "default listening sockets: $SOCK"
  stop_gw
else
  res INFO M3-baseline "default config did not start (port clash?): $(gw_log | tail -n 2 | tr '\n' ' ' | cut -c1-250)"
  stop_gw
fi

cfg m3-admin-off.yaml "$W/m3.yaml"
if ! start_gw "$W/m3.yaml" 4300; then
  res FAIL M3-admin "gateway did not start: $(gw_log | tail -n 3 | tr '\n' ' ' | cut -c1-300)"
else
  SOCK_ALL="$(gw_sockets)"; ss -ltnp 2>/dev/null | grep "pid=$GW_PID," > "$OUT/M3-adminoff-ss.txt"
  SOCK="$(echo "$SOCK_ALL" | tr ' ' '\n' | grep -v ':4300$' | tr '\n' ' ')"   # without the data-plane listener
  DATA_SOCK="$(echo "$SOCK_ALL" | tr ' ' '\n' | grep ':4300$')"
  ADMIN19300=closed; (exec 3<>/dev/tcp/127.0.0.1/19300) 2>/dev/null && ADMIN19300=open
  DUMPCODE="$(curl -s -o /dev/null -w '%{http_code}' --max-time 3 http://127.0.0.1:19300/config_dump)"
  READY="$(curl -s -o /dev/null -w '%{http_code}' --max-time 3 http://127.0.0.1:19301/healthz/ready)"
  STATS="$(curl -s -o /dev/null -w '%{http_code}' --max-time 3 http://127.0.0.1:19302/metrics)"
  EXTIP="$(hostname -I | awk '{print $1}')"; EXT_READY=n/a; EXT_STATS=n/a
  if [ -n "$EXTIP" ]; then
    EXT_READY="$(curl -s -o /dev/null -w '%{http_code}' --max-time 3 "http://$EXTIP:19301/healthz/ready")"
    EXT_STATS="$(curl -s -o /dev/null -w '%{http_code}' --max-time 3 "http://$EXTIP:19302/metrics")"
  fi
  mcp_init; tools_list "$SID" > "$OUT/M3-tools-before.json"; N1="$(tool_names < "$OUT/M3-tools-before.json")"
  # hot reload with admin off: add target d
  LOADS="$(grep -c 'loaded config' "$W/gw.log")"
  cp "$W/m3.yaml" "$W/m3.new"
  printf '%s\n' '          - name: d' '            mcp: {host: 127.0.0.1, port: 4313, path: /mcp}' >> "$W/m3.new"
  mv "$W/m3.new" "$W/m3.yaml"
  for _ in $(seq 1 30); do [ "$(grep -c 'loaded config' "$W/gw.log")" -gt "$LOADS" ] && break; sleep 0.2; done
  mcp_init; tools_list "$SID" > "$OUT/M3-tools-after.json"; N2="$(tool_names < "$OUT/M3-tools-after.json")"
  gw_log > "$OUT/M3-adminoff-gw.log"
  stop_gw
  EVID="management sockets=[$SOCK] (data-plane listener is $DATA_SOCK); 19300=$ADMIN19300 config_dump http=$DUMPCODE; readiness 127.0.0.1=$READY, on $EXTIP=$EXT_READY; stats 127.0.0.1=$STATS, on $EXTIP=$EXT_STATS; tools before=[$N1] after reload=[$N2]"
  NSOCK="$(echo "$SOCK" | tr ' ' '\n' | grep -vc '^$')"
  if [ "$ADMIN19300" = closed ] && [ "$READY" = 200 ] && [ "$STATS" = 200 ] && [ "$NSOCK" = 2 ] \
     && ! echo "$SOCK" | grep -q '0.0.0.0\|\*:\|\[::\]' \
     && has "$N2" d_echo && ! has "$N1" d_echo && [ "$EXT_READY" != 200 ] && [ "$EXT_STATS" != 200 ]; then
    res MITIGATED M3-admin-off "config.adminAddr: \"off\" + loopback readinessAddr/statsAddr: $EVID"
  else
    res NOT-MITIGATED M3-admin-off "$EVID"
  fi
fi

# ---- stdio credential without it sitting in the config text
mkdir -p "$W/secrets"; printf %s "$TOKEN_S" > "$W/secrets/stdio_token"; chmod 0400 "$W/secrets/stdio_token"
stdio_run() { # template label [ENV=val ...]; sets S_ENV, S_DUMP_HITS, S_CFG_HITS, S_GWENV_HITS
  local t="$1" label="$2"; shift 2
  cfg "$t" "$W/m3s.yaml"
  if ! start_gw "$W/m3s.yaml" 4300 "$@" GW_CANARY_SECRET=canary-test-not-a-real-secret; then
    S_ENV="gateway did not start: $(gw_log | tail -n 2 | tr '\n' ' ' | cut -c1-250)"; S_DUMP_HITS=-1; S_CFG_HITS=-1; S_GWENV_HITS=-1; stop_gw; return 1
  fi
  mcp_init; call_tool "$SID" s_env_probe > "$OUT/$label-probe.json"
  S_ENV="$(python3 -c 'import sys,json
d=json.load(open(sys.argv[1])); r=json.loads(d["result"]["content"][0]["text"])
n=r["env_names"]; print("upstream_token_matches=%s child_env_count=%d unrelated_gateway_vars_seen=[%s]" % (r["upstream_token_matches"], len(n), ",".join(x for x in n if x in ("TOKEN_A","GW_CANARY_SECRET"))))' "$OUT/$label-probe.json" 2>&1 | head -c 400)"
  python3 -c 'import sys,json
d=json.load(open(sys.argv[1])); print(d["result"]["content"][0]["text"])' "$OUT/$label-probe.json" > "$OUT/$label-probe-text.json" 2>&1
  curl -s --max-time 3 http://127.0.0.1:19300/config_dump > "$OUT/$label-config_dump.json"
  S_DUMP_HITS="$(grep -c "$TOKEN_S" "$OUT/$label-config_dump.json")"
  S_CFG_HITS="$(grep -c "$TOKEN_S" "$W/m3s.yaml")"
  S_GWENV_HITS="$(tr '\0' '\n' < /proc/$GW_PID/environ | grep -c "$TOKEN_S")"
  stop_gw "$label-gw.log"
}
stdio_run m3-stdio-env-expanded.yaml M3-stdio-expanded TOKEN_S=$TOKEN_S
res INFO M3-stdio-expanded "env: {UPSTREAM_TOKEN: \"\${TOKEN_S}\"}: token in config text=$S_CFG_HITS, in config_dump lines=$S_DUMP_HITS, in gateway process env=$S_GWENV_HITS; child: $S_ENV"
stdio_run m3-stdio-inherit.yaml M3-stdio-inherit UPSTREAM_TOKEN=$TOKEN_S TOKEN_A=$TOKEN_A
if has "$S_ENV" 'upstream_token_matches=True' && [ "$S_CFG_HITS" = 0 ] && [ "$S_DUMP_HITS" = 0 ]; then
  if has "$S_ENV" TOKEN_A || has "$S_ENV" GW_CANARY_SECRET; then
    res PARTIAL M3-stdio-inherit "clear_env:false, no env block: token not in config text ($S_CFG_HITS) or dump ($S_DUMP_HITS), but the child inherits the whole gateway env: $S_ENV"
  else
    res MITIGATED M3-stdio-inherit "token not in config or dump and no extra env leaked: $S_ENV"
  fi
else
  res NOT-MITIGATED M3-stdio-inherit "config hits=$S_CFG_HITS dump hits=$S_DUMP_HITS; child: $S_ENV"
fi
stdio_run m3-stdio-wrapper.yaml M3-stdio-wrapper
if has "$S_ENV" 'upstream_token_matches=True' && [ "$S_CFG_HITS" = 0 ] && [ "$S_DUMP_HITS" = 0 ] && [ "$S_GWENV_HITS" = 0 ] \
   && ! has "$S_ENV" TOKEN_A && ! has "$S_ENV" GW_CANARY_SECRET; then
  res MITIGATED M3-stdio-wrapper "cmd: sh -c 'UPSTREAM_TOKEN=\$(cat file) exec python3 ...': token in config=$S_CFG_HITS, dump=$S_DUMP_HITS, gateway env=$S_GWENV_HITS; child: $S_ENV"
else
  res NOT-MITIGATED M3-stdio-wrapper "config hits=$S_CFG_HITS dump hits=$S_DUMP_HITS gwenv=$S_GWENV_HITS; child: $S_ENV"
fi

# ======================================================================================
# M4: read-only config directory and Kubernetes-style secret mount
# ======================================================================================
# ---- M4a
m4a_run() { # label [VAR=val]; config dir read-only
  local label="$1"; shift
  local d="$W/ro-$label"; mkdir -p "$d"; cp "$HERE/configs/m4-ro.yaml" "$d/config.yaml"
  chmod a-w "$d/config.yaml" "$d"
  : > "$W/gw.log"
  env "$@" "$BIN" -f "$d/config.yaml" > "$W/gw.log" 2>&1 &
  GW_PID=$!
  M4A_UP=0; wait_port 4300 && M4A_UP=1
  M4A_KEYFILE=no; [ -e "$d/config.session.key" ] && M4A_KEYFILE=yes
  M4A_SERVES=0
  if [ "$M4A_UP" = 1 ]; then
    mcp_init; tools_list "$SID" > "$OUT/M4a-$label-tools.json"
    has "$(tool_names < "$OUT/M4a-$label-tools.json")" c_echo && M4A_SERVES=1
  fi
  M4A_ALIVE=no; kill -0 "$GW_PID" 2>/dev/null && M4A_ALIVE=yes
  M4A_DIR="$(ls -ld "$d" | awk '{print $1}')"
  { gw_log; echo "dir perms $M4A_DIR; files: $(ls "$d" | tr '\n' ' ')"; } > "$OUT/M4a-$label-gw.log"
  stop_gw
  M4A_LINES="$(grep -v 'request gateway' "$OUT/M4a-$label-gw.log" | grep -i 'session\|read-only\|permission\|denied\|error\|warn' | head -n 2 | cut -c1-260 | tr '\n' ' ')"
}
if [ "$(id -u)" = 0 ]; then
  res SKIP M4a "running as root: directory permissions would not bind the process"
else
  # what the write actually is: start from a writable copy and diff the config file afterwards
  mkdir -p "$W/rw"; cp "$HERE/configs/m4-ro.yaml" "$W/rw/config.yaml"; cp "$W/rw/config.yaml" "$W/rw/config.before"
  if start_gw "$W/rw/config.yaml" 4300 FOO=bar; then
    sleep 0.5; stop_gw M4a-writable-gw.log
    diff "$W/rw/config.before" "$W/rw/config.yaml" | sed "s/[0-9a-f]\{64\}/<64-hex>/" > "$OUT/M4a-writable-config.diff"
    ls "$W/rw" > "$OUT/M4a-writable-files.txt"
    res INFO M4a-writable-baseline "writable dir: files after start=[$(tr '\n' ' ' < "$OUT/M4a-writable-files.txt")]; config file changed=$([ -s "$OUT/M4a-writable-config.diff" ] && echo yes || echo no); added lines: $(grep '^>' "$OUT/M4a-writable-config.diff" | sed 's/[0-9a-f]\{64\}/<64-hex>/' | tr '\n' ' ' | cut -c1-200)"
  fi
  m4a_run nokey FOO=bar
  res INFO M4a-readonly-nokey "no SESSION_KEY: up=$M4A_UP alive=$M4A_ALIVE serves=$M4A_SERVES keyfile_written=$M4A_KEYFILE dir=$M4A_DIR log: $M4A_LINES"
  KEYHEX="$(openssl rand -hex 32)"   # random per run; not a real secret
  m4a_run env "SESSION_KEY=$KEYHEX"
  EK="up=$M4A_UP serves=$M4A_SERVES keyfile_written=$M4A_KEYFILE dir=$M4A_DIR log: $M4A_LINES"
  if [ "$M4A_UP" = 1 ] && [ "$M4A_SERVES" = 1 ] && [ "$M4A_KEYFILE" = no ] && ! grep -q 'generated a session key' "$OUT/M4a-env-gw.log"; then
    res MITIGATED M4a "read-only config dir + env SESSION_KEY=<64 hex chars, openssl rand -hex 32>: starts, serves, no key file written, no generate warning: $EK"
  elif [ "$M4A_UP" = 1 ] && [ "$M4A_SERVES" = 1 ]; then
    res PARTIAL M4a "starts and serves from a read-only dir but: $EK"
  else
    res NOT-MITIGATED M4a "with SESSION_KEY: $EK"
  fi
fi

# ---- M4b: Kubernetes secret volume layout
SEC="$W/secret"; mkdir -p "$SEC/..2026_12_18_a"
printf %s "$TOKEN_B1" > "$SEC/..2026_12_18_a/token"
ln -s ..2026_12_18_a "$SEC/..data"; ln -s ..data/token "$SEC/token"
ls -la "$SEC" > "$OUT/M4b-layout-before.txt"
reset_logs
cfg m4-k8s-secret.yaml "$W/m4b.yaml"
if ! start_gw "$W/m4b.yaml" 4300; then
  res FAIL M4b "gateway did not start: $(gw_log | tail -n 3 | tr '\n' ' ' | cut -c1-300)"
else
  mcp_init; SIDB="$SID"
  tools_list "$SIDB" > /dev/null; call_tool "$SIDB" b_echo > "$OUT/M4b-call-before.json"
  BEFORE="$(q "$W/sb.log" distinct authorization tools/call)"
  LOADS="$(grep -c 'loaded config' "$W/gw.log")"
  # kubelet-style rotation: new timestamped dir, then atomic swap of ..data
  mkdir "$SEC/..2026_12_18_b"; printf %s "$TOKEN_B2" > "$SEC/..2026_12_18_b/token"
  ln -sfn ..2026_12_18_b "$SEC/..data_tmp"; T0=$(now); mv -T "$SEC/..data_tmp" "$SEC/..data"
  ls -la "$SEC" > "$OUT/M4b-layout-after.txt"
  SEEN=""; EXTRA=""
  for _ in $(seq 1 20); do
    call_tool "$SIDB" b_echo > "$OUT/M4b-call-after.json"
    if [ "$(q "$W/sb.log" has "$TOKEN_B2")" = 1 ]; then SEEN="$(elapsed "$T0" "$(now)")"; break; fi
    sleep 0.25
  done
  if [ -z "$SEEN" ]; then
    # keep watching, then touch the config, to learn whether anything picks the new token up
    for _ in $(seq 1 40); do
      sleep 0.5; call_tool "$SIDB" b_echo > /dev/null
      if [ "$(q "$W/sb.log" has "$TOKEN_B2")" = 1 ]; then SEEN="$(elapsed "$T0" "$(now)")"; EXTRA=" (late, not within 5 s)"; break; fi
    done
    if [ -z "$SEEN" ]; then
      touch "$W/m4b.yaml"; sleep 1.5; call_tool "$SIDB" b_echo > /dev/null
      [ "$(q "$W/sb.log" has "$TOKEN_B2")" = 1 ] && EXTRA=" (only after touching the config file)"
    fi
  fi
  RELOADED=$(( $(grep -c 'loaded config' "$W/gw.log") - LOADS ))
  OLDOK=0; has "$(cat "$OUT/M4b-call-after.json")" "b echo" && OLDOK=1
  AFTER="$(q "$W/sb.log" distinct authorization tools/call)"
  gw_log > "$OUT/M4b-gw.log"; cp "$W/sb.log" "$OUT/M4b-stub-b.jsonl"
  stop_gw
  EVID="before=[$BEFORE] after=[$AFTER] reloads logged=$RELOADED seen_after=${SEEN:-never}s old session ok=$OLDOK$EXTRA"
  if [ -n "$SEEN" ] && [ -z "$EXTRA" ] && awk -v s="$SEEN" 'BEGIN{exit !(s<=5)}' && [ "$OLDOK" = 1 ]; then
    res MITIGATED M4b "{file: .../token} through a ..data symlink swap is picked up: $EVID"
  elif [ -n "$SEEN" ] || [ -n "$EXTRA" ]; then
    res PARTIAL M4b "rotation by ..data symlink swap picked up but not within 5 s: $EVID"
  else
    res NOT-MITIGATED M4b "symlink-swap rotation not picked up: $EVID"
  fi
fi

echo "--- done; evidence in $OUT"
exit 0
