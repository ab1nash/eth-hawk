//! Inventory-based cross-venue spread detection (two-leg arbitrage).
//!
//! A spread is a 2-cycle executed *simultaneously* on two venues with pre-positioned inventory:
//! sell X for Y on the expensive venue, buy X with Y on the cheap one. No bridge transit per
//! trade — but every trade skews inventory toward the cheap chain, and that skew is eventually
//! repatriated either by bridging (pay the fee) or by the spread reversing (free). We therefore
//! report both numbers per spread:
//!   - `gross_bps`: pure simultaneous-execution edge, pool fees only.
//!   - `net_bps`:   gross minus one inventory round-trip (2 × bridge fee) for cross-chain
//!                  spreads; equal to gross for same-chain spreads.
//! A spread with `net_bps > 0` is unconditionally profitable; one with only `gross_bps > 0`
//! pays out only under two-sided flow. Results are sorted by `net_bps` descending.
//!
//! Venue pairing rules mirror `window::merge_graphs`: cross-chain pairs are only formed for
//! whitelisted canonical symbols; within a chain, pools pair by exact token addresses.

use std::collections::HashMap;

use serde::Serialize;

use crate::eth::window::{is_bridgeable_symbol, NodeKey, TokenGraph};

/// One executable leg of a spread (a swap on one venue).
#[derive(Clone, Serialize)]
pub struct SpreadLeg {
    /// Token sold on this venue.
    pub sell_sym:   String,
    /// Token received on this venue.
    pub buy_sym:    String,
    pub chain:      &'static str,
    pub pool_addr:  String,
    pub pool_kind:  &'static str,
    pub fee_bps:    u16,
    /// Effective rate after pool fee (units of `buy_sym` per unit of `sell_sym`).
    pub rate:       f64,
    /// Liquidity depth on the sold side.
    pub depth_sell: f64,
    pub ts_ms:      u64,
}

/// A two-venue inventory arbitrage opportunity over one canonical asset pair.
#[derive(Serialize)]
pub struct Spread {
    /// Canonical pair label, e.g. "WETH/USDC".
    pub pair:        String,
    /// Pure simultaneous-execution profit (pool fees only), in basis points.
    pub gross_bps:   f64,
    /// Gross minus one inventory rebalance round-trip (2 × bridge fee) when legs span chains.
    pub net_bps:     f64,
    pub cross_chain: bool,
    /// Bottleneck depth across both sold sides.
    pub min_depth:   f64,
    /// Leg A: sell base on the venue where it is expensive.
    pub leg_sell:    SpreadLeg,
    /// Leg B: buy base back on the venue where it is cheap.
    pub leg_buy:     SpreadLeg,
    /// Timestamp of the staler leg (ms since epoch).
    pub stalest_ms:  u64,
}

/// Canonical identity used to decide that two edges trade "the same asset".
#[derive(Clone, PartialEq, Eq, Hash)]
enum AssetId {
    /// Whitelisted canonical symbol — same asset on any chain.
    Symbol(String),
    /// Anything else — only identical (chain, address) pairs match.
    Exact(NodeKey),
}

/// Scan a (merged) token graph for profitable two-venue spreads. Bridge edges are ignored;
/// `bridge_fee_bps` is only used to discount cross-chain spreads down to `net_bps`.
pub fn find_spreads(graph: &TokenGraph, bridge_fee_bps: u16) -> Vec<Spread> {
    // Group directed DEX edges by canonical (from_asset, to_asset).
    let mut groups: HashMap<(AssetId, AssetId), Vec<usize>> = HashMap::new();
    for (ei, e) in graph.edges.iter().enumerate() {
        if e.pool_kind == "bridge" || !e.effective_rate.is_finite() || e.effective_rate <= 0.0 {
            continue;
        }
        let from = asset_id(graph, e.from, &e.from_sym);
        let to = asset_id(graph, e.to, &e.to_sym);
        groups.entry((from, to)).or_default().push(ei);
    }

    let round_trip_factor = {
        let f = 1.0 - bridge_fee_bps as f64 / 10_000.0;
        f * f
    };

    let mut out: Vec<Spread> = Vec::new();
    for ((from, to), fwd_edges) in &groups {
        // Only process each unordered pair once.
        if !pair_ordered(from, to) {
            continue;
        }
        let Some(rev_edges) = groups.get(&(to.clone(), from.clone())) else { continue };

        for &ai in fwd_edges {
            let a = &graph.edges[ai];
            for &bi in rev_edges {
                let b = &graph.edges[bi];
                // Same pool's own forward+reverse is just its fee, never a spread.
                if a.pool_addr_hex == b.pool_addr_hex && a.chain == b.chain {
                    continue;
                }
                let product = a.effective_rate * b.effective_rate;
                if product <= 1.0 + 1e-12 {
                    continue;
                }
                let cross_chain = a.chain != b.chain;
                let gross_bps = (product - 1.0) * 10_000.0;
                let net_product = if cross_chain { product * round_trip_factor } else { product };
                let net_bps = (net_product - 1.0) * 10_000.0;

                out.push(Spread {
                    pair:        format!("{}/{}", a.from_sym, a.to_sym),
                    gross_bps,
                    net_bps,
                    cross_chain,
                    min_depth:   a.depth_from.min(b.depth_from),
                    leg_sell:    leg(a),
                    leg_buy:     leg(b),
                    stalest_ms:  a.ts_ms.max(b.ts_ms),
                });
            }
        }
    }

    out.sort_by(|x, y| y.net_bps.partial_cmp(&x.net_bps).unwrap_or(std::cmp::Ordering::Equal));
    out
}

fn leg(e: &crate::eth::window::GraphEdge) -> SpreadLeg {
    SpreadLeg {
        sell_sym:   e.from_sym.clone(),
        buy_sym:    e.to_sym.clone(),
        chain:      e.chain,
        pool_addr:  e.pool_addr_hex.clone(),
        pool_kind:  e.pool_kind,
        fee_bps:    e.fee_bps,
        rate:       e.effective_rate,
        depth_sell: e.depth_from,
        ts_ms:      e.ts_ms,
    }
}

fn asset_id(graph: &TokenGraph, key: NodeKey, sym: &str) -> AssetId {
    let _ = graph;
    if is_bridgeable_symbol(sym) {
        AssetId::Symbol(sym.to_string())
    } else {
        AssetId::Exact(key)
    }
}

/// Deterministic ordering over asset-id pairs so each unordered pair is visited once.
fn pair_ordered(a: &AssetId, b: &AssetId) -> bool {
    fn rank(x: &AssetId) -> (u8, String) {
        match x {
            AssetId::Symbol(s) => (0, s.clone()),
            AssetId::Exact(k) => (1, format!("{}{:02x?}", k.chain, k.addr)),
        }
    }
    rank(a) <= rank(b)
}

// ── tests ─────────────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eth::ledger::now_ms;
    use crate::eth::window::{addr_hex, GraphEdge, TokenNode, WINDOW_MS_DEFAULT};
    use std::collections::HashMap;

    fn tok(n: u8) -> [u8; 20] {
        let mut a = [0u8; 20]; a[19] = n; a
    }

    fn pool(n: u8) -> [u8; 20] {
        let mut a = [0u8; 20]; a[0] = 0xAA; a[19] = n; a
    }

    /// One pool = two directed edges, zero pool fee for readable math.
    fn pool_edges(
        chain: &'static str, base: u8, quote: u8, pool_n: u8, price: f64,
        base_sym: &str, quote_sym: &str,
    ) -> Vec<GraphEdge> {
        let ts = now_ms();
        let k = |n: u8| NodeKey { chain, addr: tok(n) };
        vec![
            GraphEdge {
                from: k(base), to: k(quote),
                from_sym: base_sym.into(), to_sym: quote_sym.into(),
                pool_addr_hex: addr_hex(&pool(pool_n)), chain,
                pool_kind: "v2", fee_bps: 0,
                effective_rate: price, neg_log_weight: -price.ln(),
                depth_from: 100.0, depth_to: 100.0 * price, ts_ms: ts,
            },
            GraphEdge {
                from: k(quote), to: k(base),
                from_sym: quote_sym.into(), to_sym: base_sym.into(),
                pool_addr_hex: addr_hex(&pool(pool_n)), chain,
                pool_kind: "v2", fee_bps: 0,
                effective_rate: 1.0 / price, neg_log_weight: price.ln(),
                depth_from: 100.0 * price, depth_to: 100.0, ts_ms: ts,
            },
        ]
    }

    fn graph_of(edge_sets: Vec<Vec<GraphEdge>>) -> TokenGraph {
        let edges: Vec<GraphEdge> = edge_sets.into_iter().flatten().collect();
        let mut nodes = HashMap::new();
        for e in &edges {
            nodes.entry(e.from).or_insert_with(|| TokenNode {
                addr: addr_hex(&e.from.addr), symbol: e.from_sym.clone(), chain: e.from.chain,
            });
            nodes.entry(e.to).or_insert_with(|| TokenNode {
                addr: addr_hex(&e.to.addr), symbol: e.to_sym.clone(), chain: e.to.chain,
            });
        }
        TokenGraph {
            generated_at_ms: now_ms(), window_ms: WINDOW_MS_DEFAULT,
            live_pools: 0, nodes, edges,
        }
    }

    #[test]
    fn same_chain_spread_found() {
        // Two WETH/USDC pools on one chain, 1% apart → ~100 bps gross, net == gross.
        let g = graph_of(vec![
            pool_edges("chainA", 1, 2, 1, 3000.0, "WETH", "USDC"),
            pool_edges("chainA", 1, 2, 2, 3030.0, "WETH", "USDC"),
        ]);
        let spreads = find_spreads(&g, 5);
        assert!(!spreads.is_empty());
        let s = &spreads[0];
        assert!(!s.cross_chain);
        assert!((s.gross_bps - 100.0).abs() < 5.0, "expected ~100 bps, got {}", s.gross_bps);
        assert_eq!(s.gross_bps, s.net_bps);
    }

    #[test]
    fn cross_chain_spread_nets_bridge_round_trip() {
        // Whitelisted pair on two chains, 1% apart, 5 bps bridge → net ≈ gross - 10 bps.
        let g = graph_of(vec![
            pool_edges("chainA", 1, 2, 1, 3000.0, "WETH", "USDC"),
            pool_edges("chainB", 3, 4, 2, 3030.0, "WETH", "USDC"),
        ]);
        let spreads = find_spreads(&g, 5);
        assert!(!spreads.is_empty());
        let s = &spreads[0];
        assert!(s.cross_chain);
        assert!((s.gross_bps - s.net_bps - 10.0).abs() < 0.5,
            "net should trail gross by ~10 bps, gross={} net={}", s.gross_bps, s.net_bps);
    }

    #[test]
    fn non_whitelisted_tokens_do_not_pair_across_chains() {
        // Same symbol "SCAM" on two chains must not be treated as one asset.
        let g = graph_of(vec![
            pool_edges("chainA", 1, 2, 1, 100.0, "SCAM", "USDC"),
            pool_edges("chainB", 3, 4, 2, 110.0, "SCAM", "USDC"),
        ]);
        let spreads = find_spreads(&g, 5);
        assert!(spreads.iter().all(|s| !s.pair.contains("SCAM") || !s.cross_chain),
            "SCAM tokens must not pair cross-chain");
    }

    #[test]
    fn same_pool_is_not_a_spread() {
        let g = graph_of(vec![pool_edges("chainA", 1, 2, 1, 3000.0, "WETH", "USDC")]);
        assert!(find_spreads(&g, 5).is_empty());
    }
}
