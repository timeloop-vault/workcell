#!/usr/bin/env python3
"""Reads an SSE stream on stdin; prints 'N deltas, spread S s' using arrival time of each delta event."""
import sys, time
ts = []
for line in sys.stdin:
    if line.startswith("event: content_block_delta"):
        ts.append(time.monotonic())
print(f"{len(ts)} {round(ts[-1]-ts[0],2) if ts else 0}")
