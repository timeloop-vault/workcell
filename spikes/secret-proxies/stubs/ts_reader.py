#!/usr/bin/env python3
"""Read stdin line by line, print '<seconds since start> <line>'."""
import sys, time

t0 = time.monotonic()
for line in sys.stdin:
    print(f"{time.monotonic() - t0:6.3f} {line.rstrip()}", flush=True)
