#!/usr/bin/env bash
# Download agentgateway v1.8.1 (linux amd64), verify sha256, print the binary path.
set -euo pipefail
VER=v1.8.1
DIR="${AGW_DIR:-$HOME/.cache/workcell-spike-secret-proxies}"
NAME=agentgateway-linux-amd64
URL="https://github.com/agentgateway/agentgateway/releases/download/$VER/$NAME"
mkdir -p "$DIR"
BIN="$DIR/$NAME"
TMP="$BIN.tmp"
check() {
  local file=$1 want got
  want=$(awk '{print $1}' "$BIN.sha256")
  got=$(sha256sum "$file" | awk '{print $1}')
  [ "$want" = "$got" ]
}
if [ -f "$BIN" ] && [ -f "$BIN.sha256" ] && check "$BIN"; then
  chmod +x "$BIN"; echo "$BIN"; exit 0
fi
rm -f "$TMP"
curl -fsSL -o "$TMP" "$URL"
curl -fsSL -o "$BIN.sha256" "$URL.sha256"
if ! check "$TMP"; then
  rm -f "$TMP"
  echo "checksum mismatch for $NAME" >&2
  exit 1
fi
chmod +x "$TMP"
mv -f "$TMP" "$BIN"
echo "$BIN"
