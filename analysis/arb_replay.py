#!/usr/bin/env python3
"""Time-integrated arbitrage replay over the price ledger.

`arb_estimate.py` answers "given the snapshot right now, how much exploitable
revenue is on the table?". This script answers the harder question: "if I'd been
running a bot continuously over the observed window, how much would I have
captured per hour, assuming perfect execution?"

Method:
  * Snapshot is the catalog. We read each chain's `pools[]` and key by pool
    address — label, base, quote, fee_bps, and a *reference depth*
    (reserve_base, reserve_quote at snapshot time). The reference depth is a
    rough proxy; it's the right order of magnitude for any pool we've actively
    priced. Time-varying reserves would need a richer replay over the reserves
    CSV — see roadmap note at the bottom of `arb_estimate.py`.

  * The price ledger CSVs (`devp2p/ledger/<chain>.csv`) are the event stream:
    every line is one (ts_ms, block, chain, pair, address, price, fee_bps) tick.

  * We walk the merged event stream in time order. Per (chain, address) we keep
    the latest price and join the catalog row. On every event we recompute the
    best pairwise arbitrage on the affected pair using `pairwise_profit` from
    `arb_estimate.py` (so the closed-form, slippage cap, and gas accounting all
    stay consistent across the two scripts).

  * We dedupe by (chain, block, pair): one opportunity per pair per block — that
    represents "you can fire at most one atomic tx for this pair per block." We
    keep the largest net-profit opp encountered within that block.

  * Final roll-up: per-chain and grand-total $-per-hour, assuming 100% capture
    (no MEV competition discount).

Read the output as the *upper bound* of what a single bot with no competition
could clear. Realized yield is some fraction of this — see the half-life data
on the dashboard to calibrate that fraction.
"""

import argparse
import csv
import json
import os
import urllib.request
from collections import defaultdict

# Reuse the math + constants — single source of truth across scripts.
from arb_estimate import (
    GAS_USD, USD_LIKE, ETH_LIKE, fmt_usd,
    eth_usd_from_snapshot, pairwise_profit, quote_to_usd,
)


def fetch_snapshot(url: str) -> dict:
    with urllib.request.urlopen(url) as r:
        return json.load(r)


def build_catalog(snap: dict) -> dict[tuple[str, str], dict]:
    """Index every snapshot pool by (chain_name, address_lowercase). Mainnet pools
    live under the top-level `liquidity` block (legacy path from the original
    devp2p-only design); L2 pools live in the `chains[]` array under each chain.
    Both sources have the same per-pool shape, so we merge them flat."""
    cat = {}
    missing = 0
    sources: list[tuple[str, list[dict]]] = []
    for c in snap.get("chains", []):
        sources.append((c["name"], c.get("pools", []) or []))
    liq = snap.get("liquidity") or {}
    if isinstance(liq, dict):
        sources.append(("Ethereum", liq.get("pools", []) or []))
    for chain_name, pools in sources:
        for p in pools:
            addr = (p.get("address") or "").lower()
            if not addr:
                missing += 1
                continue
            cat[(chain_name, addr)] = p
    if missing:
        print(f"WARN: {missing} snapshot pools lack `address` — restart observer "
              f"after the JSON change to enable joining.")
    return cat


def read_ledger(path: str) -> list[dict]:
    """Parse one chain's price-ledger CSV into a list of typed event dicts."""
    out = []
    if not os.path.exists(path):
        return out
    with open(path) as f:
        rdr = csv.DictReader(f)
        for row in rdr:
            try:
                out.append({
                    "ts_ms": int(row["ts_ms"]),
                    "block": int(row["block"]),
                    "chain": row["chain"],
                    "pair": row["pair"],
                    "address": row["address"].lower(),
                    "price": float(row["price"]),
                    "fee_bps": int(row["fee_bps"]),
                })
            except (KeyError, ValueError):
                continue
    return out


def replay(
    events: list[dict],
    catalog: dict[tuple[str, str], dict],
    eth_usd: float,
    slip_cap: float,
) -> dict:
    """Walk events in time order, recording one best-net-profit pairwise opp per
    (chain, block, pair) where the cap-constrained profit clears gas. Returns
    per-chain summary + the underlying opportunity list."""
    events.sort(key=lambda e: e["ts_ms"])
    if not events:
        return {"opps": [], "chains": {}, "window_hours": 0.0}

    window_secs = (events[-1]["ts_ms"] - events[0]["ts_ms"]) / 1000.0
    window_hours = max(window_secs / 3600.0, 1e-9)

    # Latest event per (chain, address) — gives us the current price and lets us
    # find all venues for any pair on a chain in O(pools).
    state: dict[tuple[str, str], dict] = {}
    seen_block_pair: dict[tuple[str, int, str], dict] = {}
    chain_event_count = defaultdict(int)

    # Pre-index catalog pools by (chain, base_addr, quote_addr) → list of pool dicts.
    # This is the *real* pair identity; symbol pairs collide for tokens like
    # "ASTEROID" and "DOGEUS" that multiple unrelated ERC-20s share. The catalog
    # only includes pools the resolver has labeled; everything else is ignored
    # (we can't price them either way).
    pair_index: dict[tuple[str, str, str], list[dict]] = defaultdict(list)
    pool_pair_key: dict[tuple[str, str], tuple[str, str, str]] = {}
    for (chain, addr), pool in catalog.items():
        ba = (pool.get("base_addr") or "").lower()
        qa = (pool.get("quote_addr") or "").lower()
        if not ba or not qa:
            continue
        key = (chain, ba, qa)
        pair_index[key].append({**pool, "_addr": addr})
        pool_pair_key[(chain, addr)] = key

    for ev in events:
        chain_event_count[ev["chain"]] += 1
        state[(ev["chain"], ev["address"])] = ev

        # Look up the real (base_addr, quote_addr) pair this pool belongs to.
        # If the pool isn't in the catalog (resolver hasn't reached it yet),
        # we can't price the leg accurately — skip.
        key = pool_pair_key.get((ev["chain"], ev["address"]))
        if key is None:
            continue
        venues_in_pair = pair_index.get(key, [])
        if len(venues_in_pair) < 2:
            continue

        # Collect live-priced venues for this address-keyed pair: take each
        # catalog pool whose latest ledger event we've seen, stamping the
        # current ledger price + fee onto the catalog row. Reserves stay at
        # snapshot value (constant-depth approximation).
        pair_venues = []
        for pool in venues_in_pair:
            e = state.get((ev["chain"], pool["_addr"]))
            if e is None:
                continue
            pair_venues.append({**pool, "price": e["price"], "fee_bps": e["fee_bps"]})
        if len(pair_venues) < 2:
            continue
        pair_venues.sort(key=lambda p: p["price"])
        lo, hi = pair_venues[0], pair_venues[-1]
        if hi["price"] <= lo["price"]:
            continue
        spread_bps = (hi["price"] - lo["price"]) / lo["price"] * 10_000
        # Belt-and-suspenders sanity bound: even with address-keyed grouping,
        # 5000-bps (50%) cross-venue inefficiency is essentially never real.
        # Catches stale-tick artifacts and resolver mislabelings.
        if spread_bps > 5_000:
            continue
        res = pairwise_profit(lo, hi, slip_cap)
        if res is None or res["profit_cap"] <= 0:
            continue

        # The quote symbol is per-pair, deterministic.
        quote = lo["quote"]
        usd = quote_to_usd(quote, eth_usd)
        if not usd:
            continue
        gross_cap = res["profit_cap"] * usd
        gas = GAS_USD.get(ev["chain"], {"pairwise": 0.05})["pairwise"]
        net = gross_cap - gas
        if net <= 0:
            continue

        # Dedup key uses the address-pair identity, not the symbol pair, so
        # cross-symbol collisions can't double-count.
        ba, qa = key[1], key[2]
        dedup_key = (ev["chain"], ev["block"], ba, qa)
        cur = seen_block_pair.get(dedup_key)
        if cur is None or net > cur["net"]:
            seen_block_pair[dedup_key] = {
                "block": ev["block"],
                "chain": ev["chain"],
                "pair": f"{lo['base']}/{lo['quote']}",
                "gross_opt": res["profit_opt"] * usd,
                "gross_cap": gross_cap,
                "net": net,
                "imp_opt": res["imp_opt"],
                "binding": res["binding"],
                "lo_label": lo["label"], "hi_label": hi["label"],
                "lo_fee": lo["fee_bps"], "hi_fee": hi["fee_bps"],
                "spread_bps": spread_bps,
            }

    # Aggregate per chain.
    per_chain: dict[str, dict] = defaultdict(lambda: {
        "events": 0, "opps": 0, "gross_opt": 0.0, "gross_cap": 0.0, "net": 0.0,
        "blocks_with_opp": set(),
    })
    for k, o in seen_block_pair.items():
        c = per_chain[o["chain"]]
        c["opps"] += 1
        c["gross_opt"] += o["gross_opt"]
        c["gross_cap"] += o["gross_cap"]
        c["net"] += o["net"]
        c["blocks_with_opp"].add(o["block"])
    for chain, n in chain_event_count.items():
        per_chain[chain]["events"] = n

    # Per-chain window may differ from the global one if some chains stop
    # ticking. Compute it from each chain's own first/last event.
    per_chain_window = {}
    chain_events: dict[str, list[dict]] = defaultdict(list)
    for ev in events:
        chain_events[ev["chain"]].append(ev)
    for chain, evs in chain_events.items():
        per_chain_window[chain] = (evs[-1]["ts_ms"] - evs[0]["ts_ms"]) / 3600_000.0

    return {
        "opps": list(seen_block_pair.values()),
        "chains": dict(per_chain),
        "chain_windows": per_chain_window,
        "window_hours": window_hours,
    }


def print_report(result: dict, top_n: int, slip_cap: float):
    print(f"\n{'=' * 92}")
    print(f"TIME-INTEGRATED ARB REPLAY  (window {result['window_hours']:.2f}h, "
          f"slip_cap={slip_cap*100:.2f}%)")
    print('=' * 92)

    if not result["opps"]:
        print("\nNo opportunities recorded. Likely causes:")
        print("  * Snapshot missing pool addresses — restart the observer after the JSON change.")
        print("  * Ledger has no events that join against the catalog (no resolved-pool overlap).")
        print("  * Window too short — let the observer run for an hour and try again.")
        return

    for chain, agg in sorted(result["chains"].items()):
        hours = result["chain_windows"].get(chain, result["window_hours"])
        blocks = len(agg["blocks_with_opp"])
        per_hr_opp = agg["opps"] / max(hours, 1e-9)
        per_hr_net = agg["net"] / max(hours, 1e-9)
        per_day_net = per_hr_net * 24
        print(f"\n  {chain}  ({agg['events']} events, {hours:.2f}h window)")
        print(f"    {agg['opps']} opps across {blocks} distinct blocks  "
              f"({per_hr_opp:.1f} opps/hr)")
        print(f"    gross @ AMM optimum : {fmt_usd(agg['gross_opt'])}")
        print(f"    gross @ slippage cap: {fmt_usd(agg['gross_cap'])}")
        print(f"    NET after gas       : {fmt_usd(agg['net'])}  "
              f"→  {fmt_usd(per_hr_net)}/hr  →  {fmt_usd(per_day_net)}/day  "
              f"(if 100% capture)")
        # Top opportunities on this chain.
        chain_opps = sorted([o for o in result["opps"] if o["chain"] == chain],
                            key=lambda o: -o["net"])[:top_n]
        if chain_opps:
            print(f"    top {len(chain_opps)} by net profit:")
            print(f"      {'block':>10} {'pair':<18} {'spr':>7} {'imp':>6} "
                  f"{'opt$':>10} {'cap$':>10} {'net$':>10}  venues")
            for o in chain_opps:
                bind = "*" if o["binding"] else " "
                print(f"      #{o['block']:>9} {o['pair'][:18]:<18} "
                      f"{o['spread_bps']:>5.0f}bp {o['imp_opt']*100:>4.1f}%{bind} "
                      f"{fmt_usd(o['gross_opt']):>10} {fmt_usd(o['gross_cap']):>10} "
                      f"{fmt_usd(o['net']):>10}  {o['lo_label'][:18]} → {o['hi_label'][:18]}")

    # Grand totals.
    total_net = sum(c["net"] for c in result["chains"].values())
    weighted_hours = max(result["window_hours"], 1e-9)
    print(f"\n{'=' * 92}")
    print(f"GRAND TOTAL across all chains: NET ≈ {fmt_usd(total_net)} over "
          f"{weighted_hours:.2f}h")
    print(f"  rate ≈ {fmt_usd(total_net / weighted_hours)}/hr  "
          f"→  {fmt_usd(total_net / weighted_hours * 24)}/day  (100% capture upper bound)")
    print()
    print("Honest assumptions baked in:")
    print("  * 100% capture rate — every detected opp is yours alone. Real bots compete;")
    print("    multiply by your win-rate against the field.")
    print("  * Reserves held constant at snapshot value across the window. Pools whose")
    print("    depth changes meaningfully (large swaps, JIT LPs) get rough sizing.")
    print("  * Only pairwise across same-pair venues — cyclic 3 is in arb_estimate.py but")
    print("    not yet time-integrated (needs per-block reserves to do properly).")
    print("  * Constant-product math on V3 virtual reserves at the active tick. Trades")
    print("    larger than the active range get optimistic profits; the slippage cap")
    print("    keeps most of that out.")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", default="http://localhost:8080/snapshot",
                    help="dashboard snapshot endpoint (catalog source)")
    ap.add_argument("--ledger-dir", default="devp2p/ledger",
                    help="directory containing per-chain price ledger CSVs")
    ap.add_argument("--slip-cap", type=float, default=1.0,
                    help="max per-leg price impact, percent (default 1.0)")
    ap.add_argument("--top", type=int, default=8,
                    help="top opportunities per chain to show (default 8)")
    args = ap.parse_args()

    slip_cap = args.slip_cap / 100.0

    snap = fetch_snapshot(args.url)
    catalog = build_catalog(snap)
    eth_usd = eth_usd_from_snapshot(snap)
    print(f"catalog: {len(catalog)} pools across {len({k[0] for k in catalog})} chains")
    print(f"WETH ≈ ${eth_usd:,.2f}")

    events: list[dict] = []
    for fn in sorted(os.listdir(args.ledger_dir)):
        if not fn.endswith(".csv"):
            continue
        path = os.path.join(args.ledger_dir, fn)
        evs = read_ledger(path)
        events.extend(evs)
        print(f"  {fn}: {len(evs)} events")
    print(f"total events: {len(events)}")

    result = replay(events, catalog, eth_usd, slip_cap)
    print_report(result, args.top, slip_cap)


if __name__ == "__main__":
    main()
