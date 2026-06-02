# DEX Observer — High-Level Design

> Observe-first, public-infra-only. No execution, no funds, no signing.
> This document covers what we have built and where the design leads next.

---

## 1. What we are building and why

A **price-truth instrument**: a system that continuously watches decentralized
exchange pools across multiple EVM chains, computes real-time spot prices, and
surfaces cross-venue and cross-chain dislocations. The sole output today is
measurement — a live dashboard and a queryable snapshot. Execution comes later,
only if measurement proves a real edge.

The core insight from our mainnet observation window: **blue-chip L1 pairs
(WETH/USDC) are arbed to within fees within one block** — no edge there on
public infra. The real opportunity is **(a) long-tail / multi-hop cycles** and
**(b) L2s, where competition is thinner and mispricings persist 10–20 blocks**.
That persistence is what makes latency stop being decisive.

---

## 2. Observation model by chain

### Ethereum mainnet — devp2p mempool

Mainnet runs the Ethereum p2p protocol (`devp2p`/`RLPx`). We open up to 32
concurrent peer sessions, sniff transaction broadcasts and `GetPooledTransactions`
responses, and follow the chain by requesting receipts per block. The key signal
is the `Sync` (V2) and `Swap` (V3) logs inside those receipts — they carry the
post-trade price with no external oracle needed.

```
[Peers] --RLPx--> [Chain Follower] --eth/69 receipts--> [Receipt Decoder]
                                                              |
                                                         [PoolState]
```

### L2s — WebSocket log subscription

L2s have no p2p mempool. Transactions land directly at a centralized sequencer.
The public, free equivalent is `eth_subscribe("logs")` over WebSocket RPC. We
subscribe to unfiltered logs (scan everything), decode any `Sync`/V3-`Swap`
topic we recognize, and feed the same `PoolState` the mainnet path uses.

```
[RPC Provider] --wss/eth_subscribe--> [Ingester] --decoded events--> [PoolState]
```

Each chain gets its own ingester task. One WebSocket connection, two
subscriptions (`newHeads` + `logs`), reconnection with exponential backoff.

**Provider choice matters.** `publicnode` serves `newHeads` but throttles `logs`
on free tiers. We use `drpc.org` / `tenderly.co` as defaults (verified empirically
to stream the full firehose). The endpoint is overridable per chain via env var
(`OBSERVER_WS_BASE`, `OBSERVER_WS_ARBITRUM`, etc.) so self-hosted nodes drop in
with zero code changes.

---

## 3. The two-layer price model

This is the most important design decision in the codebase.

### Layer 1 — Census (everything)

Every pool that emits a `Sync` or V3 `Swap` is recorded immediately, with no
prior knowledge required. We learn: address, kind (V2/V3), a raw price ratio
(token1/token0 in smallest units, no decimals), update frequency, and block range
of activity. This is the complete AMM surface — long-tail included, no liquidity
bias.

The raw price ratio is **not comparable across pools** because we don't know the
token decimals. But it is enough to rank pools by activity and fingerprint them.

### Layer 2 — Curated pricing (named subset)

For pools where we know `token0`, `token1`, and their decimals, we can compute a
**decimal-correct, human-comparable spot price**: WETH/USDC = 2008.43, etc. We
can also orient the price so stablecoins are always the quote, and compute
cross-venue spreads with a meaningful basis-points number.

Today this second layer is populated by **static tables** in `chains.rs`
(L2s) and `labels.rs` (mainnet). Those tables cover a handful of curated pools.

The `Catalog` trait is the seam between the two layers:

```
pub trait Catalog: Send + Sync {
    fn pool_info(address) -> Option<(label, token0, token1, fee_bps)>
    fn token(address)     -> Option<(symbol, decimals)>
}
```

`PoolState` calls `Catalog` to attempt enrichment. If the catalog returns
`None` — unknown pool — it records it in the census and moves on. If it returns
`Some`, it computes and stores a full `PoolLens` with a real price.

This means: **the census requires zero prior knowledge; curated pricing requires
exactly two things per pool — `token0`/`token1` addresses and each token's
decimals.**

---

## 4. Data flow end-to-end

```
                    ┌─────────────────────────────────────────────────────┐
                    │                   PoolState                         │
                    │                                                     │
 Sync / V3-Swap ──► │  observe()  ──► discovered{}  (census, unbounded)  │
 (any address)      │     │                                               │
                    │     └──► catalog.pool_info()                        │
                    │               │                                     │
                    │           known? ──► pools{}  (enriched, priced)    │
                    │                                                     │
                    └──────────────────────┬──────────────────────────────┘
                                           │ snapshot()
                                           ▼
                              ┌────────────────────────┐
                              │  PoolSnapshot          │
                              │  ├── pools[]    priced │
                              │  ├── spreads[]  priced │
                              │  └── census{}  all     │
                              └────────────┬───────────┘
                                           │ JSON / SSE
                                           ▼
                                    Dashboard (React)
```

The snapshot is served via SSE (Server-Sent Events) from an embedded HTTP server.
The dashboard polls it and renders: curated pools in the price matrix, the full
census in the "scan everything" panel.

---

## 5. Module map

```
devp2p/src/
├── main.rs              supervisor: chain follower + N ingester tasks + N resolver tasks + web
│
├── eth/
│   ├── receipt.rs       event decoder: Sync + V3-Swap topic → PoolUpdate
│   │                    (used by both devp2p and websocket paths)
│   ├── pool.rs          PoolState: census + curated pricing, Catalog trait, DecayTracker
│   ├── labels.rs        mainnet static token/pool tables (hardcoded)
│   ├── chains.rs        L2 ChainSpec + static tables; implements Catalog
│   ├── ingest.rs        WebSocket ingester per L2 chain (with optional scope rotation)
│   ├── resolver.rs      per-chain token/pool resolver — batched Multicall3 aggregate3
│   ├── abi.rs           hand-rolled keccak-4 selectors, aggregate3 encode/decode
│   ├── endpoint.rs      EndpointPool, jittered_backoff, scope-rotation parsing
│   ├── ledger.rs        append-only CSV writer for the offline decay analyzer
│   ├── chain.rs         mainnet chain follower (block tracking, receipt fetch)
│   ├── observer.rs      mainnet mempool heatmap (tx type, venue, tip buckets)
│   ├── timesync.rs      mempool first-seen latency gauge + stale-peer eviction
│   └── session.rs       RLPx peer session handler
│
└── web/
    ├── server.rs        HTTP/SSE server: /snapshot (poll) + /events (stream)
    ├── json.rs          hand-rolled snapshot serializer (no reflection)
    └── mod.rs           WebShared: the Arc'd state passed to the web layer
```

**Key design choice:** `receipt.rs` is the only event decoder. Both the devp2p
receipt path (RLP-encoded) and the WebSocket path (JSON-decoded hex) converge on
`decode_event(pool_addr, topic0, data)`. No duplication; same logic, same
correctness guarantees, tested once.

---

## 6. Peer quality — mempool latency gauge and stale-peer eviction

### Observation model

Pending transactions carry no timestamp. Instead, `timesync.rs` stamps the
backend's monotonic clock the first time **any** peer announces a hash via
`NewPooledTransactionHashes`. When a second peer announces the same hash the gap
is recorded: `gap = now − first_seen`. This gap distribution is the latency
signal — it measures how close to the network frontier we sit.

```
peer A → NewPooledTransactionHashes [h1, h2, h3]
                │ stamp h1 = T0, h2 = T0, h3 = T0 (first seen)

peer B → NewPooledTransactionHashes [h1, h4]
                │ h1: gap = now − T0  → recorded in histogram
                │ h4: first seen      → lead scored to peer B
```

Gaps are only recorded if `gap ≤ 2000 ms`. Beyond that the repeat is a slow
peer re-gossiping a transaction already deep in the mempool — it measures
**retention time**, not propagation speed. These "stale repeats" are counted
separately and visible on the dashboard.

### Stale-peer eviction

A peer that has delivered 500+ hash announcements without ever being the first
to bring us a fresh hash provides no latency value. `session.rs` checks the
`TimeSync::observe()` return value on each `NewPooledTransactionHashes` batch;
when it returns `true` (burn-in passed, zero leads), the session closes
gracefully. The freed slot is immediately available for the next discovery
candidate. This keeps the session pool populated with peers that are actually
near the gossip frontier.

### Dashboard surface

The **Mempool Time-Sync** panel on the dashboard exposes:
- Total announcements / unique hashes / fresh repeats / stale-filtered count
- Mean, min gap over the observation window (colour-coded by health)
- Gap histogram (five buckets from <50 ms to 1500+ ms)
- Rolling mean/min sparkline
- "First-to-announce" bar: which connected peer consistently wins the race

---

## 7. What the census currently tells us

In ~40 seconds of observation on a fresh start:

| Chain | Pools discovered | V2 | V3 | Curated + priced |
|---|---|---|---|---|
| Ethereum | ~60 | ~30 | ~30 | 1–3 |
| Base | ~150 | ~15 | ~130 | 2 |
| Arbitrum | ~25 | ~3 | ~20 | 1 |

Base is heavily V3-dominated, which matches the Aerodrome/Uniswap CL reality.
The curated pools are ~2% of what the chain actually trades. The other 98% are
in the census — ranked by activity, waiting to be named.

---

## 8. Census → priced (Phase 2, as built)

For any pool in the census, getting it into the "priced" layer needs exactly:

```
eth_call pool.token0()        → address (20 bytes)
eth_call pool.token1()        → address (20 bytes)
eth_call pool.fee()           → uint24  (V3 only; V2 reverts → default 30 bps)
eth_call token.decimals()     → uint8   (per unseen token)
eth_call token.symbol()       → string | bytes32  (per unseen token)
```

These are batched into a single Multicall3 `aggregate3` call per cycle (with
`allowFailure=true` so V2 pools and MKR-style bytes32 symbols degrade per-element).
A per-chain resolver task (`eth/resolver.rs`, dedicated WebSocket) drains the queue
`PoolState::observe()` fills as it watches the census; resolutions land in a
runtime overlay layered on top of the static `Catalog`. The static tables in
`chains.rs` and `labels.rs` remain as the pre-seeded subset — they don't go away,
they just no longer have to cover everything.

A disk cache per chain (`cache/resolved-<chain>.txt`, one line per token/pool)
survives restarts: the second run of the observer starts with the prior run's
resolved set already in the overlay and only resolves what's *new*.

### What it unlocked

- Real AERO/WETH, cbBTC/USDC, ARB/ETH prices — not just WETH/USDC
- Cross-venue spreads on long-tail pairs (where the edge actually lives)
- Cross-chain spread on any pair that trades on multiple chains, automatically
- No manual table maintenance as new pools launch
- Symbol names too: `decode_aggregate3_result` handles both the string and
  bytes32 forms so MKR-style legacy tokens get readable labels.

### What it deliberately does not solve

- **V4 pools**: Uniswap V4 uses a singleton `PoolManager`; pool identification
  requires decoding the `poolId`. Different problem.
- **Curve / stable math**: a different invariant (amplified, not constant product).
  Needs a separate decoder; the `eth_call` mechanism still applies for token
  addresses.
- **Filtering / alerting**: which discovered pools to care about is a separate
  decision layer on top of pricing. We observe everything; filtering happens later.

---

## 8b. Edge persistence — Phase 3, as built

Once pools are priced, the per-chain question becomes "how long does a spread
above the fee floor actually live?" — the empirical version of the trader-doc
"10–20 blocks" thesis.

`PoolState::tick_decay()` runs every snapshot tick and, for each address-pair
with ≥ 2 priced venues, samples the current high-low spread (bps). The per-pair
`DecayTracker` records:

- A 30-deep rolling history (sparkline).
- A 50-deep ring of *closed edges*: `(duration, peak_bps)` for every run where
  the spread crossed above the fee floor and came back down.
- `samples`: total ticks of evidence (≈ seconds of live tracking).
- `last_change_ms`: stamped only when the new sample *differs* from the previous —
  drives the "Age" column so a frozen-but-tracked pair is visually distinct from
  one actually moving.
- A 5-minute staleness eviction: pairs that fall below the ≥ 2-venue threshold
  for that long are dropped, so the map can't grow unbounded.

The dashboard renders this two ways:

- A sortable **Spread Decay** table (rows are pairs; columns include obs, age,
  edge count, median half-life, median peak bps, plus a live sparkline).
- An **Edge Geometry** scatter (median peak bps × median half-life × edge count,
  log-log, coloured by chain). The upper-right corner is the long-tail-wins
  region; hover for stats, click to pin a detail card.

For block-level offline analysis, the same priced updates are mirrored to an
append-only per-chain CSV ledger (`devp2p/src/eth/ledger.rs`); `analysis/decay.py`
groups by `(chain, pair, block)`, detects edges across one-block gaps, and prints
median half-life in blocks. Stdlib only.

### Address-keyed grouping

A subtle but important correctness point: spread aggregation, decay tracking,
and ledger keys all use `(token0_addr, token1_addr)` — *not* `(token0_sym,
token1_sym)`. Two different ERC-20s sharing a ticker (e.g. USDC.e vs native
USDC on Arbitrum, or any of the half-dozen "ARB" deployments on Base) would
otherwise fuse into one phantom pair with garbage spreads. When two address
pairs collide on display label, the UI tags them with a short two-address hex
fingerprint so they remain individually identifiable.

---

## 8c. Reliability: surviving free public RPC

Public RPC providers rate-limit, restart, and occasionally serve degraded
subscriptions (`publicnode` silently ignores topic filters, drpc 429's under
load). The observer absorbs all of this without a human:

- **Endpoint rotation.** Each `ChainSpec` carries a list of WS URLs
  (drpc + publicnode + native gateway). On session failure the cyclic
  `EndpointPool` (`eth/endpoint.rs`) advances to the next; a session that lasts
  ≥ 5 min resets the cursor so we always prefer the primary when it's healthy.
- **Jittered backoff.** Reconnect delay has ±25 % randomness, capped at 60 s,
  so two chains failing simultaneously don't lock-step into the same retry
  window.
- **Resolver pacing.** Default `OBSERVER_RESOLVE_INTERVAL_MS=2000` (sustained
  ~15 resolutions/s at batch=30) — well under typical anon limits. The trade-off
  is irrelevant for measurement and long-tail trading (edge half-lives are
  10×–100× longer than the resolution delay).
- **Optional scope rotation.** `OBSERVER_WS_SCOPE_ROTATION=50:10` mid-session
  flips the logs subscription between the firehose and a curated-only filter on
  a configurable cycle, trading a small amount of discovery latency for sustained
  inbound traffic on rate-sensitive providers.

---

## 9. Cross-chain spread measurement (Phase 3)

Once we price the long-tail, the interesting measurement becomes:
**for the same asset on two chains, how often does the price gap exceed the
realistic cost to bridge or route a solver transaction?**

The spread is already computed per pair in `PoolState::snapshot()`. What's
missing is: a **cost model** (bridge fee + slippage + gas on both chains) and
a **time series** (how many blocks does a gap persist before closing?).

That measurement is what justifies — or rules out — actually trading. We don't
build the cost model until the spread data tells us it's worth modelling.

---

## 10. Design principles we have been following

1. **One decoder, two paths.** `decode_event` is called identically from the
   devp2p receipt path and the WebSocket path. Correctness is not bifurcated.

2. **Enrichment, not allowlisting.** The `Catalog` is an enrichment layer.
   Unknown pools are recorded, not discarded. The census is the base; pricing
   is additive on top.

3. **Self-contained hot paths.** The chain follower/ingester tasks touch only
   their own `PoolState` (behind a `Mutex`). The web server reads snapshots.
   No shared mutable state between tasks beyond the snapshot mutex.

4. **Zero config to add a new chain.** Add a `ChainSpec` to `chains.rs`. The
   ingester loop, reconnection, catalog, and dashboard rendering all pick it up
   automatically. The endpoint is an env var override.

5. **Observe-first, no execution.** The observer process holds no keys, signs
   nothing, and spends nothing. This is a deliberate constraint, not a gap.

---

## 11. What we are not doing and why

| Skipped | Reason |
|---|---|
| Solana / non-EVM | Different VM, different ingestion (gRPC/Geyser). Separate effort entirely. |
| Uniswap V4 | Singleton `PoolManager`; pool-id decoding is a distinct problem. Later. |
| Curve stable math | Different invariant; decoder exists but adds complexity. Later. |
| CEX-DEX arb | Needs CEX inventory + private orderflow. Out of public-infra reach. |
| Mainstream-pair latency racing | Co-located bots win. The edge is long-tail. |
| Sandwiching | Never. Against the project's core tenet. |
| Any execution | Until measurement in Iterations 4–5 proves an edge exists. |
