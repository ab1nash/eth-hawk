//! In-memory liquidity tracker. Each `Sync` event for a tracked pool updates that pool's
//! reserves; we derive a decimal-correct spot price (quote per base) and the per-block delta.
//! When the same pair trades on two venues, the price spread between them is a direct
//! cross-venue arbitrage signal — no USD oracle needed, because a stablecoin is the quote.

use std::collections::HashMap;

use crate::eth::labels;

/// Resolves the per-pool and per-token metadata a `PoolState` needs to price an event. Mainnet
/// uses the static `labels` tables (`MainnetCatalog`); each additional chain supplies its own
/// catalog (see `eth::chains`). This is the single seam that makes the V2/V3 price math chain-
/// agnostic without duplicating it.
pub trait Catalog: Send + Sync {
    /// `(label, token0, token1, fee_bps)` for a tracked pair address, if known.
    fn pool_info(&self, address: &[u8; 20]) -> Option<(&'static str, [u8; 20], [u8; 20], u16)>;
    /// `(symbol, decimals)` for a token address, if known.
    fn token(&self, address: &[u8; 20]) -> Option<(&'static str, u8)>;
}

/// The default catalog: Ethereum mainnet, backed by the hand-curated `labels` tables.
pub struct MainnetCatalog;

impl Catalog for MainnetCatalog {
    fn pool_info(&self, address: &[u8; 20]) -> Option<(&'static str, [u8; 20], [u8; 20], u16)> {
        labels::pool_info(address)
    }
    fn token(&self, address: &[u8; 20]) -> Option<(&'static str, u8)> {
        labels::token(address)
    }
}

pub struct PoolView {
    pub label: String,
    pub base: String,
    pub quote: String,
    pub price: f64,
    pub delta: f64,
    pub fee_bps: u16,
    pub updates: u64,
    pub last_block: u64,
}

pub struct SpreadView {
    pub base: String,
    pub quote: String,
    pub abs_price: f64,
    pub bps: f64,
    pub venues: usize,
}

pub struct PoolSnapshot {
    pub blocks_followed: u64,
    pub head: u64,
    pub pools: Vec<PoolView>,
    pub spreads: Vec<SpreadView>,
    pub census: CensusSummary,
}

/// One discovered (not-necessarily-curated) pool, as seen purely from its log stream. We can't
/// know its tokens/decimals without an `eth_call`, so `raw_price` is the decimals-unaware
/// token1/token0 ratio — enough to fingerprint activity and rank pools before we choose which to
/// enrich.
pub struct CensusView {
    pub address: String,
    pub kind: &'static str,
    pub raw_price: f64,
    pub updates: u64,
    pub blocks_active: u64,
    pub last_block: u64,
}

/// Roll-up of every pool that has emitted a decodable AMM event: total cardinality, a V2/V3
/// split, total events, and the most active pools. This is the "scan everything" census; the
/// curated `pools`/`spreads` above are the enriched subset we can already price.
pub struct CensusSummary {
    pub pools: usize,
    pub v2: usize,
    pub v3: usize,
    pub events: u64,
    pub top: Vec<CensusView>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PoolKind {
    V2,
    V3,
}

impl PoolKind {
    fn as_str(self) -> &'static str {
        match self {
            PoolKind::V2 => "v2",
            PoolKind::V3 => "v3",
        }
    }
}

/// Lightweight per-pool record kept for *every* pool we decode, curated or not. Holds only what a
/// log carries (no tokens/decimals); promoting one to a priced `PoolLens` needs an `eth_call`.
struct Census {
    kind: PoolKind,
    raw_price: f64,
    first_block: u64,
    last_block: u64,
    updates: u64,
}

struct PoolLens {
    label: &'static str,
    base: &'static str,
    quote: &'static str,
    price: f64,
    prev_price: Option<f64>,
    fee_bps: u16,
    last_block: u64,
    updates: u64,
}

pub struct PoolState {
    pools: HashMap<[u8; 20], PoolLens>,
    /// Catalog-free inventory of every pool seen emitting a Sync/V3-Swap (includes the curated
    /// ones). Unbounded by design — we want the full census first and filter later; the snapshot
    /// reports its cardinality so growth is observable.
    discovered: HashMap<[u8; 20], Census>,
    blocks_followed: u64,
    head: u64,
    catalog: Box<dyn Catalog>,
}

impl Default for PoolState {
    fn default() -> Self {
        Self::with_catalog(Box::new(MainnetCatalog))
    }
}

impl PoolState {
    /// Build a tracker that resolves pool/token metadata through `catalog` (mainnet by default).
    pub fn with_catalog(catalog: Box<dyn Catalog>) -> Self {
        Self {
            pools: HashMap::new(),
            discovered: HashMap::new(),
            blocks_followed: 0,
            head: 0,
            catalog,
        }
    }

    /// Record any decoded pool in the catalog-free census. Called for every Sync/V3-Swap before
    /// the curated-pricing attempt, so the census reflects *all* on-chain AMM activity, not just
    /// the pairs we happen to label.
    fn observe(&mut self, pool: [u8; 20], kind: PoolKind, raw_price: f64, block: u64) {
        let entry = self.discovered.entry(pool).or_insert(Census {
            kind,
            raw_price,
            first_block: block,
            last_block: block,
            updates: 0,
        });
        entry.kind = kind;
        if raw_price.is_finite() && raw_price > 0.0 {
            entry.raw_price = raw_price;
        }
        entry.last_block = block;
        entry.updates += 1;
    }

    /// Note that we processed a block (even one with no Sync events for tracked pools).
    pub fn note_block(&mut self, number: u64) {
        self.blocks_followed += 1;
        self.head = number;
    }

    /// Apply a Uniswap-V2-style `Sync`: reserves -> spot price (token1 per token0, decimal-correct).
    pub fn update_v2(&mut self, pool: [u8; 20], reserve0: u128, reserve1: u128, block: u64) -> bool {
        let raw = if reserve0 != 0 { reserve1 as f64 / reserve0 as f64 } else { 0.0 };
        self.observe(pool, PoolKind::V2, raw, block);

        let Some((label, token0, token1, fee_bps)) = self.catalog.pool_info(&pool) else { return false };
        let Some((sym0, dec0)) = self.catalog.token(&token0) else { return false };
        let Some((sym1, dec1)) = self.catalog.token(&token1) else { return false };

        let r0 = normalize(reserve0, dec0);
        let r1 = normalize(reserve1, dec1);
        if r0 == 0.0 || r1 == 0.0 {
            return false;
        }
        self.apply(pool, label, sym0, sym1, fee_bps, r1 / r0, block)
    }

    /// Apply a Uniswap-V3 `Swap`: `sqrtPriceX96` -> spot price. The raw price (token1 per token0
    /// in smallest units) is `(sqrtPriceX96 / 2^96)^2`; scaling by `10^(dec0 - dec1)` converts it
    /// to a human, decimal-correct price comparable to the V2 spot above.
    pub fn update_v3(&mut self, pool: [u8; 20], sqrt_price_x96: f64, block: u64) -> bool {
        let ratio = sqrt_price_x96 / 2f64.powi(96);
        let price_raw = ratio * ratio;
        self.observe(pool, PoolKind::V3, price_raw, block);

        let Some((label, token0, token1, fee_bps)) = self.catalog.pool_info(&pool) else { return false };
        let Some((sym0, dec0)) = self.catalog.token(&token0) else { return false };
        let Some((sym1, dec1)) = self.catalog.token(&token1) else { return false };

        let p = price_raw * 10f64.powi(dec0 as i32 - dec1 as i32);
        if !p.is_finite() || p <= 0.0 {
            return false;
        }
        self.apply(pool, label, sym0, sym1, fee_bps, p, block)
    }

    /// Common path: given a price as token1-per-token0, orient it so the quote is the
    /// higher-ranked asset (stablecoin first, then WETH) and record the per-pool delta.
    #[allow(clippy::too_many_arguments)]
    fn apply(
        &mut self,
        pool: [u8; 20],
        label: &'static str,
        sym0: &'static str,
        sym1: &'static str,
        fee_bps: u16,
        price_t1_per_t0: f64,
        block: u64,
    ) -> bool {
        let (base, quote, price) = if quote_rank(sym1) >= quote_rank(sym0) {
            (sym0, sym1, price_t1_per_t0)
        } else {
            (sym1, sym0, 1.0 / price_t1_per_t0)
        };

        let lens = self.pools.entry(pool).or_insert(PoolLens {
            label,
            base,
            quote,
            price,
            prev_price: None,
            fee_bps,
            last_block: block,
            updates: 0,
        });
        lens.prev_price = Some(lens.price);
        lens.price = price;
        lens.last_block = block;
        lens.updates += 1;
        true
    }

    pub fn snapshot(&self) -> PoolSnapshot {
        let mut pools: Vec<PoolView> = self
            .pools
            .values()
            .map(|l| PoolView {
                label: l.label.to_string(),
                base: l.base.to_string(),
                quote: l.quote.to_string(),
                price: l.price,
                delta: l.prev_price.map_or(0.0, |prev| l.price - prev),
                fee_bps: l.fee_bps,
                updates: l.updates,
                last_block: l.last_block,
            })
            .collect();
        pools.sort_by(|a, b| a.label.cmp(&b.label));

        let mut by_pair: HashMap<(String, String), Vec<f64>> = HashMap::new();
        for p in &pools {
            by_pair.entry((p.base.clone(), p.quote.clone())).or_default().push(p.price);
        }
        let mut spreads: Vec<SpreadView> = by_pair
            .iter()
            .filter(|(_, prices)| prices.len() >= 2)
            .map(|((base, quote), prices)| {
                let min = prices.iter().copied().fold(f64::INFINITY, f64::min);
                let max = prices.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let bps = if min > 0.0 { (max - min) / min * 10_000.0 } else { 0.0 };
                SpreadView {
                    base: base.clone(),
                    quote: quote.clone(),
                    abs_price: max - min,
                    bps,
                    venues: prices.len(),
                }
            })
            .collect();
        spreads.sort_by(|a, b| b.bps.partial_cmp(&a.bps).unwrap_or(std::cmp::Ordering::Equal));

        PoolSnapshot {
            blocks_followed: self.blocks_followed,
            head: self.head,
            pools,
            spreads,
            census: self.census(),
        }
    }

    /// Roll up the catalog-free inventory: cardinality, V2/V3 split, total events, and the top
    /// pools by activity (capped, so the snapshot stays small however many pools we've seen).
    fn census(&self) -> CensusSummary {
        const TOP_N: usize = 25;
        let (mut v2, mut v3, mut events) = (0usize, 0usize, 0u64);
        for c in self.discovered.values() {
            match c.kind {
                PoolKind::V2 => v2 += 1,
                PoolKind::V3 => v3 += 1,
            }
            events += c.updates;
        }
        let mut top: Vec<CensusView> = self
            .discovered
            .iter()
            .map(|(addr, c)| CensusView {
                address: addr_hex(addr),
                kind: c.kind.as_str(),
                raw_price: c.raw_price,
                updates: c.updates,
                blocks_active: c.last_block.saturating_sub(c.first_block),
                last_block: c.last_block,
            })
            .collect();
        top.sort_by(|a, b| b.updates.cmp(&a.updates));
        top.truncate(TOP_N);
        CensusSummary { pools: self.discovered.len(), v2, v3, events, top }
    }

    pub fn print_summary(&self) {
        if self.pools.is_empty() && self.discovered.is_empty() {
            return;
        }
        let c = self.census();
        println!(
            "\n--- liquidity: {} blocks followed, head #{} | census: {} pools ({} v2, {} v3), {} events ---",
            self.blocks_followed, self.head, c.pools, c.v2, c.v3, c.events
        );

        let mut lenses: Vec<&PoolLens> = self.pools.values().collect();
        lenses.sort_by(|a, b| a.label.cmp(b.label));
        for lens in &lenses {
            let delta = lens.prev_price.map_or(0.0, |prev| lens.price - prev);
            println!(
                "  {:<22} {:>14.4} {}/{}  Δ={:+.4}  ({}bps, {} updates, #{})",
                lens.label, lens.price, lens.quote, lens.base, delta, lens.fee_bps,
                lens.updates, lens.last_block,
            );
        }
        print_spreads(&lenses);
    }
}

/// For any pair priced on 2+ venues, print the price spread — the cross-venue arbitrage window.
fn print_spreads(lenses: &[&PoolLens]) {
    let mut by_pair: HashMap<(&str, &str), Vec<f64>> = HashMap::new();
    for lens in lenses {
        by_pair.entry((lens.base, lens.quote)).or_default().push(lens.price);
    }
    for ((base, quote), prices) in &by_pair {
        if prices.len() < 2 {
            continue;
        }
        let min = prices.iter().copied().fold(f64::INFINITY, f64::min);
        let max = prices.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let bps = if min > 0.0 { (max - min) / min * 10_000.0 } else { 0.0 };
        println!(
            "  spread {}/{}: {:.4} {} ({:.1} bps across {} venues)",
            quote,
            base,
            max - min,
            quote,
            bps,
            prices.len(),
        );
    }
}

fn normalize(reserve: u128, decimals: u8) -> f64 {
    reserve as f64 / 10f64.powi(decimals as i32)
}

fn addr_hex(addr: &[u8; 20]) -> String {
    let mut s = String::with_capacity(42);
    s.push_str("0x");
    for b in addr {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Preference for which side of a pair is the price quote (higher = preferred quote).
fn quote_rank(symbol: &str) -> u8 {
    match symbol {
        "USDC" => 5,
        "USDT" => 4,
        "DAI" => 3,
        "WETH" => 2,
        "WBTC" => 1,
        _ => 0,
    }
}
