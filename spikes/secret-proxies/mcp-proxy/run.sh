#!/usr/bin/env bash
# Spike: real agentgateway v1.8.1 in front of fake MCP servers (checks 3, 4, 5b).
# Config and key files are copied to a Linux tmpdir because inotify does not work on /mnt/c.
# Ports: gateway listener 4100, admin/readiness/stats 19100-19102, stubs 4111-4125.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
OUT="$ROOT/out/mcp-proxy"
rm -rf "$OUT"; mkdir -p "$OUT"
BIN="${AGENTGATEWAY_BIN:-}"
if [ -n "$BIN" ]; then
  [ -x "$BIN" ] || { echo "FAIL setup: AGENTGATEWAY_BIN is set but $BIN is not an executable file"; exit 1; }
else
  BIN="$("$ROOT/scripts/fetch-agentgateway.sh" | tail -n1)" \
    && [ -x "$BIN" ] || { echo "FAIL setup: scripts/fetch-agentgateway.sh could not provide the binary"; exit 1; }
fi
IMAGE=ghcr.io/agentgateway/agentgateway:v0.0.0-alpha.e739a55b   # main build after PR #4861
W="$(mktemp -d)"
PIDS=(); CID=""; CFGDIRS=()
TOKEN_A=tok-test-a-not-a-real-token
TOKEN_B1=tok-test-b-not-a-real-token
TOKEN_B2=tok-test-b2-not-a-real-token
TOKEN_S=tok-test-s-not-a-real-token
CLIENT_TOK=tok-client-supplied
GW=http://127.0.0.1:4100/

cleanup() {
  [ -n "$CID" ] && docker rm -f "$CID" >/dev/null 2>&1
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done
  wait 2>/dev/null
  rm -rf "$W" "${CFGDIRS[@]}"
}
trap cleanup EXIT

check() { # id verdict(PASS|FAIL|SKIP) evidence
  echo "$2 $1: $3"; echo "$2 $1: $3" >> "$OUT/results.txt"
}
q() { python3 "$HERE/stubs/q.py" "$@"; }
spawn() { "$@" & PIDS+=($!); }          # background a process we own
GW_PID=""
stop_gw() { kill "$GW_PID" 2>/dev/null; wait "$GW_PID" 2>/dev/null; GW_PID=""; sleep 0.5; }
wait_port() { for _ in $(seq 1 50); do curl -s -o /dev/null --max-time 1 "http://127.0.0.1:$1/" && return 0; sleep 0.2; done; return 1; }

cp "$HERE"/stubs/*.py "$W/"
printf '%s' "$TOKEN_B1" > "$W/token_b"
printf '%s' "fake-client-secret-not-real" > "$W/client_secret"
sed "s#@W@#$W#g" "$HERE/config.yaml" > "$W/config.yaml"
sed -e "s#@W@#$W#g" -e "s#@STUB@#127.0.0.1#g" "$HERE/config-oauth.yaml" > "$W/config-oauth.yaml"

INIT='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"curl-spike","version":"0"}}}'
NOTIF='{"jsonrpc":"2.0","method":"notifications/initialized"}'
H_JSON=(-H 'content-type: application/json' -H 'accept: application/json, text/event-stream')
ID=10
rpc() { # sid body [extra curl args] -> JSON body on stdout (SSE "data:" unwrapped); headers in $W/rpc.hdr
  local sid="$1" body="$2"; shift 2
  local sidh=(); [ -n "$sid" ] && sidh=(-H "mcp-session-id: $sid")
  curl -s -D "$W/rpc.hdr" -X POST "$GW" "${H_JSON[@]}" "${sidh[@]}" "$@" --data-binary "$body" \
    | sed -n -e '/^data: /{s///;p;d}' -e '/^{/p'
}
mcp_init() { # extra curl args; sets SID, writes $W/init.out
  rpc "" "$INIT" "$@" > "$W/init.out"
  SID="$(grep -i '^mcp-session-id:' "$W/rpc.hdr" | awk '{print $2}' | tr -d '\r')"
  rpc "$SID" "$NOTIF" "$@" > /dev/null
}
tools_list() { ID=$((ID+1)); rpc "$1" "{\"jsonrpc\":\"2.0\",\"id\":$ID,\"method\":\"tools/list\"}" "${@:2}"; }
call_tool() { # sid tool [extra curl args]
  ID=$((ID+1))
  rpc "$1" "{\"jsonrpc\":\"2.0\",\"id\":$ID,\"method\":\"tools/call\",\"params\":{\"name\":\"$2\",\"arguments\":{\"text\":\"hi-$ID\"}}}" "${@:3}"
}
tool_names() { python3 -c 'import sys,json
try: print(" ".join(sorted(t["name"] for t in json.loads(sys.stdin.read())["result"]["tools"])))
except Exception as e: print("PARSE-ERROR", e)'; }
has() { grep -q -- "$2" <<< "$1"; }
reset_logs() { for f in "$W"/s41*.log; do : > "$f"; done; }

# ======================================================================================
# Part 1: oauthClientCredentials (checks 4a on v1.8.1, 4b on a post-v1.8.1 image)
# ======================================================================================
{ echo "# schema backendAuth variants at v1.8.1";
  curl -sf https://raw.githubusercontent.com/agentgateway/agentgateway/v1.8.1/schema/config.md \
    | grep -o '<BackendAuth>\.[A-Za-z]*`' | sort -u
  echo "# oauth-like mentions"; curl -sf https://raw.githubusercontent.com/agentgateway/agentgateway/v1.8.1/schema/config.md \
    | grep -ci 'clientCredentials\|client_credentials'
} > "$OUT/4a-schema-v1.8.1.txt" 2>&1
cp "$W/config-oauth.yaml" "$OUT/4a-config-oauth.yaml"
timeout 10 "$BIN" -f "$W/config-oauth.yaml" > "$OUT/4a-v1.8.1-load.txt" 2>&1
RC=$?
echo "exit=$RC" >> "$OUT/4a-v1.8.1-load.txt"
ERR="$(grep -iE 'error|unknown|invalid' "$OUT/4a-v1.8.1-load.txt" | head -n 3 | tr '\n' ' ' | cut -c1-400)"
if [ "$RC" -ne 0 ] && [ "$RC" -ne 124 ]; then
  check 4a-no-client-credentials PASS "v1.8.1 rejects oauthClientCredentials (exit $RC): $ERR"
else
  check 4a-no-client-credentials FAIL "v1.8.1 accepted oauthClientCredentials (exit $RC)"
fi

# ---- 4b: post-v1.8.1 container image
if ! command -v docker >/dev/null 2>&1; then
  check 4b-oauth-grant SKIP "docker not available"
elif ! { docker image inspect "$IMAGE" >/dev/null 2>&1 || docker pull -q "$IMAGE" > "$OUT/4b-pull.txt" 2>&1; }; then
  check 4b-oauth-grant SKIP "image $IMAGE not obtainable (see 4b-pull.txt)"
else
  docker image inspect "$IMAGE" --format '{{.Id}} entrypoint={{.Config.Entrypoint}} size={{.Size}}' > "$OUT/4b-image.txt" 2>&1
  : > "$W/oauth60.log"; : > "$W/oauth4.log"; : > "$W/oauthpost.log"
  spawn python3 "$W/fake_oauth.py" 4120 "$W/oauth60.log" 60
  spawn python3 "$W/fake_oauth.py" 4122 "$W/oauth4.log" 20
  spawn python3 "$W/fake_oauth.py" 4125 "$W/oauthpost.log" 60
  spawn python3 "$W/fake_mcp_http.py" 4121 "$W/s4121.log" o
  spawn python3 "$W/fake_mcp_http.py" 4123 "$W/s4123.log" r
  spawn python3 "$W/fake_mcp_http.py" 4124 "$W/s4124.log" p
  # Docker here is colima (a VM): --network host is the VM's host network, not WSL's, and bind
  # mounts must live under $HOME. So publish the listener port and reach the stubs through
  # host.docker.internal.
  CFGD="$(mktemp -d -p "$HOME/.cache")"; CFGDIRS+=("$CFGD")
  sed -e "s#@W@#/cfg#g" -e "s#@STUB@#host.docker.internal#g" "$HERE/config-oauth.yaml" > "$CFGD/config.yaml"
  cp "$W/client_secret" "$CFGD/client_secret"
  CID="$(docker run -d -p 127.0.0.1:4100:4100 --user "$(id -u):$(id -g)" -v "$CFGD:/cfg" "$IMAGE" -f /cfg/config.yaml 2>"$OUT/4b-run.err")"
  if wait_port 4100; then
    docker logs "$CID" > "$OUT/4b-container-start.log" 2>&1
    GW=http://127.0.0.1:4100/
    mcp_init; echo "$(cat "$W/init.out")" > "$OUT/4b-init.json"
    for i in 1 2 3; do call_tool "$SID" o_echo > "$OUT/4b-call-o-$i.json"; done
    call_tool "$SID" p_echo > "$OUT/4b-call-p.json"
    call_tool "$SID" r_echo > "$OUT/4b-call-r-1.json"
    cp "$W/oauth60.log" "$OUT/4b-oauth-o-grants.jsonl"; cp "$W/oauthpost.log" "$OUT/4b-oauth-p-grants.jsonl"
    cp "$W/oauth4.log" "$OUT/4b-oauth-r-grants-before-expiry.jsonl"
    G_O="$(q "$W/oauth60.log" count)"; REQ_O="$(q "$W/s4121.log" count)"
    G_R1="$(q "$W/oauth4.log" count)"
    GRANT_LINE="$(head -n1 "$W/oauth60.log" | python3 -c 'import sys,json
l=sys.stdin.read().strip()
if l:
    r=json.loads(l); import base64
    a=r["authorization"]; u=base64.b64decode(a.split()[1]).decode().split(":")[0] if a.lower().startswith("basic ") else "<none>"
    print("path=%s grant_type=%s auth=%s basic_user=%s scope=%s secret_in_form=%s" % (r["path"],r["grant_type"],r["client_auth_method"],u,r["form"].get("scope"),"client_secret" in r["form"]))')"
    AUTH_O="$(q "$W/s4121.log" distinct authorization)"
    echo "$GRANT_LINE" > "$OUT/4b-grant-summary.txt"
    if [ "$G_O" -ge 1 ] && has "$GRANT_LINE" "grant_type=client_credentials"; then
      check 4b-oauth-grant PASS "main build did a grant: $GRANT_LINE"
    else
      check 4b-oauth-grant FAIL "no client_credentials grant seen (grants=$G_O); see container log"
    fi
    if [ "$AUTH_O" = "Bearer at-test-not-a-real-token" ]; then
      check 4b-token-attached PASS "upstream saw: $AUTH_O"
    else
      check 4b-token-attached FAIL "upstream saw: $AUTH_O"
    fi
    if [ "$G_O" = 1 ] && [ "$REQ_O" -gt 1 ]; then
      check 4b-cache PASS "$REQ_O upstream requests to target o, $G_O grant"
    else
      check 4b-cache FAIL "$REQ_O upstream requests to target o, $G_O grants"
    fi
    PMETH="$(python3 -c 'import json,sys
rs=[json.loads(l) for l in open(sys.argv[1]) if l.strip()]
print(rs[-1]["client_auth_method"] if rs else "<no grant>")' "$W/oauthpost.log")"
    if [ "$PMETH" = client_secret_post ]; then check 4b-client-secret-post PASS "clientSecretPost seen as $PMETH"
    else check 4b-client-secret-post FAIL "clientSecretPost seen as $PMETH"; fi
    sleep 7   # expires_in=20 minus the gateway's 15 s safety margin = cached for 5 s
    call_tool "$SID" r_echo > "$OUT/4b-call-r-2.json"
    G_R2="$(q "$W/oauth4.log" count)"
    cp "$W/oauth4.log" "$OUT/4b-oauth-r-grants-after-expiry.jsonl"
    if [ "$G_R2" -gt "$G_R1" ]; then check 4b-refresh PASS "grants for r: $G_R1 before expiry, $G_R2 after 7 s (expires_in=20, cached for 5 s)"
    else check 4b-refresh FAIL "grants for r: $G_R1 before, $G_R2 after 7 s (expires_in=20, cached for 5 s)"; fi
    docker logs "$CID" > "$OUT/4b-container-end.log" 2>&1
    grep -c 'fake-client-secret\|at-test-not-a-real-token' "$OUT/4b-container-end.log" > "$OUT/4b-container-log-secret-count.txt"
  else
    docker logs "$CID" > "$OUT/4b-container-start.log" 2>&1
    check 4b-oauth-grant FAIL "container gateway did not listen on 4100: $(tail -n 3 "$OUT/4b-container-start.log" | tr '\n' ' ' | cut -c1-300)"
  fi
  docker rm -f "$CID" >/dev/null 2>&1; CID=""
  sleep 1
fi
# stop the oauth stubs so the ports are free and logs do not mix
for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done; wait 2>/dev/null; PIDS=()

# ======================================================================================
# Part 2: v1.8.1 with static credentials (checks 3a-3e, 5b)
# ======================================================================================
for spec in "4111 a" "4112 b" "4113 c" "4114 d"; do
  set -- $spec
  : > "$W/s$1.log"
  spawn python3 "$W/fake_mcp_http.py" "$1" "$W/s$1.log" "$2"
done
export TOKEN_A TOKEN_S GW_CANARY_SECRET=canary-test-not-a-real-secret
"$BIN" -f "$W/config.yaml" > "$W/gw.log" 2>&1 &
GW_PID=$!; PIDS+=($GW_PID)
if ! wait_port 4100; then
  cp "$W/gw.log" "$OUT/gw-startup-failed.log"
  check STARTUP FAIL "v1.8.1 gateway did not listen on 4100: $(tail -n 3 "$W/gw.log" | tr '\n' ' ' | cut -c1-300)"
  exit 1
fi
cp "$W/config.yaml" "$OUT/config-used.yaml"

# ---- 3a: per-target credentials
mcp_init; SID_A="$SID"
cp "$W/init.out" "$OUT/3a-init.json"
tools_list "$SID_A" > "$OUT/3a-tools-list.json"
NAMES="$(tool_names < "$OUT/3a-tools-list.json")"
reset_logs
call_tool "$SID_A" a_echo > "$OUT/3a-call-a.json"
call_tool "$SID_A" b_echo > "$OUT/3a-call-b.json"
call_tool "$SID_A" c_echo > "$OUT/3a-call-c.json"
AUTH_A="$(q "$W/s4111.log" distinct authorization tools/call)"
AUTH_B="$(q "$W/s4112.log" distinct authorization tools/call)"
cp "$W/s4111.log" "$OUT/3a-stub-a.jsonl"; cp "$W/s4112.log" "$OUT/3a-stub-b.jsonl"
LEAK=$(( $(q "$W/s4111.log" has "$TOKEN_B1") + $(q "$W/s4112.log" has "$TOKEN_A") ))
if has "$NAMES" a_echo && has "$NAMES" b_echo && has "$NAMES" s_env_probe && [ "$AUTH_A" = "Bearer $TOKEN_A" ] \
   && [ "$AUTH_B" = "Bearer $TOKEN_B1" ] && [ "$LEAK" = 0 ] && has "$(cat "$OUT/3a-call-a.json")" "a echo" \
   && has "$(cat "$OUT/3a-call-b.json")" "b echo"; then
  check 3a-per-target-credential PASS "tools=[$NAMES]; stub a saw '$AUTH_A'; stub b saw '$AUTH_B'; cross-leak=$LEAK"
else
  check 3a-per-target-credential FAIL "tools=[$NAMES]; stub a saw '$AUTH_A'; stub b saw '$AUTH_B'; cross-leak=$LEAK"
fi

# ---- 3b: client-supplied credentials
reset_logs
mcp_init -H "Authorization: Bearer $CLIENT_TOK" -H "x-probe: probe-1"; SID_B="$SID"
call_tool "$SID_B" a_echo -H "Authorization: Bearer $CLIENT_TOK" -H "x-probe: probe-1" > "$OUT/3b-call-a.json"
call_tool "$SID_B" b_echo -H "Authorization: Bearer $CLIENT_TOK" -H "x-probe: probe-1" > "$OUT/3b-call-b.json"
call_tool "$SID_B" c_echo -H "Authorization: Bearer $CLIENT_TOK" -H "x-probe: probe-1" > "$OUT/3b-call-c.json"
{ for s in "4111 a" "4112 b" "4113 c"; do set -- $s
    echo "stub $2: authorization=[$(q "$W/s$1.log" distinct authorization)] x-probe=[$(q "$W/s$1.log" distinct x-probe)]"
    cp "$W/s$1.log" "$OUT/3b-stub-$2.jsonl"
  done; } > "$OUT/3b-summary.txt"
SUM_AB="$(sed -n '1,2p' "$OUT/3b-summary.txt" | tr '\n' ';')"
SUM_C="$(sed -n '3p' "$OUT/3b-summary.txt")"
if [ "$(q "$W/s4111.log" has "$CLIENT_TOK")$(q "$W/s4112.log" has "$CLIENT_TOK")" = 00 ]; then
  check 3b-client-cannot-override PASS "client Authorization replaced by backendAuth on keyed targets: $SUM_AB"
else
  check 3b-client-cannot-override FAIL "client credential reached a keyed target: $SUM_AB"
fi
if [ "$(q "$W/s4113.log" has "$CLIENT_TOK")" = 0 ]; then
  check 3b-no-passthrough-without-auth PASS "target without backendAuth did not get client Authorization: $SUM_C"
else
  check 3b-no-passthrough-without-auth FAIL "target without backendAuth FORWARDED client Authorization: $SUM_C"
fi

# ---- 3c: stdio target
call_tool "$SID_A" s_env_probe > "$OUT/3c-env-probe.json"
ENVRES="$(python3 -c 'import sys,json
d=json.load(open(sys.argv[1])); print(d["result"]["content"][0]["text"])' "$OUT/3c-env-probe.json" 2>&1)"
echo "$ENVRES" > "$OUT/3c-env-probe-text.json"
if has "$ENVRES" '"upstream_token_matches": true' && ! has "$ENVRES" TOKEN_A && ! has "$ENVRES" GW_CANARY_SECRET; then
  check 3c-stdio-env PASS "child got UPSTREAM_TOKEN via env, no gateway env leaked: $ENVRES"
else
  check 3c-stdio-env FAIL "child env: $ENVRES"
fi

# ---- 3d: rotate token file (atomic rename) while session SID_A is open
reset_logs
GWLINES_BEFORE="$(wc -l < "$W/gw.log")"
printf '%s' "$TOKEN_B2" > "$W/token_b.new"; mv "$W/token_b.new" "$W/token_b"
T0=$(date +%s.%N); SEEN=""
for _ in $(seq 1 30); do
  call_tool "$SID_A" b_echo > "$OUT/3d-call-b-after-rotate.json"
  if [ "$(q "$W/s4112.log" has "$TOKEN_B2")" = 1 ]; then SEEN=$(python3 -c "import time;print(round(time.time()-$T0,2))"); break; fi
  sleep 0.5
done
cp "$W/s4112.log" "$OUT/3d-stub-b.jsonl"
tail -n +"$((GWLINES_BEFORE+1))" "$W/gw.log" | grep -v 'request gateway' > "$OUT/3d-gw-log-after-rotate.txt"
OLD_OK=0; has "$(cat "$OUT/3d-call-b-after-rotate.json")" "b echo" && OLD_OK=1
if [ -n "$SEEN" ] && python3 -c "import sys;sys.exit(0 if $SEEN<=5 else 1)" && [ "$OLD_OK" = 1 ]; then
  check 3d-token-file-rotation PASS "stub b saw new token after ${SEEN}s; old session still answered (tools/call ok)"
else
  check 3d-token-file-rotation FAIL "new token seen after '${SEEN:-never within 15s}' s; old session ok=$OLD_OK; stub b tokens: $(q "$W/s4112.log" distinct authorization)"
fi

# ---- 3e: secrets in gateway log and admin dump
cp "$W/gw.log" "$OUT/3e-gateway.log"
DUMP=""
for path in config_dump config dump; do
  code="$(curl -s -o "$OUT/3e-admin-$path.json" -w '%{http_code}' "http://127.0.0.1:19100/$path")"
  echo "GET /$path -> $code" >> "$OUT/3e-admin-probe.txt"
  [ "$code" = 200 ] && { DUMP="$OUT/3e-admin-$path.json"; break; }
done
LOGHITS="$(grep -c 'tok-test' "$W/gw.log")"
DUMPHITS=-1; [ -n "$DUMP" ] && DUMPHITS="$(grep -o 'tok-test[a-z0-9-]*' "$DUMP" | sort -u | tr '\n' ' ')"
if [ -n "$DUMP" ]; then grep -o '.\{60\}TOKEN_A.\{60\}' "$DUMP" | head -n 2 > "$OUT/3e-dump-token-a-context.txt"; fi
if [ "$LOGHITS" = 0 ] && [ -n "$DUMP" ] && [ -z "$DUMPHITS" ]; then
  check 3e-no-secret-exposure PASS "no 'tok-test' in gateway log ($LOGHITS) or admin dump ($DUMP)"
else
  check 3e-no-secret-exposure FAIL "gateway log hits=$LOGHITS; admin dump file='${DUMP##*/}' values found=[${DUMPHITS}]"
fi

# ---- 5b: hot reload with an open session
reset_logs
mcp_init; SID_OLD="$SID"
call_tool "$SID_OLD" a_echo > "$OUT/5b-old-before.json"
INITS_A_BEFORE="$(q "$W/s4111.log" count initialize)"
RELOADS_BEFORE="$(grep -c 'loaded config' "$W/gw.log")"
cp "$W/config.yaml" "$W/config.new"
cat >> "$W/config.new" <<'EOF'
          - name: d
            mcp: {host: 127.0.0.1, port: 4114, path: /mcp}
EOF
mv "$W/config.new" "$W/config.yaml"
for _ in $(seq 1 40); do
  [ "$(grep -c 'loaded config' "$W/gw.log")" -gt "$RELOADS_BEFORE" ] && break; sleep 0.25
done
sleep 1
grep -E 'loaded config|reload|Watching|error' "$W/gw.log" | tail -n 6 > "$OUT/5b-reload-log.txt"
RELOADED=0; [ "$(grep -c 'loaded config' "$W/gw.log")" -gt "$RELOADS_BEFORE" ] && RELOADED=1
call_tool "$SID_OLD" a_echo > "$OUT/5b-old-after.json"
tools_list "$SID_OLD" > "$OUT/5b-old-tools.json"
mcp_init; SID_NEW="$SID"
tools_list "$SID_NEW" > "$OUT/5b-new-tools.json"
call_tool "$SID_NEW" d_echo > "$OUT/5b-new-call-d.json"
OLD_NAMES="$(tool_names < "$OUT/5b-old-tools.json")"; NEW_NAMES="$(tool_names < "$OUT/5b-new-tools.json")"
INITS_A_AFTER="$(q "$W/s4111.log" count initialize)"
OLD_OK=0; has "$(cat "$OUT/5b-old-after.json")" "a echo" && OLD_OK=1
NEW_SEES=0; has "$NEW_NAMES" d_echo && NEW_SEES=1
OLD_SEES=0; has "$OLD_NAMES" d_echo && OLD_SEES=1
if [ "$RELOADED" = 1 ] && [ "$OLD_OK" = 1 ] && [ "$NEW_SEES" = 1 ]; then
  check 5b-reload-keeps-session PASS "reloaded=$RELOADED; old session tools/call ok=$OLD_OK, old sees d_echo=$OLD_SEES; new session sees d_echo=$NEW_SEES; upstream initialize on a: $INITS_A_BEFORE -> $INITS_A_AFTER"
else
  check 5b-reload-keeps-session FAIL "reloaded=$RELOADED; old session tools/call ok=$OLD_OK, old sees d_echo=$OLD_SEES; new session sees d_echo=$NEW_SEES; upstream initialize on a: $INITS_A_BEFORE -> $INITS_A_AFTER; old resp: $(head -c 200 "$OUT/5b-old-after.json")"
fi

# invalid config
RELOADS_BEFORE="$(grep -c 'loaded config' "$W/gw.log")"; LINES_BEFORE="$(wc -l < "$W/gw.log")"
printf 'binds:\n- port: 4100\n  listeners: [ {{{ not valid\n' > "$W/config.bad"; mv "$W/config.bad" "$W/config.yaml"
sleep 3
tail -n +"$((LINES_BEFORE+1))" "$W/gw.log" | grep -v 'request gateway' > "$OUT/5b-invalid-config-log.txt"
call_tool "$SID_NEW" a_echo > "$OUT/5b-after-invalid-call.json"
mcp_init; tools_list "$SID" > "$OUT/5b-after-invalid-tools.json"
AFTER_NAMES="$(tool_names < "$OUT/5b-after-invalid-tools.json")"
ERRLINE="$(grep -iE 'error|fail|invalid|expected' "$OUT/5b-invalid-config-log.txt" | head -n 1 | cut -c1-260)"
if kill -0 "$GW_PID" 2>/dev/null && has "$(cat "$OUT/5b-after-invalid-call.json")" "a echo" && has "$AFTER_NAMES" d_echo; then
  check 5b-invalid-config-keeps-serving PASS "gateway alive, previous config still served (tools=[$AFTER_NAMES]); log: ${ERRLINE:-<no error line>}"
else
  check 5b-invalid-config-keeps-serving FAIL "alive=$(kill -0 "$GW_PID" 2>/dev/null && echo yes || echo no); tools=[$AFTER_NAMES]; log: ${ERRLINE:-<no error line>}"
fi
cp "$W/gw.log" "$OUT/gateway-full.log"
exit 0
