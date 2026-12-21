#!/usr/bin/env python3
"""Query the fake forge's JSON-lines log.

  logq.py count LOG SINCE [cond...]   number of records after line SINCE that match all conds
  logq.py show  LOG SINCE [cond...]   one compact line per matching record
  logq.py field LOG SINCE NAME [cond...]  distinct values of NAME among matching records

cond is key=value (string equality, case-insensitive) or key~substring.
"""

import json
import sys

cmd, log, since = sys.argv[1], sys.argv[2], int(sys.argv[3])
rest = sys.argv[4:]
name = rest.pop(0) if cmd == "field" else None
with open(log) as f:
    recs = [json.loads(line) for line in f.read().splitlines()[since:] if line.strip()]


def ok(r, c):
    if "~" in c and ("=" not in c or c.index("~") < c.index("=")):
        k, v = c.split("~", 1)
        return v in str(r.get(k))
    k, v = c.split("=", 1)
    return str(r.get(k)).lower() == v.lower()


recs = [r for r in recs if all(ok(r, c) for c in rest)]
if cmd == "count":
    print(len(recs))
elif cmd == "show":
    for r in recs:
        print(
            f"{r['method']} {r['path']} auth={r['auth_scheme']}/{r['auth_ok']} "
            f"status={r.get('status')} host={r['host']} cl={r['content_length']} "
            f"te={r['transfer_encoding']} body={r['body_bytes']}"
        )
elif cmd == "field":
    print(",".join(sorted({str(r.get(name)) for r in recs})))
