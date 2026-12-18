"""Stands in for api.anthropic.com. Logs redacted requests as JSON lines.
usage: fake_upstream.py --port N --log FILE [--strict]
strict: /v1/messages needs 'Authorization: Bearer fake-upstream-subscription-token' and an
anthropic-beta token starting with 'oauth-', else 401."""
import argparse, json, sys, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from redact import redact_headers

ap = argparse.ArgumentParser()
ap.add_argument("--port", type=int, required=True)
ap.add_argument("--log", required=True)
ap.add_argument("--strict", action="store_true")
A = ap.parse_args()
GOOD = "Bearer fake-upstream-subscription-token"


def summarize(raw):
    try:
        b = json.loads(raw)
    except Exception:
        return {"unparsed_len": len(raw)}
    if not isinstance(b, dict):
        return {"non_object": True}
    s = b.get("system")
    blocks = [{"text": s}] if isinstance(s, str) else (s or [])
    first = blocks[0].get("text", "") if blocks and isinstance(blocks[0], dict) else ""
    return {"model": b.get("model"), "stream": b.get("stream"), "system_blocks": len(blocks),
            "system_first_200": first[:200], "body_keys": sorted(b)}


class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def reply(self, code, obj):
        d = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(d)))
        self.end_headers()
        self.wfile.write(d)

    def handle_any(self):
        raw = self.rfile.read(int(self.headers.get("content-length") or 0))
        path = self.path.split("?")[0]
        ok_auth = self.headers.get("authorization") == GOOD
        betas = [t.strip() for t in (self.headers.get("anthropic-beta") or "").split(",")]
        ok_beta = any(t.startswith("oauth-") for t in betas)
        msgs = self.command == "POST" and path == "/v1/messages"
        status = 404
        if msgs:
            status = 401 if (A.strict and not (ok_auth and ok_beta)) else 200
        with open(A.log, "a") as f:
            f.write(json.dumps({"ts": time.time(), "method": self.command, "path": self.path,
                                "headers": redact_headers(self.headers.items()),
                                "body": summarize(raw) if raw else None,
                                "status": status}) + "\n")
        if status == 404:
            return self.reply(404, {"type": "error", "error": {"type": "not_found_error",
                                                               "message": "stub: no such path"}})
        if status == 401:
            return self.reply(401, {"type": "error", "error": {
                "type": "authentication_error", "message": "stub: strict upstream rejected"}})
        stream = bool(json.loads(raw or b"{}").get("stream"))
        msg = {"id": "msg_stub", "type": "message", "role": "assistant", "model": "stub",
               "content": [], "stop_reason": None, "stop_sequence": None,
               "usage": {"input_tokens": 1, "output_tokens": 1}}
        if not stream:
            msg.update(content=[{"type": "text", "text": "stub-ok"}], stop_reason="end_turn")
            return self.reply(200, msg)
        ev = [("message_start", {"type": "message_start", "message": msg}),
              ("content_block_start", {"type": "content_block_start", "index": 0,
                                       "content_block": {"type": "text", "text": ""}}),
              ("content_block_delta", {"type": "content_block_delta", "index": 0,
                                       "delta": {"type": "text_delta", "text": "stub-ok"}}),
              ("content_block_stop", {"type": "content_block_stop", "index": 0}),
              ("message_delta", {"type": "message_delta", "usage": {"output_tokens": 1},
                                 "delta": {"stop_reason": "end_turn", "stop_sequence": None}}),
              ("message_stop", {"type": "message_stop"})]
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("connection", "close")
        self.end_headers()
        for n, d in ev:
            self.wfile.write(("event: %s\ndata: %s\n\n" % (n, json.dumps(d))).encode())
            self.wfile.flush()
        self.close_connection = True

    do_GET = do_POST = do_PUT = do_DELETE = do_HEAD = do_OPTIONS = handle_any


ThreadingHTTPServer(("127.0.0.1", A.port), H).serve_forever()
