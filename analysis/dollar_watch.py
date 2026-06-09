#!/usr/bin/env python3
"""Live dollar-denominated watcher for the observer.

Polls /cycles and /spreads, derives USD prices from the observed graph itself, applies
asset-class margin assumptions (AAVE-style LTV) to compute capital required per trade.
Single-line per asset class per poll so the stream stays scannable.
"""
import json, os, sys, time, urllib.request

BASE = os.environ.get("OBSERVER_URL", "http://127.0.0.1:8080")
POLL = int(os.environ.get("POLL_SECS", "30"))
SEEN_PATH = "/tmp/seen_big.txt"
ALERT_BPS = float(os.environ.get("ALERT_BPS", "30"))
ALERT_PROFIT_USD = float(os.environ.get("ALERT_PROFIT_USD", "1"))
TOP_N = int(os.environ.get("TOP_N", "3"))

# Asset class -> (sustainable LTV, symbol list). LTVs are AAVE v3 mainnet ballpark.
LEVERAGE = {
    "stable":   (0.93, {"USDC", "USDT", "DAI", "FRAX", "USDe", "TUSD", "GHO", "oUSDT"}),
    "ethbtc":   (0.80, {"WETH", "ETH", "WBTC", "BTC", "cbBTC", "wstETH", "stETH", "rETH",
                        "cbETH", "weETH", "ezETH"}),
    "altmajor": (0.60, {"ARB", "OP", "MATIC", "POL", "LINK", "UNI", "AAVE", "CRV",
                        "MKR", "LDO", "SOL", "PENDLE"}),
}

def leverage(sym: str) -> float:
    """Max leverage achievable with one round of margin borrow against this asset."""
    for ltv, syms in LEVERAGE.values():
        if sym in syms:
            return 1.0 / (1.0 - ltv)
    return 1.0  # unknown/long-tail: no margin

def fetch(path: str) -> dict:
    with urllib.request.urlopen(BASE + path, timeout=20) as r:
        return json.load(r)

def build_usd_prices(graph: dict) -> dict:
    """Anchor stables at $1, walk DEX edges to price other tokens. Return {sym: $usd}."""
    price = {s: 1.0 for s in LEVERAGE["stable"][1]}
    sym_neighbors = {}
    for e in graph["edges"]:
        if e.get("kind") == "bridge":
            continue
        sym_neighbors.setdefault(e["from"], []).append((e["to"], e["rate"]))
    for _ in range(8):
        changed = False
        for sym, neigh in sym_neighbors.items():
            if sym in price:
                continue
            qs = sorted(price[t] / r for t, r in neigh if t in price and r > 0)
            if qs:
                price[sym] = qs[len(qs) // 2]
                changed = True
        if not changed:
            break
    return price

def fmt_money(x: float) -> str:
    a = abs(x)
    if a >= 1_000_000_000: return f"${x/1e9:.2f}B"
    if a >= 1_000_000:     return f"${x/1e6:.2f}M"
    if a >= 1_000:         return f"${x/1e3:.1f}k"
    return f"${x:.1f}"

def load_seen() -> set:
    if not os.path.exists(SEEN_PATH): return set()
    return set(open(SEEN_PATH).read().splitlines())

def save_seen(seen: set, new_keys):
    with open(SEEN_PATH, "a") as f:
        for k in new_keys: f.write(k + "\n")

def cycle_key(c: dict) -> str:
    # Dedup by the *bottleneck pool* — the leg with the smallest finite depth_from. Bridge legs
    # have null (infinite) depth and aren't bottlenecks. Falls back to full pool-set if every
    # depth is null (shouldn't happen in practice).
    swap_legs = [l for l in c["legs"] if isinstance(l.get("depth_from"), (int, float))]
    if swap_legs:
        bottleneck = min(swap_legs, key=lambda l: l["depth_from"])
        return bottleneck["pool"] + "@" + bottleneck["chain"]
    return "|".join(sorted(l["pool"] + l["chain"] for l in c["legs"]))

def spread_key(s: dict) -> str:
    legs = sorted([s["leg_sell"]["pool"] + s["leg_sell"]["chain"],
                   s["leg_buy"]["pool"]  + s["leg_buy"]["chain"]])
    return s["pair"] + "|" + "|".join(legs)

def main():
    seen = load_seen()
    while True:
        ts = time.strftime("%H:%M:%S")
        try:
            graph = fetch("/graph"); cycles = fetch("/cycles")["cycles"]; spreads = fetch("/spreads")["spreads"]
        except Exception as e:
            print(f"{ts}  endpoint unreachable: {e}")
            time.sleep(POLL); continue

        price = build_usd_prices(graph)

        # ---- cycles in $ ----
        rows = []
        for c in cycles:
            if c["min_depth"] <= 0: continue
            sell = c["legs"][0]["from"]
            size = c["min_depth"] * price.get(sell, 0.0)
            if size <= 0: continue
            profit = size * c["gross_profit_bps"] / 10_000
            capital = size / leverage(sell)   # cycle: capital flows around once
            rows.append((profit, capital, size, c))
        rows.sort(reverse=True, key=lambda r: r[0])

        big_alerts = []
        if rows:
            print(f"{ts}  cyc {len(rows):>4} profitable | top {min(TOP_N,len(rows))}:")
            for p, cap, sz, c in rows[:TOP_N]:
                xc = "xc" if c["cross_chain"] else "  "
                lv = leverage(c["legs"][0]["from"])
                print(f"          {fmt_money(p):>8} on {fmt_money(sz):>8} (cap {fmt_money(cap):>8} @{lv:.1f}x)  +{c['gross_profit_bps']:6.1f}bps  {c['hops']}h {xc}  {c['path']}")
            for p, cap, sz, c in rows:
                if c["gross_profit_bps"] >= ALERT_BPS and cycle_key(c) not in seen and p >= ALERT_PROFIT_USD:
                    big_alerts.append(("CYC", c, p, cap, sz))
                    seen.add(cycle_key(c))
        else:
            print(f"{ts}  cyc    0 profitable in window")

        # ---- spreads in $ ----
        # Two tiers:
        #   "net_positive": gross beats both pool fees AND bridge round-trip (unconditionally executable)
        #   "inv_only":     gross beats pool fees but bridge would eat it — profitable only if you
        #                   hold inventory long enough for spread reversals to amortize the bridge cost
        rows_net, rows_inv = [], []
        for s in spreads:
            if s["min_depth"] <= 0 or s["gross_bps"] <= 0: continue
            sell = s["leg_sell"]["sell"]
            size = s["min_depth"] * price.get(sell, 0.0)
            if size <= 0: continue
            gross_usd = size * s["gross_bps"] / 10_000
            net_usd   = size * s["net_bps"]   / 10_000
            capital   = 2 * size / leverage(sell)   # inventory arb: capital on BOTH venues
            bucket = rows_net if s["net_bps"] > 0 else rows_inv
            bucket.append((net_usd if s["net_bps"] > 0 else gross_usd, gross_usd, net_usd, capital, size, s))
        rows_net.sort(reverse=True, key=lambda r: r[0])
        rows_inv.sort(reverse=True, key=lambda r: r[0])

        def fmt_spread_row(rank_val, gross_usd, net_usd, cap, sz, s, tag):
            sell = s["leg_sell"]["sell"]
            lv = leverage(sell)
            return (f"          {tag} {fmt_money(rank_val):>8} (g {fmt_money(gross_usd):>6} / n {fmt_money(net_usd):>6}) "
                    f"on {fmt_money(sz):>8} (cap {fmt_money(cap):>8} @{lv:.1f}x×2)  "
                    f"{s['pair']:<12} {s['leg_sell']['chain']}({s['leg_sell']['kind']}/{s['leg_sell']['fee_bps']}bps)"
                    f"→{s['leg_buy']['chain']}({s['leg_buy']['kind']}/{s['leg_buy']['fee_bps']}bps)  "
                    f"{s['gross_bps']:5.1f}g/{s['net_bps']:5.1f}n bps")

        print(f"          spr {len(rows_net):>4} net+ / {len(rows_inv):>4} inv-only | top {min(TOP_N,len(rows_net))}:")
        for r in rows_net[:TOP_N]:
            print(fmt_spread_row(*r, tag="NET"))
        if rows_inv:
            print(f"          inventory-only (bridge-fee gated):")
            for r in rows_inv[:TOP_N]:
                print(fmt_spread_row(*r, tag="INV"))

        if big_alerts:
            for tag, item, profit, cap, sz in big_alerts:
                path = item.get("path") or f"{item['pair']} {item['leg_sell']['chain']}->{item['leg_buy']['chain']}"
                print(f"          !!! NEW {tag} {fmt_money(profit)}  cap={fmt_money(cap)}  size={fmt_money(sz)}  {path}")
            save_seen(seen, [cycle_key(c) for _, c, *_ in big_alerts])

        sys.stdout.flush()
        time.sleep(POLL)

if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
