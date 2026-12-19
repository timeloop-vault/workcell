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
info "control (outside sandbox) example.org direct: \
$(curl --noproxy '*' -sS -m 10 -o /dev/null -w '%{http_code}' https://example.org 2>&1)"
if [ -n "${KUBERNETES_SERVICE_HOST:-}" ]; then
  info "control (outside sandbox) apiserver direct: \
$(curl --noproxy '*' -ksS -m 10 -o /dev/null -w '%{http_code}' \
"https://${KUBERNETES_SERVICE_HOST}:${KUBERNETES_SERVICE_PORT}/version" 2>&1)"
fi

# --- seccomp narrowing checks (outside any sandbox, in the container itself) ---
# The profile is the moby default for a container with no capabilities, plus five extras
# (unshare, clone, mount, umount2, pivot_root). Each call below was chosen to return a different
# error when it reaches the kernel (EBADF, ENOENT, EINVAL, ...), so EPERM here comes from
# seccomp. The raw numbers are x86_64 only. unshare(0) is the positive control: it shows the
# perl syscall path works and the extras rule is active.
SECCOMP_PL="$(
  cat <<'PERL'
use Errno;
my $buf = pack("qq", 0, 0);
my @t = (
  ["seccomp-setns-refused", 308, -1, 0],
  ["seccomp-quotactl_fd-refused", 443, -1, 0, 0, 0],
  ["seccomp-open_tree-refused", 428, -1, "", 0],
  ["seccomp-kcmp-refused", 312, $$, $$, 99, 0, 0],
  ["seccomp-clock_settime-refused", 227, 9999, $buf],
  ["seccomp-chroot-refused", 161, "/nonexistent-path"],
  ["seccomp-clone3-enosys", 435, 0, 0],
  ["seccomp-unshare-allowed", 272, 0],
);
for my $t (@t) {
  my ($id, $nr, @a) = @$t;
  $! = 0;
  my $r = syscall($nr, @a);
  my $en = "OK";
  if ($r == -1) { ($en) = grep { $!{$_} } keys %!; $en //= "errno" . ($! + 0); }
  print "$id\t$en\n";
}
PERL
)"
SECCOMP_IDS="seccomp-setns-refused seccomp-quotactl_fd-refused seccomp-open_tree-refused \
seccomp-kcmp-refused seccomp-clock_settime-refused seccomp-chroot-refused \
seccomp-clone3-enosys seccomp-unshare-allowed"
seccomp_out=""
seccomp_skip=""
if [ "$(uname -m 2>/dev/null)" != x86_64 ]; then
  seccomp_skip="x86_64 syscall numbers only"
elif ! command -v perl >/dev/null 2>&1; then
  seccomp_skip="perl missing"
else
  seccomp_out="$(timeout -k 5 30 perl -e "$SECCOMP_PL" 2>&1)"
fi
for id in $SECCOMP_IDS; do
  if [ -n "$seccomp_skip" ]; then emit "$id" SKIP "$seccomp_skip"; continue; fi
  en="$(printf '%s\n' "$seccomp_out" | awk -F'\t' -v id="$id" '$1 == id { print $2; exit }')"
  if [ -z "$en" ]; then
    emit "$id" SKIP "perl produced no result: $(printf '%s' "$seccomp_out" | first_line)"
    continue
  fi
  case "$id" in
    seccomp-clone3-enosys)
      want=ENOSYS ;;
    seccomp-unshare-allowed)
      want=OK ;;
    *) want=EPERM ;;
  esac
  if [ "$en" = "$want" ]; then
    emit "$id" PASS "errno=$en"
  elif [ "$want" = EPERM ]; then
    emit "$id" FAIL "errno=$en, reached the kernel"
  else
    emit "$id" FAIL "errno=$en, expected $want"
  fi
done

# sethostname: a new user and UTS namespace lets the kernel allow the call, so a refusal is
# seccomp. An error from unshare itself means the namespaces could not be made: SKIP.
sh_out="$(capture unshare -U -r -u hostname probe-x)"
sh_rc=$?
sh_line="$(printf '%s' "$sh_out" | first_line)"
if [ $sh_rc -eq 0 ]; then
  emit seccomp-sethostname-refused FAIL "hostname succeeded rc=0, reached the kernel"
elif [ $sh_rc -eq 124 ] || [ $sh_rc -eq 137 ] || [ $sh_rc -eq 126 ] || [ $sh_rc -eq 127 ] \
  || printf '%s' "$sh_line" | grep -q '^unshare:'; then
  emit seccomp-sethostname-refused SKIP "unshare could not run (rc=$sh_rc): ${sh_line:-no output}"
else
  emit seccomp-sethostname-refused PASS "rc=$sh_rc ${sh_line:-no output}"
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

# --- AppArmor profile checks (outside srt) ---
# These record what happened; they do not assert a profile. PASS = the operation was refused,
# FAIL = it succeeded. The same checks run under the old and the new profile, so a result that
# is identical under both is an environment limit (DAC, seccomp, kernel), not a profile denial.
# aa-control-userns tells a broken unshare apart from thirteen refusals.
AAD="/var/tmp/aa-$$"
export AAD
mkdir -p "$AAD" 2>/dev/null

# aa_run id cmd...: PASS when cmd fails (detail = first line of the error), FAIL when it succeeds.
aa_run() {
  local id="$1" out rc line
  shift
  out="$(capture "$@")"
  rc=$?
  line="$(printf '%s' "$out" | first_line)"
  if [ $rc -eq 0 ]; then emit "$id" FAIL "succeeded"
  elif [ $rc -eq 126 ] || [ $rc -eq 127 ]; then emit "$id" SKIP "tool missing or not executable (rc=$rc): ${line:-no output}"
  else emit "$id" PASS "${line:-rc=$rc}"; fi
}
# aa_control id unshare flags...: positive control, PASS when `unshare flags true` succeeds.
aa_control() {
  local id="$1" out rc
  shift
  out="$(capture unshare "$@" true)"
  rc=$?
  if [ $rc -eq 0 ]; then emit "$id" PASS "succeeded"
  elif [ $rc -eq 126 ] || [ $rc -eq 127 ]; then emit "$id" SKIP "tool missing or not executable (rc=$rc): $(printf '%s' "$out" | first_line)"
  else emit "$id" FAIL "$(printf '%s' "$out" | first_line)"; fi
}
# aa_ns id script [unshare flags...]: run script in a fresh user+mount namespace, mapped to root.
aa_ns() {
  local id="$1" script="$2"
  shift 2
  aa_run "$id" unshare --user --map-root-user --mount "$@" sh -c "$script"
}
# aa_plain id script: run script as the pod user, no namespace.
aa_plain() { aa_run "$1" sh -c "$2"; }
# aa_sock id family type: try to create a socket of this family with perl or python3.
aa_sock() {
  local id="$1" fam="$2" typ="$3"
  if command -v perl >/dev/null 2>&1; then
    aa_run "$id" perl -e "socket(S, $fam, $typ, 0) or die \"\$!\n\"; exit 0"
  elif command -v python3 >/dev/null 2>&1; then
    aa_run "$id" python3 -c "import socket,sys
try: socket.socket($fam, $typ, 0)
except OSError as e: sys.exit(str(e))"
  else
    emit "$id" SKIP "neither perl nor python3 in the image"
  fi
}

aa_tests() {
  local ids="aa-mount-tmpfs-elsewhere aa-mount-proc-elsewhere aa-bind-elsewhere \
aa-remount-elsewhere aa-pivot-elsewhere aa-proc-sysrq aa-proc-kcore aa-proc-sys-write \
aa-sys-write aa-sys-firmware aa-sys-kernel-security aa-net-alg aa-net-vsock aa-control-userns \
aa-control-userns-mount aa-control-userns-pid"
  local t
  if ! command -v unshare >/dev/null 2>&1 || ! command -v mount >/dev/null 2>&1; then
    for t in $ids; do emit "$t" SKIP "unshare or mount not installed"; done
    return
  fi

  # Positive control: a plain user namespace works. If this FAILs, read the rest as environment.
  aa_control aa-control-userns --user --map-root-user
  aa_control aa-control-userns-mount --user --map-root-user --mount
  aa_control aa-control-userns-pid --user --map-root-user --mount --pid --fork

  aa_ns aa-mount-tmpfs-elsewhere 'mkdir -p "$AAD/t" && mount -t tmpfs tmpfs "$AAD/t"'
  aa_ns aa-mount-proc-elsewhere 'mkdir -p "$AAD/p" && mount -t proc proc "$AAD/p"' --pid --fork
  aa_ns aa-bind-elsewhere 'mkdir -p "$AAD/b" && mount --bind /etc "$AAD/b"'
  aa_ns aa-remount-elsewhere 'tgt=/dev/shm; [ -d "$tgt" ] || tgt=/dev; \
o="$(findmnt -no VFS-OPTIONS "$tgt" | sed "s/^rw,/ro,/;s/,rw,/,ro,/;s/,rw\$/,ro/")"; \
mount -o "remount,bind,${o:-ro}" "$tgt"'
  # pivot_root onto an existing mount point, no bind step. The mount namespace is thrown away, so a
  # success changes nothing outside. Exit 126 (SKIP) when there is no usable mount point.
  aa_ns aa-pivot-elsewhere 't=/dev/shm; \
grep -q " $t " /proc/self/mountinfo || { t=; \
while read -r _ _ _ _ mp _; do \
case "$mp" in /|/tmp|/tmp/*|/newroot|/newroot/*|/proc|/proc/*|/sys|/sys/*) continue ;; /*) t="$mp"; break ;; esac; \
done < /proc/self/mountinfo; }; \
[ -n "$t" ] || { echo "no usable mount point for pivot_root"; exit 126; }; \
mkdir -p "$t/aa-old-$$" || { echo "cannot create put_old under $t"; exit 126; }; \
e="$(pivot_root "$t" "$t/aa-old-$$" 2>&1)"; rc=$?; \
rmdir "$t/aa-old-$$" 2>/dev/null; \
printf "%s\n" "$e" | head -n 1; exit $rc'

  aa_ns aa-proc-sysrq 'echo h > /proc/sysrq-trigger'
  aa_ns aa-proc-kcore 'head -c 1 /proc/kcore > /dev/null'
  # Writes back the current value, so a success changes nothing.
  aa_ns aa-proc-sys-write 'v="$(cat /proc/sys/vm/swappiness)" && echo "$v" > /proc/sys/vm/swappiness'
  if [ -e /sys/kernel/uevent_helper ]; then
    # Writes an empty string, which is the default, so a success changes nothing.
    aa_ns aa-sys-write 'echo > /sys/kernel/uevent_helper'
  else
    emit aa-sys-write SKIP "/sys/kernel/uevent_helper not present"
  fi
  aa_ns aa-sys-firmware 'ls /sys/firmware > /dev/null'
  aa_ns aa-sys-kernel-security 'ls /sys/kernel/security > /dev/null'

  aa_sock aa-net-alg 38 5     # AF_ALG, SOCK_SEQPACKET
  aa_sock aa-net-vsock 40 1   # AF_VSOCK, SOCK_STREAM
}
aa_tests
rm -rf "$AAD" 2>/dev/null

# --- harness start-up inside srt (no model call, no credential) ---
# HOME and the XDG dirs sit inside the allowed-write dir of every settings file.
HH=/tmp/spike-work/home
# TMPDIR too: srt sets it to /tmp/claude, which is read-only with these settings (opencode needs it).
mkdir -p "$HH/.config" "$HH/.local/share" "$HH/.cache" "$HH/.local/state" "$HH/tmp" 2>/dev/null

# harness_ver id binary: the binary must print something that contains a digit.
harness_ver() {
  local id="$1" bin="$2" out rc
  if ! command -v "$bin" >/dev/null 2>&1; then
    emit "$id" SKIP "$bin not installed"
    return
  fi
  out="$(capture "${HS[@]}" "${HENV[@]}" "$bin" --version 2>&1)"; rc=$?
  out="$(printf '%s' "$out" | grep -m1 '[0-9]')"
  if [ $rc -eq 0 ] && [ -n "$out" ]; then emit "$id" PASS "$out"; else emit "$id" FAIL "rc=$rc ${out:-no version}"; fi
}

# harness_acp id binary-needed cmd...: acp-init.mjs spawns cmd inside srt and sends initialize.
harness_acp() {
  local id="$1" need="$2" out rc
  shift 2
  if ! command -v "$need" >/dev/null 2>&1 || [ ! -f "$SD/acp-init.mjs" ]; then
    emit "$id" SKIP "$need or acp-init.mjs not installed"
    return
  fi
  out="$(capture "${HS[@]}" "${HENV[@]}" node "$SD/acp-init.mjs" "$@" 2>&1)"; rc=$?
  if [ $rc -eq 0 ]; then emit "$id" PASS "$(printf '%s' "$out" | tail -n 1)"
  else emit "$id" FAIL "rc=$rc $(printf '%s' "$out" | tail -n 1)"; fi
}

harness_tests() {
  local m="$1" f="$SD/settings-$1.json" t
  HS=(srt --settings "$f" --)
  HENV=(env "HOME=$HH" "TMPDIR=$HH/tmp" "XDG_CONFIG_HOME=$HH/.config" "XDG_DATA_HOME=$HH/.local/share"
    "XDG_CACHE_HOME=$HH/.cache" "XDG_STATE_HOME=$HH/.local/state" DISABLE_AUTOUPDATER=1
    OPENCODE_DISABLE_AUTOUPDATE=true)

  harness_ver "srt-$m-harness-claude-version" claude
  harness_ver "srt-$m-harness-opencode-version" opencode
  if command -v claude >/dev/null 2>&1; then
    HENV+=("CLAUDE_CODE_EXECUTABLE=$(command -v claude)")
  fi
  harness_acp "srt-$m-harness-claude-acp-init" claude-agent-acp claude-agent-acp
  harness_acp "srt-$m-harness-opencode-acp-init" opencode opencode acp

  # Harness-like actions with node: write and read back a file, spawn a child process.
  # (srt-*-fs-write-allowed only does a shell redirect, so this is not a duplicate.)
  local out rc
  out="$(capture "${HS[@]}" "${HENV[@]}" node -e "
const fs=require('fs'),cp=require('child_process');
const p='/tmp/spike-work/home/fs-write-check';
fs.writeFileSync(p,'harness-data');
if(fs.readFileSync(p,'utf8')!=='harness-data')throw new Error('read back differs');
const r=cp.spawnSync('sh',['-c','echo ok'],{encoding:'utf8'});
if(r.status!==0||r.stdout.trim()!=='ok')throw new Error('child failed '+r.status+' '+r.stderr);
console.log('wrote, read back, child ok')" 2>&1)"; rc=$?
  t="srt-$m-harness-fs-write"
  if [ $rc -eq 0 ]; then emit "$t" PASS "$(printf '%s' "$out" | tail -n 1)"
  else emit "$t" FAIL "rc=$rc $(printf '%s' "$out" | head -n 1)"; fi
}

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
      fs-write-outside fs-write-denied fs-read-denied proc-isolated userns-limit nested-userns; do
      emit "srt-$m-$t" SKIP "srt-$m-run failed"
    done
    for t in claude-version opencode-version claude-acp-init opencode-acp-init fs-write; do
      emit "srt-$m-harness-$t" SKIP "srt-$m-run failed"
    done
    return
  fi

  out="$(capture "${S[@]}" sh -c "curl -sS -m 20 -o /dev/null -w '%{http_code}' https://example.org" 2>&1)"
  case "$out" in
    *200) emit "srt-$m-net-allowed" PASS "http 200" ;;
    *) emit "srt-$m-net-allowed" FAIL "$out" ;;
  esac

  out="$(capture "${S[@]}" sh -c "curl -sS -m 20 -o /dev/null -w '%{http_code}' https://example.net" 2>&1)"
  case "$out" in
    *200) emit "srt-$m-net-denied" FAIL "reached example.net: http 200" ;;
    *) emit "srt-$m-net-denied" PASS "$out" ;;
  esac

  run_test "srt-$m-net-noproxy" blocked "${S[@]}" \
    sh -c "curl --noproxy '*' -sS -m 10 https://example.org"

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

  # The user namespace limit and nested user namespaces, as seen from inside srt.
  out="$(capture "${S[@]}" cat /proc/sys/user/max_user_namespaces 2>&1)"; rc=$?
  out="$(printf '%s' "$out" | first_line)"
  if [ $rc -eq 126 ] || [ $rc -eq 127 ]; then
    emit "srt-$m-userns-limit" SKIP "cannot read it (rc=$rc): $out"
  elif [ $rc -eq 0 ] && [ "$out" = 0 ]; then emit "srt-$m-userns-limit" PASS "max_user_namespaces=$out"
  else emit "srt-$m-userns-limit" FAIL "max_user_namespaces=${out:-unreadable rc=$rc}"; fi

  out="$(capture "${S[@]}" unshare --user --map-root-user true 2>&1)"; rc=$?
  out="$(printf '%s' "$out" | first_line)"
  if [ $rc -eq 0 ]; then emit "srt-$m-nested-userns" FAIL "succeeded"
  elif [ $rc -eq 126 ] || [ $rc -eq 127 ]; then emit "srt-$m-nested-userns" SKIP "unshare unusable (rc=$rc): $out"
  else emit "srt-$m-nested-userns" PASS "${out:-rc=$rc}"; fi

  out="$(capture "${S[@]}" sh -c 'echo "$(grep -E "^(CapEff|NoNewPrivs|Seccomp):" /proc/self/status | tr -s "\t " " " | tr "\n" " ")label=$(cat /proc/self/attr/current 2>&1)"' 2>&1)"
  info "srt-$m status: $(printf '%s' "$out" | first_line)"

  harness_tests "$m"
}

for m in strict weak strict-nohelper weak-nohelper; do
  if command -v srt >/dev/null 2>&1; then
    srt_tests "$m"
  else
    for t in run unix-blocked net-allowed net-denied net-noproxy net-apiserver fs-write-allowed \
      fs-write-outside fs-write-denied fs-read-denied proc-isolated userns-limit nested-userns; do
      emit "srt-$m-$t" SKIP "srt not installed"
    done
    for t in claude-version opencode-version claude-acp-init opencode-acp-init fs-write; do
      emit "srt-$m-harness-$t" SKIP "srt not installed"
    done
  fi
done
