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

### Iteration 2 — RPC/WS multi-chain price ingester (the architectural pivot)
- New module: subscribe via WebSocket `eth_subscribe("logs")` + `"newHeads"` to
  one chain (start: **Base** — cheap, fast, Aerodrome+Uniswap give cross-venue
  pairs). Decode `Sync`/V3 `Swap` (reuse existing decoders), feed the same
  `PoolState` shape, expose in the snapshot keyed by chain.
- Public RPC first; document a self-host path (op-geth) for latency/no-paywall.
- **Success:** fresh per-chain prices for ≥1 pair on Base, same fee-aware,
  freshness-filtered analysis we run on mainnet.

### Iteration 3 — Breadth: add chains + venues
- Add Arbitrum (sequencer feed for pre-confirmation; logs for state), Optimism,
  BSC (can reuse devp2p mempool), zkSync Era, Polygon.
- Add Curve `TokenExchange` and ve(3,3) stable-pool math; later V4 / Trader Joe LB.
- **Success:** per-pair fresh prices across chains/venues; a unified cross-chain
  price table.

### Iteration 4 — Intra-chain edge measurement (per chain)
- Reuse the fresh-spread-vs-fee-floor analyzer per chain; record **MAV**
  (max per discrepancy, not per-block sum — avoids ~5× overcount) and decay
  (how many blocks an edge persists). Long-tail focus.
- **Success:** an honest per-chain dataset: where, how often, how big, how long
  edges clear fees+gas — testing the 10–20-block persistence thesis on our data.

### Iteration 5 — Cross-chain discrepancy measurement (no trading)
- For the same asset priced on multiple chains, log the cross-chain spread and
  net it against **realistic** bridge/solver cost + latency models (synchronous
  vs async). Record would-be MAV per opportunity.
- **Success:** a multi-day cross-chain edge dataset and a clear-eyed read on
  whether inventory-based cross-chain arb would clear for a small operator.

### Infra / reliability (alongside)
- Promote the **Kademlia discovery routing-table** fix (mainnet peer starvation).
- Per-chain config (RPC/WS endpoints, genesis/forkid where devp2p applies, pool
  tables with fee tiers), persisted time series per chain for cross-day compares.
- Health/staleness monitoring per chain (sequencer stalls, RPC gaps).

---

## Explicit non-goals (for now)

- **No execution, funds, signing, or bundles** — any chain. Revisit only after
  Iterations 4–5 produce a convincing multi-day edge + an inventory/funding plan.
- **No sandwiching, ever** (tenet 3).
- **No mainstream-pair latency racing** (co-located bots win) and **no CEX-DEX**
  (needs CEX inventory + private orderflow we don't have).
- **No Solana / non-EVM** in this phase (separate VM + ingestion effort).

---

## Open questions to resolve by observing

- On L2s, with fresh prices, do long-tail / multi-hop cycles clear fees+gas, and
  for how many blocks do they persist (does the 10–20-block thesis hold in *our*
  data)?
- Which chain offers the best edge-per-unit-effort for a public-infra observer
  (Arbitrum long-tail? Base Aerodrome-vs-Uniswap? zkSync wide spreads?)?
- How much does public-RPC latency vs a self-hosted node change what we'd catch?
- For cross-chain: are inventory-based discrepancies large/frequent enough to
  beat realistic bridge cost + directional risk at small size?
- How complete is each chain's pre-confirmation view on free infra (Arbitrum
  feed vs Base Flashblocks vs OP pending)?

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
