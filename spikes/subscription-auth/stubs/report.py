"""Reads out/<case>/ files and prints results.
usage: report.py beta LOGFILE   -> prints the first oauth- beta token seen (or nothing)
       report.py table OUTDIR   -> prints the results table and per-case detail"""
import json, os, sys


def load(p):
    if not os.path.exists(p):
        return []
    return [json.loads(l) for l in open(p) if l.strip()]


def hget(r, n):
    return [v for k, v in r["headers"] if k.lower() == n]


def betas(r):
    return [t.strip() for v in hget(r, "anthropic-beta") for t in v.split(",") if t.strip()]


def tail(p, n=110):
    s = open(p, errors="replace").read().strip() if os.path.exists(p) else ""
    try:  # claude --output-format json: show only the result text
        j = json.loads(s)
        s = ("is_error " if j.get("is_error") else "") + str(j.get("result"))
    except Exception:
        pass
    return " ".join(s.split())[-n:]


if sys.argv[1] == "beta":
    for r in load(sys.argv[2]):
        for t in betas(r):
            if t.startswith("oauth-"):
                print(t)
                sys.exit(0)
    sys.exit(0)

if sys.argv[1] == "live":  # live MODE VERSION EXITCODE DIR -> safe-to-paste summary, PASS/FAIL
    mode, version, code, d = sys.argv[2:6]
    recv, up = load(d + "/proxy.log"), load(d + "/upstream.log")
    print("mode: %s\nclaude code version: %s\nrequests forwarded: %d" % (
        mode, version, len([r for r in up if not r.get("refused_locally")])))
    for r in up:
        line = "  %s -> HTTP %s" % (r["path"], r["status"])
        if r.get("refused_locally"):
            line += " (refused locally by the proxy, not forwarded)"
        if r.get("request_id"):
            line += " request-id=%s" % r["request_id"]
        if not r["ok"] and not r.get("refused_locally"):
            line += " error.type=%s error.message=%s" % (r.get("error_type"), r.get("error_message"))
        print(line)
    msgs = [r for r in recv if r["path"].startswith("/v1/messages")]
    print("harness anthropic-beta contained oauth-2025-04-20: %s" % (
        "yes" if any("oauth-2025-04-20" in betas(r) for r in recv) else
        ("no" if msgs else "n/a (no /v1/messages request)")))
    print("harness exit code: %s" % code)
    text, is_err = "", True
    try:
        j = json.load(open(d + "/stdout"))
        text, is_err = str(j.get("result") or ""), bool(j.get("is_error"))
    except Exception:
        pass
    print("result (first 80 chars): %s" % " ".join(text.split())[:80])
    good = any(r["path"].startswith("/v1/messages") and r["status"] == 200 for r in up)
    print("LIVE CHECK: PASS" if good and not is_err and text and code == "0" else "LIVE CHECK: FAIL")
    sys.exit(0)

out = sys.argv[2]
print("%-3s %-8s %-5s %-46s %-40s %-5s %s" % ("case", "started?", "exit", "cred header at proxy",
                                              "oauth beta at proxy", "reqs", "outcome"))
detail = []
for c in sorted(d for d in os.listdir(out) if os.path.isdir(os.path.join(out, d))):
    d = os.path.join(out, c)
    reqs = load(d + "/proxy.log")
    exit_ = open(d + "/exit").read().strip()
    msg = next((r for r in reqs if r["path"].startswith("/v1/messages")), None)
    cred = "none"
    if msg:
        cred = ", ".join("%s=%s" % (n, v) for n in ("authorization", "x-api-key")
                         for v in hget(msg, n)) or "none"
    ob = sorted({t for r in reqs for t in betas(r) if t.startswith("oauth-")})
    paths = sorted({r["method"] + " " + r["path"].split("?")[0] for r in reqs})
    started = "yes" if reqs else ("no" if exit_ != "0" else "yes")
    outcome = tail(d + "/stdout") if exit_ == "0" else (tail(d + "/stderr") or tail(d + "/stdout"))
    print("%-3s %-8s %-5s %-46s %-40s %-5d %s" % (c, started, exit_, cred[:46],
                                                  ",".join(ob) or "-", len(reqs), outcome))
    up = load(d + "/upstream.log")
    detail.append("== case %s ==\n  paths: %s\n  upstream status: %s" % (
        c, paths, [(r["path"], r["status"]) for r in up]))
    if msg:
        detail.append("  anthropic-beta: %s\n  header names: %s\n  body: %s" % (
            hget(msg, "anthropic-beta"), sorted({k.lower() for k, _ in msg["headers"]}),
            [r["body"] for r in up if r["path"].startswith("/v1/messages")][:1]))
print("\n" + "\n".join(detail))
