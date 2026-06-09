//! Cyclic-arbitrage detector: finds negative-weight cycles in the token exchange graph.
//!
//! Algorithm: DFS from every token node, exploring all simple paths up to `MAX_HOPS` edges.
//! When a path returns to its starting token, compute the cycle's total weight. A negative
//! total (`sum(neg_log_weight) < 0`) means the product of effective rates > 1 — profitable.
//!
//! Edge weights: `-ln((1 - fee) * rate)` as in Zhang et al. 2024.
//! Works identically for in-chain cycles and cross-chain ones (graphs merged with bridge
//! edges by `window::merge_graphs`); a cycle with ≥ 1 `bridge` leg is cross-chain.
//!
//! All nodes/edges are converted to dense integer indices up-front so the hot DFS loop touches
//! only `u32` comparisons and a visited bitmap — no hashing, no address comparisons.

use std::collections::HashMap;

use serde::Serialize;

use crate::eth::window::{GraphEdge, NodeKey, TokenGraph};

/// Maximum number of hops to search. Wang 2022: >85% of profitable cycles are length 3;
/// 4 covers the canonical cross-chain shape (swap → bridge → swap → bridge) and keeps the
/// search tight — 5+ hops on the merged graph mostly surfaces compounded noise.
pub const MAX_HOPS: usize = 4;

/// One leg (pool swap or bridge transfer) inside a detected cycle.
#[derive(Clone, Serialize)]
pub struct CycleLeg {
    pub from_sym:    String,
    pub to_sym:      String,
    /// Pool address hex for DEX legs, `"bridge"` for bridge legs.
    pub pool_addr:   String,
    pub chain:       &'static str,
    /// "v2" | "v3" | "bridge"
    pub pool_kind:   &'static str,
    pub fee_bps:     u16,
    /// Effective rate this leg delivers after fee (units of `to` per unit of `from`).
    pub rate:        f64,
    /// Approximate liquidity depth available on the `from` side of this leg.
    pub depth_from:  f64,
}

/// A detected negative-weight cycle in the exchange graph.
#[derive(Serialize)]
pub struct Cycle {
    /// Gross profit in basis points: (product_of_rates - 1) × 10 000.
    /// Does not include gas costs; executor must apply a gas floor before acting.
    pub gross_profit_bps: f64,
    /// Bottleneck depth: min `depth_from` across legs, approximates max tradeable size.
    pub min_depth:        f64,
    /// Number of legs in this cycle.
    pub hops:             usize,
    /// True if any leg is a synthetic bridge edge (cycle spans more than one chain).
    pub cross_chain:      bool,
    pub legs:             Vec<CycleLeg>,
    /// Human-readable path rotated to a canonical start, e.g. "WETH@Base → USDC@Base → WETH@Base".
    pub path_str:         String,
    /// Timestamp of the most stale price leg in this cycle (ms since epoch).
    pub stalest_leg_ms:   u64,
}

/// Run the cycle finder on `graph` and return all profitable cycles sorted by `gross_profit_bps`
/// descending. Pass `max_hops = 0` to use the default `MAX_HOPS`.
pub fn find_cycles(graph: &TokenGraph, max_hops: usize) -> Vec<Cycle> {
    let max_hops = if max_hops == 0 { MAX_HOPS } else { max_hops };

    if graph.nodes.is_empty() || graph.edges.len() < 2 {
        return vec![];
    }

    // Dense index space. Node order is sorted by NodeKey so indices are deterministic and the
    // canonical rotation (min node index) is stable across runs.
    let mut keys: Vec<NodeKey> = graph.nodes.keys().copied().collect();
    keys.sort();
    let index_of: HashMap<NodeKey, u32> =
        keys.iter().enumerate().map(|(i, k)| (*k, i as u32)).collect();
    let n = keys.len();

    let mut adj: Vec<Vec<DenseEdge>> = (0..n).map(|_| Vec::new()).collect();
    for (ei, e) in graph.edges.iter().enumerate() {
        if !e.neg_log_weight.is_finite() || e.effective_rate <= 0.0 {
            continue;
        }
        let (Some(&f), Some(&t)) = (index_of.get(&e.from), index_of.get(&e.to)) else { continue };
        adj[f as usize].push(DenseEdge { to: t, weight: e.neg_log_weight, orig: ei });
    }

    let mut results: Vec<Cycle> = Vec::new();

    let mut on_path = vec![false; n];
    let mut edge_stack: Vec<usize> = Vec::with_capacity(max_hops);

    // Canonical-start enumeration: every directed simple cycle has a unique minimum node index,
    // and we only explore neighbors with index > start. Each cycle (including distinct
    // parallel-pool variants over the same tokens) is therefore visited exactly once — no
    // post-hoc dedup needed.
    for start in 0..n as u32 {
        on_path[start as usize] = true;
        dfs(
            &adj, start, start, 0.0, max_hops,
            &mut on_path, &mut edge_stack,
            &mut results, &graph.edges,
        );
        on_path[start as usize] = false;
    }

    results.sort_by(|a, b| {
        b.gross_profit_bps.partial_cmp(&a.gross_profit_bps).unwrap_or(std::cmp::Ordering::Equal)
    });
    results
}

// ── DFS with backtracking ──────────────────────────────────────────────────────────────────────

struct DenseEdge {
    to:     u32,
    weight: f64,
    /// Index into the original `TokenGraph::edges` vec.
    orig:   usize,
}

#[allow(clippy::too_many_arguments)]
fn dfs(
    adj:        &[Vec<DenseEdge>],
    start:      u32,
    cur:        u32,
    weight:     f64,
    max_hops:   usize,
    on_path:    &mut [bool],
    edge_stack: &mut Vec<usize>,
    results:    &mut Vec<Cycle>,
    edges:      &[GraphEdge],
) {
    for de in &adj[cur as usize] {
        let next = de.to;
        if next == start {
            // Closing edge. Need >= 2 legs total and a negative weight sum.
            if !edge_stack.is_empty() && weight + de.weight < -1e-10 {
                edge_stack.push(de.orig);
                if let Some(c) = build_cycle(edges, edge_stack) {
                    results.push(c);
                }
                edge_stack.pop();
            }
            continue;
        }
        // Canonical-start pruning: only visit nodes with index > start; skip nodes on the path.
        if next < start || on_path[next as usize] || edge_stack.len() + 1 >= max_hops {
            continue;
        }
        on_path[next as usize] = true;
        edge_stack.push(de.orig);
        dfs(
            adj, start, next, weight + de.weight, max_hops,
            on_path, edge_stack, results, edges,
        );
        edge_stack.pop();
        on_path[next as usize] = false;
    }
}

// ── helpers ───────────────────────────────────────────────────────────────────────────────────

fn build_cycle(edges: &[GraphEdge], edge_path: &[usize]) -> Option<Cycle> {
    let mut legs: Vec<CycleLeg> = Vec::with_capacity(edge_path.len());
    let mut stalest = 0u64;
    let mut cross_chain = false;

    for &ei in edge_path {
        let e = &edges[ei];
        stalest = stalest.max(e.ts_ms);
        if e.pool_kind == "bridge" {
            cross_chain = true;
        }
        legs.push(CycleLeg {
            from_sym:   e.from_sym.clone(),
            to_sym:     e.to_sym.clone(),
            pool_addr:  e.pool_addr_hex.clone(),
            chain:      e.chain,
            pool_kind:  e.pool_kind,
            fee_bps:    e.fee_bps,
            rate:       e.effective_rate,
            depth_from: e.depth_from,
        });
    }

    // Cross-check profitability from the product of rates (guards against float noise).
    let product: f64 = legs.iter().map(|l| l.rate).product();
    if product <= 1.0 + 1e-10 {
        return None;
    }

    let gross_profit_bps = (product - 1.0) * 10_000.0;
    let min_depth = legs.iter().map(|l| l.depth_from).fold(f64::INFINITY, f64::min);

    let path_str = {
        let first = &legs[0];
        let mut p = format!("{}@{}", first.from_sym, first.chain);
        for l in &legs {
            p.push_str(" → ");
            // Bridge legs land on the destination chain; that chain is on the *next* leg, so
            // label the hop with the destination token's chain via the edge's `to` side.
            p.push_str(&l.to_sym);
            if l.pool_kind == "bridge" {
                p.push_str("(bridged)");
            } else {
                p.push('@');
                p.push_str(l.chain);
            }
        }
        p
    };

    Some(Cycle {
        gross_profit_bps,
        min_depth: if min_depth.is_finite() { min_depth } else { 0.0 },
        hops: legs.len(),
        cross_chain,
        legs,
        path_str,
        stalest_leg_ms: stalest,
    })
}

// ── tests ──────────────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eth::ledger::now_ms;
    use crate::eth::window::{addr_hex, merge_graphs, GraphEdge, NodeKey, TokenGraph, TokenNode,
                             WINDOW_MS_DEFAULT};
    use std::collections::HashMap;

    fn tok(n: u8) -> [u8; 20] {
        let mut a = [0u8; 20]; a[19] = n; a
    }

    fn pool(n: u8) -> [u8; 20] {
        let mut a = [0u8; 20]; a[0] = 0xAA; a[19] = n; a
    }

    fn key(n: u8) -> NodeKey {
        NodeKey { chain: "test", addr: tok(n) }
    }

    fn make_edge(from: u8, to: u8, pool_n: u8, rate: f64, fee_bps: u16, ts: u64) -> GraphEdge {
        let eff = (1.0 - fee_bps as f64 / 10_000.0) * rate;
        GraphEdge {
            from:           key(from),
            to:             key(to),
            from_sym:       format!("T{from}"),
            to_sym:         format!("T{to}"),
            pool_addr_hex:  addr_hex(&pool(pool_n)),
            chain:          "test",
            pool_kind:      "v2",
            fee_bps,
            effective_rate: eff,
            neg_log_weight: -eff.ln(),
            depth_from:     10_000.0,
            depth_to:       10_000.0 * rate,
            ts_ms:          ts,
        }
    }

    fn build_graph(edges: Vec<GraphEdge>) -> TokenGraph {
        let now = now_ms();
        let mut nodes = HashMap::new();
        for e in &edges {
            nodes.entry(e.from).or_insert_with(|| TokenNode {
                addr: addr_hex(&e.from.addr), symbol: e.from_sym.clone(), chain: e.from.chain,
            });
            nodes.entry(e.to).or_insert_with(|| TokenNode {
                addr: addr_hex(&e.to.addr), symbol: e.to_sym.clone(), chain: e.to.chain,
            });
        }
        TokenGraph { generated_at_ms: now, window_ms: WINDOW_MS_DEFAULT, live_pools: edges.len() / 2, nodes, edges }
    }

    #[test]
    fn empty_graph_no_cycles() {
        let g = build_graph(vec![]);
        assert!(find_cycles(&g, 0).is_empty());
    }

    #[test]
    fn fair_triangle_no_cycle() {
        let ts = now_ms();
        // Rates exactly cancel: product = 1.0, no profit anywhere.
        let edges = vec![
            make_edge(1, 2, 1, 2.0, 0, ts),
            make_edge(2, 1, 1, 0.5, 0, ts),
            make_edge(2, 3, 2, 0.5, 0, ts),
            make_edge(3, 2, 2, 2.0, 0, ts),
            make_edge(3, 1, 3, 1.0, 0, ts),
            make_edge(1, 3, 3, 1.0, 0, ts),
        ];
        let g = build_graph(edges);
        assert!(find_cycles(&g, 0).is_empty());
    }

    #[test]
    fn profitable_triangle() {
        let ts = now_ms();
        // 2.0 * 2.0 * 0.3 = 1.2 → +2000 bps
        let edges = vec![
            make_edge(1, 2, 1, 2.0, 0, ts),
            make_edge(2, 1, 1, 0.5, 0, ts),
            make_edge(2, 3, 2, 2.0, 0, ts),
            make_edge(3, 2, 2, 0.5, 0, ts),
            make_edge(3, 1, 3, 0.3, 0, ts),
            make_edge(1, 3, 3, 3.333, 0, ts),
        ];
        let g = build_graph(edges);
        let cycles = find_cycles(&g, 3);
        assert!(!cycles.is_empty(), "expected at least one profitable cycle");
        let best = &cycles[0];
        assert!(best.gross_profit_bps > 1900.0 && best.gross_profit_bps < 2100.0,
            "expected ~2000 bps, got {}", best.gross_profit_bps);
        assert_eq!(best.hops, 3);
        assert!(!best.cross_chain);
    }

    #[test]
    fn dedup_canonical() {
        let ts = now_ms();
        let edges = vec![
            make_edge(1, 2, 1, 2.0, 0, ts),
            make_edge(2, 1, 1, 0.5, 0, ts),
            make_edge(2, 3, 2, 2.0, 0, ts),
            make_edge(3, 2, 2, 0.5, 0, ts),
            make_edge(3, 1, 3, 0.3, 0, ts),
            make_edge(1, 3, 3, 3.333, 0, ts),
        ];
        let g = build_graph(edges);
        let cycles = find_cycles(&g, 3);
        assert_eq!(cycles.len(), 1, "expected exactly 1 deduplicated cycle, got {}", cycles.len());
    }

    // ── cross-chain ───────────────────────────────────────────────────────────────────────────

    /// Build two one-pool chains with a WETH/USDC price discrepancy, merge with the given
    /// bridge fee, and return detected cycles.
    fn cross_chain_setup(price_a: f64, price_b: f64, bridge_fee_bps: u16) -> Vec<Cycle> {
        let ts = now_ms();
        let mk = |chain: &'static str, base: u8, quote: u8, pool_n: u8, price: f64| -> TokenGraph {
            let k = |n: u8| NodeKey { chain, addr: tok(n) };
            let eff_f = price; // zero pool fee keeps the math readable
            let edges = vec![
                GraphEdge {
                    from: k(base), to: k(quote),
                    from_sym: "WETH".into(), to_sym: "USDC".into(),
                    pool_addr_hex: addr_hex(&pool(pool_n)), chain,
                    pool_kind: "v2", fee_bps: 0,
                    effective_rate: eff_f, neg_log_weight: -eff_f.ln(),
                    depth_from: 100.0, depth_to: 100.0 * price, ts_ms: ts,
                },
                GraphEdge {
                    from: k(quote), to: k(base),
                    from_sym: "USDC".into(), to_sym: "WETH".into(),
                    pool_addr_hex: addr_hex(&pool(pool_n)), chain,
                    pool_kind: "v2", fee_bps: 0,
                    effective_rate: 1.0 / price, neg_log_weight: (price).ln(),
                    depth_from: 100.0 * price, depth_to: 100.0, ts_ms: ts,
                },
            ];
            let mut nodes = HashMap::new();
            nodes.insert(k(base), TokenNode { addr: addr_hex(&tok(base)), symbol: "WETH".into(), chain });
            nodes.insert(k(quote), TokenNode { addr: addr_hex(&tok(quote)), symbol: "USDC".into(), chain });
            TokenGraph { generated_at_ms: ts, window_ms: WINDOW_MS_DEFAULT, live_pools: 1, nodes, edges }
        };

        let merged = merge_graphs(
            vec![mk("chainA", 1, 2, 1, price_a), mk("chainB", 3, 4, 2, price_b)],
            bridge_fee_bps,
        );
        find_cycles(&merged, 0)
    }

    #[test]
    fn cross_chain_cycle_found_when_spread_beats_bridge() {
        // 1% price gap, 5 bps bridge each way (10 bps round trip) → ~90 bps net cycle.
        let cycles = cross_chain_setup(3000.0, 3030.0, 5);
        assert!(!cycles.is_empty(), "expected a cross-chain cycle");
        let best = &cycles[0];
        assert!(best.cross_chain, "cycle should be flagged cross-chain");
        assert!(best.gross_profit_bps > 70.0 && best.gross_profit_bps < 100.0,
            "expected ~90 bps, got {}", best.gross_profit_bps);
        assert!(best.legs.iter().any(|l| l.pool_kind == "bridge"));
    }

    #[test]
    fn cross_chain_cycle_absent_when_bridge_eats_spread() {
        // 0.1% price gap but 30 bps bridge each way (60 bps round trip) → nothing.
        let cycles = cross_chain_setup(3000.0, 3003.0, 30);
        assert!(cycles.is_empty(), "bridge fees should erase the spread, got {} cycles", cycles.len());
    }

    #[test]
    fn canonical_path_stable_across_runs() {
        let ts = now_ms();
        let edges = vec![
            make_edge(1, 2, 1, 2.0, 0, ts),
            make_edge(2, 1, 1, 0.5, 0, ts),
            make_edge(2, 3, 2, 2.0, 0, ts),
            make_edge(3, 2, 2, 0.5, 0, ts),
            make_edge(3, 1, 3, 0.3, 0, ts),
            make_edge(1, 3, 3, 3.333, 0, ts),
        ];
        let g = build_graph(edges);
        let a = find_cycles(&g, 3);
        let b = find_cycles(&g, 3);
        assert_eq!(a[0].path_str, b[0].path_str, "path strings must be deterministic");
    }
}
