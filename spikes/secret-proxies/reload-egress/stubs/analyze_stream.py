#!/usr/bin/env python3
"""Summarise a timestamped SSE capture. Usage: analyze_stream.py FILE EXPECTED_DELTAS
FILE lines look like "<epoch-seconds> <sse line>". Prints one summary line."""
import json, sys

path, want = sys.argv[1], int(sys.argv[2])
stamps, idx, stop, other_err = [], [], False, False
for raw in open(path, errors="replace"):
    parts = raw.rstrip("\n").split(" ", 1)
    if len(parts) < 2 or not parts[1].startswith("data: "):
        continue
    try:
        d = json.loads(parts[1][6:])
    except ValueError:
        continue
    t = float(parts[0])
    if d.get("type") == "content_block_delta":
        stamps.append(t)
        idx.append(int(d["delta"]["text"].strip()[1:]))
    elif d.get("type") == "message_stop":
        stop = True
    elif d.get("type") == "error":
        other_err = True
gaps = [b - a for a, b in zip(stamps, stamps[1:])]
contiguous = idx == list(range(len(idx)))
ok = len(idx) == want and contiguous and stop and (max(gaps) < 2.5 if gaps else False)
print(f"{'OK' if ok else 'BAD'} deltas={len(idx)}/{want} contiguous={'yes' if contiguous else 'no'} "
      f"message_stop={'yes' if stop else 'no'} max_gap={max(gaps) if gaps else 0:.2f}s "
      f"span={(stamps[-1] - stamps[0]) if stamps else 0:.1f}s error_event={'yes' if other_err else 'no'}")
