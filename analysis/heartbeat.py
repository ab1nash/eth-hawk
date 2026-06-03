#!/usr/bin/env python3
"""One-line-per-chain health + opportunity summary, designed for periodic checking.

Designed to be cheap (single snapshot + replay), human-readable, and uniform across
runs so successive invocations can be diffed visually. Prints elapsed observer
uptime, per-chain pool/event counts, current cross-venue spreads above noise, and a
roll-up of cap-constrained arb yield over the full observed window.
"""

import csv
import datetime as dt
import json
import os
import sys
import urllib.request

# Reuse the math from the existing scripts. Keeps a single source of truth.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from arb_estimate import (  # noqa: E402
    GAS_USD, eth_usd_from_snapshot, pairwise_profit, quote_to_usd, fmt_usd,
)
from arb_replay import build_catalog, read_ledger, replay  # noqa: E402


def first_event_ts(ledger_dir: str) -> int | None:
    """Earliest ts_ms across all per-chain ledger CSVs — proxy for 'observer started at'."""
    best = None
    for fn in os.listdir(ledger_dir):
        if not fn.endswith(".csv"):
            continue
        try:
            with open(os.path.join(ledger_dir, fn)) as f:
                rdr = csv.DictReader(f)
                row = next(rdr, None)
                if row is None:
                    continue
                ts = int(row["ts_ms"])
                best = ts if best is None else min(best, ts)
        except (FileNotFoundError, StopIteration, KeyError, ValueError):
            continue
    return best


def main():
    url = os.environ.get("OBSERVER_URL", "http://localhost:8080/snapshot")
    ledger_dir = "devp2p/ledger"
    reserves_dir = "devp2p/reserves"
    slip_cap = 0.01  # 1% per-leg, matches arb_estimate.py default

    now_iso = dt.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    print(f"\n{'=' * 88}")
    print(f"HEARTBEAT  {now_iso}")
    print('=' * 88)

    try:
        with urllib.request.urlopen(url, timeout=4) as r:
            snap = json.load(r)
    except Exception as e:
        print(f"snapshot fetch failed: {e}")
        return

    catalog = build_catalog(snap)
    eth_usd = eth_usd_from_snapshot(snap)

    # ---- Uptime + ingest health ----
    first = first_event_ts(ledger_dir)
    if first is not None:
        uptime_min = (dt.datetime.now().timestamp() * 1000 - first) / 60_000.0
        print(f"observer uptime ≈ {uptime_min:.1f} min  (first ledger ts: "
              f"{dt.datetime.fromtimestamp(first/1000).strftime('%H:%M:%S')})")

    # Per-chain row: head, pool count, spreads >5bps, top spread
    print("\n  per-chain state")
    print(f"    {'chain':<10} {'head':>12} {'pools':>6} {'spreads':>8} "
          f"{'>50bp':>6} {'top spread':<28}")
    rows = []
    for c in snap.get("chains", []):
        rows.append((c["name"], c.get("head", 0), c.get("pools", []), c.get("spreads", [])))
    liq = snap.get("liquidity") or {}
    if isinstance(liq, dict):
        rows.append(("Ethereum", liq.get("head", 0), liq.get("pools", []), liq.get("spreads", [])))
    for name, head, pools, spreads in rows:
        big = [s for s in spreads if s.get("bps", 0) >= 50]
        top = max(spreads, key=lambda s: s.get("bps", 0), default=None)
        top_str = ""
        if top and top.get("bps", 0) > 0:
            top_str = f"{top.get('base','?')}/{top.get('quote','?')} {top.get('bps',0):.0f}bp ({top.get('venues')}v)"
        print(f"    {name:<10} #{head:<11} {len(pools):>6} {len(spreads):>8} "
              f"{len(big):>6} {top_str:<28}")

    # ---- Disk size of ledgers and reserves ----
    def dir_size(d):
        if not os.path.isdir(d):
            return 0
        return sum(os.path.getsize(os.path.join(d, f)) for f in os.listdir(d)
                   if os.path.isfile(os.path.join(d, f)))
    print(f"\n  on-disk: ledger={dir_size(ledger_dir)/1024:.1f} KiB  "
          f"reserves={dir_size(reserves_dir)/1024:.1f} KiB  "
          f"catalog={len(catalog)} pools")

    # ---- Replay everything we have so far ----
    events: list[dict] = []
    for fn in sorted(os.listdir(ledger_dir)) if os.path.isdir(ledger_dir) else []:
        if not fn.endswith(".csv"):
            continue
        events.extend(read_ledger(os.path.join(ledger_dir, fn)))
    if not events:
        print("\n  no ledger events yet — nothing to replay")
        return
    print(f"\n  replaying {len(events)} ledger events over "
          f"{(events[-1]['ts_ms']-events[0]['ts_ms'])/60_000:.1f} min span…")
    result = replay(events, catalog, eth_usd, slip_cap)

    total_net = sum(c["net"] for c in result["chains"].values())
    hours = result["window_hours"]
    print(f"\n  cap-constrained arb yield ({hours:.2f}h window, 1% slip cap):")
    print(f"    {'chain':<10} {'opps':>6} {'gross_opt':>11} {'gross_cap':>11} "
          f"{'net':>10} {'$/hr':>10} {'$/day':>10}")
    for chain, agg in sorted(result["chains"].items()):
        h = result["chain_windows"].get(chain, hours)
        rate_hr = agg["net"] / max(h, 1e-9)
        print(f"    {chain:<10} {agg['opps']:>6} {fmt_usd(agg['gross_opt']):>11} "
              f"{fmt_usd(agg['gross_cap']):>11} {fmt_usd(agg['net']):>10} "
              f"{fmt_usd(rate_hr):>10} {fmt_usd(rate_hr*24):>10}")
    rate_hr = total_net / max(hours, 1e-9)
    print(f"    {'TOTAL':<10} {sum(c['opps'] for c in result['chains'].values()):>6} "
          f"{'':>11} {'':>11} {fmt_usd(total_net):>10} "
          f"{fmt_usd(rate_hr):>10} {fmt_usd(rate_hr*24):>10}")


if __name__ == "__main__":
    main()
