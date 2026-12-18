"""Stands in for the Workcell model proxy (zone 2).
usage: inject_proxy.py --port N --upstream HOST:PORT|http(s)://HOST[:PORT] --log FILE
       --mode passthrough|inject [--token-env NAME] [--oauth-beta VALUE]
       [--upstream-log FILE] [--max-requests N] [--stop-on-error]
inject: drop client authorization/x-api-key, set Authorization from env var NAME (never argv),
and add --oauth-beta to anthropic-beta if no 'oauth-' token is present.
Logs the redacted headers RECEIVED from the harness. The injected outgoing headers are never
logged. --upstream-log records only path, HTTP status, request-id and, for non-2xx, the upstream
JSON error.type and error.message (scrubbed of the token). An https:// upstream is verified
against the system trust store and gets the right Host header. --max-requests caps forwarded
requests; --stop-on-error refuses (503, not forwarded) everything after the first non-2xx."""
import argparse, gzip, http.client, json, os, threading, time
from urllib.parse import urlsplit
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from redact import redact_headers

ap = argparse.ArgumentParser()
ap.add_argument("--port", type=int, required=True)
ap.add_argument("--upstream", required=True)
ap.add_argument("--log", required=True)
ap.add_argument("--mode", choices=["passthrough", "inject"], required=True)
ap.add_argument("--token-env")
ap.add_argument("--oauth-beta")
ap.add_argument("--upstream-log")
ap.add_argument("--max-requests", type=int)
ap.add_argument("--stop-on-error", action="store_true")
A = ap.parse_args()
HOP = {"connection", "keep-alive", "transfer-encoding", "te", "upgrade", "proxy-authorization",
       "host", "content-length"}
if "://" in A.upstream:
    u = urlsplit(A.upstream)
    TLS, HOST = u.scheme == "https", u.hostname
    PORT = u.port or (443 if TLS else 80)
else:
    TLS, (HOST, PORT) = False, A.upstream.split(":")
if A.mode == "inject" and not TLS and HOST not in ("127.0.0.1", "localhost", "::1"):
    raise SystemExit("refusing: inject mode needs an https upstream unless the host is loopback")
TOKEN = os.environ.get(A.token_env, "") if A.token_env else ""
LOCK = threading.Lock()
STATE = {"forwarded": 0, "failed": False}


def ulog(rec):
    if A.upstream_log:
        with open(A.upstream_log, "a") as f:
            f.write(json.dumps(rec) + "\n")


def err_fields(body, enc):
    try:
        if "gzip" in (enc or "").lower():
            body = gzip.decompress(body)
        e = json.loads(body).get("error") or {}
        scrub = lambda v: str(v).replace(TOKEN, "<token>") if TOKEN else str(v)
        return {"error_type": scrub(e.get("type"))[:100], "error_message": scrub(e.get("message"))[:300]}
    except Exception:
        return {"error_type": None, "error_message": "(no JSON error body)"}


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"  # close after each response: simple unbuffered streaming

    def log_message(self, *a):
        pass

    def body(self):
        if "chunked" in (self.headers.get("transfer-encoding") or "").lower():
            out = b""
            while True:
                n = int(self.rfile.readline().strip().split(b";")[0] or b"0", 16)
                out += self.rfile.read(n)
                self.rfile.readline()
                if n == 0:
                    return out
        return self.rfile.read(int(self.headers.get("content-length") or 0))

    def handle_any(self):
        raw = self.body()
        with open(A.log, "a") as f:
            f.write(json.dumps({"ts": time.time(), "method": self.command, "path": self.path,
                                "headers": redact_headers(self.headers.items())}) + "\n")
        path0 = self.path.split("?")[0]
        with LOCK:
            refuse = (A.max_requests is not None and STATE["forwarded"] >= A.max_requests) or (
                A.stop_on_error and STATE["failed"])
            if not refuse:
                STATE["forwarded"] += 1
        if refuse:
            ulog({"path": path0, "status": 503, "ok": False, "refused_locally": True})
            d = b'{"type":"error","error":{"type":"proxy_refused","message":"request cap reached"}}'
            self.send_response(503)
            self.send_header("content-type", "application/json")
            self.end_headers()
            self.wfile.write(d)
            return
        hdrs = {k: v for k, v in self.headers.items() if k.lower() not in HOP}
        if TLS:  # keep error bodies readable for the status log
            hdrs = {k: v for k, v in hdrs.items() if k.lower() != "accept-encoding"}
            hdrs["Accept-Encoding"] = "identity"
        if A.mode == "inject":
            hdrs = {k: v for k, v in hdrs.items() if k.lower() not in ("authorization", "x-api-key")}
            hdrs["Authorization"] = "Bearer " + TOKEN
            bk = next((k for k in hdrs if k.lower() == "anthropic-beta"), "anthropic-beta")
            toks = [t.strip() for t in hdrs.get(bk, "").split(",") if t.strip()]
            if A.oauth_beta and not any(t.startswith("oauth-") for t in toks):
                hdrs[bk] = ",".join(toks + [A.oauth_beta])
        c = (http.client.HTTPSConnection if TLS else http.client.HTTPConnection)(
            HOST, int(PORT), timeout=60)
        c.request(self.command, self.path, body=raw or None, headers=hdrs)
        r = c.getresponse()
        ok = 200 <= r.status < 300
        rec = {"path": path0, "status": r.status, "ok": ok, "request_id": r.getheader("request-id")}
        errbuf = b""
        if not ok:
            with LOCK:
                STATE["failed"] = True
        self.send_response(r.status)
        for k, v in r.getheaders():
            if k.lower() not in HOP:
                self.send_header(k, v)
        self.end_headers()
        while True:
            d = r.read1(65536)
            if not d:
                break
            if not ok and len(errbuf) < 65536:
                errbuf += d
            self.wfile.write(d)
            self.wfile.flush()
        c.close()
        if not ok:
            rec.update(err_fields(errbuf, r.getheader("content-encoding")))
        ulog(rec)

    do_GET = do_POST = do_PUT = do_DELETE = do_HEAD = do_OPTIONS = handle_any


ThreadingHTTPServer(("127.0.0.1", A.port), H).serve_forever()
