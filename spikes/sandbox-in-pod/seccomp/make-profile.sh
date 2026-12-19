#!/usr/bin/env bash
# Build seccomp/spike-bwrap.json: an OCI runtime-spec seccomp profile derived from the moby
# default profile, plus an unconditional allow rule for the syscalls that bubblewrap needs.
# Needs curl and jq.
#
# The moby file is in Docker's own format: rules carry includes/excludes conditions (caps,
# arches, minKernel) and the top level has archMap. containerd loads Kubernetes Localhost
# profiles as plain OCI LinuxSeccomp JSON and ignores those fields, so the conditions are
# resolved here, for a container that holds no capabilities, on one architecture:
#   - a rule with a non-empty includes.caps is dropped (we hold none);
#   - a rule with excludes.caps stays (same reason);
#   - includes.arches keeps the rule only if it lists ARCH; excludes.arches drops it if it does;
#   - includes.minKernel is assumed satisfied, so the rule stays;
#   - includes, excludes and comment are then removed from every rule.
#
# Environment (all optional):
#   EXTRA_SYSCALLS  space separated names to allow with no condition (may be empty)
#   ARCH            amd64 (default) or arm64
#   OUT             output file (default: spike-bwrap.json next to this script)
set -euo pipefail

# The default is the measured minimum: removing any one of these five stops bubblewrap.
# clone3, setns and sethostname were in the list before and are not needed.
EXTRA_SYSCALLS="${EXTRA_SYSCALLS-unshare clone mount umount2 pivot_root}"
ARCH="${ARCH:-amd64}"

# Pinned moby release tag (checked: the URL returns HTTP 200).
MOBY_TAG="v27.3.1"
URL="https://raw.githubusercontent.com/moby/moby/${MOBY_TAG}/profiles/seccomp/default.json"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="${OUT:-${here}/spike-bwrap.json}"

case "$ARCH" in
  amd64) scmp_arch="SCMP_ARCH_X86_64" ;;
  arm64) scmp_arch="SCMP_ARCH_AARCH64" ;;
  *)
    echo "make-profile.sh: ARCH must be amd64 or arm64, got '$ARCH'" >&2
    exit 1
    ;;
esac

for tool in curl jq; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "make-profile.sh: '$tool' is required but not installed" >&2
    exit 1
  }
done

tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
curl -fsSL -m 60 -o "$tmp" "$URL"

# Resolve the conditions, then remove the extra names from every remaining rule (so no rule
# contradicts ours), drop rules left empty, and append one unconditional allow rule.
jq --arg names "$EXTRA_SYSCALLS" --arg arch "$ARCH" --arg scmp "$scmp_arch" '
  ($names | split(" ") | map(select(length > 0))) as $extra
  | (.archMap[] | select(.architecture == $scmp)) as $am
  | {
      defaultAction,
      defaultErrnoRet,
      architectures: ([$am.architecture] + ($am.subArchitectures // [])),
      syscalls: (
        [ .syscalls[]
          | select((.includes.caps // []) | length == 0)
          | select(.includes.arches == null or (.includes.arches | index($arch)))
          | select(.excludes.arches == null or ((.excludes.arches | index($arch)) | not))
          | del(.includes, .excludes, .comment)
        ]
        | map(.names -= $extra | select(.names | length > 0))
        | . + (if ($extra | length) > 0
               then [{"names": $extra, "action": "SCMP_ACT_ALLOW"}] else [] end)
      )
    }
' < "$tmp" | tr -d '\r' > "$out" # jq on Windows writes CRLF; the checked-in file and its md5 are LF

echo "wrote $out (from $URL; ARCH=$ARCH; extras: ${EXTRA_SYSCALLS:-none})"
