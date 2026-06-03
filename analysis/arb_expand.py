#!/usr/bin/env python3
"""Expand the heartbeat numbers into a per-pair, per-chain, per-size breakdown.

Runs the same replay as `heartbeat.py` but instead of one-line summary rows,
slices the opportunity list along the dimensions that actually matter for
deciding whether a strategy is viable:

  * which token pairs drive the totals (top-pair concentration)
  * how much profit is "left on the table" by the slippage cap (depth-limited
    vs spread-limited mix)
  * size distribution of opportunities (one fat tail vs many thin opps)
  * per-venue pair frequency (which DEX combos light up most often)
  * realized hourly trajectory across the observation window (proxy for whether
    extrapolation is stable)
"""

import json
import os
import statistics
import sys
import urllib.request
from collections import Counter, defaultdict

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from arb_estimate import GAS_USD, eth_usd_from_snapshot, fmt_usd  # noqa: E402
from arb_replay import build_catalog, read_ledger, replay  # noqa: E402


def percentile(xs, p):
    if not xs:
        return 0.0
    xs = sorted(xs)
    k = (len(xs) - 1) * p
    lo = int(k)
    hi = min(lo + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def main():
    url = os.environ.get("OBSERVER_URL", "http://localhost:8080/snapshot")
    ledger_dir = "devp2p/ledger"
    slip_cap = 0.01

    snap = json.load(urllib.request.urlopen(url, timeout=5))
    catalog = build_catalog(snap)
    eth_usd = eth_usd_from_snapshot(snap)

    events = []
    for fn in sorted(os.listdir(ledger_dir)):
        if fn.endswith(".csv"):
            events.extend(read_ledger(os.path.join(ledger_dir, fn)))
    print(f"WETH ≈ ${eth_usd:,.2f}  |  {len(events)} events  |  "
          f"{len(catalog)} catalog pools")

    result = replay(events, catalog, eth_usd, slip_cap)
    opps = result["opps"]
    hours = result["window_hours"]
    if not opps:
        print("no opportunities — try again after the observer has run longer")
        return

    print(f"\nwindow = {hours:.2f}h  |  {len(opps)} opportunities total")

    # ---- 1. Per-chain quick recap ----
    print(f"\n{'─' * 80}")
    print("PER-CHAIN ROLL-UP")
    print(f"{'─' * 80}")
    print(f"  {'chain':<10} {'opps':>6} {'opt$':>10} {'cap$':>10} {'net$':>10} "
          f"{'$/hr':>8} {'$/day':>10}")
    for chain, agg in sorted(result["chains"].items()):
        h = result["chain_windows"].get(chain, hours)
        rate = agg["net"] / max(h, 1e-9)
        print(f"  {chain:<10} {agg['opps']:>6} {fmt_usd(agg['gross_opt']):>10} "
              f"{fmt_usd(agg['gross_cap']):>10} {fmt_usd(agg['net']):>10} "
              f"{fmt_usd(rate):>8} {fmt_usd(rate*24):>10}")

    # ---- 2. Top pairs concentration ----
    print(f"\n{'─' * 80}")
    print("TOP-PAIR CONCENTRATION (which pairs drive the totals)")
    print(f"{'─' * 80}")
    by_pair = defaultdict(lambda: {"opps": 0, "net": 0.0, "max_spread": 0.0, "max_net": 0.0})
    for o in opps:
        k = (o["chain"], o["pair"])
        p = by_pair[k]
        p["opps"] += 1
        p["net"] += o["net"]
        p["max_spread"] = max(p["max_spread"], o["spread_bps"])
        p["max_net"] = max(p["max_net"], o["net"])
    total_net = sum(p["net"] for p in by_pair.values())
    top = sorted(by_pair.items(), key=lambda kv: -kv[1]["net"])[:15]
    print(f"  {'chain':<10} {'pair':<22} {'opps':>6} {'total$':>10} "
          f"{'avg$/opp':>10} {'max$':>10} {'maxbp':>7} {'share':>7}")
    for (chain, pair), p in top:
        share = p["net"] / max(total_net, 1e-9) * 100
        avg = p["net"] / max(p["opps"], 1)
        print(f"  {chain:<10} {pair[:22]:<22} {p['opps']:>6} "
              f"{fmt_usd(p['net']):>10} {fmt_usd(avg):>10} {fmt_usd(p['max_net']):>10} "
              f"{p['max_spread']:>6.0f}bp {share:>6.1f}%")
    # Concentration metric: top-N share
    sorted_shares = sorted([p["net"] for p in by_pair.values()], reverse=True)
    top1 = sorted_shares[0] / max(total_net, 1e-9) * 100 if sorted_shares else 0
    top5 = sum(sorted_shares[:5]) / max(total_net, 1e-9) * 100
    top10 = sum(sorted_shares[:10]) / max(total_net, 1e-9) * 100
    print(f"  → top-1 pair = {top1:.1f}% of net  |  top-5 = {top5:.1f}%  |  top-10 = {top10:.1f}%")

    # ---- 3. Slippage cap binding ----
    print(f"\n{'─' * 80}")
    print("SLIPPAGE CAP — how much profit does the cap cost?")
    print(f"{'─' * 80}")
    binding = [o for o in opps if o["binding"]]
    free = [o for o in opps if not o["binding"]]
    total_opt = sum(o["gross_opt"] for o in opps)
    total_cap = sum(o["gross_cap"] for o in opps)
    leakage = total_opt - total_cap
    leak_pct = leakage / max(total_opt, 1e-9) * 100
    print(f"  cap-binding opps: {len(binding)} / {len(opps)} "
          f"({len(binding)/max(len(opps),1)*100:.1f}%)")
    print(f"  gross at AMM optimum (unconstrained): {fmt_usd(total_opt)}")
    print(f"  gross at 1% slippage cap            : {fmt_usd(total_cap)}")
    print(f"  leakage to cap                      : {fmt_usd(leakage)}  ({leak_pct:.1f}%)")
    if binding:
        imp = [o["imp_opt"] * 100 for o in binding]
        print(f"  binding-leg impacts (depth-limited opps, %): "
              f"p50={statistics.median(imp):.1f}  "
              f"p90={percentile(imp, 0.9):.1f}  max={max(imp):.1f}")

    # ---- 4. Size distribution ----
    print(f"\n{'─' * 80}")
    print("PROFIT-SIZE DISTRIBUTION (per opportunity)")
    print(f"{'─' * 80}")
    nets = [o["net"] for o in opps]
    print(f"  {'metric':<14} {'value':>12}")
    print(f"  {'count':<14} {len(nets):>12}")
    print(f"  {'sum':<14} {fmt_usd(sum(nets)):>12}")
    print(f"  {'mean':<14} {fmt_usd(sum(nets)/len(nets)):>12}")
    print(f"  {'p50':<14} {fmt_usd(percentile(nets, 0.5)):>12}")
    print(f"  {'p75':<14} {fmt_usd(percentile(nets, 0.75)):>12}")
    print(f"  {'p90':<14} {fmt_usd(percentile(nets, 0.9)):>12}")
    print(f"  {'p99':<14} {fmt_usd(percentile(nets, 0.99)):>12}")
    print(f"  {'max':<14} {fmt_usd(max(nets)):>12}")
    # bucketed histogram
    buckets = [
        (0, 0.05, "$0 – $0.05"),
        (0.05, 0.20, "$0.05 – $0.20"),
        (0.20, 1.00, "$0.20 – $1"),
        (1.00, 5.00, "$1 – $5"),
        (5.00, 20.00, "$5 – $20"),
        (20.00, 100.00, "$20 – $100"),
        (100.00, float("inf"), "$100+"),
    ]
    print(f"\n  histogram:")
    for lo, hi, label in buckets:
        in_bucket = [n for n in nets if lo <= n < hi]
        bar = "#" * min(40, len(in_bucket))
        print(f"    {label:<16} {len(in_bucket):>6}  {bar}")

    # ---- 5. Hourly trajectory ----
    print(f"\n{'─' * 80}")
    print("REALIZED HOURLY RATE (is the extrapolation stable?)")
    print(f"{'─' * 80}")
    if events:
        t0 = events[0]["ts_ms"]
        # group opportunities into 5-min wall-clock buckets via block→ts mapping.
        # We don't have ts per opp directly; approximate via "events near this block".
        block_to_ts = {}
        for ev in events:
            k = (ev["chain"], ev["block"])
            cur = block_to_ts.get(k)
            if cur is None or ev["ts_ms"] < cur:
                block_to_ts[k] = ev["ts_ms"]
        bucket_min = 5
        bucket_ms = bucket_min * 60_000
        per_bucket = defaultdict(float)
        per_bucket_count = defaultdict(int)
        for o in opps:
            ts = block_to_ts.get((o["chain"], o["block"]))
            if ts is None:
                continue
            b = (ts - t0) // bucket_ms
            per_bucket[b] += o["net"]
            per_bucket_count[b] += 1
        max_b = max(per_bucket.keys()) if per_bucket else 0
        print(f"  {'window (min)':<14} {'opps':>6} {'net':>10} {'rate':>10}")
        for b in range(int(max_b) + 1):
            lo, hi = b * bucket_min, (b + 1) * bucket_min
            n = per_bucket.get(b, 0.0)
            c = per_bucket_count.get(b, 0)
            rate_hr = n * (60 / bucket_min)
            print(f"  {f'{lo}-{hi}':<14} {c:>6} {fmt_usd(n):>10} "
                  f"{fmt_usd(rate_hr):>10}/hr")

    # ---- 6. Venue pair frequency ----
    print(f"\n{'─' * 80}")
    print("VENUE PAIRS — which DEX combos light up most often")
    print(f"{'─' * 80}")
    # Strip trailing "fee%" digits from labels to group e.g. all "V3 USDC/cbBTC" tiers.
    def venue_family(label):
        # Take first 2-3 tokens of the label as the family signature
        toks = label.split()
        return " ".join(toks[:2]) if len(toks) >= 2 else label
    venue_pairs = Counter()
    venue_net = defaultdict(float)
    for o in opps:
        a = venue_family(o["lo_label"])
        b = venue_family(o["hi_label"])
        key = " ↔ ".join(sorted([a, b]))
        venue_pairs[key] += 1
        venue_net[key] += o["net"]
    print(f"  {'venue family pair':<48} {'opps':>6} {'net':>10}")
    for key, n in venue_pairs.most_common(10):
        print(f"  {key[:48]:<48} {n:>6} {fmt_usd(venue_net[key]):>10}")


if __name__ == "__main__":
    main()
