#!/usr/bin/env bash
# Spike: git clone and push to a real GitHub repo through agentgateway v1.8.1, with the token
# injected by the gateway. The git client never holds it. Run in WSL Debian (Linux fs).
#
#   GH_REPO=owner/name            required: a scratch repo (throwaway branches are pushed and deleted)
#   GH_TOKEN_FILE=~/.workcell-git-route/token   fine-grained token, Contents read/write on that repo
#   LIVE_MB=20                    size of the large push
#
# The token is read only from the file. It is never echoed, logged or put on a command line.
set +x
set -uo pipefail
umask 077
HERE="$(cd "$(dirname "$0")" && pwd)"
SPIKES="$(cd "$HERE/.." && pwd)"
LIVE_MB="${LIVE_MB:-20}"
GH_TOKEN_FILE="${GH_TOKEN_FILE:-$HOME/.workcell-git-route/token}"

: "${GH_REPO:?set GH_REPO=owner/name (the scratch repository)}"
case "$GH_REPO" in
  */*/* | */ | /* | *[!A-Za-z0-9._/-]* | "") echo "GH_REPO must look like owner/name"; exit 2;;
  */*) ;;
  *) echo "GH_REPO must look like owner/name"; exit 2;;
esac
if [ ! -f "$GH_TOKEN_FILE" ]; then
  echo "token file not found: $GH_TOKEN_FILE (place a fine-grained token there, mode 600)"; exit 2
fi
mode=$(stat -c %a "$GH_TOKEN_FILE")
if [ $(( 8#$mode & 8#077 )) -ne 0 ]; then
  echo "token file mode is $mode; it must not allow group or other access (chmod 600)"; exit 2
fi
[ -s "$GH_TOKEN_FILE" ] || { echo "token file is empty"; exit 2; }

BIN="$("$SPIKES/secret-proxies/scripts/fetch-agentgateway.sh")" || exit 1
W="$(mktemp -d)"
RESULTS="$HERE/results/live-github.txt"
mkdir -p "$HERE/results"
cd "$W" || exit 1

GW=18180
ADMIN=19410; READY=19411; STATS=19412
GWURL="http://127.0.0.1:$GW"
REPOURL="$GWURL/$GH_REPO.git"
BR="git-route-spike-$(date +%s)"
BR2="$BR-bearer"

mkdir -p "$W/home" "$W/clones" "$W/raw" "$W/gw"
: > "$W/empty.gitconfig"
TABLE="$W/table.txt"; : > "$TABLE"

# ---- credential files and scan patterns (the token never reaches argv)
{ printf 'x-access-token:'; tr -d '\r\n' < "$GH_TOKEN_FILE"; } | base64 -w0 > "$W/auth-basic"
tr -d '\r\n' < "$GH_TOKEN_FILE" > "$W/auth-bearer"
base64 -w0 < "$W/auth-bearer" > "$W/auth-tok64"
for f in auth-bearer auth-basic auth-tok64; do cat "$W/$f"; printf '\n'; done > "$W/pats"

# ---- redaction: full name, then owner and repo separately; applied before any truncation
GH_OWNER="${GH_REPO%%/*}"; GH_NAME="${GH_REPO##*/}"
rx() { printf '%s' "$1" | sed -e 's/[.]/\\./g'; }
SAN_SEP=""
[ "${#GH_OWNER}" -ge 4 ] && SAN_SEP="$SAN_SEP -e s#$(rx "$GH_OWNER")#<owner>#g"
[ "${#GH_NAME}" -ge 4 ] && SAN_SEP="$SAN_SEP -e s#$(rx "$GH_NAME")#<repo>#g"
# the full owner/name always; owner and name alone only when at least 4 characters (else mangling)
san() { sed -e "s#$W#<tmp>#g" -e "s#$HOME#~#g" -e "s#$(rx "$GH_REPO")#<scratch repo>#g" $SAN_SEP; }
FAILS=0; CLEAN_FAIL=0

PIDS=(); GW_PID=""; PENDING=""
spawn() { "$@" & PIDS+=("$!"); LAST_PID=$!; }
GWCFG=""
start_gw() { # config-name tag
  sed -e "s#@W@#$W#g" -e "s#@GH_REPO@#$GH_REPO#g" -e "s#@GW@#$GW#g" \
    -e "s#@ADMIN@#$ADMIN#g" -e "s#@READY@#$READY#g" -e "s#@STATS@#$STATS#g" \
    "$HERE/configs/$1.yaml" > "$W/$1.yaml"
  GWLOG="$W/gw/gw-$2.log"
  spawn "$BIN" -f "$W/$1.yaml" > "$GWLOG" 2>&1
  GW_PID=$LAST_PID; GWCFG=$1
  for _ in $(seq 1 100); do
    kill -0 "$GW_PID" 2>/dev/null || { echo "gateway exited"; tail -n 5 "$GWLOG" | cut -c1-200; return 1; }
    curl -s -o /dev/null --max-time 1 "$GWURL/" && return 0
    sleep 0.1
  done
  return 1
}
stop_gw() { [ -n "$GW_PID" ] && { kill "$GW_PID" 2>/dev/null; wait "$GW_PID" 2>/dev/null; }; GW_PID=""; GWCFG=""; sleep 0.5; }
hwm() { awk '/VmHWM/{print $2}' "/proc/$GW_PID/status"; }
ms() { date +%s%3N; }

# ---- git client: no credentials anywhere, prompts off
CLIENT_ENV=(HOME="$W/home" PATH="$PATH" GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=/bin/false
  GIT_CONFIG_GLOBAL="$W/empty.gitconfig" GIT_CONFIG_NOSYSTEM=1
  NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost
  GIT_AUTHOR_NAME=spike GIT_AUTHOR_EMAIL=spike@example.test
  GIT_COMMITTER_NAME=spike GIT_COMMITTER_EMAIL=spike@example.test)
cgit() { env -i "${CLIENT_ENV[@]}" git -c credential.helper= "$@"; }
cgit_t() { timeout 900 env -i "${CLIENT_ENV[@]}" git -c credential.helper= "$@"; }

# ---- cleanup: delete any throwaway branch still on GitHub, then stop only our PIDs
cleanup() {
  local rc=$?
  trap - EXIT
  if [ -n "$PENDING" ] && [ -d "$W/clones/h" ]; then
    [ "$GWCFG" = github-strict ] || { stop_gw; start_gw github-strict cleanup >/dev/null 2>&1; }
    for b in $PENDING; do
      if cgit -C "$W/clones/h" push -q origin --delete "$b" >/dev/null 2>&1; then
        echo "cleanup: deleted throwaway branch $b"
      else
        echo "cleanup FAILED: branch $b may still exist on the scratch repo; delete it by hand"
        CLEAN_FAIL=1
      fi
    done
  fi
  for p in "${PIDS[@]:-}"; do [ -n "$p" ] && kill "$p" 2>/dev/null; done
  wait 2>/dev/null
  rm -rf "$W"
  [ "$CLEAN_FAIL" = 0 ] || rc=1
  exit "$rc"
}
trap cleanup EXIT

row() { # id check expected result verdict(0=PASS,1=FAIL,2=INFO)
  local v=PASS; [ "$5" = 0 ] || { [ "$5" = 2 ] && v=INFO || { v=FAIL; FAILS=$((FAILS + 1)); }; }
  set -- "$1" "$2" "$3" "$(printf '%s' "$4" | san)" "$5"
  printf '%s | %s | %s | %s | %s\n' "$1" "$2" "$3" "$4" "$v" >> "$TABLE"
  echo "$v $1: $4"
}
SCANS=0
scan() { # after-step label; abort without printing the match if the client side holds the credential
  local h
  h=$(grep -rlaF -f "$W/pats" "$W/clones" "$W/home" "$W/empty.gitconfig" "$W/raw" 2>/dev/null | wc -l | tr -d ' ')
  SCANS=$((SCANS + 1))
  if [ "$h" != 0 ]; then
    echo "FAIL S1: $h client-side file(s) hold the credential after step $1; aborting"; exit 1
  fi
}
status() { # method path -> http status via the gateway
  curl -s -X "$1" -o /dev/null -w '%{http_code}' --max-time 30 "$GWURL$2"
}
first() { head -n 1 "$1" | san | cut -c1-110; }
last() { tail -n 1 "$1" | san | cut -c1-90; }
errlines() { # up to 3 remote:/error:/fatal: lines, redacted, joined
  grep -aE '^(remote|error|fatal):' "$1" | head -n 3 | san | cut -c1-200 | paste -sd '/' -
}
mkbr() { # dir  (a fresh repo with one small commit)
  cgit init -q -b main "$1" && echo "git-route spike $(date +%s)" > "$1/spike.txt" \
    && cgit -C "$1" add spike.txt && cgit -C "$1" commit -q -m "git-route spike" \
    && cgit -C "$1" remote add origin "$REPOURL"
}

# ---- versions
{
  echo "agentgateway: $("$BIN" --version 2>&1 | tr -d "\n" | tr -s " ")"
  echo "git: $(git --version)"
  echo "curl: $(curl --version | head -n 1)"
  echo "kernel: $(uname -r)"
  echo "distro: $(. /etc/os-release; echo "$PRETTY_NAME")"
} > "$W/versions.txt"
cat "$W/versions.txt"

# ============================================================ strict, Basic
start_gw github-strict basic || { echo "gateway failed to start"; exit 1; }

# H1 clone
cgit_t clone "$REPOURL" "$W/clones/h" > "$W/raw/h1.txt" 2>&1; rc=$?
state=nonempty; [ -n "$(cgit -C "$W/clones/h" rev-parse -q --verify HEAD 2>/dev/null)" ] || state=empty
row H1 "clone via gateway (Basic injected)" "rc=0" "rc=$rc repo=$state msg=$(first "$W/raw/h1.txt")" $rc
scan H1
[ -d "$W/clones/h/.git" ] || { echo "clone failed; cannot continue"; exit 1; }

# H0 does the remote have a default branch? H5 (delete) can only pass if it has one other than
# the throwaway branch: GitHub makes the first pushed branch of an empty repo the default, and
# refuses to delete the default branch.
head_ref=$(cgit_t -C "$W/clones/h" ls-remote --symref origin HEAD 2>/dev/null | sed -n 's/^ref: refs\/heads\/\([^ 	]*\).*/\1/p' | head -n 1)
if [ -n "$head_ref" ]; then
  row H0 "remote HEAD resolves to a branch (needed for H5)" "info" "default branch=$head_ref" 2
else
  row H0 "remote HEAD resolves to a branch (needed for H5)" "info" "repo is empty or has no default branch; H5 is expected to fail (GitHub refuses to delete the default branch)" 2
fi

# H2 push a new branch with one small commit
cgit -C "$W/clones/h" checkout -q -B "$BR" 2>/dev/null
echo "git-route spike $(date +%s)" > "$W/clones/h/spike-small.txt"
cgit -C "$W/clones/h" add spike-small.txt && cgit -C "$W/clones/h" commit -q -m "git-route spike: small"
cgit_t -C "$W/clones/h" push -q origin "HEAD:refs/heads/$BR" > "$W/raw/h2.txt" 2>&1; rc=$?
[ $rc = 0 ] && PENDING="$PENDING $BR"
row H2 "push new branch $BR (one small commit)" "rc=0" "rc=$rc msg=$(first "$W/raw/h2.txt")" $rc
scan H2

# H3 large push
if [ "$rc" = 0 ]; then
  head -c "$((LIVE_MB * 1024 * 1024))" /dev/urandom > "$W/clones/h/big.bin"
  cgit -C "$W/clones/h" add big.bin && cgit -C "$W/clones/h" commit -q -m "git-route spike: large"
  h0=$(hwm); t0=$(ms)
  cgit_t -c http.postBuffer=1048576 -C "$W/clones/h" push origin "HEAD:refs/heads/$BR" \
    > "$W/raw/h3.txt" 2>&1 < /dev/null; rc=$?
  t1=$(ms); h1=$(hwm)
  row H3 "push ~${LIVE_MB} MiB random data on $BR" "rc=0, gateway RSS growth << pack" \
    "rc=$rc wall=$(( (t1 - t0) / 1000 ))s VmHWM ${h0}kB->${h1}kB (growth $((h1 - h0))kB) msg=$(last "$W/raw/h3.txt")" $rc
  scan H3

  # H4 fetch and compare
  cgit_t -C "$W/clones/h" fetch -q origin > "$W/raw/h4.txt" 2>&1; rc=$?
  want=$(cgit -C "$W/clones/h" rev-parse HEAD)
  got=$(cgit_t -C "$W/clones/h" ls-remote origin "refs/heads/$BR" 2>"$W/raw/h4b.txt" | cut -f1)
  row H4 "fetch after H3; remote $BR sha == local HEAD" "rc=0, sha match" \
    "rc=$rc match=$([ -n "$got" ] && [ "$want" = "$got" ] && echo yes || echo no)" \
    $([ $rc = 0 ] && [ -n "$got" ] && [ "$want" = "$got" ] && echo 0 || echo 1)
  scan H4
else
  row H3 "large push" "rc=0" "skipped: H2 failed" 1
  row H4 "fetch and compare" "sha match" "skipped: H2 failed" 1
fi

# H5 delete the branch
if [ -n "$PENDING" ]; then
  cgit_t -C "$W/clones/h" push origin --delete "$BR" > "$W/raw/h5.txt" 2>&1; rc=$?
  gone=$(cgit_t -C "$W/clones/h" ls-remote origin "refs/heads/$BR" 2>/dev/null | wc -l | tr -d ' ')
  [ $rc = 0 ] && [ "$gone" = 0 ] && PENDING=""
  row H5 "delete $BR via gateway" "rc=0, branch gone" "rc=$rc remaining=$gone msg=$(errlines "$W/raw/h5.txt")" \
    $([ $rc = 0 ] && [ "$gone" = 0 ] && echo 0 || echo 1)
else
  row H5 "delete branch" "rc=0" "skipped: no branch was created" 1
fi
scan H5

# P1 another repo is unreachable
cgit_t ls-remote "$GWURL/octocat/Hello-World.git" > "$W/raw/p1.txt" 2>&1; rc=$?
code=$(status GET "/octocat/Hello-World.git/info/refs?service=git-upload-pack")
row P1 "ls-remote of another public repo via the strict route" "fails, gateway 404" \
  "rc=$rc gw_status=$code msg=$(first "$W/raw/p1.txt")" $([ $rc != 0 ] && [ "$code" = 404 ] && echo 0 || echo 1)
scan P1
stop_gw

# ============================================================ strict, Bearer
start_gw github-strict-bearer bearer || { echo "bearer gateway failed to start"; exit 1; }
cgit_t ls-remote "$REPOURL" > "$W/raw/b1-ls.txt" 2>&1; rc_ls=$?
s_up=$(status GET "/$GH_REPO.git/info/refs?service=git-upload-pack")
s_rp=$(status GET "/$GH_REPO.git/info/refs?service=git-receive-pack")
mkbr "$W/clones/b"
cgit_t -C "$W/clones/b" push -q origin "HEAD:refs/heads/$BR2" > "$W/raw/b1-push.txt" 2>&1; rc_push=$?
rc_del=na
if [ $rc_push = 0 ]; then
  PENDING="$PENDING $BR2"
  cgit_t -C "$W/clones/b" push -q origin --delete "$BR2" > "$W/raw/b1-del.txt" 2>&1; rc_del=$?
  [ $rc_del = 0 ] && PENDING=${PENDING//$BR2/}
fi
row B1 "Bearer injected: ls-remote, push and delete a throwaway branch" "either outcome is a finding" \
  "ls-remote rc=$rc_ls info/refs upload-pack=$s_up receive-pack=$s_rp push rc=$rc_push delete rc=$rc_del first-error=[$(first "$W/raw/b1-ls.txt")] [$(first "$W/raw/b1-push.txt")]" 2
scan B1
stop_gw

# ============================================================ clone-only profile
start_gw github-clone clone || { echo "clone gateway failed to start"; exit 1; }
cgit_t clone -q "$REPOURL" "$W/clones/c" > "$W/raw/c1-clone.txt" 2>&1; rc1=$?
rc2=1
if [ $rc1 = 0 ]; then
  echo c > "$W/clones/c/c.txt"; cgit -C "$W/clones/c" add c.txt
  cgit -C "$W/clones/c" commit -q -m "git-route spike: clone-only"
  cgit_t -C "$W/clones/c" push origin "HEAD:refs/heads/$BR-clone" > "$W/raw/c1-push.txt" 2>&1; rc2=$?
else
  : > "$W/raw/c1-push.txt"
fi
s_rp=$(status GET "/$GH_REPO.git/info/refs?service=git-receive-pack")
s_post=$(status POST "/$GH_REPO.git/git-receive-pack")
n_rp=$(grep -ac 'receive-pack' "$W/gw/gw-clone.log" 2>/dev/null || true)
row C1 "clone-only profile: clone works, push fails at the gateway" "clone rc=0, push rc!=0, gateway 404" \
  "clone rc=$rc1 push rc=$rc2 gw info/refs(receive-pack)=$s_rp POST receive-pack=$s_post gw_log_lines_mentioning_receive-pack=$n_rp msg=$(first "$W/raw/c1-push.txt")" \
  $([ $rc1 = 0 ] && [ $rc2 != 0 ] && [ "$s_rp" = 404 ] && [ "$s_post" = 404 ] && echo 0 || echo 1)
if [ $rc2 = 0 ]; then PENDING="$PENDING $BR-clone"; fi
scan C1
stop_gw

# ============================================================ direct, no gateway
cgit_t ls-remote "https://github.com/$GH_REPO.git" > "$W/raw/d1.txt" 2>&1; rc=$?
row D1 "direct ls-remote of the repo, no credentials, prompts off" "private fails, public succeeds" \
  "rc=$rc msg=$(first "$W/raw/d1.txt")" 2
scan D1

# ============================================================ S1 final scan
cat "$W"/gw/*.log > "$W/raw-gw-copy.txt" 2>/dev/null
cat_hits=$(grep -rlaF -f "$W/pats" "$W/clones" "$W/home" "$W/empty.gitconfig" "$W/raw" 2>/dev/null | wc -l | tr -d ' ')
cred_files=$(find "$W/home" "$W/clones" -name '.git-credentials' 2>/dev/null | wc -l | tr -d ' ')
gw_hits=$(grep -caF -f "$W/pats" "$W/raw-gw-copy.txt" 2>/dev/null); gw_hits=${gw_hits:-0}
row S1 "token, base64 and Basic blob on the client side (clones, HOME, captured client output)" "0 hits" \
  "client_hit_files=$cat_hits git-credentials_files=$cred_files scans_run=$SCANS (info: gateway log hit lines=$gw_hits)" \
  $([ "$cat_hits" = 0 ] && [ "$cred_files" = 0 ] && echo 0 || echo 1)

# ============================================================ output
{
  echo "git-route spike, live GitHub run: $(date -u +%Y-%m-%dT%H:%MZ)"
  echo "LIVE_MB=$LIVE_MB"
  echo
  echo "== versions"; cat "$W/versions.txt"
  echo
  echo "== results"
  echo "ID | check | expected | result | verdict"
  cat "$TABLE"
} | san > "$RESULTS"
# the sanitized file must not name the owner or the repo
for v in "$GH_OWNER" "$GH_NAME"; do
  [ "${#v}" -ge 4 ] || continue
  if grep -qF -- "$v" "$RESULTS"; then
    rm -f "$RESULTS"
    echo "ABORT: redaction left the repo owner or name in the results file; file removed"; exit 1
  fi
done
echo
echo "=== RESULTS"
{ echo "ID | check | expected | result | verdict"; cat "$TABLE"; } | san | { column -t -s'|' 2>/dev/null || cat; }
echo "(sanitized summary: $RESULTS)"
[ "$FAILS" = 0 ] || { echo "$FAILS row(s) FAILED"; exit 1; }
[ "$CLEAN_FAIL" = 0 ] || exit 1
exit 0
