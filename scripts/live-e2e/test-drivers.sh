#!/bin/bash
# Stub tests of the live bed's drivers (lib.sh, run.sh, container.sh): what they delete and what
# they leave alone, the marker of a completed up, the shared AppArmor profile, an interrupted
# import, exit codes. docker, k3s, apparmor_parser and the program in the unit are stand-ins.
# Shell only until the drivers' logic moves to Rust; these tests then become unit tests there.
#
# Run: bash scripts/live-e2e/test-drivers.sh   (or: just driver-test)
# Needs Linux (bash, GNU tools). No root, docker or k3s. Everything it writes is in its own temp
# directory, which it removes. The last line is "passed N, failed M"; exit 0 only if M is 0.
#
# shellcheck disable=SC2015 # "test && ok || bad" is meant: ok only counts and cannot fail
set -u
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P) || exit 1
REPO=$(cd "$HERE/../.." && pwd -P) || exit 1
T=$(mktemp -d "${TMPDIR:-/tmp}/workcell-driver-test.XXXXXX") || exit 1
T=$(cd "$T" && pwd -P) || exit 1
trap 'rm -rf "$T"' EXIT
trap 'exit 130' INT TERM
mkdir -p "$T/bin" "$T/state" "$T/home"
PASS=0; FAIL=0
ok() { PASS=$((PASS+1)); }
bad() { FAIL=$((FAIL+1)); echo "FAIL: $*"; }
# The outer redirection drops bash's "Killed" notice for the runs that are killed on purpose.
want() { local e=$1 n=$2; shift 2; { ( "$@" ) >"$T/out" 2>&1; } 2>/dev/null; local rc=$?; [ "$rc" = "$e" ] && ok || { bad "$n: rc $rc, want $e"; tail -n 8 "$T/out"; }; }
has() { grep -qF -- "$2" "$1" && ok || bad "$3: no '$2' in $1"; }
hasnt() { grep -qF -- "$2" "$1" && bad "$3: '$2' in $1" || ok; }

# -- a test copy of the tree with the host paths moved under $T ------------------------------------
mkdir -p "$T/tree/scripts" "$T/tree/spikes/sandbox-in-pod" "$T/tree/crates"
: > "$T/tree/Cargo.toml"
cp -R "$HERE" "$T/tree/scripts/live-e2e"
cp -R "$REPO/spikes/sandbox-in-pod/apparmor" "$REPO/spikes/sandbox-in-pod/seccomp" "$T/tree/spikes/sandbox-in-pod/"
E=$T/tree/scripts/live-e2e
sed -i "s#^AA_ROOT=.*#AA_ROOT=$T/state/aa#; s#^AA_PROFILES=.*#AA_PROFILES=$T/state/profiles#; s#^AA_POLICY=.*#AA_POLICY=$T/state/policy#" "$E/lib.sh"
sed -i "s#^SECCOMP_NODE=.*#SECCOMP_NODE=$T/state/seccomp/spike-bwrap.json#; s#/var/tmp/?\*) ;;#$T/?*) ;;#" "$E/run.sh"
sed -i "s#/root/.workcell-e2e/#$T/home/.workcell-e2e/#" "$E/container.sh"
# A path that was not moved would point the drivers at the real host.
moved() { grep -qF -- "$2" "$1" || { echo "test-drivers.sh: no '$2' in ${1##*/}; its sed no longer matches" >&2; exit 1; }; }
moved "$E/lib.sh" "AA_ROOT=$T/state/aa"
moved "$E/lib.sh" "AA_PROFILES=$T/state/profiles"
moved "$E/lib.sh" "AA_POLICY=$T/state/policy"
moved "$E/run.sh" "SECCOMP_NODE=$T/state/seccomp/spike-bwrap.json"
moved "$E/run.sh" "$T/?*) ;;"
moved "$E/container.sh" "$T/home/.workcell-e2e/"
: > "$T/state/profiles"

# -- stubs ----------------------------------------------------------------------------------------
export S=$T/state
cat > "$T/bin/id" <<'EOF'
#!/bin/bash
[ "$*" = -u ] && { echo 0; exit 0; }; exec /usr/bin/id "$@"
EOF
cat > "$T/bin/stat" <<'EOF'
#!/bin/bash
[ "$1 $2" = "-c %u" ] && { echo 0; exit 0; }; exec /usr/bin/stat "$@"
EOF
printf '#!/bin/bash\nexit 0\n' > "$T/bin/chown"
printf '#!/bin/bash\nexit 0\n' > "$T/bin/journalctl"
printf '#!/bin/bash\nexit 0\n' > "$T/bin/dmesg"
cat > "$T/bin/apparmor_parser" <<'EOF'
#!/bin/bash
n=$(sed -n 's/^profile \([^ ]*\) .*/\1/p' "$2" | head -n 1)
case "$1" in
  -r) if ! grep -q "^$n " "$S/profiles"; then
        echo "$n (enforce)" >> "$S/profiles"
        seq=$(( $(cat "$S/seq" 2>/dev/null || echo 0) + 1 )); echo $seq > "$S/seq"
        mkdir -p "$S/policy/$n.$seq"
      fi
      for d in "$S/policy/$n".*; do [ ! -d "$d" ] || sha256sum < "$2" > "$d/sha1"; done ;;
  -R) sed -i "/^$n /d" "$S/profiles"; rm -rf "$S/policy/$n".*; echo "unload $n" >> "$S/log" ;;
esac
EOF
cat > "$T/bin/program" <<'EOF'
#!/bin/bash
# the program in the unit
cmd=$1; shift; in=$(cat)
echo "program $cmd $*" >> "$S/log"
printf '%s\n' "$in" > "$S/stdin.$cmd"
echo "out of $cmd"
if [ "$cmd" = run ]; then
  saved=; while [ $# -gt 0 ]; do [ "$1" = --saved-as ] && saved=$2; shift; done
  [ -f "$S/run.cut" ] || echo "saved: $saved"
  exit "$(cat "$S/run.rc" 2>/dev/null || echo 0)"
fi
exit "$(cat "$S/$cmd.rc" 2>/dev/null || echo 0)"
EOF
cat > "$T/bin/docker" <<'EOF'
#!/bin/bash
echo "docker $*" >> "$S/log"
[ ! -f "$S/daemon.fail" ] || { echo "Cannot connect to the Docker daemon" >&2; exit 1; }
case "$1" in
  info|version|logs) ;;
  buildx)
    case "$2" in
      version) ;;
      ls) [ ! -f "$S/ls.fail" ] || exit 1
        echo "NAME/NODE DRIVER/ENDPOINT STATUS"
        for f in "$S"/builder.*; do [ -f "$f" ] || continue
          echo "${f##*/builder.} docker-container"; echo " \\_ $(cat "$f")  \\_ unix:///var/run/docker.sock running"
        done
        echo "default* docker" ;;
      inspect) b=${!#}; [ -f "$S/builder.$b" ] || exit 1
        printf 'Name:          %s\nDriver:        docker-container\n\nNodes:\nName:      %s\n' "$b" "$(cat "$S/builder.$b")" ;;
      create) while [ $# -gt 0 ]; do [ "$1" = --name ] && b=$2; [ "$1" = --node ] && nd=$2; shift; done
        [ ! -f "$S/builder.$b" ] || exit 1; echo "$nd" > "$S/builder.$b"
        [ ! -f "$S/create.fail" ] || exit 1 ;;
      rm) [ ! -f "$S/brm.fail" ] || exit 1; rm "$S/builder.$3" ;;
      build) case "$*" in *" --load "*) ;; *) exit 1 ;; esac
        while [ $# -gt 0 ]; do [ "$1" = --builder ] && b=$2; [ "$1" = -t ] && img=$2; [ "$1" = --label ] && l=${2#*=}; shift; done
        [ -f "$S/builder.$b" ] || exit 1; echo "$l" > "$S/img.${img//[:\/]/_}" ;;
    esac ;;
  image) img=${!#}; f="$S/img.${img//[:\/]/_}"; [ -f "$f" ] || exit 1; case "$*" in *Labels*) cat "$f" ;; *) cat "$S/image.id" 2>/dev/null || echo sha256:0123456789abcdef0123 ;; esac ;;
  rmi) rm -f "$S/img.${2//[:\/]/_}" ;;
  save) d=$(mktemp -d "$S/save.XXXX")
    printf '{"schemaVersion":2,"manifests":[{"mediaType":"m","digest": "sha256:%064d","size":1}]}\n' $(( $(cat "$S/n" 2>/dev/null || echo 0) + 1 )) > "$d/index.json"
    tar -cf "$3" -C "$d" index.json ;;
  ps) [ ! -f "$S/ctr" ] || echo wce2e-container ;;
  inspect) [ -f "$S/ctr" ] || exit 1; case "$*" in *Labels*) cat "$S/ctr" ;; *Running*) echo true ;; esac ;;
  rm) rm -f "$S/ctr" ;;
  exec) shift 3; [ "$1" = /stage/bin/workcell-live-checks ] && shift; exec program "$@" ;;
  run)
    case "$*" in
      *" -d "*) echo container.sh > "$S/ctr" ;;
      *bwrap-gate*) echo "bubblewrap 0.12.0" ;;
      *render-config*) cat > "$S/stdin.render"; echo "rendered: yes" ;;
      *isolation-probe*) echo "PROBE line" ;;
      *"--entrypoint cat"*) echo binary ;;
      *"--entrypoint bash"*) d=$(mktemp -d "$S/gen.XXXX"); mkdir "$d/agentgateway"; echo c > "$d/agentgateway/config.yaml"; echo e > "$d/engine.json"; tar -cf - -C "$d" . ;;
    esac ;;
esac
EOF
cat > "$T/bin/k3s" <<'EOF'
#!/bin/bash
echo "k3s $*" >> "$S/log"
if [ "$1" = ctr ]; then
  shift 4
  touch "$S/ctrimages"
  case "$1" in
    ls) echo "REF TYPE DIGEST"; cat "$S/ctrimages" ;;
    import) dg=$(tar -xOf - index.json | grep -o 'sha256:[0-9a-f]*'); n=$(( $(cat "$S/n" 2>/dev/null || echo 0) + 1 )); echo $n > "$S/n"
      sed -i '\#^docker.io/library/workcell-e2e-pod:dev #d' "$S/ctrimages"
      printf 'docker.io/library/workcell-e2e-pod:dev m %s\nsha256:id%s m %s\n' "$dg" $n "$dg" >> "$S/ctrimages"
      [ ! -f "$S/import.kill" ] || kill -9 "$PPID" ;;
    rm) sed -i "\\#^$3 #d" "$S/ctrimages" ;;
  esac
  exit 0
fi
shift
case "$1" in
  wait) exit "$(cat "$S/wait.rc" 2>/dev/null || echo 0)" ;;
  describe) echo "describe output" ;;
  get)
    case "$2" in
      pods) cat "$S/inuse" 2>/dev/null || true ;;
      *) f="$S/$2"; [ -f "$f" ] || exit 0
         case "$*" in *managed-by*) sed -n 1p "$f" ;; *token*) sed -n 2p "$f" ;; *) echo "$2/x" ;; esac ;;
    esac ;;
  create)
    if [ "$2" = secret ]; then [ -f "$S/secret" ] && exit 1; cat > "$S/secret.value"; : > "$S/secret"
    else cat > "$S/manifest"; echo run.sh > "$S/pod"; fi ;;
  label) printf 'run.sh\n%s\n' "$(printf '%s\n' "$@" | sed -n 's#^workcell-e2e/token=##p')" > "$S/secret" ;;
  delete) rm -f "$S/$2" "$S/secret.value" ;;
  exec) shift 4; [ "$1" = /stage/bin/workcell-live-checks ] && shift; exec program "$@" ;;
esac
EOF
chmod +x "$T"/bin/*
export PATH="$T/bin:$PATH" HOME=$T/home
# The caller's settings of the bed do not reach the tests.
for v in $(compgen -e); do case $v in WORKCELL_E2E_*|WCE2E_*) unset "$v" ;; esac; done
export WORKCELL_E2E_STAGE=$T/stage-pod
reset() { rm -rf "${T:?}/state/"{image.id,aa,seccomp,log,ctr,pod,secret,ctrimages,n,inuse,policy,seq} "$T/state/"*.{rc,cut,fail,kill} "$T/state/"img.* "$T/state/"builder.* "${T:?}/home" "${T:?}/stage-pod"; mkdir -p "$T/home/.workcell-e2e"; : > "$T/state/profiles"; : > "$T/state/log"; }
tokfile() { printf 'sk-test-not-a-real-key\n' > "$T/key"; chmod 600 "$T/key"; }
C=$E/container.sh; R=$E/run.sh
CW=$T/home/workcell-e2e-container-work; PW=$T/home/workcell-e2e-pod-work

# -- arguments ------------------------------------------------------------------------------------
reset
want 2 container-usage bash "$C"
want 2 container-badcmd bash "$C" nope
want 2 run-usage bash "$R"
want 1 run-badmode env WORKCELL_E2E_MODE=x bash "$R" up
want 1 work-relative env WORKCELL_E2E_WORK=rel bash "$C" up
want 1 work-name env WORKCELL_E2E_WORK="$T/other" bash "$C" up
want 1 work-dotdot env WORKCELL_E2E_WORK="$T/../workcell-e2e" bash "$C" up
want 1 bad-image env 'WORKCELL_E2E_IMAGE=a b' bash "$C" up
want 1 bad-aa env WORKCELL_E2E_AA_NAME=other bash "$C" up
want 1 bad-wait env WORKCELL_E2E_EGRESS_WAIT=x bash "$C" up
want 1 bad-stage env WORKCELL_E2E_STAGE=/etc/x bash "$R" up
want 1 old-stage env WORKCELL_E2E_STAGE=/var/tmp/wclive1 bash "$R" up
want 1 opencode-no-upstream env WORKCELL_E2E_MODE=opencode bash "$R" up
tokfile
want 1 upstream-two-lines env WORKCELL_E2E_MODE=opencode $'WORKCELL_E2E_UPSTREAM=http://a/v1\nkey=x' WORKCELL_E2E_MODEL=m WORKCELL_E2E_TOKEN_FILE="$T/key" bash "$R" up
chmod 644 "$T/key"
want 1 key-mode env WORKCELL_E2E_MODE=opencode WORKCELL_E2E_UPSTREAM=http://models.example.com/v1 WORKCELL_E2E_MODEL=m WORKCELL_E2E_TOKEN_FILE="$T/key" bash "$R" up
has "$T/out" "mode 600" key-mode-msg
printf '  \n' > "$T/key"; chmod 600 "$T/key"
want 1 key-blank env WORKCELL_E2E_MODE=opencode WORKCELL_E2E_UPSTREAM=http://models.example.com/v1 WORKCELL_E2E_MODEL=m WORKCELL_E2E_TOKEN_FILE="$T/key" bash "$R" up
: > "$T/key"
want 1 key-empty env WORKCELL_E2E_MODE=opencode WORKCELL_E2E_UPSTREAM=http://models.example.com/v1 WORKCELL_E2E_MODEL=m WORKCELL_E2E_TOKEN_FILE="$T/key" bash "$R" up

# -- container mode, whole flow --------------------------------------------------------------------
reset
want 0 c-up bash "$C" up
has "$S/log" "program start --mode claude" c-start
has "$S/log" "program egress --mode claude --limit 360" c-egress
[ -f "$CW/stage/bin/workcell-live-checks" ] && [ -f "$CW/stage/measured-versions" ] && [ -f "$CW/stage/workflows/hello.yaml" ] && [ ! -e "$CW/stage/in-pod" ] && ok || bad c-stage
for rc in 0 1 3; do echo $rc > "$S/run.rc"; want $rc c-check-$rc bash "$C" check; done
has "$T/out" "out of run" c-check-out
grep -q "out of run" "$CW"/results/check-*.txt && ok || bad c-results
has "$S/log" "run --bed container --mode claude --token-state placeholder --measured-versions /stage/measured-versions --image workcell-e2e-container:dev --unit wce2e-container" c-run-args
want 0 c-probe bash "$C" probe
has "$T/out" "PROBE line" c-probe-out
want 0 c-down bash "$C" down
[ ! -e "$CW/secret" ] && [ ! -e "$CW/stage" ] && ok || bad c-down-files
has "$S/log" "program stop" c-stop
has "$S/log" "unload workcell-srt" c-unload
want 0 c-purge bash "$C" purge
[ ! -e "$CW" ] && [ ! -e "$S/img.workcell-e2e-container_dev" ] && ok || bad c-purge-left
reset
echo 3 > "$S/run.rc"; want 3 c-all bash "$C" all
has "$S/log" "program stop" c-all-down
reset
echo 1 > "$S/start.rc"; want 1 c-up-fail bash "$C" up
[ ! -e "$CW/secret" ] && ok || bad c-token-left-after-failed-up
reset
echo other > "$S/ctr"
want 1 c-foreign-ctr bash "$C" up
want 0 c-foreign-down bash "$C" down
[ -f "$S/ctr" ] && ok || bad foreign-container-removed
reset
echo other > "$S/img.workcell-e2e-container_dev"
want 1 c-foreign-image bash "$C" up
want 0 c-foreign-purge bash "$C" purge
[ -f "$S/img.workcell-e2e-container_dev" ] && ok || bad foreign-image-removed
reset
tokfile
want 0 c-real-token env WORKCELL_E2E_TOKEN_FILE="$T/key" bash "$C" up
[ "$(cat "$CW/secret/wce2e/token")" = sk-test-not-a-real-key ] && ok || bad c-token-copy
grep -rqF sk-test "$S/log" "$T/out" && bad token-in-argv-or-output || ok

# -- pod mode, opencode ----------------------------------------------------------------------------
reset; tokfile
oc() { env WORKCELL_E2E_MODE=opencode WORKCELL_E2E_UPSTREAM=http://models.example.com/v1 WORKCELL_E2E_MODEL=m WORKCELL_E2E_TOKEN_FILE="$T/key" WORKCELL_E2E_CONTROL_URL=https://control.example.com bash "$R" "$@"; }
want 0 p-up oc up
[ "$(cat "$S/secret.value")" = sk-test-not-a-real-key ] && ok || bad p-secret
[ "$(cat "$S/stdin.start")" = $'upstream=http://models.example.com/v1\nkey=sk-test-not-a-real-key' ] && ok || bad p-start-stdin
[ "$(cat "$S/stdin.egress")" = upstream=http://models.example.com/v1 ] && ok || bad p-egress-stdin
[ "$(head -n 2 "$S/stdin.render")" = $'upstream=http://models.example.com/v1\n---' ] && ok || bad p-render-stdin
has "$S/stdin.render" "@UPSTREAM@" p-render-template
has "$S/manifest" "workcell-e2e.managed-by: run.sh" p-pod-label
has "$S/manifest" "{path: $T/stage-pod," p-hostpath
has "$S/log" "wait --for=condition=Ready pod/wce2e" p-wait
echo 3 > "$S/run.rc"; want 3 p-check oc check
[ "$(cat "$S/stdin.run")" = $'upstream=http://models.example.com/v1\nkey=sk-test-not-a-real-key\ncontrol-url=https://control.example.com' ] && ok || bad p-run-stdin
has "$S/log" "--token-state real" p-token-state
has "$S/log" "--model m" p-model
hasnt "$S/log" sk-test p-key-in-argv
hasnt "$S/log" models.example.com p-upstream-in-argv
hasnt "$S/log" control.example.com p-control-in-argv
want 0 p-reup oc up
want 0 p-down oc down
[ ! -e "$S/pod" ] && [ ! -e "$S/secret" ] && [ ! -e "$T/stage-pod" ] && ok || bad p-down-left
has "$S/log" "unload workcell-srt" p-unload
[ -f "$S/seccomp/spike-bwrap.json" ] && ok || bad p-seccomp-kept-by-down
want 0 p-purge oc purge
[ ! -s "$S/ctrimages" ] && [ ! -e "$PW" ] && [ ! -e "$S/seccomp/spike-bwrap.json" ] && ok || { bad p-purge-left; cat "$S/ctrimages"; }

# -- pod mode: ownership and failures --------------------------------------------------------------
reset
printf 'someone\n' > "$S/pod"
want 1 p-foreign-pod bash "$R" up
want 0 p-foreign-down bash "$R" down
[ -f "$S/pod" ] && ok || bad foreign-pod-deleted
reset
echo "docker.io/library/workcell-e2e-pod:dev m sha256:other" > "$S/ctrimages"
want 1 p-foreign-image bash "$R" up
has "$T/out" "not imported by this script" p-foreign-image-msg
want 0 p-foreign-image-purge bash "$R" purge
has "$S/ctrimages" sha256:other p-foreign-image-kept
reset
mkdir -p "$S/seccomp"; echo different > "$S/seccomp/spike-bwrap.json"
want 1 p-seccomp-foreign bash "$R" up
[ "$(cat "$S/seccomp/spike-bwrap.json")" = different ] && ok || bad seccomp-overwritten
reset
mkdir -p "$S/seccomp"; cp "$T/tree/spikes/sandbox-in-pod/seccomp/spike-bwrap.json" "$S/seccomp/"
want 0 p-seccomp-equal bash "$R" up
want 0 p-seccomp-equal-purge bash "$R" purge
[ -f "$S/seccomp/spike-bwrap.json" ] && ok || bad foreign-equal-seccomp-removed
reset
want 0 p-up2 bash "$R" up
echo changed > "$T/x"; cp "$S/seccomp/spike-bwrap.json" "$T/orig"
echo older > "$S/seccomp/spike-bwrap.json"; sha256sum < "$S/seccomp/spike-bwrap.json" | awk '{print $1}' > "$S/seccomp/spike-bwrap.json.wce2e"
want 0 p-seccomp-replace-own bash "$R" up
cmp -s "$T/orig" "$S/seccomp/spike-bwrap.json" && ok || bad own-seccomp-not-replaced
echo "profiles/spike-bwrap.json" > "$S/inuse"
want 0 p-purge-inuse bash "$R" purge
[ -f "$S/seccomp/spike-bwrap.json" ] && ok || bad in-use-seccomp-removed
reset
echo 1 > "$S/wait.rc"; want 1 p-node-notready bash "$R" up
has "$T/out" "describe output" p-describe
reset
mkdir "$T/stage-pod"; want 1 p-foreign-stage bash "$R" up
[ -d "$T/stage-pod" ] && ok || bad foreign-stage-removed

# -- both modes share the profile -------------------------------------------------------------------
reset
want 0 both-c-up bash "$C" up
want 0 both-p-up bash "$R" up
want 0 both-c-down bash "$C" down
has "$S/profiles" workcell-srt kept-for-pod
has "$T/out" "still used by the pod mode" kept-msg
want 0 both-p-down bash "$R" down
hasnt "$S/profiles" workcell-srt unloaded-at-last
reset
echo "workcell-srt (enforce)" > "$S/profiles"
want 1 pre-up bash "$C" up
has "$T/out" "WORKCELL_E2E_AA_NAME" pre-msg-name
has "$T/out" "WORKCELL_E2E_AA_REPLACE=1" pre-msg-replace
[ ! -e "$S/policy" ] && ok || bad pre-profile-replaced
want 1 pre-p-up bash "$R" up
want 0 pre-down bash "$C" down
has "$S/profiles" workcell-srt preloaded-kept

# -- a cut-off run ----------------------------------------------------------------------------------
reset
want 0 cut-up bash "$C" up
: > "$S/run.cut"
want 1 cut-check-0 bash "$C" check
has "$T/out" "cut off" cut-msg
echo 3 > "$S/run.rc"; want 3 cut-check-3 bash "$C" check
rm "$S/run.rc" "$S/run.cut"
want 0 whole-check bash "$C" check
hasnt "$T/out" "cut off" whole-no-msg
reset
: > "$S/run.cut"; want 1 cut-pod-all bash "$R" all
has "$T/out" "cut off" cut-pod-msg

# -- the builder ------------------------------------------------------------------------------------
BC=$S/builder.workcell-e2e-container; BP=$S/builder.workcell-e2e-pod
reset
want 0 b-up bash "$C" up
has "$S/log" "buildx build --builder workcell-e2e-container --load" b-build-args
[ "$(cat "$BC")" = "$(cat "$CW/builder")" ] && ok || bad b-record
want 0 b-reup bash "$C" up
[ "$(grep -c 'buildx create' "$S/log")" = 1 ] && ok || bad b-created-once
want 0 b-pup bash "$R" up
[ -f "$BP" ] && ok || bad b-pod-builder
want 0 b-purge bash "$C" purge
[ ! -e "$BC" ] && [ -f "$BP" ] && [ ! -e "$CW" ] && ok || bad b-purge
hasnt "$S/log" "rmi rust" b-no-base-rm
hasnt "$S/log" "rmi node" b-no-node-rm
hasnt "$S/log" "prune" b-no-prune
[ "$(grep -c '^docker rmi' "$S/log")" = 1 ] && ok || bad b-one-rmi
reset
echo theirs0 > "$BC"
want 1 b-foreign-up bash "$C" up
has "$T/out" "no record that this bed made it" b-foreign-msg
want 0 b-foreign-purge bash "$C" purge
has "$BC" theirs0 b-foreign-kept
hasnt "$S/log" "buildx rm" b-foreign-no-rm
reset
echo theirs0 > "$BP"
want 1 b-foreign-pup bash "$R" up
want 0 b-foreign-ppurge bash "$R" purge
has "$BP" theirs0 b-foreign-pkept
reset
want 0 b-up3 bash "$C" up
echo theirs0 > "$BC"
want 0 b-replaced-purge bash "$C" purge
has "$BC" theirs0 b-replaced-kept
reset
: > "$S/create.fail"; want 1 b-create-fail bash "$C" up
rm "$S/create.fail"; want 0 b-create-fail-purge bash "$C" purge
[ ! -e "$BC" ] && ok || bad b-interrupted-create-left
reset
want 0 b-up4 bash "$C" up
: > "$S/brm.fail"; want 1 b-rm-fail bash "$C" purge
[ -f "$CW/builder" ] && ok || bad b-record-lost
rm "$S/brm.fail"; : > "$S/ls.fail"; want 1 b-ls-fail bash "$C" purge
[ -f "$CW/builder" ] && [ -f "$BC" ] && ok || bad b-record-lost-ls
want 1 b-ls-fail-up bash "$C" up
rm "$S/ls.fail"; want 0 b-retry bash "$C" purge
[ ! -e "$BC" ] && [ ! -e "$CW" ] && ok || bad b-retry-left

# -- apparmor: whose load ----------------------------------------------------------------------------
# someone else unloads and loads again: same name, same content, a new load
reload() { rm -rf "$S/policy/$1".*; mkdir -p "$S/policy/$1.999"; cp "$S/aa/$1/profile" "$T/p"; sha256sum < "$T/p" > "$S/policy/$1.999/sha1"; }
reset
want 0 aa-up bash "$C" up
reload workcell-srt
want 1 aa-reup-refused bash "$C" up
want 0 aa-down bash "$C" down
has "$S/profiles" workcell-srt aa-reloaded-kept
has "$T/out" "loaded again" aa-reloaded-msg
reset
want 0 aa-up2 bash "$C" up
echo other-content > "$S/policy/workcell-srt.1/sha1"
want 0 aa-down2 bash "$C" down
has "$S/profiles" workcell-srt aa-replaced-kept
reset
echo "workcell-srt (enforce)" > "$S/profiles"; mkdir -p "$S/policy/workcell-srt.7"
want 0 aa-replace env WORKCELL_E2E_AA_REPLACE=1 bash "$C" up
want 0 aa-replace-reup bash "$C" up
want 0 aa-replace-down bash "$C" down
has "$S/profiles" workcell-srt aa-replaced-not-unloaded
hasnt "$S/log" "unload workcell-srt" aa-no-unload
reset
want 1 aa-bad-replace env WORKCELL_E2E_AA_REPLACE=yes bash "$C" up
want 1 aa-bad-pod-name env WORKCELL_E2E_AA_NAME=other bash "$R" up
reset
sed -i "s#^AA_POLICY=.*#AA_POLICY=$T/state/nopolicy#" "$E/lib.sh"
want 0 aa-noid-up bash "$C" up
has "$T/out" "cannot identify this load" aa-noid-warn
want 0 aa-noid-down bash "$C" down
has "$S/profiles" workcell-srt aa-noid-kept
sed -i "s#^AA_POLICY=.*#AA_POLICY=$T/state/policy#" "$E/lib.sh"
reset
echo "workcell-srt (enforce)" > "$S/profiles"
want 0 aa-pod-name env WORKCELL_E2E_AA_NAME=workcell-srt-x bash "$R" up
has "$S/manifest" "      localhostProfile: workcell-srt-x" aa-manifest-name
has "$S/manifest" "localhostProfile: profiles/spike-bwrap.json" aa-manifest-seccomp
has "$S/profiles" workcell-srt-x aa-name-loaded
want 1 aa-pod-purge-other bash "$R" purge
has "$T/out" "WORKCELL_E2E_AA_NAME=workcell-srt-x run.sh down" aa-other-msg
[ -e "$PW" ] && ok || bad aa-work-removed
want 0 aa-pod-down-x env WORKCELL_E2E_AA_NAME=workcell-srt-x bash "$R" down
hasnt "$S/profiles" workcell-srt-x aa-name-unloaded
want 0 aa-pod-purge bash "$R" purge

# -- an interrupted import ---------------------------------------------------------------------------
reset
: > "$S/import.kill"; want 137 i-killed bash "$R" up
[ -s "$PW/importing" ] && [ ! -e "$PW/imported" ] && [ -s "$S/ctrimages" ] && ok || bad i-state
rm "$S/import.kill"
want 0 i-reup bash "$R" up
[ ! -e "$PW/importing" ] && ok || bad i-intent-left
want 0 i-purge bash "$R" purge
[ ! -s "$S/ctrimages" ] && [ ! -e "$PW" ] && ok || { bad i-purge-left; cat "$S/ctrimages"; }
reset
: > "$S/import.kill"; want 137 i-killed2 bash "$R" up
rm "$S/import.kill"
want 0 i-purge-direct bash "$R" purge
[ ! -s "$S/ctrimages" ] && [ ! -e "$PW" ] && ok || { bad i-direct-left; cat "$S/ctrimages"; }

# -- only a completed up is checked ---------------------------------------------------------------
for drv in "$C" "$R"; do
  reset
  if [ "$drv" = "$C" ]; then n=c W=$CW; else n=p W=$PW; fi
  want 0 $n-m-up bash "$drv" up
  [ "$(cat "$W/completed")" = $'claude\n'"workcell-e2e-$([ $n = c ] && echo container || echo pod):dev"$'\nsha256:0123456789abcdef0123' ] && ok || bad $n-marker-content
  want 0 $n-m-check bash "$drv" check
  echo 1 > "$S/start.rc"; want 1 $n-second-up-fails bash "$drv" up
  [ "$n" != p ] || [ -f "$S/pod" ] && ok || bad $n-unit-gone
  [ ! -e "$W/completed" ] && ok || bad $n-marker-left
  [ "$n" != c ] || echo container.sh > "$S/ctr"
  want 1 $n-check-after-failed-up bash "$drv" check
  has "$T/out" "no completed up" $n-failed-up-msg
  rm "$S/start.rc"
  want 0 $n-m-up2 bash "$drv" up
  # fails before preflight is through: the marker is gone all the same
  want 1 $n-early-fail env WORKCELL_E2E_EGRESS_WAIT=x bash "$drv" up
  want 1 $n-check-after-early-fail bash "$drv" check
  want 0 $n-m-up3 bash "$drv" up
  echo sha256:ffff > "$S/image.id"
  want 1 $n-other-id bash "$drv" check
  has "$T/out" "names another image" $n-other-id-msg
  rm "$S/image.id"
  cp "$S/img.workcell-e2e-$([ $n = c ] && echo container || echo pod)_dev" "$S/img.other_dev"
  want 1 $n-other-tag env WORKCELL_E2E_IMAGE=other:dev bash "$drv" check
  has "$T/out" "use the same tag" $n-other-tag-msg
  want 0 $n-m-down bash "$drv" down
  [ ! -e "$W/completed" ] && ok || bad $n-down-keeps-marker
done
reset; tokfile
want 0 m-claude-up bash "$R" up
want 1 m-check-opencode oc check
has "$T/out" "up ran in claude mode" m-check-opencode-msg
hasnt "$S/log" "program run" m-no-run
want 0 m-oc-up oc up
want 1 m-check-claude bash "$R" check
has "$T/out" "up ran in opencode mode" m-check-claude-msg
want 0 m-check-same oc check

# -- unreachable docker or cluster during down -----------------------------------------------------
reset; tokfile
want 0 u-up env WORKCELL_E2E_TOKEN_FILE="$T/key" bash "$C" up
: > "$S/daemon.fail"
# down, purge and all remove the token copy and nothing else
copy() { [ -e "$CW/secret/wce2e/token" ] || { mkdir -p "$CW/secret/wce2e"; echo sk-test-not-a-real-key > "$CW/secret/wce2e/token"; }; }
for cmd in down purge all; do
  copy
  want 1 u-$cmd bash "$C" $cmd
  has "$T/out" "cannot tell" u-$cmd-msg
  has "$T/out" "removed: the token copy" u-$cmd-removed-msg
  has "$T/out" "left: container" u-$cmd-left-msg
  [ ! -e "$CW/secret" ] && ok || bad u-$cmd-token-left
  [ -d "$CW/stage" ] && [ -f "$S/ctr" ] && [ -e "$S/img.workcell-e2e-container_dev" ] && ok || bad u-$cmd-changed
  # `all` starts with an `up`, which drops the marker itself
  [ $cmd = all ] || { [ -f "$CW/completed" ] && ok || bad u-$cmd-marker-gone; }
  [ $cmd != purge ] || has "$T/out" "nothing more was removed" u-purge-stops
done
has "$S/profiles" workcell-srt u-profile-kept
hasnt "$S/log" "unload" u-no-unload
want 1 u-check bash "$C" check
# a failed up that never got to the token step leaves an existing copy alone
copy
want 1 u-reup bash "$C" up
[ -f "$CW/secret/wce2e/token" ] && ok || bad u-reup-removed-token
rm "$S/daemon.fail"; want 0 u-down-again bash "$C" down
reset
want 0 u-pup bash "$R" up
cat > "$T/bin/k3s.down" <<'X'
#!/bin/bash
exit 1
X
mv "$T/bin/k3s" "$T/bin/k3s.ok"; cp "$T/bin/k3s.down" "$T/bin/k3s"; chmod +x "$T/bin/k3s"
want 1 u-pdown bash "$R" down
has "$T/out" "cannot tell" u-pdown-msg
[ -d "$T/stage-pod" ] && [ -f "$PW/completed" ] && [ -f "$PW/token-state" ] && ok || bad u-pdown-changed
has "$S/profiles" workcell-srt u-pprofile-kept
want 1 u-ppurge bash "$R" purge
[ -f "$PW/completed" ] && ok || bad u-ppurge-changed
mv "$T/bin/k3s.ok" "$T/bin/k3s"

# -- a foreign import under our name ---------------------------------------------------------------
foreign='docker.io/library/workcell-e2e-pod:dev m sha256:other'
for next in up purge; do
  reset
  : > "$S/import.kill"; want 137 f-killed-$next bash "$R" up
  rm "$S/import.kill"
  echo "$foreign" > "$S/ctrimages"
  if [ $next = up ]; then
    want 1 f-up bash "$R" up
    has "$T/out" "not imported by this script" f-up-msg
  else
    want 0 f-purge bash "$R" purge
  fi
  has "$T/out" "not what the interrupted import" f-warn-$next
  has "$S/ctrimages" sha256:other f-kept-$next
done

# -- a policy without a hash -----------------------------------------------------------------------
reset
want 0 h-up bash "$C" up
rm "$S/policy/workcell-srt.1/sha1"
want 0 h-down bash "$C" down
has "$S/profiles" workcell-srt h-kept
hasnt "$S/log" "unload" h-no-unload
reset
echo "workcell-srt (enforce)" > "$S/profiles"; mkdir -p "$S/policy/workcell-srt.7"; mkdir -p "$S/aa/workcell-srt"
echo "workcell-srt.7 " > "$S/aa/workcell-srt/load"; : > "$S/aa/workcell-srt/loaded-by-bed"; echo "profile workcell-srt flags {" > "$S/aa/workcell-srt/profile"
want 0 h-oldrecord-down bash "$C" down
has "$S/profiles" workcell-srt h-oldrecord-kept
want 1 h-oldrecord-up bash "$C" up

# -- pure functions -------------------------------------------------------------------------------
sed '/^case "${1:-}" in$/,$d' "$R" > "$E/funcs.sh"
ref() { bash -c 'set -euo pipefail; . "$1"; containerd_ref "$2"' x "$E/funcs.sh" "$1"; }
for p in a=docker.io/library/a:latest a:1=docker.io/library/a:1 u/a=docker.io/u/a:latest \
  registry.example.com/a:2=registry.example.com/a:2 localhost:5000/a=localhost:5000/a:latest; do
  [ "$(ref "${p%%=*}")" = "${p#*=}" ] && ok || bad "ref $p -> $(ref "${p%%=*}")"
done
rm -rf "$T/rw"; mkdir -p "$T/rw/workcell-e2e"
# shellcheck disable=SC2016 # the inner bash expands $1 and $2, this shell must not
want 1 tee-fail-is-not-a-pass bash -c 'set -euo pipefail; . "$1"; WORK=$2; px() { echo y; }; tee() { cat >/dev/null; return 1; }; run_checks real' x "$E/funcs.sh" "$T/rw/workcell-e2e"
# shellcheck disable=SC2016 # the inner bash expands $1 and $2, this shell must not
want 7 all-up-fails bash -c '. "$1"; cmd_up() { return 7; }; cmd_check() { echo CHECKED; }; cmd_down() { echo DOWN; return 1; }; run_all' x "$E/funcs.sh"
has "$T/out" DOWN all-down-after-up; hasnt "$T/out" CHECKED all-no-check
# shellcheck disable=SC2016 # the inner bash expands $1 and $2, this shell must not
want 3 all-check-code bash -c '. "$1"; cmd_up() { :; }; cmd_check() { return 3; }; cmd_down() { return 1; }; pr() { return 5; }; run_all pr' x "$E/funcs.sh"
# shellcheck disable=SC2016 # the inner bash expands $1 and $2, this shell must not
want 1 all-down-code bash -c '. "$1"; cmd_up() { :; }; cmd_check() { :; }; cmd_down() { return 1; }; run_all' x "$E/funcs.sh"

echo "passed $PASS, failed $FAIL"
[ "$FAIL" = 0 ]
