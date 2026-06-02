# hello-eth — Running Doc

> Living document. Update this as we learn, build, and change direction.

---

## Goal

Learn and execute **basic cyclic arbitrage strategies on DEX networks**.

Start simple. Two layers only:

| Layer | Role | For now |
|-------|------|---------|
| **Observer** | Read market data, detect opportunities | Quotes, pool prices, spreads |
| **Execution** | Act on findings | Swap via Gateway when profitable |

We are **not** writing smart contracts from scratch yet. **Hummingbot Gateway** is the middleware that handles chain interaction (quotes, swaps, wallets, gas).

---

## Context So Far

- Started with Hummingbot Gateway as a quote/execution middle layer — superseded by the custom observer.
- Built a full **devp2p Rust crate** from scratch: ECIES handshake, RLPx framing, discv4 UDP discovery, eth/69 Receipts decoding.
- Pivoted to **multi-chain observation** over WebSocket RPC for L2s (no p2p mempool on sequencer chains).
- Instated a **"scan everything first"** census so the long tail of AMM pools is inventoried before any filtering by liquidity or token type.
- Execution is explicitly deferred — we earn the right to act by measuring first.

---

## Architecture (Current)

The project has moved past Hummingbot and now runs a custom Rust observer that taps price data directly from the chain layer. Execution is still deferred (observe-only).

```
┌─────────────────────────────────────────────────────────────────────┐
│                        devp2p crate  (Rust)                         │
│                                                                     │
│  ┌─────────────────────────┐   ┌─────────────────────────────────┐  │
│  │   Mainnet (Ethereum)    │   │   L2s (Base, Arbitrum, …)       │  │
│  │                         │   │                                 │  │
│  │  discv4 UDP crawler     │   │  eth/ingest.rs                  │  │
│  │   → RLPx TCP sessions   │   │   one tokio task per chain      │  │
│  │   → eth/69 Receipts     │   │   eth_subscribe(newHeads+logs)  │  │
│  │   → receipt.rs decoder  │   │   over public WebSocket RPC     │  │
│  │       (Sync / V3 Swap)  │   │   (drpc / tenderly)             │  │
│  └───────────┬─────────────┘   └──────────────┬──────────────────┘  │
│              │                                │                     │
│              └──────────┬─────────────────────┘                     │
│                         ▼                                           │
│              eth/pool.rs  ─  PoolState                              │
│                │  Catalog trait (static + runtime overlay)          │
│                │  curated pools → priced PoolView                   │
│                │  all pools     → census (catalog-free inventory)   │
│                │  per-pair       DecayTracker (edges + half-life)   │
│                ▼                                                     │
│   eth/resolver.rs        eth/ledger.rs        eth/endpoint.rs       │
│   batched Multicall3     append-only CSV       endpoint rotation,   │
│   token/pool ID,         per-chain, for        jittered backoff,    │
│   layered catalog        offline decay         scope rotation       │
│                                                                     │
│              web/  ─  SSE snapshot server (:8080)                   │
│                hand-rolled JSON, zero extra crates                  │
└─────────────────────────────────────────────────────────────────────┘
                          │
          ┌───────────────▼───────────────┐
          │  observer-ui  (React / Vite)  │
          │  :5173                        │
          │  • Mainnet tab  (mempool,     │
          │    devp2p peers, V2/V3 prices)│
          │  • Multi-Chain tab            │
          │    – Pool Census (all pools)  │
          │    – Priced venues + spreads  │
          │    – Cross-chain price matrix │
          │    – Spread Decay (sortable)  │
          │    – Edge Geometry (scatter)  │
          └───────────────────────────────┘
```

### How the two ingestion paths differ

| | Mainnet | L2s |
|---|---|---|
| Transport | devp2p RLPx TCP | WebSocket RPC (`eth_subscribe`) |
| Discovery | discv4 UDP DHT | n/a — connect directly to public endpoint |
| Data | eth/69 Receipts (confirmed blocks) | `logs` + `newHeads` notifications |
| Mempool | yes — pending txs via GetPooledTransactions | no — L2s have no p2p mempool |
| Pool decoder | `receipt::parse_log` (RLP path) | `ingest::apply_log` (JSON path) |
| Shared kernel | ← `receipt::decode_event` + `PoolState` → |

### Cyclic arbitrage (the goal we're measuring toward)

A **cycle** returns to the same asset after 2+ swaps:

`USDC → WETH → AERO → USDC`

Profit exists when, after **fees + slippage + gas**, you end with more USDC than you started. We are currently in the **observe-only** phase: measure cross-venue and cross-chain price dislocations, verify the persistence thesis (do edges last 10–20 blocks on L2?), and earn the right to act by understanding the data first.

---

## Observation Roadmap

Gated, observe-only. No execution until we understand the data.

### ✅ Iteration 1 — Mainnet price truth (done)
- devp2p observer tapping confirmed Receipts for V2/V3 pool prices.
- Cross-venue spread measurement (same pair, different pools on mainnet).
- Dashboard: mempool heatmap, liquidity prices, peer distribution.

### ✅ Iteration 2 — Multi-chain + full AMM census (done)
- WebSocket ingester (`eth/ingest.rs`) for L2s: Base + Arbitrum over drpc/tenderly.
- `Catalog` trait makes price math chain-agnostic; curated table is enrichment, not allowlist.
- Catalog-free census records **every** pool emitting Sync/V3-Swap — long tail, no liquidity bias.
- Dashboard Multi-Chain tab: Pool Census panel (all discovered pools), cross-chain price matrix, spread sparklines.

### ✅ Iteration 3 — Token resolution (done)
- `eth_call token0() / token1() / fee() / decimals() / symbol()` for census pools, batched via Multicall3 (`aggregate3` with `allowFailure=true`).
- New `eth/resolver.rs`: one task per chain, dedicated WebSocket, monotonic-id JSON-RPC. Hand-rolled ABI primitives in `eth/abi.rs` (no extra crates).
- High-activity discovered pools auto-promote: at `OBSERVER_RESOLVE_MIN_UPDATES` updates, `PoolState.observe()` enqueues the address; on resolution the layered catalog overlays the static one, so the very next swap gets priced.
- Disk cache `cache/resolved-<chain>.txt` survives restarts.
- Knobs: `OBSERVER_RESOLVE=0` to disable, `OBSERVER_RESOLVE_MIN_UPDATES`, `OBSERVER_RESOLVE_BATCH`, `OBSERVER_RESOLVE_INTERVAL_MS`, `OBSERVER_RESOLVE_RETRY_COOLDOWN`, `OBSERVER_RESOLVE_CACHE_DIR`, plus the per-chain `OBSERVER_WS_<NAME>` (re-used by the resolver socket).

### ✅ Iteration 4 — Price decay measurement (done)
- In-memory `DecayTracker` per address-pair (`eth/pool.rs`): rolling 30-sample
  spread history, 50-edge closed-edge ring, `samples` (evidence count) and
  `last_change_ms` (recency). Stale trackers (no ≥ 2-venue activity for 5 min)
  are evicted.
- Address-keyed grouping kills symbol-collision phantom pairs (USDC.e vs native USDC,
  multiple "ARB"s); colliding display labels get a short two-address hex tag.
- Append-only CSV ledger per chain (`eth/ledger.rs`); `analysis/decay.py` does
  block-level offline half-life computation, stdlib only.
- Dashboard: sortable Spread Decay table (Obs + Age columns, 3-tier freshness
  colouring); Edge Geometry scatter (median bps × half-life × edge count,
  log-log, hover + click-to-pin interactions, collision-aware labels).

### 🔲 Iteration 5 — Cross-chain discrepancy (netted)
- Same asset on 2+ chains: measure raw spread, then net against realistic bridge cost / time.
- Synchronous (pre-positioned inventory) vs async (bridge) path comparison.
- Output: "actionable gap" metric — how often does the net edge exceed round-trip cost?

### 🔲 Later — Execution (gated)
Only after Iterations 3–5 produce clear, repeatable edges. Constraints: L2-only, long-tail pairs, public RPC is fine, no mainnet latency games, no sandwiching, no CEX-DEX.

---

## Technical Docs

| Doc | What's in it |
|-----|-------------|
| [`docs/DISCOVERY_HLD.md`](docs/DISCOVERY_HLD.md) | High-level design: observation model per chain, two-layer price model (census + priced), data flow, module map, design principles, what we explicitly don't do. |
| [`docs/DISCOVERY_LLD.md`](docs/DISCOVERY_LLD.md) | Low-level design: task topology, RLPx + discv4 protocol details, event decoder, `PoolState` internals, ingester / resolver / decay state machines, endpoint pool + scope rotation, web layer. |
| [`devp2p/DISCOVERY.md`](devp2p/DISCOVERY.md) | Focused low-level design of the discv4 discovery backend: packet framing, bonding state machine, ENR filter design, sequence diagrams. |
| [`analysis/plan.md`](analysis/plan.md) | Multi-chain observation plan: architectural pivot rationale, per-chain data availability table, DEX coverage, cross-chain framing, iteration roadmap, non-goals. |

---

## Known Issues / Fix Later

- **Graceful shutdown on SIGTERM is unreliable.** The observer handles Ctrl-C (SIGINT) cleanly — it signals all sessions, sends Disconnect, drains under a deadline, prints a final report, and persists the peer cache. A SIGTERM handler is also wired (`tokio::signal::unix` for `kill` / `timeout` / IDE stop), but in sandboxed test runs SIGTERM still terminated the process without running the graceful path (likely a PID-namespace / target-dir artifact of the test sandbox rather than the app). Blanket fix accepted for now; revisit to confirm SIGTERM triggers the graceful path in a normal terminal, and consider a single unified shutdown future. Prefer Ctrl-C to stop the observer until then.
- **ENR mainnet filter (`OBSERVER_ENR_FILTER`) is too strict in practice.** With it on, most discv4 nodes don't answer EIP-868 ENRRequest, so almost nothing passes the fork-id filter and mainnet peer supply drops (often just the chain-follower). With it **off** (the default), we get real mainnet mempool peers and tx flow — mainnet-only is still enforced by dropping non-mainnet peers at the Status step. Turn the filter on for experiments with `OBSERVER_ENR_FILTER=1`; harden it later (ENRRequest timeouts/retries, accept nodes without an `eth` ENR entry via Status fallback) before making it the default.

---

## Glossary

| Term | Meaning |
|------|---------|
| **DEX** | Decentralized exchange; trades via smart contracts / pools. |
| **Cyclic arb** | Profit from a closed loop of swaps (A→B→C→A). |
| **devp2p** | Ethereum's p2p networking stack: discv4 (UDP peer discovery) + RLPx (TCP encrypted sessions) + eth wire protocol. |
| **Catalog** | Per-chain trait (`pool_info` + `token`) that supplies symbols/decimals to `PoolState`. Curated chains ship a static `Catalog`; discovered pools get none until token resolution. |
| **Census** | The catalog-free pool inventory: every address emitting a `Sync`/V3-`Swap`, ranked by activity. Enrichment (symbols, prices) is layered on top. |
| **Sync** | Uniswap V2-style event: emitted after every trade with updated pool reserves. |
| **V3 Swap** | Uniswap V3-style event: carries `sqrtPriceX96` instead of reserves. |
| **Spread** | Price difference between two venues quoting the same pair, in basis points (bps). A spread > round-trip fee is a potential arb edge. |
| **Quote** | Simulated swap output at current pool state (not yet executed). |

---

## Log

| Date | Note |
|------|------|
| 2026-05-29 | Project started. Goal: learn cyclic DEX arb via Hummingbot Observer + Execution layers; backtest before live; The Graph deferred. |
| 2026-05-31 | devp2p crate reorganized into crypto/ rlpx/ eth/ modules. Added a thin mempool observer: fetch announced tx bodies (GetPooledTransactions) + watch broadcasts, Tier 0 decode, tag `to` via a small router/bridge/token label table, and print a periodic activity heatmap. Deliberately no deep ABI/calldata decode or sender recovery yet. |
| 2026-05-31 | Added discv4 UDP discovery (minimal harvester: Ping/Pong bonding + random-target FindNode -> Neighbors, leaf node) feeding a candidate stream. Reworked main into a supervisor running up to 12 concurrent RLPx sessions into one shared, dedup'd activity heatmap, with graceful Disconnect-on-shutdown drained under a deadline. NEXT (deferred): full Kademlia routing table (256 buckets, iterative alpha=3 lookups + refresh) and EIP-2124/EIP-1459 pre-filtering so we stop wasting dials on non-mainnet (BSC/testnet) nodes also present in discv4. |
| 2026-06-01 | Added a decoupled observer dashboard: snapshot-driven SSE data server in `devp2p/src/web/` (zero new backend crates, hand-rolled JSON, CORS) + a React/Vite/Tremor SPA in `observer-ui/` (mempool heatmap, liquidity prices/deltas, cross-venue spreads, per-peer parallelism, chain/client buckets). Backend hot paths untouched. |
| 2026-06-01 | Made the observer mainnet-only: drop non-mainnet peers immediately after Status (frees the slot), raised concurrent sessions 12 -> 40, added a file-based peer cache (`peers_cache.txt`, enode URLs) that reseeds mainnet peers on restart, and an EIP-868 ENR fork-id discovery filter (`OBSERVER_ENR_FILTER`, default **off** — see Known Issues) that can crawl only the mainnet subgraph when enabled. See Known Issues re: ENR strictness and SIGTERM. Cross-chain/testnet observation deferred to its own phase (needs per-chain Status/genesis/forkid + per-chain pool tables). |
| 2026-06-01 | Added `devp2p/DISCOVERY.md`: low-level design doc for the discovery backend in research-paper format (intro, related work, protocol details, state machine, sequence diagrams, experiments/observations, design trade-offs, future work, references). |
| 2026-06-01 | Live-observation window + research pass (`analysis/`): time-series sampler over `/snapshot`, analyzer (spread-vs-fee-floor, gas market, pool staleness). Finding: tracked V2/Sushi pools are low-volume relics whose cross-venue "spreads" are staleness artifacts that never clear the 60 bps round-trip fee floor — real flow is on V3/V4/aggregators we don't yet decode, and we observe ~1 block behind. Consolidated V2/V3/V4/Curve/Balancer mechanics + MEV/LVR research into `analysis/PLAN.md`: an observe-only, multi-day, gated plan (fresh V3/V4/Curve prices → big-dog pending-swap detection → paper PnL), explicitly no execution and no sandwiching. |
| 2026-06-01 | Multi-chain pivot (plan Iteration 2): observe non-mainnet chains over public WebSocket RPC, since L2s have no p2p mempool. New `eth/ingest.rs` subscribes to `eth_subscribe(newHeads + logs)` and reuses the existing `receipt::decode_event` + `PoolState` price math via a small per-chain `Catalog` seam (`eth/chains.rs`); mainnet stays on devp2p, untouched (default `Catalog` = `labels`). Added Base (Uniswap V3 + Aerodrome Slipstream WETH/USDC) and a `chains[]` snapshot section. Live result: both venues priced, cross-venue spread ~0.7 bps. Finding: `publicnode` honors `newHeads` and the log *address* filter only intermittently (topic filters are ignored), so the ingester filters by address and the decoder drops non-Sync/V3-Swap logs; `OBSERVER_WS_FILTER={}` (unfiltered) is the reliable fallback there, and `OBSERVER_WS_BASE` points at a self-hosted/better node. |
| 2026-06-01 | Added Arbitrum + Optimism `ChainSpec`s (native-USDC Uniswap V3 WETH/USDC, standard V3 `Swap`). Finding: `publicnode` withholds `logs` subscriptions entirely on some L2s (serves only `newHeads`) — fatal for a log-driven observer; switched default endpoints to drpc/tenderly, which stream the full firehose (Base ~280 logs/s, Arbitrum ~24/s). Optimism publicnode delivers zero logs even unfiltered; left configured but off by default. |
| 2026-06-01 | "Scan everything first" census (plan Iteration 2 breadth): the curated `chains.rs`/`labels` table is now an *enrichment* layer, not an allowlist. `PoolState` keeps a catalog-free `discovered` map keyed by every address emitting a Sync/V3-Swap (recorded in `update_v2/v3` before the curated-pricing attempt), so the whole AMM surface — long tail included, no liquidity bias — is inventoried; curated pools just get symbols/decimals/price on top. Ingester now defaults to **unfiltered** logs (`OBSERVER_WS_FILTER` narrows). Snapshot gains a `census` block (cardinality, V2/V3 split, events, top-by-activity) on mainnet + each chain; dashboard Multi-Chain tab shows a "Pool Census" panel. Live (~40s): mainnet 62, Base 146 (129 V3), Arbitrum 23 pools — vs 1–2 curated each. Token/decimals resolution via `eth_call` to promote discovered → priced is the Phase-2 follow-up. Census map is unbounded by design (reports its own size); cap later if RSS warrants. |
| 2026-06-02 | Dashboard filtering + sorting: Multi-Chain tab gains a compact two-row filter bar (chain chips, kind toggle, free-text search, min-spread threshold, cross-chain-only + resolved-only toggles) and a sortable "Most active pools" table with column tooltips, freshness dots, and "show more" pagination cycling through 16 → 50 → 200 → all. `overflow-x: hidden` added to the root container so horizontal overflow in narrow/embedded Chromium viewports (e.g. Cursor IDE preview) does not kill vertical scrolling; filter bar split into two explicit rows so it stays coherent below ~600 px without flex-wrap fighting. |
| 2026-06-02 | Reliability pass after a soak-test wedge (drpc rate-limit + synchronized retries starving the runtime). Address-keyed spread + decay grouping in `pool.rs` so colliding tickers (USDC.e vs native-USDC, multiple "ARB"s) stop fusing into phantom pairs; the display label gets a short two-address hex tag only when two address-pairs would otherwise render the same string. Stale `DecayTracker` eviction (5-min idle) so pairs that fall below 2 active venues stop showing as ghost rows. New shared `eth/endpoint.rs`: `EndpointPool` (cyclic per-chain WS URL list, advances on failure, resets on a healthy session ≥ 5 min), `jittered_backoff` (±25 % so chains don't lock-step into the same rate-limit window), `parse_scope_rotation`. `ChainSpec` now carries `default_ws_list: &'static [&'static str]` (drpc + publicnode + native gateway per L2; both ingester and resolver use it). Resolver default pacing relaxed 500 ms → 2000 ms (= ~15 resolutions/s sustained at batch=30) — irrelevant for measurement and long-tail edges, opt back in via `OBSERVER_RESOLVE_INTERVAL_MS`. Optional subscription-scope rotation: `OBSERVER_WS_SCOPE_ROTATION=50:10` flips the logs subscription between the full firehose and a curated-only filter on a 60 s cycle, mid-session, by `eth_unsubscribe` + new `eth_subscribe`. Live verification: Base auto-rolled drpc → publicnode on first 429, Arbitrum and Base both cycled `scope -> filtered / -> unfiltered`, decay-row duplicates went 2 → 0. New dashboard panel `EdgeGeometryPanel` (SVG scatter: median peak bps × median half-life × edge count, colored by chain) lands the long-tail visualization. Skipped: free-tier API keys (defeats the point), self-hosted node (deferred), split ingester/resolver endpoints (no benefit over rotation). |
| 2026-06-02 | Iteration 3 — token-ID resolution + auto-promotion. New `eth/resolver.rs` (per-chain task, dedicated WS, monotonic-id JSON-RPC) + `eth/abi.rs` (hand-rolled keccak-4 selectors, `aggregate3` encode/decode, string-then-bytes32 symbol fallback — no extra crates beyond `sha3`/`serde_json` already present). `PoolState` gains a layered catalog: a runtime `resolved_pools`/`resolved_tokens` overlay consulted before the static `Catalog`, populated by `register_pool`/`register_token`. `observe()` enqueues any non-curated address that crosses `OBSERVER_RESOLVE_MIN_UPDATES` (default 2) on a `mpsc` to the resolver; the resolver batches up to `OBSERVER_RESOLVE_BATCH` pools per Multicall3 `aggregate3` (default 30), runs two phases per cycle (token0/token1/fee, then decimals/symbol for newly seen tokens), `allowFailure=true` per call so V2 pools (no `fee()`, defaulted to 30 bps) and bytes32-symbol tokens (MKR-style) degrade gracefully. Fee decoded as hundredths-of-a-bip ÷ 100 → bps. Disk cache `cache/resolved-<chain>.txt` is one record per line (token / pool), loaded *before* tasks spawn so re-runs skip resolution. Three-strike failure cap → permafail set. Snapshot adds `census.resolved/unresolved/pending` plus a per-pool `pair` label; UI shows "Resolved" + "Pending" columns and a "Pair" column in the most-active-pools table. Live smoke (~75 s, fresh cache): 207 resolutions — mainnet 56/205 (devp2p path, real long-tail labels: WETH/ASTEROID, WETH/DOGEA, WETH/LQTY, USDC/USDT 30bps), Base 97/186 (CTR, ZORA, BNKR, PESHI, USDbC), Arbitrum 61/143 (ARB, PENDLE, ZRO, weETH, tBTC, cbBTC). Caveat: a single drpc.org WS endpoint can hit rate-limit when ingester + resolver share it (Base saw "Too many request"); cache warm-up + per-chain `OBSERVER_WS_<NAME>` override are the safety valves. |
