#!/usr/bin/env python3
"""Query the stub request log. Usage: logq.py LOGFILE (count | last-header NAME | last-json | last-raw)"""
import json, sys

recs = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
cmd = sys.argv[2]
if cmd == "count":
    print(len(recs))
elif not recs:
    print("")
elif cmd == "last-header":
    print(recs[-1]["headers"].get(sys.argv[3].lower(), "<absent>"))
elif cmd == "last-json":
    r = dict(recs[-1])
    r.pop("raw_body", None)
    print(json.dumps(r, indent=1, sort_keys=True))
elif cmd == "last-raw":
    sys.stdout.write(recs[-1]["raw_body"])
