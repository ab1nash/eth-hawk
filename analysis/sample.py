#!/usr/bin/env python3
"""Poll the observer's /snapshot endpoint at a fixed interval and append each
result, with a wall-clock timestamp, as one JSON object per line.

The observer's counters (mempool totals, per-venue, tip buckets) are cumulative
since process start, so differencing consecutive samples yields per-interval
flow. Liquidity prices/spreads are instantaneous. We keep the raw snapshot and
let the analyzer derive everything, so we never lose information here.
"""

import json
import sys
import time
import urllib.request

URL = "http://127.0.0.1:8080/snapshot"
OUT = "analysis/snapshots.jsonl"
INTERVAL_S = 10


def fetch():
    with urllib.request.urlopen(URL, timeout=5) as r:
        return json.loads(r.read().decode())


def main():
    interval = float(sys.argv[1]) if len(sys.argv) > 1 else INTERVAL_S
    out = sys.argv[2] if len(sys.argv) > 2 else OUT
    print(f"sampling {URL} every {interval}s -> {out}", flush=True)
    n = 0
    with open(out, "a") as f:
        while True:
            ts = time.time()
            try:
                snap = fetch()
            except Exception as e:  # observer down / restarting — note the gap, keep going
                f.write(json.dumps({"ts": ts, "error": str(e)}) + "\n")
                f.flush()
                time.sleep(interval)
                continue
            f.write(json.dumps({"ts": ts, "snap": snap}) + "\n")
            f.flush()
            n += 1
            if n % 30 == 0:
                print(f"{n} samples; last mempool total={snap['mempool']['total']}", flush=True)
            time.sleep(interval)


if __name__ == "__main__":
    main()
