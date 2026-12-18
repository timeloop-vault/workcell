#!/usr/bin/env python3
"""Minimal stdio MCP server (newline-delimited JSON-RPC). Tool env_probe reports its env."""
import json, os, sys

EXPECTED = "tok-test-s-not-a-real-token"


def out(o):
    sys.stdout.write(json.dumps(o) + "\n")
    sys.stdout.flush()


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m, mid = msg.get("method"), msg.get("id")
    if mid is None:
        continue
    if m == "initialize":
        out({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": msg.get("params", {}).get("protocolVersion", "2025-03-26"),
            "capabilities": {"tools": {}}, "serverInfo": {"name": "fake-stdio", "version": "0"}}})
    elif m == "tools/list":
        out({"jsonrpc": "2.0", "id": mid, "result": {"tools": [{
            "name": "env_probe", "description": "report environment",
            "inputSchema": {"type": "object", "properties": {}}}]}})
    elif m == "tools/call":
        r = {"env_names": sorted(os.environ),
             "upstream_token_matches": os.environ.get("UPSTREAM_TOKEN") == EXPECTED}
        out({"jsonrpc": "2.0", "id": mid, "result": {
            "content": [{"type": "text", "text": json.dumps(r)}]}})
    else:
        out({"jsonrpc": "2.0", "id": mid, "result": {}})
