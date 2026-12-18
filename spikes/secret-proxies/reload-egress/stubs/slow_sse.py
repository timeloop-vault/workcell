#!/usr/bin/env python3
"""Fake Anthropic /v1/messages upstream that streams slowly.

Usage: slow_sse.py PORT LOGFILE [DELTAS] [INTERVAL_SECONDS]
Requires x-api-key. Logs one JSON line per request (including the key it saw).
Streaming requests get DELTAS content_block_delta events, one per INTERVAL.
Non-stream requests get a small JSON message at once.
"""
import json, sys, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT, LOG = int(sys.argv[1]), sys.argv[2]
DELTAS = int(sys.argv[3]) if len(sys.argv) > 3 else 20
INTERVAL = float(sys.argv[4]) if len(sys.argv) > 4 else 1.0


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def _json(self, code, obj):
        b = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def do_POST(self):
        n = int(self.headers.get("content-length") or 0)
        raw = self.rfile.read(n)
        try:
            body = json.loads(raw)
        except Exception:
            body = {}
        key = self.headers.get("x-api-key")
        with open(LOG, "a") as f:
            f.write(json.dumps({"t": time.time(), "path": self.path, "key": key,
                                "model": body.get("model"), "stream": body.get("stream")}) + "\n")
        if self.path.split("?")[0] != "/v1/messages":
            return self._json(404, {"type": "error", "error": {"type": "not_found_error", "message": "no"}})
        if not key:
            return self._json(401, {"type": "error", "error": {"type": "authentication_error", "message": "x-api-key required"}})
        model = body.get("model", "claude-test")
        if body.get("stream") is not True:
            return self._json(200, {"id": "msg_test", "type": "message", "role": "assistant", "model": model,
                                    "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
                                    "usage": {"input_tokens": 1, "output_tokens": 1}})
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("cache-control", "no-cache")
        self.send_header("transfer-encoding", "chunked")
        self.end_headers()

        def ev(name, data):
            s = f"event: {name}\ndata: {json.dumps(data)}\n\n".encode()
            self.wfile.write(b"%x\r\n%s\r\n" % (len(s), s))
            self.wfile.flush()

        try:
            ev("message_start", {"type": "message_start", "message": {"id": "msg_test", "type": "message", "role": "assistant", "model": model, "content": [], "stop_reason": None, "usage": {"input_tokens": 10, "output_tokens": 1}}})
            ev("content_block_start", {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})
            for i in range(DELTAS):
                time.sleep(INTERVAL)
                ev("content_block_delta", {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": f"d{i:02d} "}})
            ev("content_block_stop", {"type": "content_block_stop", "index": 0})
            ev("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": None}, "usage": {"output_tokens": DELTAS}})
            ev("message_stop", {"type": "message_stop"})
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            with open(LOG, "a") as f:
                f.write(json.dumps({"t": time.time(), "event": "client-gone"}) + "\n")


ThreadingHTTPServer.daemon_threads = True
ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
