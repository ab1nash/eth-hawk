#!/usr/bin/env python3
"""Digest the sampled snapshots into insights.

Reads analysis/snapshots.jsonl (see sample.py) and reports:
  * Cross-venue spread behaviour vs the fee floor — does any pair ever clear
    the cost of a round-trip arb? (the tenet-2 question)
  * Per-interval mempool flow and the gas/tip market (how cheap is execution?).
  * Venue concentration (where flow and fees actually go).
  * WETH price level and dispersion across venues.
  * Peer / discovery health (is the feed healthy enough to trust?).

All tracked pools are Uniswap-V2-style 30 bps pools, so a 2-leg cross-venue
arb pays ~60 bps in LP fees alone before gas. We surface that floor explicitly
rather than cheering a raw spread that wouldn't actually clear.
"""

import json
import statistics
import sys
from collections import defaultdict

# A pool is "fresh" if it synced within this many blocks of the follower head;
# a spread between a fresh and a stale pool is an artifact, not a live quote.
FRESH_BLOCKS = 3


def load(path):
    rows = []
    with open(path) as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            obj = json.loads(line)
            if "snap" in obj:
                rows.append(obj)
    return rows


def pct(xs, p):
    if not xs:
        return float("nan")
    xs = sorted(xs)
    k = (len(xs) - 1) * p
    lo = int(k)
    hi = min(lo + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def fmt_dur(secs):
    m, s = divmod(int(secs), 60)
    h, m = divmod(m, 60)
    return f"{h}h{m:02d}m" if h else f"{m}m{s:02d}s"


def main():
    path = sys.argv[1] if len(sys.argv) > 1 else "analysis/snapshots.jsonl"
    rows = load(path)
    if len(rows) < 2:
        print(f"need >=2 samples, have {len(rows)}")
        return

    t0, t1 = rows[0]["ts"], rows[-1]["ts"]
    span = t1 - t0
    print("=" * 64)
    print(f"OBSERVATION DIGEST  ({len(rows)} samples over {fmt_dur(span)})")
    print("=" * 64)

    # ---- gas / tip market + flow (from cumulative mempool counters) ----
    first, last = rows[0]["snap"], rows[-1]["snap"]
    m0, m1 = first["mempool"], last["mempool"]
    d_tx = m1["total"] - m0["total"]
    d_eth = m1["total_eth"] - m0["total_eth"]
    print(f"\nMEMPOOL FLOW")
    print(f"  txs observed this window : {d_tx}  ({d_tx / span * 60:.0f}/min)")
    print(f"  value moved this window  : {d_eth:.1f} ETH")

    tips0 = {t["label"]: t["count"] for t in m0["tips"]}
    tips1 = {t["label"]: t["count"] for t in m1["tips"]}
    labels = ["<1", "1-3", "3-10", "10-50", "50+"]
    d_tips = {k: tips1.get(k, 0) - tips0.get(k, 0) for k in labels}
    tot = sum(d_tips.values()) or 1
    print(f"  tip distribution (gwei)  :")
    for k in labels:
        print(f"      {k:>6} gwei: {d_tips[k]:6d}  ({d_tips[k]/tot*100:5.1f}%)")
    sub1 = d_tips["<1"] / tot * 100
    print(f"  -> {sub1:.0f}% of flow tips <1 gwei: blockspace is cheap; arb gas cost is low.")

    # venue mix delta
    v0 = {v[0]: v[1] for v in m0["by_venue"]}
    v1 = {v[0]: v[1] for v in m1["by_venue"]}
    dv = sorted(((k, v1.get(k, 0) - v0.get(k, 0)) for k in v1), key=lambda x: -x[1])
    print(f"  top venues by flow this window:")
    for name, c in dv[:8]:
        if c <= 0:
            continue
        print(f"      {name:<32} {c}")

    # ---- FRESH cross-venue spreads vs the real fee floor ----
    # For each sample we recompute the spread per pair using only pools that synced within
    # FRESH_BLOCKS of that sample's head, then compare it to the pair's true fee floor (the two
    # lowest fee tiers among its venues). net_edge = fresh_spread - floor; >0 would clear fees.
    print(f"\nFRESH CROSS-VENUE SPREADS  (fresh = synced within {FRESH_BLOCKS} blocks; "
          f"floor = sum of 2 lowest fee tiers)")
    spread_series = defaultdict(list)   # pair -> [fresh_spread_bps]
    edge_series = defaultdict(list)     # pair -> [net_edge_bps]
    floor_seen = {}                     # pair -> fee floor bps
    venue_set = defaultdict(set)        # pair -> {labels}
    for r in rows:
        liq = r["snap"]["liquidity"]
        head = liq["head"]
        by_pair = defaultdict(list)
        for p in liq["pools"]:
            if "fee_bps" not in p:       # pre-V3 samples; skip for this section
                continue
            if head - p["last_block"] <= FRESH_BLOCKS:
                by_pair[(p["base"], p["quote"])].append((p["price"], p["fee_bps"], p["label"]))
        for (base, quote), entries in by_pair.items():
            if len(entries) < 2:
                continue
            pair = f"{base}/{quote}"
            prices = [e[0] for e in entries]
            fees = sorted(e[1] for e in entries)
            lo, hi = min(prices), max(prices)
            spread_bps = (hi - lo) / lo * 10_000.0 if lo > 0 else 0.0
            floor = float(fees[0] + fees[1])
            spread_series[pair].append(spread_bps)
            edge_series[pair].append(spread_bps - floor)
            floor_seen[pair] = floor
            for e in entries:
                venue_set[pair].add(e[2])

    if not spread_series:
        print("  no pair priced on 2+ FRESH venues yet (need more V3 pools to sync this window).")
    for pair in sorted(spread_series):
        xs = spread_series[pair]
        edges = edge_series[pair]
        floor = floor_seen[pair]
        clears = sum(1 for e in edges if e > 0)
        print(f"  {pair}  (venues: {', '.join(sorted(venue_set[pair]))})")
        print(f"      fee floor {floor:.0f}bps | fresh spread  min={min(xs):.1f} "
              f"med={pct(xs,0.5):.1f} p95={pct(xs,0.95):.1f} max={max(xs):.1f} bps")
        print(f"      net edge   med={pct(edges,0.5):+.1f} max={max(edges):+.1f} bps | "
              f"cleared floor: {clears}/{len(edges)} ({clears/len(edges)*100:.1f}%)")

    # ---- pool freshness: how many blocks since each pool last synced ----
    head = last["liquidity"]["head"]
    print(f"\nPOOL FRESHNESS  (head #{head})")
    for p in sorted(last["liquidity"]["pools"], key=lambda x: x["label"]):
        stale = head - p["last_block"]
        flag = "  <- STALE" if stale > 5 else ""
        print(f"  {p['label']:<20} {p['price']:>10.2f} {p['quote']}/{p['base']}"
              f"  upd={p['updates']:<4} last=#{p['last_block']} ({stale} blocks ago){flag}")

    # ---- WETH price level / dispersion ----
    print(f"\nWETH PRICE (latest, by quote asset)")
    weth = []
    for p in last["liquidity"]["pools"]:
        if p["base"] == "WETH" and p["quote"] in ("USDC", "USDT", "DAI"):
            weth.append((p["label"], p["quote"], p["price"]))
    for label, quote, price in sorted(weth):
        print(f"  {label:<20} {price:.2f} {quote}/WETH")

    # ---- feed health ----
    pe = last["peers"]
    disc = last["discovery"]
    print(f"\nFEED HEALTH")
    print(f"  peers by chain : {pe['by_chain']}")
    print(f"  peers by client: {pe['by_client']}")
    print(f"  discovery      : active={disc['active']} queued={disc['queued']} dialed={disc['dialed']}")
    blocks = last["liquidity"]["blocks_followed"]
    print(f"  blocks followed: {blocks}  head=#{last['liquidity']['head']}")

    # gaps in sampling
    gaps = 0
    for a, b in zip(rows, rows[1:]):
        if b["ts"] - a["ts"] > 30:
            gaps += 1
    if gaps:
        print(f"  NOTE: {gaps} sampling gap(s) >30s (observer may have restarted).")


if __name__ == "__main__":
    main()
