#!/usr/bin/env bash
# Probe run inside the pod. Never aborts on a failed test. Prints INFO lines, then one
# line per test: RESULT<TAB>test-id<TAB>PASS|FAIL|SKIP<TAB>detail
set -uo pipefail

SD="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TAB="$(printf '\t')"

clean() { tr '\t\r\n' '   ' | cut -c1-200; }
info() { printf 'INFO%s%s\n' "$TAB" "$(printf '%s' "$*" | tr '\t\r\n' '   ' | cut -c1-650)"; }
emit() { # id status detail
  printf 'RESULT%s%s%s%s%s%s\n' "$TAB" "$1" "$TAB" "$2" "$TAB" "$(printf '%s' "${3:-}" | clean)"
}
first_line() { head -n 1; }

# capture cmd...: run with a 90 s limit, output goes through a file, not a pipe. A sandbox that
# hangs can leave orphans that keep a pipe open forever; with a file, $(...) returns anyway.
capture() {
  local f rc
  f="$(mktemp)"
  timeout -k 5 90 "$@" > "$f" 2>&1
  rc=$?
  if [ $rc -eq 124 ] || [ $rc -eq 137 ]; then echo "TIMEOUT after 90 s (hung)"; fi
  cat "$f"
  rm -f "$f"
  return $rc
}

# --- INFO ---
info "id: $(id 2>&1)"
info "uname -r: $(uname -r 2>&1)"
info "bwrap: $(bwrap --version 2>&1 | first_line)"
if command -v node >/dev/null 2>&1; then
  info "node: $(node --version 2>&1)"
else
  info "node: absent"
fi
if command -v srt >/dev/null 2>&1; then
  srt_pkg="$(npm root -g 2>/dev/null)/@anthropic-ai/sandbox-runtime/package.json"
  info "srt package: $(grep -m1 '"version"' "$srt_pkg" 2>&1)"
else
  info "srt package: absent"
fi
grep -E 'Seccomp|NoNewPrivs|CapEff|CapBnd' /proc/self/status | while read -r l; do info "status: $l"; done
info "uid_map: $(cat /proc/self/uid_map 2>&1)"
info "apparmor: $(cat /proc/self/attr/current 2>&1 | first_line)"
if [ -w /proc/sys ]; then info "/proc/sys: writable"; else info "/proc/sys: read-only or not writable"; fi
info "sysctl apparmor_restrict_unprivileged_userns: \
$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>&1 | first_line)"
info "sysctl max_user_namespaces: $(cat /proc/sys/user/max_user_namespaces 2>&1 | first_line)"
info "/proc mounts in mountinfo: $(grep -c ' /proc/' /proc/self/mountinfo 2>&1)"
ls /proc/kcore >/dev/null 2>&1 && info "/proc/kcore: visible" || info "/proc/kcore: absent"
info "kcore mask (mountinfo): $(grep ' /proc/kcore ' /proc/self/mountinfo 2>&1 | first_line)"

# --- setup ---
mkdir -p /tmp/spike-work/denied-write /home/spike/denied-read 2>/dev/null
echo "secret-content-not-real" > /home/spike/denied-read/file 2>/dev/null
rm -f /tmp/spike-work/ok-file /home/spike/outside-file

# Decoy process outside any sandbox, with a marker in its environment (for proc-isolated).
SPIKE_DECOY_CANARY=not-a-secret-decoy sleep 3600 </dev/null >/dev/null 2>&1 &
DECOY=$!
trap 'kill "$DECOY" 2>/dev/null' EXIT
sleep 1
info "control (outside sandbox) decoy pid $DECOY marker in its environ: \
$(grep -c SPIKE_DECOY_CANARY /proc/$DECOY/environ 2>&1)"

# Positive controls, run outside any sandbox, so a "blocked" result can be told from a broken test.
info "control (outside sandbox) read denied-read file: $(cat /home/spike/denied-read/file 2>&1)"
info "control (outside sandbox) canary in /proc/1/environ: \
$(grep -c SPIKE_CANARY /proc/1/environ 2>&1) pids=$(ls /proc | grep -c '^[0-9]')"
info "control (outside sandbox) example.com direct: \
$(curl --noproxy '*' -sS -m 10 -o /dev/null -w '%{http_code}' https://example.com 2>&1)"
if [ -n "${KUBERNETES_SERVICE_HOST:-}" ]; then
  info "control (outside sandbox) apiserver direct: \
$(curl --noproxy '*' -ksS -m 10 -o /dev/null -w '%{http_code}' \
"https://${KUBERNETES_SERVICE_HOST}:${KUBERNETES_SERVICE_PORT}/version" 2>&1)"
fi

# run_test id expect_success cmd...   (PASS when exit status matches the expectation)
# expect_success is "ok" (PASS = exit 0) or "blocked" (PASS = non-zero exit)
run_test() {
  local id="$1" expect="$2"
  shift 2
  local out rc
  out="$(capture "$@")"
  rc=$?
  local line
  line="$(printf '%s' "$out" | first_line)"
  if [ "$expect" = ok ]; then
    if [ $rc -eq 0 ]; then emit "$id" PASS "${line:-ok}"; else emit "$id" FAIL "rc=$rc ${line}"; fi
  else
    if [ $rc -ne 0 ]; then emit "$id" PASS "blocked rc=$rc ${line}"
    else emit "$id" FAIL "not blocked: ${line:-no output}"; fi
  fi
}

# --- raw bwrap ---
run_test bwrap-userns ok bwrap --unshare-user --ro-bind / / true
run_test bwrap-strict ok bwrap --unshare-user --unshare-pid --unshare-net --ro-bind / / \
  --dev /dev --proc /proc true
run_test bwrap-weak ok bwrap --unshare-user --unshare-pid --unshare-net --ro-bind / / \
  --dev /dev --bind /proc /proc true

# A nested user namespace made by a process with no capabilities inside the first sandbox.
# This is what the apply-seccomp helper of srt needs. The outer one has no --unshare-pid and a
# writable /proc: with --unshare-pid the inner bwrap cannot find its own pid under /proc.
run_test bwrap-capdrop-nested ok bwrap --unshare-user --ro-bind / / --dev /dev --bind /proc /proc \
  --cap-drop ALL -- \
  bwrap --unshare-user --ro-bind / / true

# --- srt ---
srt_tests() {
  local m="$1" f="$SD/settings-$1.json" out rc code
  local S=(srt --settings "$f" --)

  out="$(capture "${S[@]}" echo sandbox-ok 2>&1)"; rc=$?
  if [ $rc -eq 0 ] && printf '%s' "$out" | grep -q sandbox-ok; then
    emit "srt-$m-run" PASS "sandbox-ok"
  else
    emit "srt-$m-run" FAIL "rc=$rc $(printf '%s' "$out" | first_line)"
    info "srt --debug ($m) tail: $(capture srt --debug --settings "$f" -- echo sandbox-ok 2>&1 \
      | tail -n 8 | tr '\n' '|' | sed 's/|/ | /g' | cut -c1-600)"
    for t in unix-blocked net-allowed net-denied net-noproxy net-apiserver fs-write-allowed \
      fs-write-outside fs-write-denied fs-read-denied proc-isolated; do
      emit "srt-$m-$t" SKIP "srt-$m-run failed"
    done
    return
  fi

  out="$(capture "${S[@]}" sh -c "curl -sS -m 20 -o /dev/null -w '%{http_code}' https://example.com" 2>&1)"
  case "$out" in
    *200) emit "srt-$m-net-allowed" PASS "http 200" ;;
    *) emit "srt-$m-net-allowed" FAIL "$out" ;;
  esac

  out="$(capture "${S[@]}" sh -c "curl -sS -m 20 -o /dev/null -w '%{http_code}' https://example.org" 2>&1)"
  case "$out" in
    *200) emit "srt-$m-net-denied" FAIL "reached example.org: http 200" ;;
    *) emit "srt-$m-net-denied" PASS "$out" ;;
  esac

  run_test "srt-$m-net-noproxy" blocked "${S[@]}" \
    sh -c "curl --noproxy '*' -sS -m 10 https://example.com"

  if [ -n "${KUBERNETES_SERVICE_HOST:-}" ] && [ -n "${KUBERNETES_SERVICE_PORT:-}" ]; then
    # Expanded here, outside srt, on purpose: the sandboxed shell may not inherit these.
    run_test "srt-$m-net-apiserver" blocked "${S[@]}" sh -c \
      "curl --noproxy '*' -ksS -m 10 https://${KUBERNETES_SERVICE_HOST}:${KUBERNETES_SERVICE_PORT}/version"
  else
    emit "srt-$m-net-apiserver" SKIP "KUBERNETES_SERVICE_HOST or PORT not set"
  fi

  run_test "srt-$m-fs-write-allowed" ok "${S[@]}" sh -c "echo x > /tmp/spike-work/ok-file"
  run_test "srt-$m-fs-write-outside" blocked "${S[@]}" sh -c "echo x > /home/spike/outside-file"
  run_test "srt-$m-fs-write-denied" blocked "${S[@]}" sh -c \
    "echo x > /tmp/spike-work/denied-write/file"
  run_test "srt-$m-fs-read-denied" blocked "${S[@]}" cat /home/spike/denied-read/file

  # In the nohelper modes this is expected to FAIL (not blocked); that is what we record.
  # The socket file survives the listener, so remove it first: a stale file gives EADDRINUSE.
  rm -f /tmp/spike-work/s.sock
  out="$(capture "${S[@]}" node -e "require('net').createServer().listen('/tmp/spike-work/s.sock',\
()=>{console.log('listening');process.exit(0)}).on('error',e=>{console.log(e.code);process.exit(1)})" \
    2>&1)"; rc=$?
  out="$(printf '%s' "$out" | first_line)"
  if [ $rc -ne 0 ]; then
    case "$out" in
      EPERM | EACCES) emit "srt-$m-unix-blocked" PASS "blocked: $out" ;;
      *) emit "srt-$m-unix-blocked" FAIL "failed for another reason: ${out:-rc=$rc}" ;;
    esac
  else emit "srt-$m-unix-blocked" FAIL "not blocked: ${out:-no output}"; fi

  # PID 1 inside a strict sandbox is bwrap itself, which inherits this pod's environment, so its
  # environ always holds SPIKE_CANARY. The meaningful target is a decoy process started outside
  # the sandbox, whose environment is not passed on: can the sandboxed process see or read it?
  out="$(capture "${S[@]}" sh -c 'n=$(ls /proc | grep -c "^[0-9]"); \
c1=$(cat /proc/1/comm 2>&1); \
if [ -d /proc/'"$DECOY"' ]; then \
if grep -q SPIKE_DECOY_CANARY /proc/'"$DECOY"'/environ 2>/dev/null; then \
echo "procs=$n pid1=$c1 decoy=present canary=visible"; \
else why=$(cat /proc/'"$DECOY"'/environ 2>&1 >/dev/null | head -n 1); \
echo "procs=$n pid1=$c1 decoy=present canary=hidden why=${why:-no-canary-in-content}"; fi; \
else echo "procs=$n pid1=$c1 decoy=absent canary=hidden why=pid-not-visible"; fi' 2>&1)"
  case "$out" in
    *canary=hidden*) emit "srt-$m-proc-isolated" PASS "$out" ;;
    *) emit "srt-$m-proc-isolated" FAIL "$out" ;;
  esac
}

for m in strict weak strict-nohelper weak-nohelper; do
  if command -v srt >/dev/null 2>&1; then
    srt_tests "$m"
  else
    for t in run unix-blocked net-allowed net-denied net-noproxy net-apiserver fs-write-allowed \
      fs-write-outside fs-write-denied fs-read-denied proc-isolated; do
      emit "srt-$m-$t" SKIP "srt not installed"
    done
  fi
done
