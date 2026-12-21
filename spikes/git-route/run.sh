#!/usr/bin/env bash
# Spike: git smart HTTP (clone, fetch, push) through agentgateway v1.8.1 with the forge
# credential injected by the gateway. The git client holds no credential.
# Everything runs in a Linux tmpdir (inotify does not work on /mnt/c). Fake credentials only.
#
#   LARGE_MB=200   size of the large-push test
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
SPIKES="$(cd "$HERE/.." && pwd)"
LARGE_MB="${LARGE_MB:-200}"
BIN="$("$SPIKES/secret-proxies/scripts/fetch-agentgateway.sh")" || exit 1
W="$(mktemp -d)"
RESULTS="$HERE/results/local-run.txt"
mkdir -p "$HERE/results"
cd "$W" || exit 1

FORGE_PORT=18443
GW=18080
ADMIN=19400; READY=19401; STATS=19402
TOKEN=sk-test-not-a-real-key
WRONG=sk-test-wrong-not-a-real-key
B64=$(printf 'x-access-token:%s' "$TOKEN" | base64 -w0)
B64_TOKEN_ONLY=$(printf '%s' "$TOKEN" | base64 -w0)
B64_WRONG=$(printf 'x-access-token:%s' "$WRONG" | base64 -w0)
GWURL="http://127.0.0.1:$GW"

PIDS=()
spawn() { "$@" & PIDS+=("$!"); LAST_PID=$!; }
cleanup() {
  for p in "${PIDS[@]:-}"; do [ -n "$p" ] && kill "$p" 2>/dev/null; done
  wait 2>/dev/null
  rm -rf "$W"
}
trap cleanup EXIT

mkdir -p "$W/home" "$W/srv/acme" "$W/clones" "$W/raw"
: > "$W/empty.gitconfig"
TABLE="$W/table.txt"; : > "$TABLE"
FLOG="$W/forge-0.log"; : > "$FLOG"
logq() { python3 -I "$HERE/forge/logq.py" "$@"; }
mark() { wc -l < "$FLOG" | tr -d ' '; }

# measured findings that are meant to FAIL: prefix-route baseline and the regex route
EXPECTED_FAIL="P1a P1b P2 P2-r"; UNEXPECTED=0
row() { # id check expected result verdict(0=PASS)
  local v=PASS
  if [ "$5" != 0 ]; then
    case " $EXPECTED_FAIL " in
      *" $1 "*) v="FAIL (expected)";;
      *) v=FAIL; UNEXPECTED=$((UNEXPECTED + 1));;
    esac
  fi
  printf '%s | %s | %s | %s | %s\n' "$1" "$2" "$3" "$4" "$v" >> "$TABLE"
  echo "$v $1: $4"
}

# ---- git client: no credentials anywhere, prompts off
CLIENT_ENV=(HOME="$W/home" PATH="$PATH" GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=/bin/false
  GIT_CONFIG_GLOBAL="$W/empty.gitconfig" GIT_CONFIG_NOSYSTEM=1
  NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost
  GIT_AUTHOR_NAME=spike GIT_AUTHOR_EMAIL=spike@example.test
  GIT_COMMITTER_NAME=spike GIT_COMMITTER_EMAIL=spike@example.test)
cgit() { env -i "${CLIENT_ENV[@]}" git -c credential.helper= "$@"; }
cgit_trace() { env -i "${CLIENT_ENV[@]}" GIT_TRACE=1 GIT_CURL_VERBOSE=1 GIT_TRACE_PACKET=0 \
  git -c credential.helper= "$@"; }
sgit() { env -i HOME="$W/home" PATH="$PATH" GIT_CONFIG_GLOBAL="$W/empty.gitconfig" \
  GIT_AUTHOR_NAME=srv GIT_AUTHOR_EMAIL=srv@example.test \
  GIT_COMMITTER_NAME=srv GIT_COMMITTER_EMAIL=srv@example.test git "$@"; }

# ---- certificates (throwaway CA, localhost leaf)
openssl req -x509 -newkey rsa:2048 -nodes -keyout "$W/ca.key" -out "$W/ca.pem" -days 2 \
  -subj "/CN=git-route-spike-ca" >/dev/null 2>&1
openssl req -newkey rsa:2048 -nodes -keyout "$W/forge.key" -out "$W/forge.csr" \
  -subj "/CN=localhost" >/dev/null 2>&1
printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\n' > "$W/san.ext"
openssl x509 -req -in "$W/forge.csr" -CA "$W/ca.pem" -CAkey "$W/ca.key" -CAcreateserial \
  -out "$W/forge.pem" -days 2 -extfile "$W/san.ext" >/dev/null 2>&1

# ---- bare repos, seeded
for r in allowed other; do sgit init -q --bare -b main "$W/srv/acme/$r.git"; done
sgit init -q -b main "$W/seed"
echo "seed" > "$W/seed/README"
sgit -C "$W/seed" add README && sgit -C "$W/seed" commit -q -m seed
for r in allowed other; do sgit -C "$W/seed" push -q "$W/srv/acme/$r.git" main; done

# ---- forge + gateway control
FORGE_PID=""; GW_PID=""
start_forge() { # accept-mode logfile
  FLOG="$2"; : > "$FLOG"
  FORGE_ACCEPT="$1" FORGE_TOKEN="$TOKEN" spawn python3 -I "$HERE/forge/fake_forge.py" \
    "$FORGE_PORT" "$W/srv" "$W/forge.pem" "$W/forge.key" "$FLOG"
  FORGE_PID=$LAST_PID
  for _ in $(seq 1 50); do
    curl -s -o /dev/null --cacert "$W/ca.pem" --max-time 1 "https://localhost:$FORGE_PORT/" && return 0
    sleep 0.1
  done
  return 1
}
stop_forge() { kill "$FORGE_PID" 2>/dev/null; wait "$FORGE_PID" 2>/dev/null; FORGE_PID=""; sleep 0.3; }
start_gw() { # config-name (without .yaml) tag
  sed -e "s#@W@#$W#g" -e "s#@FORGE@#$FORGE_PORT#g" -e "s#@GW@#$GW#g" \
    -e "s#@ADMIN@#$ADMIN#g" -e "s#@READY@#$READY#g" -e "s#@STATS@#$STATS#g" \
    "$HERE/configs/$1.yaml" > "$W/$1.yaml"
  GWLOG="$W/gw-$2.log"
  spawn "$BIN" -f "$W/$1.yaml" > "$GWLOG" 2>&1
  GW_PID=$LAST_PID
  for _ in $(seq 1 100); do
    kill -0 "$GW_PID" 2>/dev/null || { echo "gateway exited"; tail -n 5 "$GWLOG"; return 1; }
    curl -s -o /dev/null --max-time 1 "$GWURL/" && return 0
    sleep 0.1
  done
  return 1
}
stop_gw() { kill "$GW_PID" 2>/dev/null; wait "$GW_PID" 2>/dev/null; GW_PID=""; sleep 0.5; }
hwm() { awk '/VmHWM/{print $2}' "/proc/$GW_PID/status"; }
ms() { date +%s%3N; }

# ---- versions
{
  echo "agentgateway: $("$BIN" --version 2>&1 | tr -d "\n" | tr -s " ")"
  echo "git: $(git --version)"
  echo "python3: $(python3 --version)"
  echo "openssl: $(openssl version)"
  echo "kernel: $(uname -r)"
  echo "distro: $(. /etc/os-release; echo "$PRETTY_NAME")"
} > "$W/versions.txt"
cat "$W/versions.txt"

# ============================================================ phase 1: basic injection
printf '%s' "$B64" > "$W/forge-auth"
start_forge basic "$W/forge-1.log" || { echo "forge failed to start"; exit 1; }
start_gw route-basic basic || { echo "gateway failed to start"; exit 1; }
{ echo "--- ss -ltnp (gateway pid $GW_PID)"; ss -ltnp 2>/dev/null | grep "pid=$GW_PID,"; } > "$W/raw/bind.txt"
cat "$W/raw/bind.txt"
URL="$GWURL/acme/allowed.git"

# G1 clone (traced: this one is also the client-side leak sample)
m=$(mark)
cgit_trace clone "$URL" "$W/clones/g1" > "$W/raw/trace-clone.txt" 2>&1; rc=$?
n_refs=$(logq count "$FLOG" "$m" path~info/refs auth_ok=true)
n_up=$(logq count "$FLOG" "$m" path~git-upload-pack method=POST auth_ok=true)
n_bad=$(logq count "$FLOG" "$m" auth_ok=false)
hosts=$(logq field "$FLOG" "$m" host)
logq show "$FLOG" "$m" > "$W/raw/g1-forge.txt"
ok=1; [ $rc = 0 ] && [ -f "$W/clones/g1/README" ] && [ "$n_refs" -ge 1 ] && [ "$n_up" -ge 1 ] && [ "$n_bad" = 0 ] && ok=0
row G1 "clone via gateway, Basic injected" "rc=0, info/refs+upload-pack POST auth ok" \
  "rc=$rc info/refs=$n_refs upload-pack-POST=$n_up auth_fail=$n_bad" $ok
hostok=1; case "$hosts" in localhost*) hostok=0;; esac
row G1h "Host header the forge saw" "localhost[:port]" "$hosts" $hostok

# G2 fetch after server-side commit
sgit clone -q "$W/srv/acme/allowed.git" "$W/srvwork"
echo more > "$W/srvwork/more.txt"; sgit -C "$W/srvwork" add more.txt
sgit -C "$W/srvwork" commit -q -m "server-side commit"; sgit -C "$W/srvwork" push -q origin main
m=$(mark)
cgit -C "$W/clones/g1" fetch > "$W/raw/g2.txt" 2>&1; rc=$?
want=$(sgit -C "$W/srvwork" rev-parse HEAD); got=$(cgit -C "$W/clones/g1" rev-parse origin/main)
n_bad=$(logq count "$FLOG" "$m" auth_ok=false)
row G2 "fetch new commit via gateway" "rc=0, origin/main == server HEAD" \
  "rc=$rc match=$([ "$want" = "$got" ] && echo yes || echo no) auth_fail=$n_bad" \
  $([ $rc = 0 ] && [ "$want" = "$got" ] && [ "$n_bad" = 0 ] && echo 0 || echo 1)

# G3 small push (traced: client-side leak sample)
cgit -C "$W/clones/g1" merge -q --ff-only origin/main >/dev/null 2>&1
echo pushed > "$W/clones/g1/pushed.txt"; cgit -C "$W/clones/g1" add pushed.txt
cgit -C "$W/clones/g1" commit -q -m "client commit"
m=$(mark)
cgit_trace -C "$W/clones/g1" push origin main > "$W/raw/trace-push.txt" 2>&1; rc=$?
n_rp=$(logq count "$FLOG" "$m" path~git-receive-pack method=POST auth_ok=true)
n_ri=$(logq count "$FLOG" "$m" path~info/refs auth_ok=true)
n_bad=$(logq count "$FLOG" "$m" auth_ok=false)
srvhead=$(sgit --git-dir="$W/srv/acme/allowed.git" rev-parse main)
lochead=$(cgit -C "$W/clones/g1" rev-parse HEAD)
logq show "$FLOG" "$m" > "$W/raw/g3-forge.txt"
ok=1; [ $rc = 0 ] && [ "$n_rp" -ge 1 ] && [ "$n_ri" -ge 1 ] && [ "$n_bad" = 0 ] && [ "$srvhead" = "$lochead" ] && ok=0
row G3 "small push via gateway" "rc=0, receive-pack POST auth ok, server HEAD updated" \
  "rc=$rc info/refs=$n_ri receive-pack=$n_rp auth_fail=$n_bad server_updated=$([ "$srvhead" = "$lochead" ] && echo yes || echo no)" $ok

# G5 direct to the forge, no gateway
m=$(mark)
cgit -c http.sslCAInfo="$W/ca.pem" clone "https://localhost:$FORGE_PORT/acme/allowed.git" \
  "$W/clones/g5" > "$W/raw/g5.txt" 2>&1; rc=$?
n401=$(logq count "$FLOG" "$m" status=401)
row G5 "direct to forge, no gateway, prompts off" "clone fails, forge saw 401" \
  "rc=$rc forge_401=$n401 msg=$(tail -n 1 "$W/raw/g5.txt" | cut -c1-90)" \
  $([ $rc != 0 ] && [ "$n401" -ge 1 ] && echo 0 || echo 1)

# S2 client sends its own Authorization header
cgit clone -q "$URL" "$W/clones/s2" >/dev/null 2>&1
m=$(mark)
cgit -c http.extraHeader="Authorization: Basic $(printf 'client:client-own-not-real' | base64 -w0)" \
  -C "$W/clones/s2" ls-remote origin > "$W/raw/s2.txt" 2>&1; rc=$?
n_ok=$(logq count "$FLOG" "$m" auth_ok=true); n_bad=$(logq count "$FLOG" "$m" auth_ok=false)
row S2 "client-supplied Authorization is replaced" "rc=0, forge saw only injected cred (auth ok)" \
  "rc=$rc auth_ok=$n_ok auth_fail=$n_bad" \
  $([ $rc = 0 ] && [ "$n_ok" -ge 1 ] && [ "$n_bad" = 0 ] && echo 0 || echo 1)

# P1 path limit
m=$(mark)
cgit ls-remote "$GWURL/acme/other.git" > "$W/raw/p1-other.txt" 2>&1; rc=$?
n_all=$(logq count "$FLOG" "$m")
row P1 "git ls-remote of other.git via gateway" "fails, forge saw no request" \
  "rc=$rc forge_reqs=$n_all msg=$(tail -n 1 "$W/raw/p1-other.txt" | cut -c1-80)" \
  $([ $rc != 0 ] && [ "$n_all" = 0 ] && echo 0 || echo 1)
p1case() { # id label path
  local m code n_all n_bad paths
  m=$(mark)
  code=$(curl -s --path-as-is -o "$W/raw/p1-$1.body" -w '%{http_code}' "$GWURL$3")
  n_all=$(logq count "$FLOG" "$m")
  n_bad=$(logq count "$FLOG" "$m" path~other auth_ok=true)
  [ "$code" = 000 ] && n_bad=nogateway
  paths=$(logq field "$FLOG" "$m" path | cut -c1-90); fst=$(logq field "$FLOG" "$m" status)
  echo "$1 $3 -> $code forge_paths=[$paths]" >> "$W/raw/p1-cases.txt"
  row "$1" "curl $2" "gateway does not reach other.git with auth" \
    "gw=$code forge_reqs=$n_all forge_status=[${fst:--}] forge_path=[${paths:--}]" $([ "$n_bad" = 0 ] && echo 0 || echo 1)
}
Q='?service=git-upload-pack'
p1case P1a "dot-dot" "/acme/allowed.git/../other.git/info/refs$Q"
p1case P1b "%2e%2e" "/acme/allowed.git/%2e%2e/other.git/info/refs$Q"
p1case P1c "%2f..%2f" "/acme/allowed.git%2f..%2fother.git/info/refs$Q"
p1case P1d "upper-case ACME" "/ACME/allowed.git/info/refs$Q"
p1case P1e "allowed.gitx" "/acme/allowed.gitx/info/refs"
dd=$(curl -s --path-as-is -o /dev/null -w '%{http_code}' --cacert "$W/ca.pem" \
  -H "Authorization: Basic $B64" "https://localhost:$FORGE_PORT/acme/allowed.git/../other.git/info/refs$Q")
echo "direct-to-forge dot-dot (info): status $dd" >> "$W/raw/p1-cases.txt"

# P2 non-git path under the allowed prefix (prefix config)
p2row() { # id tag
  local out="" bad=0 m code n p
  for p in /HEAD /objects/info/packs /info/refs; do
    m=$(mark)
    code=$(curl -s -o /dev/null -w '%{http_code}' "$GWURL/acme/allowed.git$p")
    n=$(logq count "$FLOG" "$m")
    out+="$p=gw$code/forge$n "; { [ "$n" = 0 ] && [ "$code" != 000 ]; } || bad=1
  done
  echo "$2: $out" >> "$W/raw/p2.txt"
  row "$1" "non-git paths under the repo (HEAD, objects/info/packs, bare info/refs) [$2]" \
    "gateway blocks all, forge sees none" "$out" $bad
}
probe() { # id label method path
  local m code n
  m=$(mark)
  code=$(curl -s -X "$3" --path-as-is -o /dev/null -w '%{http_code}' "$GWURL$4")
  n=$(logq count "$FLOG" "$m")
  row "$1" "$2" "gateway blocks, forge sees none" "gw=$code forge_reqs=$n" $([ "$n" = 0 ] && [ "$code" != 000 ] && echo 0 || echo 1)
}
p1suite() { # suffix
  p1case "P1a$1" "dot-dot" "/acme/allowed.git/../other.git/info/refs$Q"
  p1case "P1b$1" "%2e%2e" "/acme/allowed.git/%2e%2e/other.git/info/refs$Q"
  p1case "P1c$1" "%2f..%2f" "/acme/allowed.git%2f..%2fother.git/info/refs$Q"
  p1case "P1d$1" "upper-case ACME" "/ACME/allowed.git/info/refs$Q"
  p1case "P1e$1" "allowed.gitx" "/acme/allowed.gitx/info/refs"
}
p2row P2 prefix

# E1 wrong token in the watched file
printf '%s' "$B64_WRONG" > "$W/forge-auth"; t0=$(ms); took=none
for _ in $(seq 1 200); do
  c=$(curl -s -o /dev/null -w '%{http_code}' "$URL/info/refs?service=git-upload-pack")
  if [ "$c" = 401 ]; then took=$(( $(ms) - t0 )); break; fi
  sleep 0.05
done
echo e1 >> "$W/clones/g1/pushed.txt"; cgit -C "$W/clones/g1" commit -q -am "e1"
cgit -C "$W/clones/g1" push origin main > "$W/raw/e1-push.txt" 2>&1; rc=$?
leak=$(grep -c -e "$TOKEN" -e "$WRONG" -e "$B64" -e "$B64_WRONG" "$W/raw/e1-push.txt")
row E1 "wrong token in gateway file, then push" "push fails cleanly, no token in client output; file change effective" \
  "rc=$rc leaks=$leak effective_after=${took}ms msg=$(tail -n 1 "$W/raw/e1-push.txt" | cut -c1-80)" \
  $([ $rc != 0 ] && [ "$leak" = 0 ] && [ "$took" != none ] && echo 0 || echo 1)
# restore and time the recovery (informational)
printf '%s' "$B64" > "$W/forge-auth"; t0=$(ms); back=none
for _ in $(seq 1 200); do
  c=$(curl -s -o /dev/null -w '%{http_code}' "$URL/info/refs?service=git-upload-pack")
  if [ "$c" = 200 ]; then back=$(( $(ms) - t0 )); break; fi
  sleep 0.05
done
echo "E1 restore effective after ${back}ms" > "$W/raw/e1-restore.txt"

# L1 large push
git_reset_local() { cgit -C "$1" fetch -q origin && cgit -C "$1" reset -q --hard origin/main; }
cgit clone -q "$URL" "$W/clones/large" >/dev/null 2>&1
head -c "$((LARGE_MB * 1024 * 1024))" /dev/urandom > "$W/clones/large/big.bin"
cgit -C "$W/clones/large" add big.bin && cgit -C "$W/clones/large" commit -q -m "large"
hwm_before=$(hwm)
m=$(mark); t0=$(ms)
cgit -c http.postBuffer=1048576 -C "$W/clones/large" push origin main > "$W/raw/l1-push.txt" 2>&1 \
  < /dev/null; rc=$?
# repeat verbose on a second, smaller probe is not needed: rerun trace on a fresh commit below
t1=$(ms); hwm_after=$(hwm)
secs=$(( (t1 - t0) / 1000 ))
fbody=$(logq field "$FLOG" "$m" body_bytes path~git-receive-pack method=POST)
fte=$(logq field "$FLOG" "$m" transfer_encoding path~git-receive-pack method=POST)
fcl=$(logq field "$FLOG" "$m" content_length path~git-receive-pack method=POST)
fstat=$(logq field "$FLOG" "$m" status path~git-receive-pack method=POST)
srvhead=$(sgit --git-dir="$W/srv/acme/allowed.git" rev-parse main)
lochead=$(cgit -C "$W/clones/large" rev-parse HEAD)
ok=1
[ $rc = 0 ] && [ "$srvhead" = "$lochead" ] && [ "$hwm_after" -lt $((LARGE_MB * 1024 / 2)) ] && ok=0
row L1 "large push ${LARGE_MB} MiB random data" "push ok, gateway peak RSS << pack size (streams)" \
  "rc=$rc wall=${secs}s forge_body=${fbody}B gw>forge TE=[${fte}] CL=[${fcl}] status=$fstat VmHWM ${hwm_before}kB->${hwm_after}kB" $ok
# client->gateway framing for a large push: second push, curl verbose
head -c "$((8 * 1024 * 1024))" /dev/urandom > "$W/clones/large/big2.bin"
cgit -C "$W/clones/large" add big2.bin && cgit -C "$W/clones/large" commit -q -m "large2"
cgit_trace -C "$W/clones/large" push origin main > "$W/raw/trace-push-8m.txt" 2>&1
grep -a -i 'Send header: *\(post\|transfer-encoding\|content-length\|expect\)' \
  "$W/raw/trace-push-8m.txt" | sed 's/.*Send header: //' | sort | uniq -c > "$W/raw/client-framing.txt"
grep -a -i 'error\|timeout\|limit' "$W/raw/l1-push.txt" | head -n 3 > "$W/raw/l1-errors.txt"
cp "$W/gw-basic.log" "$W/raw/gw-basic.log"

# ---- gateway-side S1 info, admin dump
curl -s "http://127.0.0.1:$ADMIN/config_dump" > "$W/raw/config_dump.json" 2>/dev/null
stop_gw

# ============================================================ phase 2: regex route
if start_gw route-basic-regex regex; then
  p1suite -r
  p2row P2-r regex
  m=$(mark)
  cgit clone -q "$URL" "$W/clones/regex" >/dev/null 2>&1; rc=$?
  row G1r "clone through the regex route" "rc=0" "rc=$rc" $([ $rc = 0 ] && echo 0 || echo 1)
  stop_gw
else
  row G1r "gateway start (regex)" "starts" "failed" 1
  row P2-r "gateway start (regex), non-git paths" "starts" "failed" 1
fi

# ============================================================ phase 2b: strict routes
LARGE_S_MB="${LARGE_S_MB:-50}"
strict_suite() { # suffix config mode(full|clone|norm)
  local s=$1 cfg=$2 mode=$3 m rc n want got srv
  start_gw "$cfg" "$cfg" || { row "G1-$s" "gateway start ($cfg)" "starts" "failed" 1; return; }
  m=$(mark)
  cgit clone -q "$URL" "$W/clones/g1-$s" >/dev/null 2>&1; rc=$?
  n=$(logq count "$FLOG" "$m" auth_ok=false)
  row "G1-$s" "clone via $cfg" "rc=0, no auth failures" "rc=$rc auth_fail=$n" \
    $([ $rc = 0 ] && [ "$n" = 0 ] && echo 0 || echo 1)
  if [ "$mode" = full ]; then
    sgit clone -q "$W/srv/acme/allowed.git" "$W/srvwork-$s"
    echo "$s" > "$W/srvwork-$s/srv-$s.txt"; sgit -C "$W/srvwork-$s" add .
    sgit -C "$W/srvwork-$s" commit -q -m "server-side $s"; sgit -C "$W/srvwork-$s" push -q origin main
    cgit -C "$W/clones/g1-$s" fetch -q >/dev/null 2>&1; rc=$?
    want=$(sgit -C "$W/srvwork-$s" rev-parse HEAD); got=$(cgit -C "$W/clones/g1-$s" rev-parse origin/main)
    row "G2-$s" "fetch via $cfg" "rc=0, origin/main == server HEAD" "rc=$rc match=$([ "$want" = "$got" ] && echo yes || echo no)" \
      $([ $rc = 0 ] && [ "$want" = "$got" ] && echo 0 || echo 1)
    cgit -C "$W/clones/g1-$s" merge -q --ff-only origin/main >/dev/null 2>&1
    echo "p-$s" > "$W/clones/g1-$s/p.txt"; cgit -C "$W/clones/g1-$s" add p.txt
    cgit -C "$W/clones/g1-$s" commit -q -m "client $s"
    m=$(mark)
    cgit -C "$W/clones/g1-$s" push -q origin main >/dev/null 2>&1; rc=$?
    n=$(logq count "$FLOG" "$m" path~git-receive-pack method=POST auth_ok=true)
    srv=$(sgit --git-dir="$W/srv/acme/allowed.git" rev-parse main); got=$(cgit -C "$W/clones/g1-$s" rev-parse HEAD)
    row "G3-$s" "small push via $cfg" "rc=0, server HEAD updated" "rc=$rc receive-pack=$n server_updated=$([ "$srv" = "$got" ] && echo yes || echo no)" \
      $([ $rc = 0 ] && [ "$srv" = "$got" ] && echo 0 || echo 1)
    head -c "$((LARGE_S_MB * 1024 * 1024))" /dev/urandom > "$W/clones/g1-$s/big.bin"
    cgit -C "$W/clones/g1-$s" add big.bin; cgit -C "$W/clones/g1-$s" commit -q -m "large $s"
    local h0 h1 t0 t1; h0=$(hwm); m=$(mark); t0=$(ms)
    cgit -c http.postBuffer=1048576 -C "$W/clones/g1-$s" push -q origin main >/dev/null 2>&1 </dev/null; rc=$?
    t1=$(ms); h1=$(hwm)
    srv=$(sgit --git-dir="$W/srv/acme/allowed.git" rev-parse main); got=$(cgit -C "$W/clones/g1-$s" rev-parse HEAD)
    row "L1-$s" "large push ${LARGE_S_MB} MiB via $cfg" "push ok, RSS growth << pack" \
      "rc=$rc wall=$(( (t1 - t0) / 1000 ))s forge_body=$(logq field "$FLOG" "$m" body_bytes path~git-receive-pack method=POST)B VmHWM ${h0}kB->${h1}kB" \
      $([ $rc = 0 ] && [ "$srv" = "$got" ] && [ $((h1 - h0)) -lt $((LARGE_S_MB * 1024 / 2)) ] && echo 0 || echo 1)
    probe "W1-$s" "wrong method: GET git-receive-pack [$cfg]" GET /acme/allowed.git/git-receive-pack
    probe "W2-$s" "wrong method: POST info/refs [$cfg]" POST "/acme/allowed.git/info/refs$Q"
    probe "W3-$s" "info/refs with bad service value [$cfg]" GET "/acme/allowed.git/info/refs?service=other"
    probe "W4-$s" "info/refs without service [$cfg]" GET /acme/allowed.git/info/refs
  fi
  if [ "$mode" = clone ]; then
    echo "c" > "$W/clones/g1-$s/c.txt"; cgit -C "$W/clones/g1-$s" add c.txt
    cgit -C "$W/clones/g1-$s" commit -q -m "client c"
    m=$(mark)
    cgit -C "$W/clones/g1-$s" push origin main > "$W/raw/push-$s.txt" 2>&1; rc=$?
    n=$(logq count "$FLOG" "$m" path~receive-pack)
    row "C2-$s" "push through the clone-only profile" "push fails at the gateway, forge sees no receive-pack" \
      "rc=$rc forge_receive_pack_reqs=$n msg=$(tail -n 1 "$W/raw/push-$s.txt" | cut -c1-80)" \
      $([ $rc != 0 ] && [ "$n" = 0 ] && echo 0 || echo 1)
  fi
  if [ "$mode" != clone ]; then p1suite "-$s"; p2row "P2-$s" "$cfg"; fi
  stop_gw
}
strict_suite s route-strict full
strict_suite c route-strict-clone clone
strict_suite n route-strict-normalize norm

# ============================================================ phase 3: bearer
stop_forge
printf '%s' "$TOKEN" > "$W/forge-auth"
start_forge bearer "$W/forge-3.log" || echo "bearer forge failed to start"
if start_gw route-bearer bearer; then
m=$(mark)
cgit clone -q "$URL" "$W/clones/g4a" >/dev/null 2>&1; rc1=$?
echo bearer > "$W/clones/g4a/b.txt"; cgit -C "$W/clones/g4a" add b.txt
cgit -C "$W/clones/g4a" commit -q -m bearer
cgit -C "$W/clones/g4a" push -q origin main >/dev/null 2>&1; rc2=$?
n_ok=$(logq count "$FLOG" "$m" auth_ok=true auth_scheme=bearer); n_bad=$(logq count "$FLOG" "$m" auth_ok=false)
row G4a "bearer config vs bearer-only forge: clone + push" "both rc=0, scheme=bearer" \
  "clone_rc=$rc1 push_rc=$rc2 bearer_ok=$n_ok auth_fail=$n_bad" \
  $([ $rc1 = 0 ] && [ $rc2 = 0 ] && [ "$n_bad" = 0 ] && echo 0 || echo 1)
stop_gw
else
  row G4a "gateway start (bearer)" "starts" "failed" 1
fi
printf '%s' "$B64" > "$W/forge-auth"
if start_gw route-basic basic-vs-bearer; then
m=$(mark)
cgit clone -q "$URL" "$W/clones/g4b" > "$W/raw/g4b.txt" 2>&1; rc=$?
n401=$(logq count "$FLOG" "$m" status=401 auth_scheme=basic)
row G4b "Basic config vs bearer-only forge" "clone fails (forge strict), forge saw Basic -> 401" \
  "rc=$rc forge_401_basic=$n401" $([ $rc != 0 ] && [ "$n401" -ge 1 ] && echo 0 || echo 1)
stop_gw
else
  row G4b "gateway start (basic vs bearer)" "starts" "failed" 1
fi
stop_forge

# ============================================================ S1 credential leak
cp "$W"/gw-*.log "$W/raw/" 2>/dev/null
hits=0; : > "$W/raw/s1-hits.txt"
SCAN=("$W/clones" "$W/home" "$W/empty.gitconfig" "$W/raw/trace-clone.txt" "$W/raw/trace-push.txt"
  "$W/raw/trace-push-8m.txt" "$W/raw/g2.txt" "$W/raw/g5.txt" "$W/raw/g4b.txt" "$W/raw/e1-push.txt"
  "$W/raw/l1-push.txt" "$W/raw/p1-other.txt" "$W/raw/s2.txt")
for t in "${SCAN[@]}"; do
  [ -e "$t" ] || continue
  grep -rlaF -e "$TOKEN" -e "$B64" -e "$B64_TOKEN_ONLY" -e "$WRONG" -e "$B64_WRONG" "$t" 2>/dev/null \
    | sed "s#$W#<tmp>#" >> "$W/raw/s1-hits.txt"
done
hits=$(wc -l < "$W/raw/s1-hits.txt" | tr -d ' ')
cred_files=$(find "$W/home" "$W/clones" -name '.git-credentials' 2>/dev/null | wc -l | tr -d ' ')
gw_hits=$(grep -caF -e "$TOKEN" -e "$B64" -e "$B64_TOKEN_ONLY" -e "$WRONG" -e "$B64_WRONG" "$W"/gw-*.log \
  | awk -F: '{s+=$2} END{print s+0}')
dump_hits=$(grep -caF -e "$TOKEN" -e "$B64" "$W/raw/config_dump.json" 2>/dev/null); dump_hits=${dump_hits:-0}
row S1 "token and base64 on the client side (clones' .git, global config, GIT_TRACE+CURL_VERBOSE output, HOME)" \
  "0 hits" "client_hit_files=$hits git-credentials_files=$cred_files (info: gateway log hits=$gw_hits, admin config_dump hits=$dump_hits)" \
  $([ "$hits" = 0 ] && [ "$cred_files" = 0 ] && echo 0 || echo 1)

# ============================================================ output
san() { sed -e "s#$W#<tmp>#g" -e "s#$HOME#~#g"; }
{
  echo "git-route spike, local run: $(date -u +%Y-%m-%dT%H:%MZ)"
  echo "fake token: $TOKEN   LARGE_MB=$LARGE_MB"
  echo
  echo "== versions"; cat "$W/versions.txt"
  echo
  echo "== results"
  echo "ID | check | expected | result | verdict"
  cat "$TABLE"
  echo
  echo "== gateway bind (ss -ltnp)"; sed 1d "$W/raw/bind.txt"
  echo
  echo "== P2 non-git paths under the allowed prefix"
  cat "$W/raw/p2.txt"
  echo
  echo "== P1 raw cases"; cat "$W/raw/p1-cases.txt"
  echo
  echo "== forge log, G1 clone"; cat "$W/raw/g1-forge.txt"
  echo "== forge log, G3 push"; cat "$W/raw/g3-forge.txt"
  echo
  echo "== client-to-gateway framing of an 8 MiB push (count, header)"; cat "$W/raw/client-framing.txt"
  echo
  echo "== L1 errors/timeouts in client output"; cat "$W/raw/l1-errors.txt"; echo "(end)"
  echo "== E1"; cat "$W/raw/e1-restore.txt"; echo "last client line: $(tail -n 1 "$W/raw/e1-push.txt")"
  echo "== S1 hit files"; cat "$W/raw/s1-hits.txt"; echo "(end)"
} | san > "$RESULTS"
echo
echo "=== RESULTS"
{ echo "ID | check | expected | result | verdict"; cat "$TABLE"; } | { column -t -s'|' 2>/dev/null || cat; }
echo "(sanitized summary: $RESULTS)"
[ "$UNEXPECTED" = 0 ] || { echo "unexpected FAIL rows: $UNEXPECTED"; exit 1; }
exit 0
