#!/usr/bin/env python3
"""Fake git forge for the git-route spike. Throwaway.

HTTPS server (stdlib only) that serves `git http-backend` as CGI and requires auth on every
request. Usage: fake_forge.py PORT PROJECT_ROOT CERT KEY LOGFILE

Env:
  FORGE_TOKEN   the fake token (default sk-test-not-a-real-key)
  FORGE_ACCEPT  basic | bearer | both   (which Authorization scheme is accepted)

The request body is streamed into the CGI stdin (chunked or Content-Length framing is
decoded here); it is never held in memory. One JSON line per request goes to LOGFILE. The
auth value is never logged, only the scheme.
"""

import base64
import json
import os
import ssl
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import unquote, urlsplit

PORT = int(sys.argv[1])
ROOT = sys.argv[2]
CERT, KEY = sys.argv[3], sys.argv[4]
LOGFILE = sys.argv[5]
TOKEN = os.environ.get("FORGE_TOKEN", "sk-test-not-a-real-key")
ACCEPT = os.environ.get("FORGE_ACCEPT", "basic")
BASIC = base64.b64encode(f"x-access-token:{TOKEN}".encode()).decode()
LOG_LOCK = threading.Lock()
CHUNK = 64 * 1024


def log(rec):
    with LOG_LOCK, open(LOGFILE, "a") as f:
        f.write(json.dumps(rec) + "\n")


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "fake-forge"

    def log_message(self, *a):
        pass

    # ---- body reading, streaming
    def body_chunks(self):
        """Yield decoded request body pieces."""
        te = (self.headers.get("Transfer-Encoding") or "").lower()
        if "chunked" in te:
            while True:
                size_line = self.rfile.readline(65536)
                size = int(size_line.split(b";")[0].strip() or b"0", 16)
                if size == 0:
                    while self.rfile.readline(65536).strip():
                        pass  # trailers
                    return
                left = size
                while left:
                    data = self.rfile.read(min(left, CHUNK))
                    if not data:
                        return
                    left -= len(data)
                    yield data
                self.rfile.readline(65536)
        else:
            left = int(self.headers.get("Content-Length") or 0)
            while left:
                data = self.rfile.read(min(left, CHUNK))
                if not data:
                    return
                left -= len(data)
                yield data

    def auth_state(self):
        h = self.headers.get("Authorization")
        if not h:
            return "none", False
        scheme, _, val = h.partition(" ")
        scheme = scheme.lower()
        ok = False
        if scheme == "basic" and ACCEPT in ("basic", "both"):
            ok = val.strip() == BASIC
        elif scheme == "bearer" and ACCEPT in ("bearer", "both"):
            ok = val.strip() == TOKEN
        return scheme, ok

    def send_plain(self, code, text, extra=()):
        body = text.encode()
        self.send_response(code)
        for k, v in extra:
            self.send_header(k, v)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)
        self.close_connection = True

    def handle_any(self):
        t0 = time.time()
        rec = {
            "t": round(t0, 3),
            "method": self.command,
            "path": self.path,
            "host": self.headers.get("Host"),
            "content_length": self.headers.get("Content-Length"),
            "transfer_encoding": self.headers.get("Transfer-Encoding"),
            "content_encoding": self.headers.get("Content-Encoding"),
            "body_bytes": 0,
        }
        scheme, ok = self.auth_state()
        rec["auth_scheme"], rec["auth_ok"] = scheme, ok
        if not ok:
            rec["status"] = 401
            log(rec)
            self.send_plain(
                401, "auth required\n", [("WWW-Authenticate", 'Basic realm="fake-forge"')]
            )
            return
        sp = urlsplit(self.path)
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "GIT_PROJECT_ROOT": ROOT,
            "GIT_HTTP_EXPORT_ALL": "1",
            "REMOTE_USER": "x-access-token",
            "REMOTE_ADDR": self.client_address[0],
            "REQUEST_METHOD": self.command,
            "PATH_INFO": unquote(sp.path),
            "QUERY_STRING": sp.query,
            "SERVER_PROTOCOL": "HTTP/1.1",
            "CONTENT_TYPE": self.headers.get("Content-Type", ""),
            "GIT_CONFIG_COUNT": "1",
            "GIT_CONFIG_KEY_0": "http.receivepack",
            "GIT_CONFIG_VALUE_0": "true",
            "HOME": ROOT,
        }
        if self.headers.get("Content-Encoding"):
            env["HTTP_CONTENT_ENCODING"] = self.headers["Content-Encoding"]
        if self.headers.get("Git-Protocol"):
            env["GIT_PROTOCOL"] = self.headers["Git-Protocol"]
        p = subprocess.Popen(
            ["git", "http-backend"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=env,
        )
        total = [0]

        def feed():
            try:
                for piece in self.body_chunks():
                    total[0] += len(piece)
                    p.stdin.write(piece)
            except Exception:
                pass
            finally:
                try:
                    p.stdin.close()
                except Exception:
                    pass

        th = threading.Thread(target=feed, daemon=True)
        th.start()
        # CGI header block
        status, hdrs = 200, []
        while True:
            line = p.stdout.readline()
            if not line or not line.strip():
                break
            k, _, v = line.decode().partition(":")
            if k.lower() == "status":
                status = int(v.strip().split()[0])
            else:
                hdrs.append((k.strip(), v.strip()))
        self.send_response(status)
        for k, v in hdrs:
            self.send_header(k, v)
        framed = any(k.lower() == "content-length" for k, _ in hdrs)
        if not framed:
            self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        while True:
            data = p.stdout.read1(CHUNK)
            if not data:
                break
            self.wfile.write(data if framed else b"%x\r\n" % len(data) + data + b"\r\n")
        th.join()
        p.wait()
        rec["status"] = status
        rec["body_bytes"] = total[0]
        rec["secs"] = round(time.time() - t0, 3)
        log(rec)  # before the terminator, so a finished client implies a logged request
        if not framed:
            self.wfile.write(b"0\r\n\r\n")

    do_GET = do_POST = do_PUT = do_HEAD = do_DELETE = handle_any


class Srv(ThreadingHTTPServer):
    daemon_threads = True
    request_queue_size = 64


ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain(CERT, KEY)
srv = Srv(("127.0.0.1", PORT), Handler)
srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
srv.serve_forever()
