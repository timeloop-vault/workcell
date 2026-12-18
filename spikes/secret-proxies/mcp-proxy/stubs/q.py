#!/usr/bin/env python3
"""Query a JSON-lines stub log.
  q.py LOG count [RPC_METHOD]
  q.py LOG distinct HEADER [RPC_METHOD]   unique values, '<absent>' when missing
  q.py LOG last HEADER [RPC_METHOD]
  q.py LOG has TEXT                       1 if any record's raw line contains TEXT, else 0"""
import json, sys

log, cmd, args = sys.argv[1], sys.argv[2], sys.argv[3:]
try:
    lines = [l for l in open(log) if l.strip()]
except FileNotFoundError:
    lines = []
if cmd == "has":
    print(1 if any(args[0] in l for l in lines) else 0)
    sys.exit()
recs = [json.loads(l) for l in lines]
want = args[1] if cmd in ("distinct", "last") and len(args) > 1 else (
    args[0] if cmd == "count" and args else None)
if want:
    recs = [r for r in recs if r.get("rpc_method") == want]
if cmd == "count":
    print(len(recs))
elif cmd == "distinct":
    print(" | ".join(sorted({r["headers"].get(args[0].lower(), "<absent>") for r in recs})) or "<none>")
elif cmd == "last":
    print(recs[-1]["headers"].get(args[0].lower(), "<absent>") if recs else "<none>")
