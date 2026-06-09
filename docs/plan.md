# Multi-Chain Observation + Cross-Chain Arbitrage — Plan

> Living doc. **Observe-first, public-infra-only.** No execution, no funds, no
> signing yet (decided earlier: too many unknowns; earn the right by measuring).
> This plan extends the observer from Ethereum-mainnet-only to a multi-chain
> price-truth instrument, and frames the cross-chain arbitrage we will *measure*
> (not yet trade). Supersedes the previous single-chain `PLAN.md`.

Tenets, in priority order:

1. **Add value to the network** — bias to good MEV (backrun/arbitrage that
   restores price). Never sandwich.
2. **Make money from arbitrage** — only after measurement proves a real,
   fee-and-gas-and-bridge-clearing edge.
3. **Do not exploit retail. Exploit only the big dogs** — only ever react to
   large dislocations / aggregator flow; never target small wallets; never
   front-run.

---

## Why go multi-chain (what mainnet taught us)

The mainnet window proved, with fresh V3 prices, that **blue-chip L1 spreads
stay arbed to within fees** (WETH/USDC fresh spread ~26 bps vs a 35 bps floor —
never cleared). Combined with the literature and our trader-layer doc, the
frontier is clearly **(a) long-tail / multi-hop cycles** and **(b) cheaper L2s
where competition is thinner and mispricings persist 10–20 blocks**. That
persistence is the whole reason a non-co-located, public-infra observer can play:
when an edge lives 10–20 blocks, latency stops being decisive.

---

## Hard reality: how we observe each chain (public infra only)

**L2s have no p2p mempool.** Our mainnet devp2p approach (RLPx sessions, sniff
gossip) **does not port**. Transactions go to a centralized sequencer. The free,
public equivalents:

| Chain(s) | Pre-confirmation signal (free) | Confirmed signal (free) | Execution |
|----------|-------------------------------|--------------------------|-----------|
| Ethereum L1 | devp2p mempool (what we have) | receipts / `eth_subscribe logs` | needs private relay (Flashbots) |
| Arbitrum | **sequencer feed** (WS :9642 off a local relay) — accepted, FCFS, no reordering | `eth_subscribe logs/newHeads` (~0.25s) | public RPC `eth_sendRawTransaction`; **FCFS, can't bid priority** |
| Base / OP / Superchain | `newPendingTransactions` (degraded, sequencer-downstream) + **Flashblocks** (200ms) | `eth_subscribe logs/newHeads` (~2s) | public RPC; OP Stack has priority fees (PGA) |
| BSC / Polygon / Avalanche (alt-L1/EVM) | p2p mempool exists (devp2p, like mainnet) | `eth_subscribe logs` | public RPC |

**Architectural consequence:** the multi-chain observer is **RPC/WebSocket-driven**
(`eth_subscribe` to `logs` + `newHeads`), not devp2p. This matches the trader
doc's "Data Streamer leverages gRPC and WebSockets." The devp2p crate stays as
the mainnet mempool feed; new chains come in via a WS log-subscription ingester.

**The unlock that stays free:** self-host nodes (Nitro / op-geth are open source)
→ local sequencer feed + low-latency local RPC, no per-call paywall. Cost = a VPS.

**Public-only ceiling (honest):** enough for *all* observation, and realistically
for *long-tail / complex-cycle* execution later. **Not** enough for mainstream-pair
latency races (co-located bots win) or CEX-DEX (needs CEX inventory + private flow).

---

## Candidate chain set (initial observation targets)

Ranked by fit for a public-infra, long-tail-leaning observer. (TVL/volume per
2026 research; treat as directional, re-confirm live.)

| Chain | Why include | Dominant DEXes | Notes for us |
|-------|-------------|----------------|--------------|
| **Arbitrum** | deepest L2 liquidity; fragmented DEX mix → cross-venue spreads | Uniswap V3, **Camelot** (V3-style), GMX, Curve | FCFS sequencer; long-tail less contested than WETH/USDC |
| **Base** | huge volume, ve(3,3) hub distinct from Uniswap | **Aerodrome** (ve(3,3): stable=Curve-math, vol=xy=k, CL=V3-style), Uniswap | Flashblocks 200ms; Aerodrome vs Uniswap = real cross-venue pairs |
| **Optimism** | Superchain; ve(3,3) | **Velodrome** (→ merging into "Aero"), Uniswap, Curve | similar to Base |
| **BSC** | very deep volume; **has a real p2p mempool** (devp2p ports!) | **PancakeSwap** (V2/V3), Uniswap | our devp2p code largely reusable; PancakeSwap ~85% share |
| **zkSync Era** | trader doc flags ~0.25% MAV — extensive unexploited disparities | Uniswap forks, SyncSwap | ZK rollup; thinner liquidity = wider spreads |
| **Polygon PoS** | mature, EVM, p2p mempool | Uniswap V3, QuickSwap, Curve | cheap; lower competition than top L2s |
| **Avalanche** | re-entered top-10 DEX volume | **Trader Joe** (Liquidity Book — *not* V2/V3!), Uniswap, Curve | LB needs a new decoder (bin liquidity) |
| **Emerging: Berachain / Monad / Unichain / Sonic** | low-competition frontier, shallow liquidity | chain-native + Uniswap | highest edge / least mature; observe opportunistically |

Deliberately **out of initial scope:** Solana (non-EVM — Orca/Raydium/Meteora;
different VM, different ingestion, big separate effort) and Hyperliquid (order-book L1).

---

## DEX coverage: what our decoders already handle vs. what's new

- **Reusable now:** Uniswap **V2** forks (`Sync` → reserves) and Uniswap **V3**
  forks (`Swap` → `sqrtPriceX96`) — which already covers PancakeSwap V2/V3,
  Camelot V3, Aerodrome/Velodrome CL & volatile pools, QuickSwap, SushiSwap, etc.
- **New decoders to add (gated, later iterations):**
  - **Curve / StableSwap** `TokenExchange` (and ve(3,3) *stable* pools that use
    Curve math) — needs the amplified invariant, not a simple ratio.
  - **Uniswap V4** `Swap` from the singleton `PoolManager` (keyed by `poolId`).
  - **Trader Joe Liquidity Book** (bin-based) — Avalanche; distinct model.
  - **Balancer** weighted pools (optional).

---

## Cross-chain arbitrage — what we will *measure* (not yet trade)

Two mechanics (from 2026 research; ~242k cross-chain arbs / $868M over a year,
~67% inventory-based settling in ~9s, the rest bridge-based at ~240s):

| | Synchronous (intent/solver) | Asynchronous (classic bridge) |
|---|---|---|
| Rails | Across, deBridge DLN, Mayan | Stargate, Wormhole, Synapse, LayerZero |
| Settle | 5–30s | 5–60 min |
| Capital risk | low (atomic-ish) | high (directional during transit) |
| Edge | latency + working capital | spread-reading + timing |
| Return/arb | 0.05–0.4% | 0.3–2.5% (when it works) |

**The binding constraint is inventory, not access:** you pre-position capital on
each chain and rebalance asynchronously; bridges add latency + real loss risk.
That's why cross-chain stays *measurement-only* for us until we have a multi-day
edge dataset and a funding decision.

---

## Plan: observation iterations (no execution)

Gated; each only proceeds when the prior is measured. Hot paths stay isolated.

### ✅ Iteration 2 — RPC/WS multi-chain price ingester + full AMM census
- `eth/ingest.rs`: one tokio task per chain, `eth_subscribe(logs+newHeads)` over
  public WebSocket RPC, reusing `receipt::decode_event` + `PoolState`.
- Base (Aerodrome + Uniswap) + Arbitrum live; Optimism configured but off
  (drpc delivers zero logs unfiltered — leave for later).
- Catalog-free census: every address emitting Sync/V3-Swap recorded before the
  curated-pricing step — long tail, no liquidity bias. Live: ~62 mainnet,
  ~146 Base, ~143 Arbitrum pools discovered in under 2 min on a warm cache.
- Dashboard Multi-Chain tab: Pool Census panel, cross-chain price matrix,
  spread sparklines, chain status, filter/sort bar.

### ✅ Iteration 3 — Token resolution + auto-promotion
- `eth/abi.rs` + `eth/resolver.rs`: per-chain task, dedicated WS, batched
  `aggregate3` Multicall3 calls for `token0/token1/fee/decimals/symbol`.
  Hand-rolled ABI — no extra crates. `allowFailure=true` so V2 pools (no `fee()`)
  and bytes32-symbol tokens (MKR-style) degrade gracefully.
- Layered catalog: runtime `resolved_pools/tokens` overlay on top of the static
  `Catalog`; non-curated pools auto-enqueue at `OBSERVER_RESOLVE_MIN_UPDATES`
  updates. Disk cache survives restarts.
- Live smoke (75 s, fresh cache): 207 resolutions across 3 chains; real long-tail
  labels: WETH/ASTEROID, WETH/LQTY, ZORA, BNKR, ARB, PENDLE, weETH, cbBTC.

### ✅ Iteration 4 — Intra-chain edge measurement (per chain)
- `PoolState` carries a per-pair `DecayTracker` (in-memory, address-keyed so
  bridged vs native token variants don't collide into phantom pairs). Each
  second of live tracking pushes one sample; an "edge" is a run of seconds with
  spread > fee floor, closed edges store `(duration, peak_bps)` in a 50-deep
  ring buffer. Stale trackers (no live ≥ 2-venue group for 5 min) are evicted.
- Append-only CSV ledger (`devp2p/src/eth/ledger.rs`, one file per chain) writes
  every priced update — wall-clock, block, chain, pair, pool, raw price, fee bps —
  for offline block-level half-life analysis (`analysis/decay.py`, stdlib only).
- Dashboard: live **Spread Decay** table (sortable on every column, with `Obs`
  and `Age` columns for evidence/freshness) + **Edge Geometry** scatter plot
  (median bps × median half-life × edge count, log-log, interactive — hover for
  stats, click to pin a detail card). Both panels share address-keyed grouping
  with the backend, so symbol collisions can never produce phantom rows.
- Live data on Base + Arbitrum is now generating real edges in the 1–100 bps,
  10s–10 min range — the 10–20-block persistence thesis is observable.

### ✅ Iteration 4½ — Rolling window, token graph, cycles + spreads (observation only)
- 45-min rolling price window per chain (`eth/window.rs`, `OBSERVER_WINDOW_MS`):
  latest price/depth per pool, fed from `PoolState::apply()` via channel.
- Cross-chain token graph: nodes are `(chain, token)`, pools contribute two
  fee-adjusted edges (`-ln((1-fee)·rate)` weights); `merge_graphs()` joins chains
  with synthetic bridge edges (whitelisted symbols only, `OBSERVER_BRIDGE_FEE_BPS`).
- Cycle detector (`eth/graph.rs`): canonical-start DFS ≤ 5 hops, dense-index hot
  loop (full 3-chain search ~25 ms). In-chain + cross-chain (bridge-netted) cycles.
- Two-venue inventory spreads (`eth/spreads.rs`): same canonical pair on two
  venues, reported as `gross_bps` (simultaneous execution, pool fees only) and
  `net_bps` (minus one bridge round-trip for the eventual inventory rebalance).
- HTTP: `/graph`, `/cycles`, `/spreads` (merged, cross-chain), per-chain variants.

### 🔲 Iteration 5 — Cross-chain discrepancy measurement (no trading)
- Same asset priced across 2+ chains: log the raw spread, net against a realistic
  bridge/solver cost model (Across sync ~5-30s, Stargate async ~240s, CCTP ~15min).
  Record would-be MAV per opportunity without ever executing.
- We already see cross-chain spreads in the price matrix; this iteration makes the
  measurement rigorous: timestamps aligned to block finality, cost subtracted,
  "actionable gap" flagged.
- **Decision gate:** if multi-day data shows repeatable net-positive edges at
  realistic size, this is where the inventory + execution planning starts.

### 🔲 Iteration 6 — CEX edges + funding/basis (future)
- **CEX–DEX arbitrage data**: one CEX bookTicker WS feed (e.g. Binance) emitting
  `WindowSample`s into the same window; CEX venues become graph edges
  (deposit/withdraw replacing bridge edges), so `/cycles` and `/spreads` cover
  CEX–DEX with zero algorithm changes. Inventory-based execution via Hummingbot
  connectors when the execution phase starts.
- **Funding-rate / basis arb**: long DEX spot vs short CEX perp, harvesting
  funding. Needs perp funding-rate feeds; execution side comes free with
  Hummingbot's perp connectors. Data collection first, same observe-only gate.

### Infra / reliability (alongside all iterations)
- ✅ **Endpoint rotation**: `eth/endpoint.rs::EndpointPool` cycles through a
  per-chain list of WS URLs (drpc + publicnode + native gateway). Advances on
  session failure; resets to head after a session lasts ≥ 5 min ("healthy").
  One provider 429'ing no longer kills the chain.
- ✅ **Jittered backoff**: reconnect delay has ±25 % randomness, capped at 60 s.
  Multiple chains' retries no longer lock-step into the same rate-limit window.
- ✅ **Scope rotation** (opt-in via `OBSERVER_WS_SCOPE_ROTATION=50:10`): mid-session,
  the logs subscription flips between the full firehose and a curated-pool-only
  filter on a configurable cycle. Trades discovery latency for sustained traffic.
- ✅ **Time-series persistence**: per-chain append-only CSV (`ledger/<chain>.csv`),
  flushed every 64 rows. Captured for the decay analyzer; SQLite deferred.
- 🔲 **Kademlia routing table** (mainnet): replace the random-walk harvester with
  a proper 256-bucket k-table + iterative alpha=3 lookups so mainnet peer supply
  is stable without the ENR filter crutch.
- 🔲 **Self-hosted nodes**: op-geth (Base/OP) + Nitro (Arbitrum) eliminate per-call
  rate limits and give local sequencer feed access. VPS cost only; no paywall.
- 🔲 **Mainnet over WS** (open): the devp2p chain-follower is post-Merge-fragile —
  block gossip is sparse on EL, so the follower stalls when its block-pushing peers
  churn out. Adding mainnet as a WS chain (same `ChainSpec` path as Base/Arbitrum)
  would give a deterministic block clock + pool updates and keep the devp2p crate
  for what it's still good at (mempool gossip).
- 🔲 **V3 full liquidity-distribution fetcher** (depth accuracy): the dashboard
  Depth column and the reserves ledger today expose V3 *virtual reserves at the
  active tick* (`L·2⁹⁶/√P`, `L·√P/2⁹⁶`) — correct for small/medium trades that
  don't cross a tick boundary, but blind to liquidity in adjacent ranges. For
  accurate slippage on larger trades and proper cycle-replay across thin V3 pools
  we need the **tick-bitmap profile**: per pool, `tickBitmap(wordPos)` over a
  window around the current tick, plus `ticks(t).liquidityNet/Gross` for every
  initialized tick in range. Multicall3 batching (~5–20 calls/pool) and a cache
  invalidated by `Mint`/`Burn` events keeps it cheap. Defer until trade-size
  modelling demands it; until then the active-tick number is the honest depth
  available to small actors and the UI tooltip flags the caveat.

---

## Explicit non-goals (for now)

- **No execution, funds, signing, or bundles** — any chain. Revisit only after
  Iterations 4–5 produce a convincing multi-day edge + an inventory/funding plan.
- **No sandwiching, ever** (tenet 3).
- **No mainstream-pair latency racing** (co-located bots win). CEX-DEX moves from
  non-goal to data-collection-only in Iteration 6 (execution still gated).
- **No Solana / non-EVM** in this phase (separate VM + ingestion effort).

---

## Open questions to resolve by observing

**Already partially answered:**
- Public RPC (drpc/tenderly) does deliver the full log firehose on Base +
  Arbitrum — ~280 logs/s and ~24/s respectively. Rate limits appear when ingester
  + resolver share the same endpoint; a second per-chain WS URL (`OBSERVER_WS_<NAME>`)
  is the fix, and self-hosting eliminates it entirely.
- Token resolution via Multicall3 is practical: 207 resolutions in 75 s on a
  cold cache; warm restarts skip all of it. Long-tail labels are useful and real.

**Partially answered (Iteration 4 data, ongoing):**
- Long-tail edges on Base + Arbitrum *do* persist for tens of seconds to minutes
  — the Edge Geometry plot now shows clear standouts in the high-bps + high-
  half-life corner. Whether they reliably clear fee+gas at executable size needs
  multi-day data and a gas-cost model.
- Which chain offers the best edge-per-unit-effort: too early. Both chains are
  generating edges; ranking needs a stable observation window.

**Still open (Iteration 5+):**
- How much does self-hosted RPC latency vs public RPC change what we catch
  (especially for short-lived edges < 5 blocks)?
- For cross-chain: are the raw spreads we already see in the matrix large and
  frequent enough to beat realistic bridge cost + directional risk at small size?
- How complete is Base Flashblocks pre-confirmation view vs just `newHeads`?

---

## Appendix — references for implementation

**Free signal sources:** Arbitrum sequencer feed (`wss` :9642 via local relay,
`docs.arbitrum.io/run-arbitrum-node/sequencer/read-sequencer-feed`); Base/OP
`eth_subscribe(logs|newHeads|newPendingTransactions)`, Base Flashblocks (200ms),
`optimism_syncStatus`; BSC/Polygon/Avalanche standard `eth_subscribe`.

**Event topic0 (verify against live logs before trusting):**

| Event | topic0 |
|-------|--------|
| V2 `Sync(uint112,uint112)` | `1c411e9a…fffbbad1` (verified in code) |
| V3 `Swap(...sqrtPriceX96...)` | `0xc42079f9…fbcca67` (verified live) |
| V4 `Swap(id,...,fee)` | verify |
| Curve `TokenExchange(address,int128,uint256,int128,uint256)` | verify |
| Balancer `Swap(bytes32,address,address,uint256,uint256)` | verify |

**Bridges/solvers (for cross-chain cost modelling):** Across (USDC, EVM, fast),
Stargate (USDC+USDT, more chains), deBridge DLN / Mayan (incl. Solana), CCTP
(burn-and-mint, ~15–20 min). Inventory + netting is how solvers avoid per-tx
bridging.

**Downstream trader layer:** see `Cyclic Arbitrage Strategy Viability Analysis`
— line-graph + Modified Bellman-Ford cycle detection, Marginal Price Optimization
for sizing, native-Rust (`alloy`) execution, atomic revert-protected contract.
Context for where this observation feeds; not in scope to build here.
