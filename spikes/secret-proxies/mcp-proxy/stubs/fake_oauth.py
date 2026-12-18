#!/usr/bin/env python3
"""Fake OAuth token endpoint. Usage: fake_oauth.py PORT LOGFILE [EXPIRES_IN]
Logs grant_type, client auth method (basic header vs form fields) and the form."""
import json, sys, urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT, LOG = int(sys.argv[1]), sys.argv[2]
EXP = int(sys.argv[3]) if len(sys.argv) > 3 else 60
N = [0]


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def do_POST(self):
        n = int(self.headers.get("Content-Length") or 0)
        form = {k: v[0] for k, v in urllib.parse.parse_qs(self.rfile.read(n).decode()).items()}
        auth = self.headers.get("Authorization", "")
        method = ("client_secret_basic" if auth.lower().startswith("basic ")
                  else "client_secret_post" if "client_secret" in form else "none")
        N[0] += 1
        with open(LOG, "a") as f:
            f.write(json.dumps({"path": self.path, "grant_type": form.get("grant_type"),
                                "client_auth_method": method, "authorization": auth,
                                "form": form, "n": N[0]}) + "\n")
        data = json.dumps({"access_token": "at-test-not-a-real-token", "token_type": "Bearer",
                           "expires_in": EXP}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
