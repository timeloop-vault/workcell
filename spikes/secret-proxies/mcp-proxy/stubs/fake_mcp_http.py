#!/usr/bin/env python3
"""Minimal streamable-HTTP MCP server. Usage: fake_mcp_http.py PORT LOGFILE NAME
Logs one JSON line per request: {server, http_method, path, headers, rpc_method, body}."""
import json, sys, uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT, LOG, NAME = int(sys.argv[1]), sys.argv[2], sys.argv[3]


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def _log(self, rpc, body):
        rec = {"server": NAME, "http_method": self.command, "path": self.path,
               "headers": {k.lower(): v for k, v in self.headers.items()},
               "rpc_method": rpc, "body": body}
        with open(LOG, "a") as f:
            f.write(json.dumps(rec) + "\n")

    def _send(self, code, obj=None, extra=None):
        data = json.dumps(obj).encode() if obj is not None else b""
        self.send_response(code)
        if obj is not None:
            self.send_header("Content-Type", "application/json")
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self._log("GET", "")
        self._send(405)

    def do_DELETE(self):
        self._log("DELETE", "")
        self._send(200)

    def do_POST(self):
        n = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(n).decode() if n else ""
        try:
            msg = json.loads(raw)
        except Exception:
            msg = {}
        m = msg.get("method")
        self._log(m, raw)
        mid = msg.get("id")
        if m == "initialize":
            self._send(200, {"jsonrpc": "2.0", "id": mid, "result": {
                "protocolVersion": msg.get("params", {}).get("protocolVersion", "2025-03-26"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake-" + NAME, "version": "0"}}},
                {"Mcp-Session-Id": uuid.uuid4().hex})
        elif mid is None:
            self._send(202)
        elif m == "tools/list":
            self._send(200, {"jsonrpc": "2.0", "id": mid, "result": {"tools": [{
                "name": "echo", "description": "echo from " + NAME,
                "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}}]}})
        elif m == "tools/call":
            t = msg.get("params", {}).get("arguments", {}).get("text", "")
            self._send(200, {"jsonrpc": "2.0", "id": mid, "result": {
                "content": [{"type": "text", "text": f"{NAME} echo: {t}"}]}})
        elif m == "ping":
            self._send(200, {"jsonrpc": "2.0", "id": mid, "result": {}})
        else:
            self._send(200, {"jsonrpc": "2.0", "id": mid,
                             "error": {"code": -32601, "message": "no such method"}})


ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
