#!/usr/bin/env python3
"""Tiny MCP streamable-HTTP stub (JSON replies only). Usage: mcp_stub.py PORT"""
import json, sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get("content-length") or 0))
        try:
            m = json.loads(raw)
        except ValueError:
            m = {}
        meth, rid = m.get("method"), m.get("id")
        if rid is None:
            self.send_response(202)
            self.send_header("content-length", "0")
            self.end_headers()
            return
        if meth == "initialize":
            res = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                   "serverInfo": {"name": "stub", "version": "0"}}
        elif meth == "tools/list":
            res = {"tools": [{"name": "ping", "description": "ping",
                              "inputSchema": {"type": "object", "properties": {}}}]}
        else:
            res = {}
        b = json.dumps({"jsonrpc": "2.0", "id": rid, "result": res}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)


ThreadingHTTPServer.daemon_threads = True
ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
