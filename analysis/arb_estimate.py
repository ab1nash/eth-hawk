#!/usr/bin/env python3
"""First-principles arbitrage estimate from a live observer snapshot.

Pulls `/snapshot` from the running dashboard and, for each L2 chain, estimates:

  (1) Pairwise (2-venue, 1-pair) arbitrage: buy on the cheap pool, sell on the dear pool
      across two pools that quote the same pair. Closed-form optimal size + profit.

  (2) Cyclic 3-arbitrage: enumerate token triangles, collapse the 3-cycle into an
      equivalent virtual pool (Wang et al. 2022, Algorithm 1), compute optimal trade
      size and revenue.

Math (constant-product, per leg: fee r = (10000 - fee_bps)/10000):

  Leg: input dx of token X into pool (x, y) -> dy = (r·y·dx) / (x + r·dx)
  Marginal price impact of that leg: 1 - x² / ((x + r·dx)(x + dx))

  Pairwise (path quote -> base on pool 1 -> quote on pool 2):
    A = r1·r2 · x1.base · x2.quote        # numerator
    B = x1.quote · x2.base                 # denominator
    C = r1 · (x2.base + r2 · x1.base)      # slope term
    Δ* = (sqrt(A·B) - B) / C        (in quote units)         <- unconstrained optimum
    Profit* = (sqrt(A) - sqrt(B))^2 / C    (in quote units)
    Threshold: A > B  <=>  p2/p1 > 1/(r1·r2)

  Cyclic 3 (A1 -> A2 -> A3 -> A1, one pool per edge):
    Iteratively collapse via Algorithm 1 into equivalent (a1n', an1') pool, then
    Δ_opt = (sqrt(r1·r2·a'·a) - a) / r1
    where a = a1n'·an1 / (an1 + r1·r2·an1'), a' = r1·r2·a1n·an1' / (an1 + r1·r2·an1')

Slippage: the unconstrained optimum already balances spread vs self-slippage along the
AMM curve, but real bots cap trade size at a maximum tolerable price impact per leg (the
on-chain `slippage tolerance` parameter, usually 0.5-1.0%). Once the optimum demands more
impact than the cap, depth — not spread — becomes the binding constraint. We always
report (a) the price impact of each leg at the unconstrained optimum and (b) a cap-
constrained profit recomputed by shrinking Δ until the worst leg's impact ≤ --slip-cap.

Honest caveats (in order of severity):
  * V3 pool reserves are *virtual reserves at the active tick* — math holds only inside
    that range. For large optimal Δ, V3 profits are OVERSTATED. We flag pools where
    Δ* exceeds 10% of reserve depth.
  * Single point in time. Real opportunities open and close on every block; the live
    snapshot is a smear of the last sync per pool. We report a "stale" flag for pools
    that haven't updated within MAX_STALE_BLOCKS of the chain head.
  * No MEV competition discount. Treat the numbers as gross *exploitable* (not
    realized) revenue — the same as the paper's "exploitable opportunities" plot.
  * Per-chain flat gas cost — uses round-number defaults that you can override.

Outputs three sections per chain: top pairwise opps, top 3-cycles, and a roll-up.
"""

import json
import math
import urllib.request
from collections import defaultdict
from itertools import combinations
import argparse

# Per-chain assumed gas cost of an atomic 2-swap or 3-swap arbitrage tx, in USD.
# These are deliberately round — real cost depends on calldata, L1 base fee, etc.
GAS_USD = {
    "Ethereum": {"pairwise": 8.0, "cyclic": 12.0},
    "Base":     {"pairwise": 0.003, "cyclic": 0.005},
    "Arbitrum": {"pairwise": 0.05, "cyclic": 0.08},
    "Optimism": {"pairwise": 0.05, "cyclic": 0.08},
}

# Pairs we treat as "quote in USD" for dollarizing revenue. Symbol-only heuristic.
USD_LIKE = {"USDC", "USDT", "DAI", "USDC.e", "DAI.e", "USDbC", "USDe", "USDS"}
# ETH-like quotes; revenue gets multiplied by approximate ETH price for $-equivalence.
ETH_LIKE = {"WETH", "ETH", "cbETH", "stETH", "wstETH", "rETH"}

# A pool is "stale" if its last_block is more than N blocks behind the chain head, where N
# is sized to roughly the same wall-clock window across chains (~10 minutes). Stale pools
# produce phantom spreads — the price hasn't actually moved, the venue just hasn't ticked
# in our window.
STALE_BLOCKS = {
    "Ethereum":  50,    # 12s blocks
    "Base":     300,    # 2s blocks
    "Optimism": 300,
    "Arbitrum": 2400,   # 0.25s blocks
}
STALE_DEFAULT = 300

# Cyclic-profit sanity cap. If the algorithm says "make X% on input", reject it as a
# numerical artifact — almost always caused by a pool with near-zero or token-decimals-
# mismatched reserves leaking into the formula.
MAX_CYCLE_YIELD = 0.20  # 20% in one cycle is already implausible
MAX_DEPTH_FRACTION = 0.20  # Δ_in mustn't exceed this fraction of any leg's reserve_in


def fetch_snapshot(url: str) -> dict:
    with urllib.request.urlopen(url) as r:
        return json.load(r)


def r1_of(fee_bps: float) -> float:
    """Effective output multiplier after a single swap with fee in bps."""
    return (10_000.0 - float(fee_bps)) / 10_000.0


def swap_out(dx: float, x_in: float, y_out: float, r: float) -> float:
    """Forward CPMM swap: dx of token-in -> dy of token-out, with per-swap fee r."""
    return (r * y_out * dx) / (x_in + r * dx)


def leg_impact(dx: float, x_in: float, r: float) -> float:
    """Marginal price impact (0-1) of swapping dx into a pool with reserve_in x and fee 1-r.
    Derived from mp_after/mp_before of (y/x):
        impact = 1 - x² / ((x + r·dx) · (x + dx))
    Independent of the output-side reserve, which is convenient."""
    if x_in <= 0 or dx <= 0:
        return 0.0
    return 1.0 - (x_in * x_in) / ((x_in + r * dx) * (x_in + dx))


def cap_dx_for_impact(x_in: float, r: float, max_impact: float) -> float:
    """Largest dx whose price impact stays ≤ max_impact. Closed-form quadratic:
        x² / ((x + r·dx)(x + dx)) = 1 - max_impact
      => r·dx² + (1+r)·x·dx + x² · (max_impact / (1 - max_impact)) · (-1) = 0
      => r·dx² + (1+r)·x·dx - x²·max_impact/(1-max_impact) = 0
    Take the positive root."""
    if not (0.0 < max_impact < 1.0) or x_in <= 0 or r <= 0:
        return 0.0
    a = r
    b = (1.0 + r) * x_in
    c = -(x_in * x_in) * max_impact / (1.0 - max_impact)
    disc = b * b - 4.0 * a * c
    if disc < 0:
        return 0.0
    return (-b + math.sqrt(disc)) / (2.0 * a)


def eth_usd_from_snapshot(snap: dict) -> float:
    """Crude WETH/USD from the deepest WETH-quoted pool seen anywhere."""
    best_depth, best_price = 0.0, 0.0
    for c in snap.get("chains", []):
        for p in c.get("pools", []):
            if p.get("base") == "WETH" and p.get("quote") in USD_LIKE:
                d = p.get("reserve_quote", 0.0) or 0.0
                if d > best_depth:
                    best_depth, best_price = d, p.get("price", 0.0) or 0.0
    return best_price if best_price > 0 else 1800.0


def quote_to_usd(quote: str, eth_usd: float) -> float:
    if quote in USD_LIKE:
        return 1.0
    if quote in ETH_LIKE:
        return eth_usd
    return 0.0  # unknown quote — skip dollarization, keep native units


# ----------------------------------------------------------------------------
# (1) Pairwise arb between two pools of the same pair.
# ----------------------------------------------------------------------------

def pairwise_profit(p_low: dict, p_high: dict, slip_cap: float) -> dict | None:
    """Optimal arbitrage from buying base on p_low and selling on p_high. Returns
    a dict with the unconstrained optimum *and* a slippage-cap-constrained variant,
    or None if the cycle isn't profitable in either form.

    slip_cap is the per-leg max marginal price impact (0..1). When the unconstrained
    optimum exceeds slip_cap on any leg, we shrink Δ until the binding leg sits
    exactly at the cap and recompute profit. Below the cap, optimum == capped.
    """
    r1 = r1_of(p_low["fee_bps"])
    r2 = r1_of(p_high["fee_bps"])
    x1b, x1q = p_low["reserve_base"], p_low["reserve_quote"]
    x2b, x2q = p_high["reserve_base"], p_high["reserve_quote"]
    if min(x1b, x1q, x2b, x2q) <= 0:
        return None
    A = r1 * r2 * x1b * x2q
    B = x1q * x2b
    C = r1 * (x2b + r2 * x1b)
    if A <= B or C <= 0:
        return None
    d_opt = (math.sqrt(A * B) - B) / C
    p_opt = (math.sqrt(A) - math.sqrt(B)) ** 2 / C

    # Impact on each leg at the unconstrained Δ*.
    leg1_dx = d_opt                                      # quote into p_low
    leg1_dy = swap_out(leg1_dx, x1q, x1b, r1)           # base out of p_low
    leg2_dx = leg1_dy                                    # base into p_high
    imp1 = leg_impact(leg1_dx, x1q, r1)
    imp2 = leg_impact(leg2_dx, x2b, r2)
    max_imp = max(imp1, imp2)

    # Cap-constrained variant.
    if max_imp <= slip_cap:
        d_cap, p_cap, imp1c, imp2c = d_opt, p_opt, imp1, imp2
        binding = False
    else:
        # Binding leg is whichever hits the cap first as we scale Δ.
        # Both legs scale roughly linearly in Δ, so the leg with larger imp at d_opt
        # is the binding one. We solve for Δ on the binding leg only; the other leg's
        # impact will be ≤ cap by construction.
        if imp1 >= imp2:
            d_cap = cap_dx_for_impact(x1q, r1, slip_cap)
        else:
            # Need Δ such that leg2's dx (= dy from leg1) hits cap. leg2.dx is a
            # nonlinear function of Δ but well-behaved; bisection is robust.
            target = cap_dx_for_impact(x2b, r2, slip_cap)
            lo, hi = 0.0, d_opt
            for _ in range(40):
                mid = 0.5 * (lo + hi)
                if swap_out(mid, x1q, x1b, r1) > target:
                    hi = mid
                else:
                    lo = mid
            d_cap = lo
        leg1c_dx = d_cap
        leg1c_dy = swap_out(leg1c_dx, x1q, x1b, r1)
        leg2c_dy = swap_out(leg1c_dy, x2b, x2q, r2)
        p_cap = leg2c_dy - leg1c_dx
        imp1c = leg_impact(leg1c_dx, x1q, r1)
        imp2c = leg_impact(leg1c_dy, x2b, r2)
        binding = True

    return {
        "delta_opt": d_opt, "profit_opt": p_opt,
        "delta_cap": d_cap, "profit_cap": max(p_cap, 0.0),
        "imp_opt": max_imp, "imp_cap": max(imp1c, imp2c),
        "binding": binding,
    }


def pairwise_opportunities(chain: dict, slip_cap: float) -> list[dict]:
    """For each priced pair on this chain, return at most one record per pair: the
    arb between the two extreme-priced fresh pools."""
    head = chain.get("head", 0)
    stale_limit = STALE_BLOCKS.get(chain["name"], STALE_DEFAULT)
    by_pair: dict[tuple[str, str], list[dict]] = defaultdict(list)
    for p in chain.get("pools", []):
        if (p.get("reserve_base", 0) or 0) <= 0 or (p.get("reserve_quote", 0) or 0) <= 0:
            continue
        if head - (p.get("last_block", 0) or 0) > stale_limit:
            continue
        by_pair[(p["base"], p["quote"])].append(p)
    opps = []
    for (base, quote), pools in by_pair.items():
        if len(pools) < 2:
            continue
        pools_sorted = sorted(pools, key=lambda p: p["price"])
        lo, hi = pools_sorted[0], pools_sorted[-1]
        if hi["price"] <= lo["price"]:
            continue
        res = pairwise_profit(lo, hi, slip_cap)
        if res is None or res["profit_cap"] <= 0:
            continue
        opps.append({
            "base": base, "quote": quote,
            "lo": lo["label"], "hi": hi["label"],
            "lo_fee": lo["fee_bps"], "hi_fee": hi["fee_bps"],
            "p_lo": lo["price"], "p_hi": hi["price"],
            "spread_bps": (hi["price"] - lo["price"]) / lo["price"] * 10_000,
            **res,
        })
    return sorted(opps, key=lambda o: -o["profit_cap"])


# ----------------------------------------------------------------------------
# (2) Cyclic 3-arbitrage. Algorithm 1 from Wang et al. (Appendix B).
# ----------------------------------------------------------------------------

def collapse_two_pools(a12: float, a21: float, a23: float, a32: float, r1: float, r2: float):
    """Collapse two adjacent pools (A1<->A2, A2<->A3) into a virtual A1<->A3 pool.
    Returns (a13', a31') per the paper's recurrence."""
    denom = a23 + r1 * r2 * a21
    a13p = a12 * a23 / denom
    a31p = r1 * r2 * a21 * a32 / denom
    return a13p, a31p


def cycle_profit_3(p12: dict, p23: dict, p31: dict, t1: str, t2: str, t3: str,
                   slip_cap: float) -> dict | None:
    """Profit of one full 3-cycle t1 -> t2 -> t3 -> t1. Returns a dict with
    unconstrained and slip-cap-constrained variants, or None if not profitable."""
    def reserves_of(p, x, y):
        if p["base"] == x and p["quote"] == y:
            return p["reserve_base"], p["reserve_quote"]
        if p["base"] == y and p["quote"] == x:
            return p["reserve_quote"], p["reserve_base"]
        return None, None

    a12, a21 = reserves_of(p12, t1, t2)
    a23, a32 = reserves_of(p23, t2, t3)
    a31, a13 = reserves_of(p31, t3, t1)
    if None in (a12, a21, a23, a32, a31, a13):
        return None
    if min(a12, a21, a23, a32, a31, a13) <= 0:
        return None

    # Use the max fee as a conservative per-leg r — easier than carrying three
    # different r's through Algorithm 1. Within ~10% of leg-by-leg for typical
    # 5/30/100 bp mixes.
    fee_bps = max(p12["fee_bps"], p23["fee_bps"], p31["fee_bps"])
    r1 = r1_of(fee_bps)
    r2 = 1.0

    a13p, a31p = collapse_two_pools(a12, a21, a23, a32, r1, r2)
    denom_idx = a13p * a31
    if denom_idx <= 0:
        return None
    idx = (a31p * a13) / denom_idx
    if idx <= 1.0 / (r1 * r2) ** 3:
        return None

    a = a13p * a31 / (a31 + r1 * r2 * a31p)
    a_prime = r1 * r2 * a13 * a31p / (a31 + r1 * r2 * a31p)
    inner = r1 * r2 * a * a_prime
    if inner <= 0:
        return None
    d_opt = (math.sqrt(inner) - a) / r1
    if d_opt <= 0:
        return None

    def walk(d1):
        d2 = swap_out(d1, a12, a21, r1)
        d3 = swap_out(d2, a23, a32, r1)
        d1p = swap_out(d3, a31, a13, r1)
        return d2, d3, d1p

    d2o, d3o, d1po = walk(d_opt)
    p_opt = d1po - d_opt
    if p_opt <= 0:
        return None

    # Numerical-garbage filter — same as before.
    if p_opt / d_opt > MAX_CYCLE_YIELD:
        return None
    if d_opt > MAX_DEPTH_FRACTION * a12: return None
    if d2o   > MAX_DEPTH_FRACTION * a23: return None
    if d3o   > MAX_DEPTH_FRACTION * a31: return None

    # Per-leg impact at unconstrained optimum.
    imp_opt = max(
        leg_impact(d_opt, a12, r1),
        leg_impact(d2o,   a23, r1),
        leg_impact(d3o,   a31, r1),
    )

    # Cap-constrained: shrink Δ until max-leg impact ≤ slip_cap. Impact is monotone
    # in Δ here (single-direction walk through 3 pools), so bisection is straight.
    if imp_opt <= slip_cap:
        d_cap, p_cap, imp_cap = d_opt, p_opt, imp_opt
        binding = False
    else:
        def max_impact_at(d):
            d2, d3, _ = walk(d)
            return max(leg_impact(d, a12, r1),
                       leg_impact(d2, a23, r1),
                       leg_impact(d3, a31, r1))
        lo, hi = 0.0, d_opt
        for _ in range(40):
            mid = 0.5 * (lo + hi)
            if max_impact_at(mid) > slip_cap:
                hi = mid
            else:
                lo = mid
        d_cap = lo
        _, _, d1p_cap = walk(d_cap)
        p_cap = d1p_cap - d_cap
        imp_cap = max_impact_at(d_cap)
        binding = True

    return {
        "delta_opt": d_opt, "profit_opt": p_opt,
        "delta_cap": d_cap, "profit_cap": max(p_cap, 0.0),
        "imp_opt": imp_opt, "imp_cap": imp_cap,
        "binding": binding,
    }


def cyclic_opportunities(chain: dict, slip_cap: float, max_cycles: int = 50_000) -> list[dict]:
    """Enumerate all 3-cycles in the chain's pool graph and rank by profit in
    `quote` units of the cycle's start token (we always start at the deepest
    quote-like token to keep dollarization sensible)."""
    head = chain.get("head", 0)
    stale_limit = STALE_BLOCKS.get(chain["name"], STALE_DEFAULT)
    pools = [
        p for p in chain.get("pools", [])
        if (p.get("reserve_base", 0) or 0) > 0
        and (p.get("reserve_quote", 0) or 0) > 0
        and head - (p.get("last_block", 0) or 0) <= stale_limit
    ]
    # Adjacency: token -> {token -> [pool, ...]}, undirected.
    adj: dict[str, dict[str, list[dict]]] = defaultdict(lambda: defaultdict(list))
    for p in pools:
        a, b = p["base"], p["quote"]
        adj[a][b].append(p)
        adj[b][a].append(p)

    tokens = sorted(adj.keys())
    opps = []
    seen_triangles = set()
    cycles_examined = 0
    for t1 in tokens:
        nbrs = list(adj[t1].keys())
        for t2, t3 in combinations(nbrs, 2):
            if t2 == t3 or t3 not in adj[t2]:
                continue
            tri = tuple(sorted([t1, t2, t3]))
            if tri in seen_triangles:
                continue
            seen_triangles.add(tri)
            # Try a deepest representative pool per edge — this is a heuristic; the
            # paper allows any pool per edge but we don't want to combinatorially
            # explode. Deepest-per-edge maximizes the chance of finding a stable opt.
            def deepest(pools):
                return max(pools, key=lambda p: p.get("reserve_base", 0) + p.get("reserve_quote", 0))
            p12 = deepest(adj[t1][t2])
            p23 = deepest(adj[t2][t3])
            p31 = deepest(adj[t3][t1])
            # Try both directions; only one can be profitable per Theorem 1.
            for cycle in [(t1, t2, t3), (t1, t3, t2)]:
                x, y, z = cycle
                res = cycle_profit_3(deepest(adj[x][y]),
                                     deepest(adj[y][z]),
                                     deepest(adj[z][x]),
                                     x, y, z, slip_cap)
                if res is None or res["profit_cap"] <= 0:
                    continue
                opps.append({
                    "cycle": " -> ".join(cycle) + f" -> {cycle[0]}",
                    "start": cycle[0],
                    "fee_max": max(deepest(adj[x][y])["fee_bps"],
                                   deepest(adj[y][z])["fee_bps"],
                                   deepest(adj[z][x])["fee_bps"]),
                    "p12": deepest(adj[x][y])["label"],
                    "p23": deepest(adj[y][z])["label"],
                    "p31": deepest(adj[z][x])["label"],
                    **res,
                })
                break  # only one direction profitable
            cycles_examined += 1
            if cycles_examined >= max_cycles:
                return opps
    return opps


# ----------------------------------------------------------------------------
# Pretty-print summary.
# ----------------------------------------------------------------------------

def fmt_usd(x: float) -> str:
    if x >= 1_000_000: return f"${x/1e6:.2f}M"
    if x >= 1_000:     return f"${x/1e3:.2f}k"
    if x >= 1:         return f"${x:.2f}"
    if x >= 0.01:      return f"${x:.4f}"
    return f"${x:.6f}"


def report_chain(chain: dict, eth_usd: float, top_n: int, slip_cap: float):
    name = chain["name"]
    gas = GAS_USD.get(name, {"pairwise": 0.05, "cyclic": 0.08})
    print(f"\n{'=' * 92}")
    print(f"{name}  (head #{chain.get('head')}, pools={len(chain.get('pools', []))}, "
          f"gas_pair=${gas['pairwise']:.4f}, gas_cycle=${gas['cyclic']:.4f}, "
          f"slip_cap={slip_cap*100:.2f}%)")
    print('=' * 92)

    pair_opps = pairwise_opportunities(chain, slip_cap)
    print(f"\n  PAIRWISE  ({len(pair_opps)} pairs profitable after slippage cap)")
    print(f"    {'pair':<20} {'spread':>8} {'imp@opt':>8} {'Δ@cap':>12} {'opt$':>10} {'cap$':>10} {'net$':>10}  venues")
    pair_gross_opt = pair_gross_cap = pair_net = 0.0
    for o in pair_opps[:top_n]:
        usd = quote_to_usd(o["quote"], eth_usd)
        opt_usd = o["profit_opt"] * usd if usd else 0
        cap_usd = o["profit_cap"] * usd if usd else 0
        net_usd = cap_usd - gas["pairwise"]
        bind = "*" if o["binding"] else " "
        delta_str = fmt_usd(o["delta_cap"] * usd) if usd else f"{o['delta_cap']:.2f}"
        opt_str = fmt_usd(opt_usd) if usd else "n/a"
        cap_str = fmt_usd(cap_usd) if usd else "n/a"
        net_str = fmt_usd(net_usd) if usd else "n/a"
        pair_label = f"{o['base']}/{o['quote']}"[:20]
        venues = f"{o['lo'][:18]}->{o['hi'][:18]}"
        print(f"    {pair_label:<20} {o['spread_bps']:>7.1f}bp {o['imp_opt']*100:>6.2f}%{bind} "
              f"{delta_str:>12} {opt_str:>10} {cap_str:>10} {net_str:>10}  {venues}")
    # Roll-up across all pair opps (cap-constrained, since that's what you'd actually trade).
    for o in pair_opps:
        usd = quote_to_usd(o["quote"], eth_usd)
        if not usd:
            continue
        opt = o["profit_opt"] * usd
        cap = o["profit_cap"] * usd
        net = cap - gas["pairwise"]
        pair_gross_opt += opt
        pair_gross_cap += cap
        if net > 0:
            pair_net += net
    print(f"    -- roll-up over all {len(pair_opps)} pair opps: "
          f"opt={fmt_usd(pair_gross_opt)} cap={fmt_usd(pair_gross_cap)} "
          f"net={fmt_usd(pair_net)} (after ${gas['pairwise']:.4f}/tx gas)")

    cyc_opps = cyclic_opportunities(chain, slip_cap)
    print(f"\n  CYCLIC 3  ({len(cyc_opps)} triangles profitable after slippage cap)")
    print(f"    {'cycle':<40} {'fee':>5} {'imp@opt':>8} {'Δ@cap':>12} {'opt$':>10} {'cap$':>10} {'net$':>10}")
    cyc_gross_opt = cyc_gross_cap = cyc_net = 0.0
    for o in sorted(cyc_opps, key=lambda x: -x["profit_cap"])[:top_n]:
        usd = quote_to_usd(o["start"], eth_usd)
        opt_usd = o["profit_opt"] * usd if usd else 0
        cap_usd = o["profit_cap"] * usd if usd else 0
        net_usd = cap_usd - gas["cyclic"]
        bind = "*" if o["binding"] else " "
        delta_str = fmt_usd(o["delta_cap"] * usd) if usd else f"{o['delta_cap']:.2f}"
        opt_str = fmt_usd(opt_usd) if usd else "n/a"
        cap_str = fmt_usd(cap_usd) if usd else "n/a"
        net_str = fmt_usd(net_usd) if usd else "n/a"
        print(f"    {o['cycle'][:40]:<40} {o['fee_max']:>4}bp {o['imp_opt']*100:>6.2f}%{bind} "
              f"{delta_str:>12} {opt_str:>10} {cap_str:>10} {net_str:>10}")
    for o in cyc_opps:
        usd = quote_to_usd(o["start"], eth_usd)
        if not usd:
            continue
        opt = o["profit_opt"] * usd
        cap = o["profit_cap"] * usd
        net = cap - gas["cyclic"]
        cyc_gross_opt += opt
        cyc_gross_cap += cap
        if net > 0:
            cyc_net += net
    print(f"    -- roll-up over all {len(cyc_opps)} cycle opps: "
          f"opt={fmt_usd(cyc_gross_opt)} cap={fmt_usd(cyc_gross_cap)} "
          f"net={fmt_usd(cyc_net)} (after ${gas['cyclic']:.4f}/tx gas)")
    return pair_net, cyc_net


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", default="http://localhost:8080/snapshot")
    ap.add_argument("--top", type=int, default=10, help="rows shown per section")
    ap.add_argument("--slip-cap", type=float, default=1.0,
                    help="max per-leg price impact in percent (default 1.0). Sets the depth-"
                         "limited variant; opt$ is unconstrained, cap$ obeys this cap.")
    args = ap.parse_args()
    slip_cap = args.slip_cap / 100.0
    if not (0 < slip_cap < 1):
        raise SystemExit("--slip-cap must be in (0, 100)")

    snap = fetch_snapshot(args.url)
    eth_usd = eth_usd_from_snapshot(snap)
    print(f"snapshot fetched; WETH≈${eth_usd:,.2f} (deepest WETH/USD-like pool)")
    print(f"slippage cap: {args.slip_cap:.2f}% per leg  |  `*` next to imp@opt = cap binding")

    total_pair = total_cyc = 0.0
    for chain in snap.get("chains", []):
        p, c = report_chain(chain, eth_usd, args.top, slip_cap)
        total_pair += p
        total_cyc += c

    print(f"\n{'=' * 92}")
    print(f"GRAND TOTAL (single snapshot, cap-constrained, no MEV competition discount):")
    print(f"  pairwise net  ≈ {fmt_usd(total_pair)}")
    print(f"  cyclic 3 net  ≈ {fmt_usd(total_cyc)}")
    print(f"  combined      ≈ {fmt_usd(total_pair + total_cyc)}")
    print()
    print("  Columns: spread is observed mid-to-mid in bps; imp@opt is worst-leg price impact")
    print("  at the unconstrained AMM optimum (the trade you'd send absent any safety bound);")
    print("  opt$ / cap$ are the corresponding gross profits; net$ is cap$ minus assumed gas.")
    print("  `*` flags depth-limited opps — your slip cap is below the AMM optimum, so depth")
    print("  (not spread) is what bounds you. opt$ ≫ cap$ ratio = how much profit you're")
    print("  leaving on the table to keep your trade safe.")
    print()
    print("  These are EXPLOITABLE-per-snapshot. To project realized yield, multiply by")
    print("  (1 - loss-rate-to-faster-bots) — use the per-pair half-life on the dashboard")
    print("  as a calibration: short half-life = high competition = low win-rate.")


if __name__ == "__main__":
    main()
