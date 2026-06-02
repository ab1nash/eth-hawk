#!/usr/bin/env python3
"""
Spread-decay analyzer for the price ledger produced by the observer.

Reads ledger/<chain>.csv files, reconstructs block-level cross-venue spreads for
every (chain, pair), detects "edge events" (spread > fee floor), and reports:
  - edge count
  - median spread magnitude (bps)
  - half-life: median edge duration in blocks

Usage:
    python analysis/decay.py [ledger_dir]   # default: ledger/
    python analysis/decay.py ledger/ --min-edges 3
"""

import csv
import statistics
import sys
from collections import defaultdict
from pathlib import Path


def load_ledger(ledger_dir: Path):
    """
    Returns a dict keyed by (chain, pair) -> list of (block, address, price, fee_bps).
    Skips header rows and malformed lines silently.
    """
    rows = defaultdict(list)
    for csv_file in sorted(ledger_dir.glob("*.csv")):
        with csv_file.open(newline="") as f:
            reader = csv.DictReader(f)
            for row in reader:
                try:
                    rows[(row["chain"], row["pair"])].append((
                        int(row["block"]),
                        row["address"],
                        float(row["price"]),
                        int(row["fee_bps"]),
                    ))
                except (KeyError, ValueError):
                    continue
    return rows


def block_snapshots(entries):
    """
    Groups per-(block, address) to get the last price per venue per block.
    Returns sorted list of (block, {address: (price, fee_bps)}).
    """
    by_block = defaultdict(dict)
    for block, address, price, fee_bps in entries:
        by_block[block][address] = (price, fee_bps)
    return sorted(by_block.items())


def spread_series(snapshots):
    """
    For each block that has >=2 venues, yields (block, spread_bps, fee_bps).
    spread_bps = (max_price - min_price) / min_price * 10000.
    Uses the minimum fee_bps across venues as the round-trip floor.
    """
    for block, venues in snapshots:
        if len(venues) < 2:
            continue
        prices = [p for p, _ in venues.values()]
        fee_bps = min(f for _, f in venues.values())
        lo, hi = min(prices), max(prices)
        if lo <= 0:
            continue
        spread_bps = (hi - lo) / lo * 10_000
        yield block, spread_bps, fee_bps


def detect_edges(series):
    """
    An edge is a maximal run of consecutive blocks where spread_bps > fee_bps.
    Yields (open_block, close_block, peak_bps, duration_blocks) for each edge.
    'Consecutive' allows a gap of 1 block (missed block in the log).
    """
    edge_open = None
    edge_peak = 0.0
    prev_block = None

    for block, spread_bps, fee_bps in series:
        above = spread_bps > fee_bps
        gap = (block - prev_block) > 2 if prev_block is not None else False

        if above and edge_open is None:
            edge_open = block
            edge_peak = spread_bps
        elif above and edge_open is not None:
            if gap:
                # Gap closes the current edge; start a new one
                yield edge_open, prev_block, edge_peak, prev_block - edge_open
                edge_open = block
                edge_peak = spread_bps
            else:
                edge_peak = max(edge_peak, spread_bps)
        elif not above and edge_open is not None:
            yield edge_open, block, edge_peak, block - edge_open
            edge_open = None
            edge_peak = 0.0

        prev_block = block

    if edge_open is not None and prev_block is not None:
        yield edge_open, prev_block, edge_peak, prev_block - edge_open


def analyze(ledger_dir: Path, min_edges: int = 1):
    rows_by_pair = load_ledger(ledger_dir)
    if not rows_by_pair:
        print(f"No CSV files found in {ledger_dir}/")
        return

    results = []
    for (chain, pair), entries in sorted(rows_by_pair.items()):
        snaps = block_snapshots(entries)
        series = list(spread_series(snaps))

        # Only pairs ever seen on 2+ venues are meaningful for spread analysis.
        if not series:
            continue

        edges = list(detect_edges(series))
        if len(edges) < min_edges:
            continue

        durations = [d for *_, d in edges]
        magnitudes = [p for _, _, p, _ in edges]
        results.append({
            "chain": chain,
            "pair": pair,
            "updates": len(entries),
            "blocks_seen": len(snaps),
            "edges": len(edges),
            "median_bps": statistics.median(magnitudes),
            "p90_bps": sorted(magnitudes)[int(len(magnitudes) * 0.9)],
            "half_life_blocks": statistics.median(durations),
            "max_duration_blocks": max(durations),
        })

    if not results:
        print(f"No pairs with >= {min_edges} detected edge(s). Run the observer longer.")
        return

    results.sort(key=lambda r: (-r["edges"], r["chain"], r["pair"]))

    # Pretty-print table
    cols = [
        ("chain",              "<", 12),
        ("pair",               "<", 20),
        ("updates",            ">",  8),
        ("edges",              ">",  6),
        ("median_bps",         ">", 11),
        ("p90_bps",            ">",  9),
        ("half_life_blocks",   ">", 17),
        ("max_duration_blocks",">", 20),
    ]
    header = "  ".join(f"{label:{align}{width}}" for label, align, width in cols)
    sep    = "  ".join("-" * width for _, _, width in cols)
    print(header)
    print(sep)
    for r in results:
        parts = []
        for label, align, width in cols:
            v = r[label]
            text = f"{v:.1f}" if isinstance(v, float) else str(v)
            parts.append(f"{text:{align}{width}}")
        print("  ".join(parts))
    print()
    print(f"Loaded {sum(len(v) for v in rows_by_pair.values())} price updates "
          f"across {len(rows_by_pair)} (chain, pair) combinations.")


if __name__ == "__main__":
    args = sys.argv[1:]
    ledger_dir = Path(args[0]) if args else Path("ledger")
    min_edges = int(args[args.index("--min-edges") + 1]) if "--min-edges" in args else 1
    analyze(ledger_dir, min_edges)
