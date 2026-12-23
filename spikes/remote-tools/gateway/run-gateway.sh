#!/usr/bin/env bash
# Spike: run agentgateway with mcp-route.yaml in the foreground (Linux).
# Usage: run-gateway.sh <backend-host:port> <token-file>
# The config is copied to a Linux tmpdir because config watching fails on /mnt/c.
set -euo pipefail
BACKEND="${1:?usage: run-gateway.sh <backend-host:port> <token-file>}"
TOKEN_FILE="$(realpath -e "${2:?usage: run-gateway.sh <backend-host:port> <token-file>}")"
HERE="$(cd "$(dirname "$0")" && pwd)"
BIN="$(bash "$HERE/../../secret-proxies/scripts/fetch-agentgateway.sh" | tail -n1)"
DIR="$(mktemp -d)"
sed -e "s#@BACKEND_HOST@#${BACKEND%:*}#" -e "s#@BACKEND_PORT@#${BACKEND##*:}#" \
  -e "s#@TOKEN_FILE@#$TOKEN_FILE#" "$HERE/mcp-route.yaml" > "$DIR/config.yaml"
exec "$BIN" -f "$DIR/config.yaml"
