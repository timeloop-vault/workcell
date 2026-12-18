#!/usr/bin/env bash
# Build seccomp/spike-bwrap.json: the moby default profile plus an unconditional allow rule
# for the syscalls that bubblewrap needs. Needs curl and jq.
set -euo pipefail

# Extra syscalls to allow with no condition. Space separated. Extend here.
EXTRA_SYSCALLS="unshare clone clone3 setns mount umount2 pivot_root sethostname"

# Pinned moby release tag (checked: the URL returns HTTP 200).
MOBY_TAG="v27.3.1"
URL="https://raw.githubusercontent.com/moby/moby/${MOBY_TAG}/profiles/seccomp/default.json"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="${here}/spike-bwrap.json"

for tool in curl jq; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "make-profile.sh: '$tool' is required but not installed" >&2
    exit 1
  }
done

tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
curl -fsSL -m 60 -o "$tmp" "$URL"

# Remove the extra names from every existing rule (so no rule contradicts ours), drop rules
# left empty, then append one unconditional allow rule.
jq --arg names "$EXTRA_SYSCALLS" '
  ($names | split(" ")) as $extra
  | .syscalls |= (
      map(.names -= $extra | select(.names | length > 0))
      + [{"names": $extra, "action": "SCMP_ACT_ALLOW"}]
    )
' "$tmp" > "$out"

echo "wrote $out (from $URL)"
