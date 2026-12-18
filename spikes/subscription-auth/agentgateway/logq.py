#!/usr/bin/env python3
"""logq.py LOGFILE HEADER  -> values of HEADER in the last logged request, joined by ' | '
(prints <absent> when missing, <no-request> when the log is empty). 'paths' prints the path."""
import json, sys
log, name = sys.argv[1], sys.argv[2].lower()
lines = [l for l in open(log) if l.strip()]
if not lines:
    print("<no-request>"); sys.exit()
rec = json.loads(lines[-1])
if name == "path":
    print(rec["path"]); sys.exit()
vals = [v for k, v in rec["headers"] if k == name]
print(" | ".join(vals) if vals else "<absent>")
