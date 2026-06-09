//! In-memory liquidity tracker. Each `Sync` event for a tracked pool updates that pool's
//! reserves; we derive a decimal-correct spot price (quote per base) and the per-block delta.
//! When the same pair trades on two venues, the price spread between them is a direct
//! cross-venue arbitrage signal — no USD oracle needed, because a stablecoin is the quote.

use std::collections::{HashMap, HashSet, VecDeque};

use tokio::sync::mpsc;

use crate::eth::labels;
use crate::eth::ledger::{self, LedgerEvent};
use crate::eth::reserves::ReservesEvent;
use crate::eth::window::WindowSample;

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
    /// On-chain pool contract address as a lowercase 0x-hex string. Joined against the reserves
    /// and price ledger CSVs during off-line replay (e.g. `analysis/arb_replay.py`) so the
    /// catalog-rich snapshot can be merged with raw per-event timeseries.
    pub address: String,
    pub label: String,
    pub base: String,
    pub quote: String,
    /// Token contract addresses, hex-encoded. Surfaced so downstream consumers can group venues
    /// by the *real* token identity instead of the (often-colliding) symbol pair. Multiple
    /// unrelated ERC-20s can share a symbol like "ASTEROID" or "DOGEUS"; symbol-pair grouping
    /// then produces 3000-bps "spreads" that are pure phantom. Address grouping is the fix.
    pub base_addr: String,
    pub quote_addr: String,
    pub price: f64,
    pub delta: f64,
    pub fee_bps: u16,
    pub updates: u64,
    pub last_block: u64,
    /// Pool depth in *human* units, oriented same as `base`/`quote`. For V2 these are the raw
    /// `Sync` reserves divided by decimals; for V3 they are the virtual reserves at the current
    /// tick (`L·2⁹⁶/sqrtP` and `L·sqrtP/2⁹⁶`) — i.e. the depth tradeable inside the active range,
    /// not the pool-wide TVL. `reserve_quote` is the most useful single-number depth signal.
    pub reserve_base: f64,
    pub reserve_quote: f64,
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
    pub decay: Vec<DecayView>,
}

/// Live decay stats for one (pair, chain) — fed from the per-second snapshot loop.
/// `history_bps` is the last ≤30 spread observations (newest last) for a mini-sparkline.
pub struct DecayView {
    pub pair: String,
    pub spread_bps: f64,
    pub fee_bps: u16,
    /// True while the current spread exceeds the fee floor.
    pub edge_open: bool,
    /// Seconds the current edge has been open (0 when closed).
    pub edge_open_secs: f64,
    /// Number of closed edges in the rolling buffer.
    pub recent_edges: usize,
    /// Median closed-edge duration in seconds (0 when < 2 edges).
    pub median_dur_secs: f64,
    /// Median closed-edge peak magnitude in bps (0 when < 2 edges).
    pub median_bps: f64,
    /// Total per-second sampling ticks this tracker has ever received. A coarse "how much
    /// evidence backs the medians" metric — distinct from `recent_edges` (which counts only
    /// closed edges above the fee floor). One sample ≈ one second of live tracking.
    pub samples: u64,
    /// Seconds since the spread last *moved* (history value changed). Stale rows have a high
    /// age — the pair still has ≥ 2 venues, but neither has emitted a new event in a while.
    pub age_secs: f64,
    pub history_bps: Vec<f64>,
}

/// One discovered (not-necessarily-curated) pool, as seen purely from its log stream. We can't
/// know its tokens/decimals from the log alone; `pair` is filled in once the resolver succeeds
/// (or for pools the static catalog already covers). `raw_price` is the decimals-unaware
/// token1/token0 ratio — enough to fingerprint activity and rank pools before enrichment.
pub struct CensusView {
    pub address: String,
    pub kind: &'static str,
    pub raw_price: f64,
    pub updates: u64,
    pub blocks_active: u64,
    pub last_block: u64,
    /// `Some("WETH/USDC 5bps")` once resolved, `None` for anonymous census entries.
    pub pair: Option<String>,
}

/// Roll-up of every pool that has emitted a decodable AMM event: total cardinality, a V2/V3
/// split, total events, and the most active pools. This is the "scan everything" census; the
/// curated `pools`/`spreads` above are the enriched subset we can already price.
///
/// `resolved` and `unresolved` partition the census on the question "do we know what this pool
/// trades?" — `resolved` = static catalog hit OR resolver filled it in. `pending` is how many
/// addresses are sitting in the resolver queue.
pub struct CensusSummary {
    pub pools: usize,
    pub v2: usize,
    pub v3: usize,
    pub events: u64,
    pub resolved: usize,
    pub unresolved: usize,
    pub pending: usize,
    pub top: Vec<CensusView>,
}

const DECAY_HISTORY: usize = 30;  // spread values kept for the sparkline
const DECAY_EDGE_BUF: usize = 50; // closed edges kept per pair
/// Drop a tracker if no priced-venue pair has touched it in this long. Keeps the map from
/// growing forever as pools rotate in/out of "≥ 2 active venues" status.
const DECAY_STALE_MS: u64 = 300_000; // 5 minutes

struct ClosedEdge {
    dur_secs: f64,
    peak_bps: f64,
}

/// Rolling decay tracker for one (pair) within a single chain's `PoolState`.
/// Pair identity is the address tuple (the map key); `pair_label` is just the human display
/// (kept here so changing display rules later doesn't force a key migration).
struct DecayTracker {
    pair_label: String,
    fee_bps: u16,
    above_floor: bool,
    edge_open_ms: Option<u64>,
    edge_peak_bps: f64,
    edges: VecDeque<ClosedEdge>,
    history: VecDeque<f64>,
    /// Wall-clock of the last `tick_decay` that saw this pair as live (≥ 2 venues).
    /// Used to evict trackers whose pair stopped trading on enough venues.
    last_tick_ms: u64,
    /// Wall-clock of the most recent sample where the spread *changed* (history value differed
    /// from the previous one). Drives the "age" column — distinguishes a frozen pair (sampled
    /// every second but unchanging price) from one that actually moved recently.
    last_change_ms: u64,
    /// Total sampling ticks ever applied to this tracker. Roughly one per second of live
    /// observation; surfaces as the "obs" column so the user can tell which medians are robust.
    samples: u64,
}

impl DecayTracker {
    fn new(pair_label: String, fee_bps: u16, now_ms: u64) -> Self {
        Self {
            pair_label,
            fee_bps,
            above_floor: false,
            edge_open_ms: None,
            edge_peak_bps: 0.0,
            edges: VecDeque::new(),
            history: VecDeque::new(),
            last_tick_ms: now_ms,
            last_change_ms: now_ms,
            samples: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PoolKind {
    V2,
    V3,
}

impl PoolKind {
    pub fn as_str(self) -> &'static str {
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

/// A priced pool's display state. Strings are owned because labels can come from either the
/// static catalog (`&'static str` we clone on read) or the runtime resolver (genuinely dynamic).
struct PoolLens {
    label: String,
    base: String,
    quote: String,
    /// On-chain address of the base token. Used as the spread/decay grouping key, so two pools
    /// whose tokens *coincidentally share a symbol* (e.g. multiple ERC-20s named "ASTEROID")
    /// don't get pooled into a single phantom spread.
    base_addr: [u8; 20],
    quote_addr: [u8; 20],
    price: f64,
    prev_price: Option<f64>,
    fee_bps: u16,
    last_block: u64,
    updates: u64,
    /// Pool depth in human units, oriented same as `base`/`quote`. See `PoolView` for semantics.
    reserve_base: f64,
    reserve_quote: f64,
}

/// A pool resolved at runtime (Phase-2 resolver). Sits in `resolved_pools` and is consulted
/// before the static catalog by `lookup_pool`.
struct ResolvedPool {
    label: String,
    token0: [u8; 20],
    token1: [u8; 20],
    fee_bps: u16,
}

/// A token resolved at runtime. Sits in `resolved_tokens`.
struct ResolvedToken {
    symbol: String,
    decimals: u8,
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
    /// Runtime overlay on top of `catalog` — populated by the resolver. Lookup precedence: this
    /// map first, static catalog second. New entries are added via `register_pool`/`register_token`.
    resolved_pools: HashMap<[u8; 20], ResolvedPool>,
    resolved_tokens: HashMap<[u8; 20], ResolvedToken>,
    /// Optional channel to a resolver task. When `observe()` sees a discovered pool cross
    /// `resolve_threshold` updates we send its address here exactly once (tracked in `resolve_sent`).
    resolve_tx: Option<mpsc::UnboundedSender<[u8; 20]>>,
    resolve_threshold: u64,
    resolve_sent: HashSet<[u8; 20]>,
    /// Chain display name used in ledger rows (e.g. "Ethereum", "Base", "Arbitrum").
    chain_name: &'static str,
    /// Optional channel to the ledger writer task. Installed via `install_ledger`.
    ledger_tx: Option<mpsc::UnboundedSender<LedgerEvent>>,
    /// Optional channel to the raw-reserves writer. Unlike `ledger_tx`, this fires for *every*
    /// decoded Sync/V3-Swap — resolved or not — because cycle replay needs the full census.
    reserves_tx: Option<mpsc::UnboundedSender<ReservesEvent>>,
    /// Optional channel to the rolling price window (cycle detector feed).
    window_tx: Option<mpsc::UnboundedSender<WindowSample>>,
    /// Per-pair decay state. Keyed by `"WETH/USDC"` (quote/base, same orientation as PoolLens).
    /// Updated each time `snapshot()` is called (once per second from the web server).
    decay_trackers: HashMap<([u8; 20], [u8; 20]), DecayTracker>,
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
            resolved_pools: HashMap::new(),
            resolved_tokens: HashMap::new(),
            resolve_tx: None,
            resolve_threshold: 2,
            resolve_sent: HashSet::new(),
            chain_name: "unknown",
            ledger_tx: None,
            reserves_tx: None,
            window_tx: None,
            decay_trackers: HashMap::new(),
        }
    }

    /// Set the chain display name embedded in every ledger row (call once after construction).
    pub fn set_chain_name(&mut self, name: &'static str) {
        self.chain_name = name;
    }

    /// Wire this state to a ledger writer task. Every resolved price update will be sent there.
    pub fn install_ledger(&mut self, tx: mpsc::UnboundedSender<LedgerEvent>) {
        self.ledger_tx = Some(tx);
    }

    /// Wire this state to a raw-reserves writer task. Every decoded Sync/V3-Swap will be sent
    /// there, including pools the catalog/resolver hasn't (yet) priced. The downstream consumer
    /// (cycle replay) needs reserves for the full census, not just the curated subset.
    pub fn install_reserves_ledger(&mut self, tx: mpsc::UnboundedSender<ReservesEvent>) {
        self.reserves_tx = Some(tx);
    }

    /// Wire this state to the rolling price window (cycle detector feed). Every resolved price
    /// update is forwarded; unresolved census pools are excluded because we need token metadata.
    pub fn install_window(&mut self, tx: mpsc::UnboundedSender<WindowSample>) {
        self.window_tx = Some(tx);
    }

    /// Wire this state up to a resolver task. Once installed, any pool that crosses
    /// `threshold` updates is sent on `tx` for resolution (deduped — sent at most once per pool).
    pub fn install_resolver(&mut self, tx: mpsc::UnboundedSender<[u8; 20]>, threshold: u64) {
        self.resolve_tx = Some(tx);
        self.resolve_threshold = threshold.max(1);
    }

    // --- runtime registration ------------------------------------------------------------------
    // The resolver calls these once it has `eth_call`-confirmed metadata. They are idempotent
    // and override any prior entry, so the cache-load + live-resolve paths can both call them.

    pub fn register_pool(
        &mut self,
        address: [u8; 20],
        token0: [u8; 20],
        token1: [u8; 20],
        fee_bps: u16,
        label: String,
    ) {
        self.resolved_pools.insert(address, ResolvedPool { label, token0, token1, fee_bps });
    }

    pub fn register_token(&mut self, address: [u8; 20], symbol: String, decimals: u8) {
        self.resolved_tokens.insert(address, ResolvedToken { symbol, decimals });
    }

    /// Look up a token's (symbol, decimals) — checks the runtime overlay first, then the static
    /// catalog. Owned `String` because the resolver path is dynamic.
    pub fn token_meta(&self, address: &[u8; 20]) -> Option<(String, u8)> {
        if let Some(t) = self.resolved_tokens.get(address) {
            return Some((t.symbol.clone(), t.decimals));
        }
        self.catalog.token(address).map(|(s, d)| (s.to_string(), d))
    }

    pub fn dump_resolved_tokens(&self) -> Vec<([u8; 20], String, u8)> {
        self.resolved_tokens
            .iter()
            .map(|(addr, t)| (*addr, t.symbol.clone(), t.decimals))
            .collect()
    }

    pub fn dump_resolved_pools(&self) -> Vec<([u8; 20], [u8; 20], [u8; 20], u16, String)> {
        self.resolved_pools
            .iter()
            .map(|(addr, p)| (*addr, p.token0, p.token1, p.fee_bps, p.label.clone()))
            .collect()
    }

    /// How many in-flight resolution requests we've emitted (deduped count). Snapshot only.
    pub fn pending_resolutions(&self) -> usize {
        // `resolve_sent` is monotonic; pending = sent − resolved. The resolver-side queue is the
        // truth, but this is the per-chain proxy the dashboard can read without IPC.
        self.resolve_sent.len().saturating_sub(self.resolved_pools.len())
    }

    /// Internal: look up pool info, runtime overlay first then static catalog.
    fn lookup_pool(&self, address: &[u8; 20]) -> Option<(String, [u8; 20], [u8; 20], u16)> {
        if let Some(p) = self.resolved_pools.get(address) {
            return Some((p.label.clone(), p.token0, p.token1, p.fee_bps));
        }
        self.catalog
            .pool_info(address)
            .map(|(l, t0, t1, f)| (l.to_string(), t0, t1, f))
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
        let updates = entry.updates;

        // Once the pool crosses the resolution threshold, ask the resolver to fetch its tokens
        // (deduped — at most one queue entry per pool, even if it sees thousands of swaps).
        if updates >= self.resolve_threshold
            && !self.resolved_pools.contains_key(&pool)
            && self.catalog.pool_info(&pool).is_none()
            && self.resolve_sent.insert(pool)
        {
            if let Some(tx) = &self.resolve_tx {
                let _ = tx.send(pool);
            }
        }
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

        if let Some(tx) = &self.reserves_tx {
            let _ = tx.send(ReservesEvent::V2 {
                ts_ms: ledger::now_ms(),
                block,
                pool,
                reserve0,
                reserve1,
            });
        }

        let Some((label, token0, token1, fee_bps)) = self.lookup_pool(&pool) else { return false };
        let Some((sym0, dec0)) = self.token_meta(&token0) else { return false };
        let Some((sym1, dec1)) = self.token_meta(&token1) else { return false };

        let r0 = normalize(reserve0, dec0);
        let r1 = normalize(reserve1, dec1);
        if r0 == 0.0 || r1 == 0.0 {
            return false;
        }
        self.apply(pool, PoolKind::V2, label, token0, token1, sym0, sym1, fee_bps, r1 / r0, r0, r1, block)
    }

    /// Apply a Uniswap-V3 `Swap`: `sqrtPriceX96` -> spot price. The raw price (token1 per token0
    /// in smallest units) is `(sqrtPriceX96 / 2^96)^2`; scaling by `10^(dec0 - dec1)` converts it
    /// to a human, decimal-correct price comparable to the V2 spot above. `liquidity` and `tick`
    /// are the swap-quote inputs — kept here so the reserves ledger can record them; the spot
    /// price itself is independent of both.
    pub fn update_v3(
        &mut self,
        pool: [u8; 20],
        sqrt_price_x96: f64,
        liquidity: u128,
        tick: i32,
        block: u64,
    ) -> bool {
        let ratio = sqrt_price_x96 / 2f64.powi(96);
        let price_raw = ratio * ratio;
        self.observe(pool, PoolKind::V3, price_raw, block);

        if let Some(tx) = &self.reserves_tx {
            let _ = tx.send(ReservesEvent::V3 {
                ts_ms: ledger::now_ms(),
                block,
                pool,
                sqrt_price_x96,
                liquidity,
                tick,
            });
        }

        let Some((label, token0, token1, fee_bps)) = self.lookup_pool(&pool) else { return false };
        let Some((sym0, dec0)) = self.token_meta(&token0) else { return false };
        let Some((sym1, dec1)) = self.token_meta(&token1) else { return false };

        let p = price_raw * 10f64.powi(dec0 as i32 - dec1 as i32);
        if !p.is_finite() || p <= 0.0 {
            return false;
        }

        // Virtual reserves at the current tick (Uniswap V3 invariants):
        //   x_virt = L / sqrtP    y_virt = L * sqrtP    (sqrtP in token1/token0 in smallest units)
        // We carry sqrtP as `sqrt_price_x96` (X96 fixed-point), so:
        //   x_virt_raw = L * 2^96 / sqrtPriceX96
        //   y_virt_raw = L * sqrtPriceX96 / 2^96
        // Then divide by 10^decimals to get human units. This represents the depth tradeable
        // inside the active tick range, not pool-wide TVL — good enough for sizing small/medium
        // trades; large trades that cross ticks need the full liquidity profile.
        let l = liquidity as f64;
        let two_96 = 2f64.powi(96);
        let (r0, r1) = if sqrt_price_x96 > 0.0 {
            let x_raw = l * two_96 / sqrt_price_x96;
            let y_raw = l * sqrt_price_x96 / two_96;
            (x_raw / 10f64.powi(dec0 as i32), y_raw / 10f64.powi(dec1 as i32))
        } else {
            (0.0, 0.0)
        };

        self.apply(pool, PoolKind::V3, label, token0, token1, sym0, sym1, fee_bps, p, r0, r1, block)
    }

    /// Common path: given a price as token1-per-token0, orient it so the quote is the
    /// higher-ranked asset (stablecoin first, then WETH) and record the per-pool delta.
    /// Address args travel alongside the symbols so they stay in sync after reorientation —
    /// `base_addr`/`quote_addr` are what later spread/decay grouping keys off. `r0`/`r1` are
    /// the normalized (human-unit) reserves for token0/token1 (virtual reserves for V3); they
    /// are swapped here in lockstep with the price so the final `reserve_base`/`reserve_quote`
    /// always match the displayed `base`/`quote`.
    #[allow(clippy::too_many_arguments)]
    fn apply(
        &mut self,
        pool: [u8; 20],
        kind: PoolKind,
        label: String,
        tok0_addr: [u8; 20],
        tok1_addr: [u8; 20],
        sym0: String,
        sym1: String,
        fee_bps: u16,
        price_t1_per_t0: f64,
        r0: f64,
        r1: f64,
        block: u64,
    ) -> bool {
        let (base, quote, base_addr, quote_addr, price, reserve_base, reserve_quote) =
            if quote_rank(&sym1) >= quote_rank(&sym0) {
                (sym0, sym1, tok0_addr, tok1_addr, price_t1_per_t0, r0, r1)
            } else {
                (sym1, sym0, tok1_addr, tok0_addr, 1.0 / price_t1_per_t0, r1, r0)
            };

        let lens = self.pools.entry(pool).or_insert(PoolLens {
            label,
            base: base.clone(),
            quote: quote.clone(),
            base_addr,
            quote_addr,
            price,
            prev_price: None,
            fee_bps,
            last_block: block,
            updates: 0,
            reserve_base,
            reserve_quote,
        });
        lens.prev_price = Some(lens.price);
        lens.price = price;
        lens.last_block = block;
        lens.updates += 1;
        lens.reserve_base = reserve_base;
        lens.reserve_quote = reserve_quote;

        if let Some(tx) = &self.ledger_tx {
            let _ = tx.send(LedgerEvent {
                ts_ms: ledger::now_ms(),
                block,
                pair: format!("{base}/{quote}"),
                address: pool,
                price,
                fee_bps,
            });
        }

        if let Some(tx) = &self.window_tx {
            // Convert "reserves" into *slippage-bounded tradeable depth* — the max input you
            // can swap while moving spot price by at most `WINDOW_SLIPPAGE_BPS`. Same closed
            // form for V2 (constant-product) and V3 within a single tick:
            //   max_in ≈ R_in · (s / 2)
            // where `R_in` is the sell-side reserve (real for V2, virtual-at-tick for V3).
            //
            // Derivation (V3, Uniswap v3 Core §6.2.1 + §6.2.3):
            //   x_virt = L/√P,  y_virt = L·√P                  (eq 6.5, 6.6)
            //   Δy = L·Δ√P,     Δx = L·Δ(1/√P)                 (eq 6.14, 6.16)
            //   target √P_new = √P·√(1±s) ≈ √P·(1 ± s/2)
            //   ⇒ Δy_max = L·√P·s/2 = y_virt·s/2,  Δx_max = x_virt·s/2.
            // For V2 the same `R·s/2` result follows from x·y=k. Pool fee γ is *not* applied
            // here — it's already netted into `effective_rate` upstream, so `s` is pure price
            // impact and is the right number to compare against an arb spread.
            //
            // Accuracy note: V3 single-tick assumption is exact for 30bps/1% tier pools at any
            // reasonable `s`; for tight stable pools (5bps tier, ~10bps tick spacing) the
            // swap crosses ticks for s≳10bps, and this formula becomes a *lower bound*
            // because concentrated stable liquidity is typically denser in adjacent ticks.
            // Full bitmap-walking depth needs the tick-bitmap fetcher (LLD §13a TODO).
            let s = crate::eth::window::WINDOW_SLIPPAGE_BPS as f64 / 10_000.0;
            let factor = s / 2.0;
            let _ = tx.send(WindowSample {
                ts_ms:       ledger::now_ms(),
                block,
                pool,
                chain:       self.chain_name,
                pool_kind:   kind.as_str(),
                base:        base_addr,
                quote:       quote_addr,
                base_sym:    base.clone(),
                quote_sym:   quote.clone(),
                fee_bps,
                price,
                depth_base:  reserve_base * factor,
                depth_quote: reserve_quote * factor,
            });
        }

        true
    }

    /// Update decay trackers for every pair currently priced on 2+ venues.
    /// Called at the start of each `snapshot()` — once per SSE tick (~1 s).
    fn tick_decay(&mut self) {
        let now = ledger::now_ms();

        // Evict trackers whose pair hasn't been live (≥ 2 venues) for `DECAY_STALE_MS`.
        // Without this the map grows unbounded as pools come and go, and the UI shows ghost rows.
        self.decay_trackers
            .retain(|_, t| now.saturating_sub(t.last_tick_ms) <= DECAY_STALE_MS);

        // Group priced pools by *address pair*, not symbol pair, so different ERC-20s with the
        // same ticker (e.g. several "ASTEROID"s) don't get pooled into a phantom spread.
        // Symbols still go along for display; we use the first lens we see as the label source.
        struct PairAgg<'a> {
            prices: Vec<f64>,
            min_fee: u16,
            label: (&'a str, &'a str),
        }
        let mut by_pair: HashMap<([u8; 20], [u8; 20]), PairAgg<'_>> = HashMap::new();
        for lens in self.pools.values() {
            let e = by_pair.entry((lens.base_addr, lens.quote_addr)).or_insert(PairAgg {
                prices: Vec::new(),
                min_fee: lens.fee_bps,
                label: (lens.base.as_str(), lens.quote.as_str()),
            });
            e.prices.push(lens.price);
            e.min_fee = e.min_fee.min(lens.fee_bps);
        }

        for (addrs, agg) in &by_pair {
            if agg.prices.len() < 2 {
                continue;
            }
            let lo = agg.prices.iter().copied().fold(f64::INFINITY, f64::min);
            let hi = agg.prices.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let spread_bps = if lo > 0.0 { (hi - lo) / lo * 10_000.0 } else { 0.0 };
            let above = spread_bps > agg.min_fee as f64;

            let label = format!("{}/{}", agg.label.1, agg.label.0);
            let tracker = self
                .decay_trackers
                .entry(*addrs)
                .or_insert_with(|| DecayTracker::new(label.clone(), agg.min_fee, now));
            tracker.pair_label = label;
            tracker.fee_bps = agg.min_fee;
            tracker.last_tick_ms = now;
            tracker.samples = tracker.samples.saturating_add(1);

            // Rolling sparkline history. Record "change" recency before mutating the buffer so
            // the comparison is against the *previous* sample, not the one we're about to push.
            let prev_sample = tracker.history.back().copied();
            if prev_sample.map(|p| (p - spread_bps).abs() > f64::EPSILON).unwrap_or(true) {
                tracker.last_change_ms = now;
            }
            if tracker.history.len() >= DECAY_HISTORY {
                tracker.history.pop_front();
            }
            tracker.history.push_back(spread_bps);

            match (above, tracker.above_floor) {
                (true, false) => {
                    // Edge just opened.
                    tracker.edge_open_ms = Some(now);
                    tracker.edge_peak_bps = spread_bps;
                }
                (true, true) => {
                    // Edge continues.
                    tracker.edge_peak_bps = tracker.edge_peak_bps.max(spread_bps);
                }
                (false, true) => {
                    // Edge just closed.
                    if let Some(open_ms) = tracker.edge_open_ms.take() {
                        let dur_secs = (now.saturating_sub(open_ms)) as f64 / 1000.0;
                        if tracker.edges.len() >= DECAY_EDGE_BUF {
                            tracker.edges.pop_front();
                        }
                        tracker.edges.push_back(ClosedEdge { dur_secs, peak_bps: tracker.edge_peak_bps });
                    }
                    tracker.edge_peak_bps = 0.0;
                }
                (false, false) => {}
            }
            tracker.above_floor = above;
        }
    }

    fn decay_views(&self) -> Vec<DecayView> {
        let now = ledger::now_ms();

        // When two address pairs project to the same display label (e.g. WETH/USDC.e and
        // WETH/USDC.native both render as "WETH/USDC"), suffix the colliding ones with a short
        // hex tag from the base-token address so the table doesn't show identical-looking rows.
        let mut label_counts: HashMap<&str, usize> = HashMap::new();
        for t in self.decay_trackers.values() {
            *label_counts.entry(t.pair_label.as_str()).or_insert(0) += 1;
        }

        let mut views: Vec<DecayView> = self
            .decay_trackers
            .iter()
            .map(|(addrs, t)| {
                let current_spread = t.history.back().copied().unwrap_or(0.0);
                let edge_open_secs = t.edge_open_ms
                    .map(|ms| now.saturating_sub(ms) as f64 / 1000.0)
                    .unwrap_or(0.0);
                let (median_dur_secs, median_bps) = if t.edges.len() >= 2 {
                    let mut durs: Vec<f64> = t.edges.iter().map(|e| e.dur_secs).collect();
                    let mut peaks: Vec<f64> = t.edges.iter().map(|e| e.peak_bps).collect();
                    durs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                    peaks.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                    let mid = durs.len() / 2;
                    (durs[mid], peaks[mid])
                } else {
                    (0.0, 0.0)
                };
                let collides = label_counts.get(t.pair_label.as_str()).copied().unwrap_or(0) > 1;
                let pair = if collides {
                    // Two address-pairs share a label — show a short hex fingerprint of *both*
                    // sides. (Just base, or just quote, would still collide for cases like
                    // bridged-USDC vs native-USDC sharing the WETH side or vice-versa.)
                    let (b, q) = (addrs.0, addrs.1);
                    format!(
                        "{} ({:02x}{:02x}…/{:02x}{:02x}…)",
                        t.pair_label, b[0], b[1], q[0], q[1]
                    )
                } else {
                    t.pair_label.clone()
                };
                let age_secs = now.saturating_sub(t.last_change_ms) as f64 / 1000.0;
                DecayView {
                    pair,
                    spread_bps: current_spread,
                    fee_bps: t.fee_bps,
                    edge_open: t.above_floor,
                    edge_open_secs,
                    recent_edges: t.edges.len(),
                    median_dur_secs,
                    median_bps,
                    samples: t.samples,
                    age_secs,
                    history_bps: t.history.iter().copied().collect(),
                }
            })
            .collect();
        views.sort_by(|a, b| b.spread_bps.partial_cmp(&a.spread_bps).unwrap_or(std::cmp::Ordering::Equal));
        views
    }

    pub fn snapshot(&mut self) -> PoolSnapshot {
        self.tick_decay();
        let decay = self.decay_views();

        let mut pools: Vec<PoolView> = self
            .pools
            .iter()
            .map(|(addr, l)| PoolView {
                address: addr_hex(addr),
                label: l.label.clone(),
                base: l.base.clone(),
                quote: l.quote.clone(),
                base_addr: addr_hex(&l.base_addr),
                quote_addr: addr_hex(&l.quote_addr),
                price: l.price,
                delta: l.prev_price.map_or(0.0, |prev| l.price - prev),
                fee_bps: l.fee_bps,
                updates: l.updates,
                last_block: l.last_block,
                reserve_base: l.reserve_base,
                reserve_quote: l.reserve_quote,
            })
            .collect();
        pools.sort_by(|a, b| a.label.cmp(&b.label));

        // Group spreads by (base_addr, quote_addr) — same address-keyed identity rule as the
        // decay tracker. The symbol pair is captured from the first lens we see for display
        // only; multiple unrelated ERC-20s sharing a symbol no longer collapse into one row.
        struct SpreadAgg {
            prices: Vec<f64>,
            base: String,
            quote: String,
        }
        let mut by_pair: HashMap<([u8; 20], [u8; 20]), SpreadAgg> = HashMap::new();
        for lens in self.pools.values() {
            by_pair
                .entry((lens.base_addr, lens.quote_addr))
                .or_insert_with(|| SpreadAgg {
                    prices: Vec::new(),
                    base: lens.base.clone(),
                    quote: lens.quote.clone(),
                })
                .prices
                .push(lens.price);
        }
        let mut spreads: Vec<SpreadView> = by_pair
            .into_values()
            .filter(|agg| agg.prices.len() >= 2)
            .map(|agg| {
                let min = agg.prices.iter().copied().fold(f64::INFINITY, f64::min);
                let max = agg.prices.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let bps = if min > 0.0 { (max - min) / min * 10_000.0 } else { 0.0 };
                SpreadView {
                    base: agg.base,
                    quote: agg.quote,
                    abs_price: max - min,
                    bps,
                    venues: agg.prices.len(),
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
            decay,
        }
    }

    /// Roll up the catalog-free inventory: cardinality, V2/V3 split, total events, and the top
    /// pools by activity (capped, so the snapshot stays small however many pools we've seen).
    /// Each top entry carries its resolved pair label when the static catalog or resolver knows it.
    fn census(&self) -> CensusSummary {
        const TOP_N: usize = 25;
        let (mut v2, mut v3, mut events) = (0usize, 0usize, 0u64);
        let (mut resolved, mut unresolved) = (0usize, 0usize);
        for (addr, c) in &self.discovered {
            match c.kind {
                PoolKind::V2 => v2 += 1,
                PoolKind::V3 => v3 += 1,
            }
            events += c.updates;
            if self.lookup_pool(addr).is_some() { resolved += 1 } else { unresolved += 1 }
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
                pair: self.pair_label(addr),
            })
            .collect();
        top.sort_by(|a, b| b.updates.cmp(&a.updates));
        top.truncate(TOP_N);
        CensusSummary {
            pools: self.discovered.len(),
            v2,
            v3,
            events,
            resolved,
            unresolved,
            pending: self.pending_resolutions(),
            top,
        }
    }

    /// Compose a short human label for a resolved pool: `WETH/USDC 5bps`. None if we still don't
    /// know either side. Pure read; uses the same orientation as `apply()` so the dashboard label
    /// matches the priced spot.
    fn pair_label(&self, address: &[u8; 20]) -> Option<String> {
        let (_, t0, t1, fee_bps) = self.lookup_pool(address)?;
        let (sym0, _) = self.token_meta(&t0)?;
        let (sym1, _) = self.token_meta(&t1)?;
        let (base, quote) = if quote_rank(&sym1) >= quote_rank(&sym0) {
            (sym0, sym1)
        } else {
            (sym1, sym0)
        };
        Some(format!("{quote}/{base} {fee_bps}bps"))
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
        lenses.sort_by(|a, b| a.label.cmp(&b.label));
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
        by_pair.entry((lens.base.as_str(), lens.quote.as_str())).or_default().push(lens.price);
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
