//! 45-minute rolling price window.
//!
//! Keeps the most recent `WindowSample` per pool address and builds the directed token exchange
//! graph used by the cycle detector. Pools whose last update is older than `window_ms` are
//! treated as stale and excluded from the graph.
//!
//! Each pool contributes two directed edges (forward + reverse), each weighted by
//! `-ln((1 - fee) * rate)`. A negative-weight cycle in this graph corresponds to a profitable
//! arbitrage sequence. Reference: Wang et al. 2022, Zhang et al. 2024.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio::sync::mpsc;

use crate::eth::ledger::now_ms;

pub const WINDOW_MS_DEFAULT: u64 = 45 * 60 * 1_000;

/// Price-impact budget used when converting pool reserves into tradeable depth in
/// `PoolState::apply()`. 50 bps is a comfortable headroom for arb sizing — leaves most of
/// any 100 bps+ spread intact after slippage. See pool.rs for derivation.
pub const WINDOW_SLIPPAGE_BPS: u16 = 50;

// ── types emitted from PoolState::apply() ─────────────────────────────────────────────────────

/// One resolved price update, sent from `PoolState::apply()` to the window task.
/// Carries every field the graph builder needs.
#[derive(Clone)]
pub struct WindowSample {
    pub ts_ms:       u64,
    pub block:       u64,
    pub pool:        [u8; 20],
    pub chain:       &'static str,
    /// "v2" or "v3"
    pub pool_kind:   &'static str,
    pub base:        [u8; 20],
    pub quote:       [u8; 20],
    pub base_sym:    String,
    pub quote_sym:   String,
    pub fee_bps:     u16,
    /// quote-per-base spot price, decimal-correct, oriented by quote_rank.
    pub price:       f64,
    pub depth_base:  f64,
    pub depth_quote: f64,
}

// ── internal window state ──────────────────────────────────────────────────────────────────────

struct PoolEntry {
    chain:       &'static str,
    pool_kind:   &'static str,
    base:        [u8; 20],
    quote:       [u8; 20],
    base_sym:    String,
    quote_sym:   String,
    fee_bps:     u16,
    price:       f64,
    depth_base:  f64,
    depth_quote: f64,
    ts_ms:       u64,
    #[allow(dead_code)]
    block:       u64,
}

// ── graph types (shared with graph.rs) ────────────────────────────────────────────────────────

/// Graph node identity: a token *on a specific chain*. The same asset on two chains is two
/// nodes — connected only by synthetic bridge edges. This is what makes cross-chain cycles
/// representable, and extends naturally to CEX venues later (deposit/withdraw edges).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeKey {
    pub chain: &'static str,
    pub addr:  [u8; 20],
}

/// A token node in the exchange graph.
#[derive(Clone, Serialize)]
pub struct TokenNode {
    pub addr:   String,   // 0x-hex
    pub symbol: String,
    pub chain:  &'static str,
}

/// One directed exchange edge: a pool swap (two per pool) or a synthetic cross-chain bridge.
#[derive(Clone)]
pub struct GraphEdge {
    pub from:           NodeKey,
    pub to:             NodeKey,
    pub from_sym:       String,
    pub to_sym:         String,
    /// Pool address hex for DEX edges, `"bridge"` for synthetic bridge edges.
    pub pool_addr_hex:  String,
    pub chain:          &'static str,
    /// "v2" | "v3" | "bridge"
    pub pool_kind:      &'static str,
    pub fee_bps:        u16,
    /// Effective rate from→to after fee deduction: (1 - fee) * exchange_rate.
    pub effective_rate: f64,
    /// Bellman-Ford weight: `-ln(effective_rate)`. Negative cycle sum = profitable arb.
    pub neg_log_weight: f64,
    pub depth_from:     f64,
    pub depth_to:       f64,
    pub ts_ms:          u64,
}

/// The directed token exchange graph built from non-stale pool prices.
pub struct TokenGraph {
    pub generated_at_ms: u64,
    pub window_ms:       u64,
    pub live_pools:      usize,
    pub nodes:           HashMap<NodeKey, TokenNode>,
    pub edges:           Vec<GraphEdge>,
}

// ── PriceWindow ───────────────────────────────────────────────────────────────────────────────

pub struct PriceWindow {
    window_ms: u64,
    pools:     HashMap<[u8; 20], PoolEntry>,
}

impl PriceWindow {
    pub fn new(window_ms: u64) -> Self {
        Self { window_ms, pools: HashMap::new() }
    }

    /// Insert or overwrite the entry for this pool.
    pub fn upsert(&mut self, s: WindowSample) {
        self.pools.insert(
            s.pool,
            PoolEntry {
                chain:       s.chain,
                pool_kind:   s.pool_kind,
                base:        s.base,
                quote:       s.quote,
                base_sym:    s.base_sym,
                quote_sym:   s.quote_sym,
                fee_bps:     s.fee_bps,
                price:       s.price,
                depth_base:  s.depth_base,
                depth_quote: s.depth_quote,
                ts_ms:       s.ts_ms,
                block:       s.block,
            },
        );
    }

    /// Drop pools whose last update is older than `window_ms`.
    pub fn prune(&mut self) {
        let cutoff = now_ms().saturating_sub(self.window_ms);
        self.pools.retain(|_, e| e.ts_ms >= cutoff);
    }

    pub fn pool_count(&self) -> usize {
        self.pools.len()
    }

    pub fn live_count(&self) -> usize {
        let cutoff = now_ms().saturating_sub(self.window_ms);
        self.pools.values().filter(|e| e.ts_ms >= cutoff).count()
    }

    /// Build a directed token exchange graph from all non-stale pool entries.
    ///
    /// Each pool contributes exactly two edges: base→quote (forward) and quote→base (reverse).
    /// Edge weights follow Zhang et al. 2024: `w = -ln((1 - fee) * rate)`.
    /// Pools reporting zero/negative depth on either side are skipped — those are mis-resolved
    /// decimals or empty pools, and their garbage rates poison the cycle search.
    pub fn to_graph(&self) -> TokenGraph {
        let now = now_ms();
        let cutoff = now.saturating_sub(self.window_ms);

        let mut nodes: HashMap<NodeKey, TokenNode> = HashMap::new();
        let mut edges: Vec<GraphEdge> = Vec::new();
        let mut live_count = 0usize;

        for (pool_addr, e) in &self.pools {
            if e.ts_ms < cutoff || !e.price.is_finite() || e.price <= 0.0 {
                continue;
            }
            if e.depth_base <= 0.0 || e.depth_quote <= 0.0 {
                continue;
            }
            live_count += 1;

            let base_key = NodeKey { chain: e.chain, addr: e.base };
            let quote_key = NodeKey { chain: e.chain, addr: e.quote };

            nodes.entry(base_key).or_insert_with(|| TokenNode {
                addr:   addr_hex(&e.base),
                symbol: e.base_sym.clone(),
                chain:  e.chain,
            });
            nodes.entry(quote_key).or_insert_with(|| TokenNode {
                addr:   addr_hex(&e.quote),
                symbol: e.quote_sym.clone(),
                chain:  e.chain,
            });

            let fee_factor = 1.0 - e.fee_bps as f64 / 10_000.0;
            let hex = addr_hex(pool_addr);

            // Forward: base → quote  (price = quote per base)
            let fwd = fee_factor * e.price;
            edges.push(GraphEdge {
                from:           base_key,
                to:             quote_key,
                from_sym:       e.base_sym.clone(),
                to_sym:         e.quote_sym.clone(),
                pool_addr_hex:  hex.clone(),
                chain:          e.chain,
                pool_kind:      e.pool_kind,
                fee_bps:        e.fee_bps,
                effective_rate: fwd,
                neg_log_weight: -fwd.ln(),
                depth_from:     e.depth_base,
                depth_to:       e.depth_quote,
                ts_ms:          e.ts_ms,
            });

            // Reverse: quote → base  (rate = 1 / price)
            let rev = fee_factor / e.price;
            edges.push(GraphEdge {
                from:           quote_key,
                to:             base_key,
                from_sym:       e.quote_sym.clone(),
                to_sym:         e.base_sym.clone(),
                pool_addr_hex:  hex,
                chain:          e.chain,
                pool_kind:      e.pool_kind,
                fee_bps:        e.fee_bps,
                effective_rate: rev,
                neg_log_weight: -rev.ln(),
                depth_from:     e.depth_quote,
                depth_to:       e.depth_base,
                ts_ms:          e.ts_ms,
            });
        }

        TokenGraph { generated_at_ms: now, window_ms: self.window_ms, live_pools: live_count, nodes, edges }
    }
}

// ── cross-chain merge ─────────────────────────────────────────────────────────────────────────

/// Canonical assets we trust to be the *same asset* across chains when symbols match exactly.
/// Symbol matching outside this list is unsafe (scam tokens reuse blue-chip symbols).
const BRIDGEABLE_SYMBOLS: &[&str] = &["WETH", "USDC", "USDT", "DAI", "WBTC", "ARB", "OP"];

pub fn is_bridgeable_symbol(sym: &str) -> bool {
    BRIDGEABLE_SYMBOLS.contains(&sym)
}

/// Merge per-chain graphs into one cross-chain graph and synthesize bridge edges.
///
/// For each whitelisted symbol present on ≥ 2 chains, every chain-pair gets two directed
/// bridge edges with rate `1 - bridge_fee`. A negative cycle that includes a bridge edge is a
/// cross-chain arbitrage net of the assumed bridging cost. `bridge_fee_bps` should approximate
/// a fast-bridge fee (e.g. 5–10 bps); gas is the executor's problem, as with DEX legs.
pub fn merge_graphs(graphs: Vec<TokenGraph>, bridge_fee_bps: u16) -> TokenGraph {
    let now = now_ms();
    let mut nodes: HashMap<NodeKey, TokenNode> = HashMap::new();
    let mut edges: Vec<GraphEdge> = Vec::new();
    let mut live_pools = 0usize;
    let mut window_ms = 0u64;

    for g in graphs {
        live_pools += g.live_pools;
        window_ms = window_ms.max(g.window_ms);
        nodes.extend(g.nodes);
        edges.extend(g.edges);
    }

    // Group bridgeable nodes by symbol.
    let mut by_symbol: HashMap<&str, Vec<NodeKey>> = HashMap::new();
    for (key, node) in &nodes {
        if let Some(sym) = BRIDGEABLE_SYMBOLS.iter().find(|s| **s == node.symbol) {
            by_symbol.entry(sym).or_default().push(*key);
        }
    }

    let fee_factor = 1.0 - bridge_fee_bps as f64 / 10_000.0;
    let weight = -fee_factor.ln();
    for (sym, keys) in &by_symbol {
        for a in keys {
            for b in keys {
                if a.chain == b.chain {
                    continue;
                }
                edges.push(GraphEdge {
                    from:           *a,
                    to:             *b,
                    from_sym:       sym.to_string(),
                    to_sym:         sym.to_string(),
                    pool_addr_hex:  "bridge".into(),
                    chain:          a.chain,
                    pool_kind:      "bridge",
                    fee_bps:        bridge_fee_bps,
                    effective_rate: fee_factor,
                    neg_log_weight: weight,
                    depth_from:     f64::INFINITY, // bottleneck comes from swap legs
                    depth_to:       f64::INFINITY,
                    ts_ms:          now,
                });
            }
        }
    }

    TokenGraph { generated_at_ms: now, window_ms, live_pools, nodes, edges }
}

// ── background task ───────────────────────────────────────────────────────────────────────────

/// Spawn the window maintenance task.
///
/// Returns:
/// - The `UnboundedSender<WindowSample>` to install in `PoolState` via `install_window`.
/// - The `Arc<Mutex<PriceWindow>>` to pass into `WebShared` / the cycle finder.
pub fn spawn(window_ms: u64) -> (mpsc::UnboundedSender<WindowSample>, Arc<Mutex<PriceWindow>>) {
    let win = Arc::new(Mutex::new(PriceWindow::new(window_ms)));
    let (tx, mut rx) = mpsc::unbounded_channel::<WindowSample>();
    let w = win.clone();

    tokio::spawn(async move {
        let mut since_prune: u64 = 0;
        while let Some(sample) = rx.recv().await {
            w.lock().unwrap().upsert(sample);
            since_prune += 1;
            if since_prune >= 500 {
                w.lock().unwrap().prune();
                since_prune = 0;
            }
        }
    });

    (tx, win)
}

// ── helpers ───────────────────────────────────────────────────────────────────────────────────

pub fn addr_hex(addr: &[u8; 20]) -> String {
    let mut s = String::with_capacity(42);
    s.push_str("0x");
    for b in addr {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

// ── tests ─────────────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn make_token(n: u8) -> [u8; 20] {
        let mut a = [0u8; 20];
        a[19] = n;
        a
    }

    fn make_pool(n: u8) -> [u8; 20] {
        let mut a = [0u8; 20];
        a[0] = 0xAA;
        a[19] = n;
        a
    }

    fn sample(pool: u8, base: u8, quote: u8, price: f64, fee_bps: u16) -> WindowSample {
        WindowSample {
            ts_ms:       now_ms(),
            block:       1,
            pool:        make_pool(pool),
            chain:       "test",
            pool_kind:   "v2",
            base:        make_token(base),
            quote:       make_token(quote),
            base_sym:    format!("T{base}"),
            quote_sym:   format!("T{quote}"),
            fee_bps,
            price,
            depth_base:  1000.0,
            depth_quote: 1000.0 * price,
        }
    }

    #[test]
    fn empty_window_empty_graph() {
        let w = PriceWindow::new(WINDOW_MS_DEFAULT);
        let g = w.to_graph();
        assert_eq!(g.nodes.len(), 0);
        assert_eq!(g.edges.len(), 0);
    }

    #[test]
    fn single_pool_two_edges() {
        let mut w = PriceWindow::new(WINDOW_MS_DEFAULT);
        w.upsert(sample(1, 1, 2, 2000.0, 5));
        let g = w.to_graph();
        assert_eq!(g.nodes.len(), 2);
        assert_eq!(g.edges.len(), 2);
    }

    #[test]
    fn stale_pool_excluded() {
        let mut w = PriceWindow::new(1_000); // 1 second window
        let mut s = sample(1, 1, 2, 2000.0, 5);
        s.ts_ms = now_ms().saturating_sub(5_000); // 5 s old
        w.upsert(s);
        let g = w.to_graph();
        assert_eq!(g.live_pools, 0);
        assert_eq!(g.edges.len(), 0);
    }

    #[test]
    fn edge_weights_are_finite() {
        let mut w = PriceWindow::new(WINDOW_MS_DEFAULT);
        w.upsert(sample(1, 1, 2, 2000.0, 30));
        let g = w.to_graph();
        for e in &g.edges {
            assert!(e.neg_log_weight.is_finite(), "weight not finite for edge {}->{}", e.from_sym, e.to_sym);
        }
    }

    #[test]
    fn zero_depth_pool_excluded() {
        let mut w = PriceWindow::new(WINDOW_MS_DEFAULT);
        let mut s = sample(1, 1, 2, 3.12e8, 5);
        s.depth_base = 0.0; // mis-resolved pool: garbage rate, no liquidity
        w.upsert(s);
        let g = w.to_graph();
        assert_eq!(g.live_pools, 0);
        assert_eq!(g.edges.len(), 0);
    }

    #[test]
    fn merge_adds_bridge_edges() {
        // WETH exists on two chains -> 2 directed bridge edges; T-symbols are not whitelisted.
        let mut w = PriceWindow::new(WINDOW_MS_DEFAULT);
        let mut s = sample(1, 1, 2, 2000.0, 5);
        s.base_sym = "WETH".into();
        s.quote_sym = "USDC".into();
        w.upsert(s);
        let g1 = w.to_graph();

        let mut w2 = PriceWindow::new(WINDOW_MS_DEFAULT);
        let mut s2 = sample(2, 3, 4, 2010.0, 5);
        s2.chain = "test2";
        s2.base_sym = "WETH".into();
        s2.quote_sym = "USDC".into();
        w2.upsert(s2);
        let g2 = w2.to_graph();

        let merged = merge_graphs(vec![g1, g2], 5);
        assert_eq!(merged.nodes.len(), 4);
        let bridges = merged.edges.iter().filter(|e| e.pool_kind == "bridge").count();
        // WETH and USDC each on 2 chains -> 2 directed bridges each = 4 total.
        assert_eq!(bridges, 4);
    }
}
