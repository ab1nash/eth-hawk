# DEX Observer — Low-Level Design

*hello-eth · devp2p crate*

> **Upstream:** `analysis/design.md` (HLD). Read that first for the "what" and
> "why"; this document covers the "how" — wire formats, state machines, data
> structures, concurrency model, and per-subsystem design decisions. The two
> documents are intentionally consistent: anything stated here that contradicts
> the HLD is a bug in this document.

---

## Abstract

The observer is a single Rust process built on `tokio`. It maintains concurrent
RLPx peer sessions on Ethereum mainnet (for mempool and receipt observation) and
parallel WebSocket subscriptions on L2 chains (for post-confirmation price
signals), feeds all decoded events into per-chain `PoolState` instances, and
serves a live JSON snapshot to a React dashboard via SSE. This document details
every subsystem: protocol framing, state machines, data structures, algorithms,
concurrency wiring, and the design decisions behind each.

---

## 1. Task Topology and Shared State

The process runs the following long-lived tokio tasks, all under a single
`watch::channel` shutdown signal:

```
main.rs
  │
  ├─► discv4::run(...)              UDP event loop; feeds cand_tx
  │
  ├─► supervisor loop               dials candidates; manages JoinSet of sessions
  │     └─► session::run(...)  ×N   one RLPx TCP session per peer
  │
  ├─► chain::follow(...)            block clock; fetches receipts
  │
  ├─► ingest::run(spec, state) ×M   one WebSocket ingester per L2 chain
  │
  └─► web::server::serve(...)       HTTP/SSE snapshot server
```

**Shared state layout:**

```
Arc<Mutex<Activity>>       mempool heatmap (observer.rs)
Arc<Mutex<TimeSync>>       first-seen latency gauge + stale-peer verdicts (timesync.rs)
Arc<Mutex<PoolState>>      mainnet priced pools + census (pool.rs)
Arc<Mutex<PeerRegistry>>   connected peer info (session.rs → web)
Arc<DiscoveryStats>        atomic counters: active/queued/dialed (discv4 → web)
Registry (Arc<Vec<ChainPools>>)
  └─ ChainPools { spec, Arc<Mutex<PoolState>> }  one per L2 chain
```

The web server holds `WebShared` — a struct of clones of the Arcs above — and
snapshots them on each SSE tick without blocking any writer. No task writes to
another task's primary state.

---

## 2. Peer Discovery — discv4

### 2.1 Purpose

Find dialable Ethereum mainnet peers. The rest of the system is useless without
an initial peer set; discv4 is the bootstrap mechanism.

### 2.2 Wire Protocol

Every UDP datagram has the fixed layout:

```
 offset  0        32               97   98
 ┌───────────────┬────────────────┬────┬─────────────────┐
 │  hash (32 B)  │  sig (65 B)    │type│  RLP data       │
 └───────────────┴────────────────┴────┴─────────────────┘
```

- `hash` = `keccak256(sig || type || data)` — integrity, not authentication.
- `sig` = 64-byte compact secp256k1 + 1-byte recovery ID, over
  `keccak256(type || data)`. Sender node-ID is recovered from this; it is never
  transmitted explicitly.
- `type` = 1 byte identifying message kind.
- `data` = RLP-encoded payload. Max datagram 1280 bytes total.

Encode path (`packet::encode`):
```
typed  = [type_byte] ++ rlp_data
sig    = secp256k1_sign_recoverable(keccak256(typed), our_secret)
body   = sig_compact(64B) ++ recovery_id(1B) ++ typed
hash   = keccak256(body)
output = hash ++ body
```

Decode path (`packet::decode`):
```
1. len ∈ [HEADER_LEN, MAX_PACKET]
2. assert keccak256(datagram[32:]) == datagram[:32]
3. sender = ecrecover(keccak256(type || data), sig[0:65])
4. return Packet { sender_id, kind, data_bytes, hash }
```

Using the UDP source address (not the RLP `from` field) as the peer's external
endpoint prevents spoofing and avoids needing to know our own public IP.

### 2.3 Message Types

| Type | Name | Direction | Purpose |
|------|------|-----------|---------|
| 0x01 | Ping | Both | Start bonding; prove we exist at this IP:port |
| 0x02 | Pong | Both | Reply to Ping with its hash |
| 0x03 | FindNode | Out | Ask bonded peer for ≤16 nodes near a random target |
| 0x04 | Neighbors | In | Reply with `[[ip, udp, tcp, id], ...]` |
| 0x05 | ENRRequest | Out | Ask bonded peer for its signed ENR (EIP-868) |
| 0x06 | ENRResponse | In | `[request_hash, ENR]` |

**Ping payload**: `[version=4, from=[our_ip, udp, tcp], to=[peer_ip, udp, 0], expiry]`

**FindNode payload**: `[target(64-byte random pubkey), expiry]`. The target is
random, making this a random-walk rather than a directed Kademlia lookup. This
sacrifices lookup efficiency for implementation simplicity (§2.7).

**ENR fork-hash extraction**: the `eth` ENR key holds EIP-2124 fork-id as
`[[fork_hash(4B), fork_next(8B)]]`. Parser walks key-value pairs starting at
index 2 (after signature and sequence), finds key `"eth"`, returns `fork_id[0][0:4]`.
Current mainnet fork hash (Fusaka BPO2): `0x07c9462e`.

### 2.4 Per-peer State Machine

Every discovered peer is tracked as a `PeerState` in `HashMap<[u8;64], PeerState>`.

```
[*] ──Ping sent──► Unbonded
                     │
           ┌─────────┴─────────┐
      got_pong            ponged_them
           │                   │
      HalfBonded_A       HalfBonded_B
           │                   │
      ponged_them          got_pong
           └─────────┬─────────┘
                  Bonded
                  │        │
         [filter off]  [filter on]
                  │        │
               Emitted  ENR_Requested
                           │
                    ┌──────┴──────┐
               fork_ok       mismatch
                    │              │
                 Emitted      Discarded
                    │
                 Crawling ──findnode_failures>5──► Evicted
```

Bonding requires **both** directions to confirm liveness (`got_pong &&
ponged_them`). A one-sided Pong is not sufficient — this is the discv4 endpoint
proof requirement. When an inbound Ping arrives from an unknown peer, we insert
it and send both a Pong (reply) and a Ping (to collect their Pong), covering
both timing orderings.

### 2.5 Maintenance Tick (every 2s)

Three phases in order, each capped at `MAX_QUERIES_PER_TICK=8` to avoid UDP burst:

1. **Eviction** — `peers.retain(|_, st| st.findnode_failures <= 5)`.
2. **ENR phase** (filter-on only) — send `ENRRequest` to each bonded peer that
   hasn't been queried yet.
3. **FindNode phase** — send `FindNode` to eligible bonded peers (all bonded if
   filter off; only `fork_ok` if filter on), with a 5-second per-peer cooldown.
4. **Re-ping** — retry liveness on unbonded peers.

### 2.6 Seed Sources

On startup, seeds come in order:
1. **Peer cache** (`peers_cache.txt`, enode URLs) — previously confirmed mainnet
   peers; these bypass cold-start entirely. Loaded by `peer_cache::load`.
2. **Hard-coded Ethereum Foundation bootnodes** — four nodes in `main.rs`.

The cache grows each run: every peer that passes the RLPx Status handshake with
the correct chain/fork is written back. A restart re-establishes mainnet sessions
in under 5 seconds vs ~60 seconds cold.

### 2.7 Known Limitations

**Random-walk inefficiency.** A full Kademlia implementation would maintain a
256-bucket routing table and run iterative alpha=3 lookups, converging on the
part of the keyspace nearest our node ID. The current random-target `FindNode`
may revisit the same region repeatedly. Deferred as `TODO(discv4-table)`.

**ENR adoption is incomplete.** In practice, fewer than 10% of discv4 nodes
respond to `ENRRequest` at all, and many that do omit the `eth` key. With the
filter on, the crawl can starve: only `fork_ok` peers issue `FindNode`, and if
none make it through ENR, the graph stops growing. The pragmatic fix is the
default: filter **off**, rely on Status-level filtering, raise the session cap.
If the ENR path is revisited, it needs a per-peer timeout plus a fallback: emit
anyway if ENR times out rather than blocking the candidate forever.

**IPv6 peers skipped.** Neighbors entries with 16-byte IP fields are silently
ignored. Dual-stack support is future work.

**EIP-1459 DNS seeding not implemented.** The Ethereum Foundation publishes
`enrtree://` records with a chain-filtered node set. Adding DNS seeding alongside
bootnodes would accelerate cold-start and provide a more diverse seed set.

---

## 3. RLPx Session Layer

### 3.1 Purpose

Establish authenticated TCP sessions with discovered peers, negotiate capabilities,
and multiplex eth sub-protocol messages. Each session runs in its own tokio task.

### 3.2 ECIES Handshake

RLPx uses ECIES (elliptic-curve integrated encryption scheme) for the initial
handshake. The initiator sends an `auth` message (encrypted to the recipient's
static public key); the recipient replies with `authAck`. Both sides then derive
the same symmetric session keys from the shared ECDH secret. After this, the
connection is encrypted and MAC'd with AES-256-CTR + keccak256-MAC.

The handshake negotiates:
- **`Hello`** — `[p2p_version, client_id, capabilities, listen_port, node_id]`.
  We advertise `eth/68` and `eth/69`.
- **`Status`** — eth sub-protocol: `[eth_version, network_id, td, head_hash,
  genesis_hash, fork_id]`. We immediately drop any peer whose `network_id` ≠ 1
  (mainnet) or `genesis_hash` ≠ mainnet genesis. This is the reliable post-dial
  filter that compensates for discv4's chain-agnosticism.

### 3.3 Session Lifecycle

```
Dial (TCP connect)
  └─► ECIES auth / authAck
        └─► Hello / Hello
              └─► Status / Status
                    ├── mismatch → Disconnect + drop
                    └── match    → record in PeerRegistry
                                    └─► session loop
                                          ├─ NewPooledTransactionHashes
                                          │    ├─ stamp first-seen (TimeSync)
                                          │    ├─ stale verdict? → Disconnect + drop
                                          │    └─ GetPooledTransactions
                                          ├─ Ping / Pong keepalive
                                          └─ GetBlockHeaders → empty reply
```

The supervisor runs a `JoinSet` of up to 40 concurrent session tasks. When a
task exits (clean disconnect or error), the slot is freed and the next candidate
from `cand_rx` is dialed. The 40-slot cap is empirically chosen: enough
parallelism that mainnet peers are always available, low enough to avoid hitting
OS file-descriptor limits on a typical dev machine.

### 3.4 Non-mainnet Fast Drop

The `Status` check is the primary correctness gate. Non-mainnet peers are dropped
within one round-trip of the TCP connect, freeing the slot for the next candidate.
Before this was implemented, all 12 (then-cap) slots could be held by Polygon/Ronin
peers for minutes at a time with zero mempool traffic — the root cause of the
observed zero-tx window (§7.1 in the original discv4 experiments).

---

## 4. Mainnet Chain Follower

### 4.1 Purpose

Provide a block clock and receipt stream to the `PoolState`. The chain follower
tracks the chain head, requests `eth/69` Receipts for each new block, and passes
them to the event decoder.

### 4.2 Block Tracking

The follower receives `NewBlockHashes` and `NewBlock` announcements from peers.
On each new block number, it issues `GetReceipts` to the announcing peer and
records the block number for staleness tracking.

```
peer sends NewBlockHashes [hash, number]
  └─► GetReceipts [hash]
        └─► Receipts [block_receipts]
              └─► receipt::parse_pool_updates(payload)
                    └─► PoolState::update_v2 / update_v3
```

### 4.3 eth/69 Receipt Format

`eth/69` (EIP-7642) simplified the receipt encoding: the bloom filter is dropped,
and the tx-type is the first list element. All receipts have the same shape
regardless of transaction type:

```
receipt = [tx_type, post_state_or_status, cumulative_gas, [log, ...]]
log     = [address(20B), [topic(32B), ...], data]
```

The parser (`receipt::parse_pool_updates`) walks this structure: message → blocks
→ receipts → logs → `decode_event(pool, topic0, data)`. Logs with
unrecognized topic0 are silently skipped. This is the same `decode_event` the
WebSocket ingester uses — a single implementation for both paths.

---

## 5. Mempool Observer

### 5.1 Purpose

Build a real-time heatmap of pending transaction flow: by venue (to-address
label), transaction type (EIP-1559 vs legacy), tip bucket, and contributing peer.

### 5.2 Transaction Acquisition

Two sources:
- **`NewPooledTransactionHashes`** — peers broadcast tx hashes as they see them.
  We extract the `to` address from the hash announcement (only available in
  `eth/68+` which also sends `types` and `sizes`). Cheap: no body fetch required
  for the heatmap.
- **`GetPooledTransactions`** / **`PooledTransactions`** — we request full bodies
  for a sample. Required for tip/type breakdown and ETH value aggregation.

### 5.3 Activity Struct

The `Activity` struct (`observer.rs`) accumulates counts behind a `Mutex`:

```rust
struct Activity {
    total: u64,
    total_eth: f64,           // sum of value fields
    by_venue: HashMap<String, u64>,
    by_type:  HashMap<String, u64>,
    tips:     [u64; TIP_BUCKETS],  // bucketed by gwei
    by_peer:  HashMap<String, u64>,
}
```

Snapshots are taken on each SSE tick. The `Activity` struct is never reset
between snapshots — it is cumulative, so the dashboard shows totals and the
frontend derives rates if needed.

### 5.4 TimeSync — First-Seen Latency Gauge

`timesync.rs` runs alongside the `Activity` heatmap. On every
`NewPooledTransactionHashes` frame:

```
for each hash in batch:
    if hash in first_seen:
        gap = now − first_seen[hash]
        if gap ≤ FRESHNESS_MS (2 s):  → record in histogram
        else:                          → increment stale_repeats; skip
    else:
        first_seen[hash] = now
        lead_by_peer[peer] += 1
```

**Data structures:**

```rust
struct TimeSync {
    first_seen:    HashMap<[u8;32], Instant>,  // capped at 200k; cleared wholesale
    announcements: u64,
    unique:        u64,
    repeats:       u64,       // fresh cross-peer repeats (gap ≤ 2 s)
    stale_repeats: u64,       // filtered out (gap > 2 s)
    gap_sum_ms:    f64,
    gap_min_ms:    f64,
    gap_max_ms:    f64,
    buckets:       [u64; 5],  // edges: 50, 150, 500, 1500 ms
    lead_by_peer:  HashMap<String, u64>,
    seen_by_peer:  HashMap<String, u64>,
}
```

**Stale-peer eviction:** `observe()` returns `true` when
`seen_by_peer[peer] ≥ 500 && lead_by_peer[peer] == 0`. The session handler
treats this as a drop signal: it closes the connection gracefully (sends
`Disconnect 0x08`) and logs the eviction. The freed slot enters the supervisor's
dial queue immediately.

The freshness window (2 s) and eviction threshold (500 hashes) are compile-time
constants in `timesync.rs`. Tuning: lower the threshold to be more aggressive;
raise the window to tolerate slower networks.

### 5.5 Venue Labeling

The `to` address is resolved against `labels::router_label`, a static table of
known DEX routers and bridges (Uniswap UniversalRouter, 1inch, Curve, etc.).
Unknown addresses are bucketed as `"other"`. This is deliberately coarse — the
label table is not meant to classify every contract, only to distinguish DEX
swap flow from everything else.

---

## 6. Event Decoder — `receipt.rs`

This module is the convergence point of both ingestion paths. It deserves its
own section because the correctness of all downstream pricing depends on it.

### 6.1 Recognised Events

Two event shapes carry a post-trade price signal:

**Uniswap V2 `Sync(uint112 reserve0, uint112 reserve1)`**
- topic0: `keccak256("Sync(uint112,uint112)")` = `0x1c411e9a...fffbbad1`
- data: `[reserve0(32B), reserve1(32B)]` — big-endian, right-aligned in 32-byte words
- Covers: any V2 fork (SushiSwap, PancakeSwap V2, Aerodrome volatile, QuickSwap, etc.)

**Uniswap V3 `Swap(..., uint160 sqrtPriceX96, uint128 liquidity, int24 tick)`**
- topic0: `keccak256("Swap(address,address,int256,int256,uint160,uint128,int24)")` = `0xc42079f9...fbcca67`
- data (160 bytes): `amount0(32) | amount1(32) | sqrtPriceX96(32) | liquidity(32) | tick(32)`
- Covers: Uniswap V3, Aerodrome/Velodrome CL (Slipstream), Camelot V3, etc.

Both topic0 constants are verified against live on-chain events, not just
computed from the ABI string.

### 6.2 Decode Function

```rust
pub(crate) fn decode_event(
    pool: [u8; 20],
    topic0: &[u8],
    data: &[u8],
) -> Option<PoolUpdate>
```

This function is `pub(crate)` — internal to the crate, shared between the RLP
receipt path and the WebSocket path. No pool metadata is consulted here; the
function is purely structural. A `PoolUpdate` is:

```rust
pub enum PoolUpdate {
    Sync { pool: [u8; 20], reserve0: u128, reserve1: u128 },
    V3Swap { pool: [u8; 20], sqrt_price_x96: f64 },
}
```

### 6.3 Word Parsers

`word_to_u128(word: &[u8]) -> u128`: reads bytes `[16..32]` of a 32-byte EVM
word. The upper 16 bytes must be zero for any `uint112` or smaller; silently
truncates larger values. Correct for all V2 reserves.

`word_to_f64(word: &[u8]) -> f64`: folds all 32 bytes into an `f64` using
`acc * 256.0 + byte`. Used for `sqrtPriceX96` (a `uint160` which overflows
`u128`). ~15 significant figures — far more than a price ratio needs.

### 6.4 Why Two Paths, One Decoder

The devp2p path receives receipts as RLP-encoded bytes; the WebSocket path
receives logs as JSON with hex-encoded fields. Both paths decode the binary
`topic0` and `data` fields (RLP directly; JSON via hex decode) and call
`decode_event` with the same three arguments. If the event shape changes or a
topic0 constant is wrong, it is wrong in both paths equally and fixed once.
This is design principle #1 from the HLD.

### 6.5 Future: Additional Event Shapes

Decoders for the following are deferred until their chains are prioritised:

| Event | Note |
|---|---|
| Curve `TokenExchange(address,int128,uint256,int128,uint256)` | Amplified invariant, not constant product |
| Uniswap V4 `Swap(bytes32 id, ...)` | Singleton PoolManager; pool identified by poolId, not address |
| Trader Joe LB `Swap(address,address,uint24,bytes32,bytes32)` | Bin-based model; Avalanche |
| Balancer `Swap(bytes32,address,address,uint256,uint256)` | Weighted invariant |

Each new decoder is a new `if topic0 == X` branch in `decode_event`, isolated from
all existing cases.

---

## 7. PoolState — The Two-Layer Price Model

`pool.rs` is the analytical core of the system. It implements the two-layer
model described in HLD §3 and is the same code for mainnet and every L2.

### 7.1 The Catalog Trait

```rust
pub trait Catalog: Send + Sync {
    fn pool_info(&self, address: &[u8; 20])
        -> Option<(&'static str, [u8; 20], [u8; 20], u16)>;
        //          label          token0    token1    fee_bps
    fn token(&self, address: &[u8; 20])
        -> Option<(&'static str, u8)>;
        //          symbol         decimals
}
```

This trait is the seam. Anything that can answer "do I know this pool?" and "do
I know this token?" can be a `Catalog`. Today there are two implementations:

- `MainnetCatalog` — delegates to static tables in `labels.rs`.
- `&'static ChainSpec` — delegates to the chain's static `TokenRow`/`PoolRow` slices.

Phase 2 will add a `DynamicCatalog` that wraps a runtime-populated `HashMap`.

### 7.2 Layer 1: Census

Every `PoolUpdate` — V2 or V3, for any address — is recorded in the
`discovered: HashMap<[u8;20], Census>` map before any catalog lookup:

```rust
fn observe(&mut self, pool: [u8;20], kind: PoolKind, raw_price: f64, block: u64) {
    let entry = self.discovered.entry(pool).or_insert(Census {
        kind, raw_price, first_block: block, last_block: block, updates: 0,
    });
    entry.raw_price = raw_price;  // last observed ratio
    entry.last_block = block;
    entry.updates += 1;
}
```

`raw_price` for V2 is `reserve1 / reserve0` (both in smallest units). For V3 it
is `(sqrtPriceX96 / 2^96)^2` — also in smallest units. Neither is
decimal-correct; they are sufficient to fingerprint activity and rank pools.

The census map is **unbounded by design**. Every new pool seen on-chain is added.
The `CensusSummary` in each snapshot reports the cardinality so RSS growth is
observable; a cap can be added if warranted.

### 7.3 Layer 2: Curated Pricing

After `observe()`, the code calls `self.catalog.pool_info(&pool)`. On a miss,
it returns `false` and the pool exists only in the census. On a hit:

**V2 path**: convert reserves to human units via `normalize(reserve, decimals)`,
compute `r1 / r0` as the token1-per-token0 spot price.

**V3 path**: apply the sqrtPrice formula:
```
ratio = sqrtPriceX96 / 2^96
price_raw = ratio^2                        // token1 per token0 in smallest units
price = price_raw × 10^(dec0 - dec1)      // decimal correction
```

Both paths then call `apply()` which orients the price so the
higher-ranked token is the quote (stablecoins > WETH > WBTC > others), stores
it in `pools: HashMap<[u8;20], PoolLens>`, and returns `true`.

### 7.4 Quote Ranking

```rust
fn quote_rank(symbol: &str) -> u8 {
    match symbol {
        "USDC" => 5, "USDT" => 4, "DAI" => 3, "WETH" => 2, "WBTC" => 1, _ => 0,
    }
}
```

If `quote_rank(sym1) >= quote_rank(sym0)`, price is reported as token1/token0
(e.g., USDC per WETH = 2008). Otherwise it is inverted. This keeps all prices
comparable across V2 and V3 pools for the same pair without needing a separate
normalisation step in the dashboard.

### 7.5 Spread Computation

`snapshot()` groups the priced `pools` by `(base, quote)` pair. For any pair
with ≥2 venues:

```
bps = (max_price - min_price) / min_price × 10,000
```

This is the cross-venue arbitrage signal. No oracle, no external price feed — the
spread is meaningful precisely because both prices are for the same pair, quoted
in the same units, oriented the same way.

### 7.6 Snapshot Structure

```rust
pub struct PoolSnapshot {
    pub blocks_followed: u64,
    pub head: u64,
    pub pools:   Vec<PoolView>,    // priced, enriched
    pub spreads: Vec<SpreadView>,  // cross-venue gaps
    pub census:  CensusSummary,    // catalog-free inventory
}

pub struct CensusSummary {
    pub pools:  usize,         // total distinct addresses seen
    pub v2:     usize,
    pub v3:     usize,
    pub events: u64,           // total Sync/Swap logs processed
    pub top:    Vec<CensusView>,  // most active, capped at 25
}
```

`snapshot()` is called under the lock only long enough to copy the data out.
The web server holds its own snapshot between ticks; it never blocks a writer.

---

## 8. WebSocket Ingester — `ingest.rs`

### 8.1 Purpose

One ingester task per L2 chain. Subscribes to `newHeads` and `logs` over
WebSocket, decodes incoming events with `receipt::decode_event`, and feeds the
chain's `PoolState`. Self-heals via exponential backoff.

### 8.2 TLS Bootstrapping

`tokio-tungstenite` with `rustls-tls-webpki-roots` requires an explicit
`CryptoProvider`. A `std::sync::Once` guard installs `ring` exactly once,
before the first `wss://` handshake:

```rust
static CRYPTO_PROVIDER: Once = Once::new();
fn install_crypto_provider() {
    CRYPTO_PROVIDER.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}
```

Without this, the first WebSocket open panics. The `Once` makes it idempotent
across all chain ingesters running in the same process.

### 8.3 Reconnection Loop

```rust
pub async fn run(spec, state, shutdown) {
    install_crypto_provider();
    let mut backoff = Duration::from_secs(1);
    while !*shutdown.borrow() {
        match session(spec, &url, &state, &mut shutdown).await {
            Ok(())  => break,           // graceful shutdown
            Err(e)  => eprintln!("[{}] {e}; reconnecting in {backoff:?}", spec.name),
        }
        tokio::select! {
            _ = shutdown.changed() => {}
            _ = sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);  // cap: 30s
    }
}
```

The backoff is reset to 1s on each successful `session()` call, so a brief
disconnect doesn't leave the ingester sleeping for 30 seconds on the next attempt.

### 8.4 Subscription Setup

One `session()` call opens one WebSocket connection and sends two subscription
requests:

```json
{"jsonrpc":"2.0","id":1,"method":"eth_subscribe","params":["newHeads"]}
{"jsonrpc":"2.0","id":2,"method":"eth_subscribe","params":["logs", {}]}
```

The `{}` filter means "all logs" — the full unfiltered firehose. This is the
"scan everything" stance. `OBSERVER_WS_FILTER` overrides it with raw JSON for
narrow runs (e.g., `{"address":["0x..."]}` for a curated-only session).

**Why unfiltered?** Several public providers (publicnode) silently ignore topic
filters and intermittently drop address filters on `eth_subscribe`. An address
filter that is silently ignored leaves the ingester appearing connected but
delivering zero events. The unfiltered subscription is reliable on all tested
providers; the decoder discards non-AMM logs cheaply (topic0 comparison).

**Subscription ID binding**: the provider returns an opaque subscription ID in
the `result` field of the response to each request. The ingester binds `id:1`
result → `heads_sub` string and `id:2` result → `logs_sub` string. Subsequent
`eth_subscription` notifications are routed by comparing the `params.subscription`
field against these strings.

### 8.5 Message Routing

```rust
fn handle_text(txt, spec, state, heads_sub, logs_sub) {
    let v = serde_json::from_str(txt)?;

    // Subscribe responses: learn the sub IDs
    if let Some(id) = v["id"].as_u64() {
        if let Some(err) = v.get("error") { eprintln!(...); return; }
        match id {
            1 => *heads_sub = v["result"].as_str()?.to_string(),
            2 => *logs_sub  = v["result"].as_str()?.to_string(),
        }
        return;
    }

    // Notifications
    if v["method"] != "eth_subscription" { return; }
    let sub = v["params"]["subscription"].as_str()?;
    let result = &v["params"]["result"];

    if sub == heads_sub {
        let n = hex_to_u64(result["number"].as_str()?)?;
        state.lock().unwrap().note_block(n);
    } else if sub == logs_sub {
        apply_log(result, spec, state);
    }
}
```

`apply_log` extracts `address`, `topics[0]`, and `data` from the JSON log
object, hex-decodes them, calls `decode_event`, and dispatches the result to
`PoolState::update_v2` / `update_v3`. The block number from the log is also
extracted and passed through.

### 8.6 Provider Reality (Empirical)

| Provider | `newHeads` | `logs` (unfiltered) | `logs` (address filter) | `logs` (topic filter) |
|---|---|---|---|---|
| drpc.org | ✓ | ✓ (~280/s on Base) | ✓ | untested |
| tenderly.co | ✓ | ✓ (~25/s on Arbitrum) | ✓ | untested |
| publicnode | ✓ | ✗ (0 delivered) | intermittent | silently ignored |
| mainnet.base.org | — | — | — | 405 on WS connect |

drpc and tenderly are the current defaults. The endpoint is overridable via
`OBSERVER_WS_{CHAIN}` so a self-hosted node slots in with no code change.

---

## 9. Chain Configuration — `chains.rs` and `labels.rs`

### 9.1 Static Tables (Current)

The `Catalog` is today backed by static tables compiled into the binary.

**Mainnet** — `labels.rs`: hand-curated `pool_info` and `token` functions keyed
by address, covering a small set of mainnet Uniswap V2/V3/Sushi pools.

**L2s** — `chains.rs`: one `ChainSpec` per chain with `&'static [TokenRow]` and
`&'static [PoolRow]`. The `&'static ChainSpec` implements `Catalog` by linear
scan over these slices (tiny tables, linear search is fine).

**`ChainSpec` fields:**

```rust
pub struct ChainSpec {
    pub id:         u64,            // EIP-155 chain id (informational)
    pub name:       &'static str,
    pub ws_env:     &'static str,   // env var that overrides the endpoint
    pub default_ws: &'static str,   // drpc/tenderly default
    pub tokens:     &'static [TokenRow],
    pub pools:      &'static [PoolRow],
}
```

### 9.2 ChainSpec as Catalog

```rust
impl Catalog for &'static ChainSpec {
    fn pool_info(&self, address) -> Option<...> {
        self.pools.iter().find(|p| &p.address == address)
            .map(|p| (p.label, p.token0, p.token1, p.fee_bps))
    }
    fn token(&self, address) -> Option<...> {
        self.tokens.iter().find(|t| &t.address == address)
            .map(|t| (t.symbol, t.decimals))
    }
}
```

This is the single place the static table is consulted for enrichment. The
`PoolState` never imports `ChainSpec` directly — it only sees the `Catalog` trait.

### 9.3 Chain Registry and Selection

`chains::init()` builds the `Registry` (an `Arc<Vec<ChainPools>>`), filtering
`CHAINS` by the `OBSERVER_CHAINS` env var (comma-separated chain names). Empty or
unset means all configured chains. The registry is passed to both the ingester
spawner (one task per entry) and `WebShared` (for dashboard snapshots).

### 9.4 Layered catalog (as built)

`PoolState` holds two layers:

```rust
struct PoolState<C: Catalog> {
    static_catalog:  C,                                              // ChainSpec / labels
    resolved_pools:  HashMap<[u8;20], ResolvedPool>,                 // runtime overlay
    resolved_tokens: HashMap<[u8;20], (String /* symbol */, u8)>,    // runtime overlay
    // …
}
```

`pool_info()` / `token()` check the runtime overlay first and fall through to
the static catalog. The static tables in `chains.rs` and `labels.rs` are now a
*pre-seeded* subset, not an allowlist; the runtime overlay is populated by the
per-chain resolver task (§ 12) and the disk cache reloaded on startup.

---

## 10. Web Layer

### 10.1 Server

`web/server.rs` runs a single-threaded `tokio` HTTP server on
`OBSERVER_ADDR` (default `127.0.0.1:8080`). Two routes:

| Route | Protocol | Behaviour |
|---|---|---|
| `GET /snapshot` | HTTP/1.1 JSON | One-shot: serialize current state, return |
| `GET /events` | SSE | Stream: send snapshot every ~1s as `data: {...}\n\n` |

SSE is the primary path. The dashboard opens one persistent `EventSource`
connection; the server ticks every second, builds a snapshot, and sends it.
Reconnection on disconnect is handled by the browser's `EventSource` API with a
3-second retry in `useObserverStream.js`.

The snapshot is built by calling `WebShared::snapshot()`, which acquires each
mutex in turn, takes a clone of the data, and releases the lock before
serializing. Serialization (`json::write_snapshot`) never holds a lock.

### 10.2 JSON Serializer — `web/json.rs`

Hand-rolled, no `serde` reflection. The reason: the snapshot structs map
directly to JSON arrays and objects; `serde_json::to_string` would add a
runtime dependency and schema indirection for something that can be written in
~200 lines. The format is owned here and explicitly stable (frontend depends on it).

Key decisions:
- `f64` values use `{:.6}` formatting; `NaN`/`Inf` are serialized as `0` to keep
  the JSON valid.
- `census.top` is capped at 25 entries at the Rust level before serialization;
  the JSON never grows unboundedly.
- All pool addresses in the census are `0x`-prefixed lowercase hex strings,
  matching the format returned by `eth_subscribe` logs so the frontend can
  correlate them.

### 10.3 WebShared

```rust
#[derive(Clone)]
pub struct WebShared {
    pub activity:  Arc<Mutex<Activity>>,
    pub timesync:  Arc<Mutex<TimeSync>>,    // first-seen latency gauge
    pub pools:     Arc<Mutex<PoolState>>,   // mainnet
    pub peers:     Peers,                    // Arc<Mutex<PeerRegistry>>
    pub discovery: Arc<DiscoveryStats>,
    pub chains:    Registry,                 // L2s
}
```

Cloned once at startup and moved into the web task. The web task is the only
reader of these Arcs in the steady state; writers are the session tasks (activity,
pools, peers) and ingester tasks (each chain's PoolState). No writer blocks the
web task beyond the time it takes to clone the snapshot data out of the mutex.

---

## 11. Concurrency Model

### 11.1 Task Isolation

Each task owns its primary state:
- Discovery → its `HashMap<[u8;64], PeerState>` (single task, no mutex needed)
- Each session → its TCP socket and per-session buffers
- Chain follower → its block-tracking state
- Each ingester → communicates only through the chain's `Arc<Mutex<PoolState>>`

Shared state is wrapped in `Arc<Mutex<T>>` and held for the minimum duration.
The web server never writes; it acquires each mutex once per tick, copies out,
releases.

### 11.2 Shutdown

A `tokio::sync::watch::channel(false)` carries the shutdown signal. All tasks
`tokio::select!` on `shutdown.changed()` in their event loops. On SIGTERM or
SIGINT (`tokio::signal`), `main.rs` sends `true`, and tasks exit their loops
gracefully. The `JoinSet` for RLPx sessions is then joined with a deadline.

### 11.3 Backpressure

The discovery → supervisor channel is a bounded `mpsc` (capacity 128). If the
supervisor is not consuming candidates fast enough (e.g., all 40 slots are
occupied), the discovery task's `cand_tx.send()` will block. This is intentional
back-pressure: it prevents building up a huge pending candidate queue when the
system is saturated. The discovery task can still process inbound UDP during the
blocked send because the send is `async` and yields.

---

## 12. Dynamic Token Resolution (as built)

### 12.1 Problem and approach

The census contains addresses of every active AMM pool. Without `token0`,
`token1`, and their decimals, we can't compute a decimal-correct price. The
resolver (`eth/resolver.rs`) answers these per-pool questions on-chain via
Multicall3 `aggregate3` (one batched `eth_call` for N pools), with `allowFailure`
so a V2 pool's missing `fee()` and a legacy bytes32-symbol token degrade
per-element instead of aborting the whole batch.

### 12.2 Resolution pipeline

```
ingest::apply_log
  │
  └── PoolState::observe(addr)
        │
        └── crosses OBSERVER_RESOLVE_MIN_UPDATES (default 2)?
              └── resolver_tx.send(addr)        (unbounded mpsc, dedup'd by HashSet)

resolver task (one per chain)
  │
  ├── tick interval (OBSERVER_RESOLVE_INTERVAL_MS, default 2000 ms)
  │
  ├── drain up to OBSERVER_RESOLVE_BATCH addresses (default 30)
  │
  ├── Phase A: Multicall3 aggregate3 over batch × {token0, token1, fee}
  │     │     (allowFailure=true; V2 pools return None for fee → default 30 bps)
  │     └── for each pool, collect tentative metadata
  │
  ├── Phase B: Multicall3 aggregate3 over newly-seen tokens × {decimals, symbol}
  │     │     symbol decoded as string OR bytes32 (MKR-style fallback)
  │     └── register_token() into PoolState's resolved_tokens overlay
  │
  ├── register_pool() into PoolState's resolved_pools overlay (label =
  │   "{kind} {sym0}/{sym1} {fee_bps}bps")
  │
  └── persist_cache(): rewrite cache/resolved-<chain>.txt (one line per record)
```

Resolution sockets are independent from the ingester socket (separate WS), so
ingester failures don't kill resolution and vice-versa. Both share the same
`EndpointPool` (§ 8) for failover.

Failure handling: a per-pool `fail_count`; after 3 failed attempts the pool is
added to `permafail` and never re-tried. Between attempts, a `cooldown` map
delays re-queue by `OBSERVER_RESOLVE_RETRY_COOLDOWN` ticks (default 20).

### 12.3 Promotion to priced

When `register_pool` lands, the next `Sync`/`Swap` log from that pool calls
`catalog.pool_info()`, gets `Some(...)` from the overlay, and computes a real
price. The pool moves from `census` (unnamed) to `snapshot.pools` (priced)
automatically. No restart; the dashboard reflects the new pair on the next SSE
tick.

### 12.4 Disk cache

`cache/resolved-<chain>.txt` is a flat-file record of every resolved token and
pool, one per line:

```
token 0x… <SYMBOL> <decimals>
pool  0x… 0x<t0> 0x<t1> <fee_bps> <label>
```

Loaded by `warm_state_from_cache()` *before* the ingester and resolver tasks
spawn, so on every subsequent run the resolver only does net-new work.

---

## 13. Edge persistence — Spread Decay (as built)

### 13.1 What it measures

For every priced pair with ≥ 2 venues, we record:

- **Live spread** in basis points, sampled once per snapshot tick (~1 Hz).
- **Closed edges** — runs where the spread crossed above the fee floor and
  came back down — as `(duration_seconds, peak_bps)` tuples.
- Per-pair **`samples`** count (≈ seconds of live tracking) and
  **`last_change_ms`** (when the sampled spread last differed from the prior
  tick), which jointly answer "how much evidence backs this row" and "is the
  pair actually moving or just sitting there".

The pair identity is the address tuple `([u8;20], [u8;20])` — symbol collisions
(USDC.e vs native USDC; multiple "ARB"s) are explicitly *not* allowed to fuse
into one phantom pair.

### 13.2 Data structures

```rust
struct DecayTracker {
    pair_label:     String,
    fee_bps:        u16,
    above_floor:    bool,                   // current edge open?
    edge_open_ms:   Option<u64>,
    edge_peak_bps:  f64,
    edges:          VecDeque<ClosedEdge>,   // capacity DECAY_EDGE_BUF = 50
    history:        VecDeque<f64>,          // capacity DECAY_HISTORY  = 30
    last_tick_ms:   u64,                    // eviction clock
    last_change_ms: u64,                    // "Age" column
    samples:        u64,                    // "Obs" column
}
```

The map `decay_trackers: HashMap<([u8;20], [u8;20]), DecayTracker>` is owned by
`PoolState`. Stale trackers (no live ≥ 2-venue group for `DECAY_STALE_MS = 5 min`)
are evicted at the top of every `tick_decay()` so the map can't grow unbounded as
pools rotate in and out of the priced set.

### 13.3 Median half-life

When `edges.len() >= 2`, `decay_views()` computes the median of `dur_secs` and
the median of `peak_bps` from the ring buffer — these are what the dashboard
plots as the long-tail-wins signal. Below 2 edges, the values render as `—` and
are excluded from the Edge Geometry scatter.

### 13.4 Append-only ledger

Mirroring the in-memory tracker, `eth/ledger.rs` runs a background task per
chain (and one for mainnet) that consumes a `LedgerEvent` stream from `apply()`
and appends:

```
wall_clock_ms,block,chain,pair_label,pool_addr,price_t1_per_t0,fee_bps
```

to `ledger/<chain>.csv`, flushed every 64 rows. `analysis/decay.py` reads this,
groups by `(chain, pair, block)`, treats one-block gaps as "still the same edge",
and reports median half-life in *blocks* — the cleanest unit for the trader-doc
"10–20 block" thesis.

### 13.5 Dashboard surface

- **Spread Decay** table — every column sortable, with a column for each of
  the tracker's exposed fields (spread, fee floor, edges, half-life, peak bps,
  `samples`, `age_secs`, sparkline). Three-tier age colouring (green / amber /
  red) flags pairs that are tracked but no longer moving.
- **Edge Geometry** scatter — median peak bps (x, log) × median half-life (y,
  log) × edge count (radius) × chain (colour). Hover shows a custom HTML tooltip;
  click pins the point and renders a detail card with stat tiles. A greedy
  collision-aware label placer assigns labels to the highest area-under-edge
  points first, skipping any whose anchor would land within 28 px of an
  already-placed label — readable in clusters.

---

## 14. Endpoint pool, jitter, scope rotation (`eth/endpoint.rs`)

Public RPC providers rate-limit. Three primitives in this module absorb that:

- **`EndpointPool`** — cyclic list of WS URLs per chain. `advance()` on
  session failure; `reset()` after a session lasts ≥ 5 min ("healthy"). One
  pool is shared between the ingester and resolver tasks for that chain — if
  one socket needs a different endpoint, the other won't fight it.
- **`jittered_backoff(base, cap)`** — `(base × Uniform(0.75, 1.25)).min(cap)`.
  Capped at 60 s. Multiple chains' reconnects don't lock-step into the same
  rate-limit window any more.
- **`parse_scope_rotation()`** — reads `OBSERVER_WS_SCOPE_ROTATION=<unfiltered>:<filtered>`.
  When set, `ingest::session` runs a phase timer; on each flip it sends
  `eth_unsubscribe` for the current logs subscription and a new `eth_subscribe`
  with the opposite filter (full firehose ↔ curated address list from
  `spec.pools`). The trade-off is small: a brief window of curated-only logs
  during the "filtered" phase, in exchange for reduced inbound bandwidth on
  rate-sensitive providers.

The startup banner reflects this: `Base -> wss://base.drpc.org (+2 fallback)`.

### Resolver pacing

`OBSERVER_RESOLVE_INTERVAL_MS` defaults to 2000 ms (was 500 ms; relaxed because
the old default was rate-limit-bait on free public RPC). At batch=30 that's
~15 resolutions/s sustained — irrelevant for measurement, irrelevant for
long-tail trading (edges live 10×–100× longer than the resolution delay), and
mildly relevant only for blue-chip sub-second races we explicitly don't
compete in.

For cross-chain: bridge fee (Across quotes via API or hardcoded schedule), plus
gas on both chains. This requires an external API call and is not modelled yet.
The measurement phase will reveal whether spreads are large enough to bother.

---

## 15. Known Limitations and Planned Work

| Item | Current state | Next step |
|---|---|---|
| Kademlia routing table | Random-walk FindNode | Full 256-bucket routing table + iterative lookup |
| ENR filter | Off by default; too strict when on | Per-peer timeout + fallback emit |
| IPv6 peers | Silently skipped | Dual-stack Neighbors parsing |
| DNS seeding (EIP-1459) | Not implemented | Seed from `enrtree://` alongside bootnodes |
| Mainnet block follower post-Merge | devp2p block gossip stalls when its NewBlock-pushing peers churn out | Promote `MAINNET_SPEC` from resolver-only to a full WS chain in `ALL_CHAINS` — same path as Base/Arbitrum, deterministic block clock, mempool stays on devp2p |
| Bridge cost model | Not implemented | Iteration 5: Across/Stargate/CCTP cost subtracted from raw cross-chain spread |
| Curve / stable math | No decoder | Add `TokenExchange` topic + amplified invariant |
| Uniswap V4 | No decoder | Add `poolId`-keyed singleton PoolManager support |
| Trader Joe Liquidity Book | No decoder | Bin-based model; Avalanche priority |
| BSC devp2p | Not started | Port mainnet devp2p session/chain-follower to BSC genesis |
| Stale-peer threshold | 500 hashes, compile-time constant | Make configurable via env var; consider sliding window |
| TimeSync first_seen eviction | Wholesale clear at 200 k entries | LRU or TTL-based eviction to avoid false eviction after map reset |
| Census memory cap | Unbounded by design | Add LRU eviction if RSS growth observed |
| Multi-day persistence of census | Lost on restart | Persist census to disk (JSONL or SQLite) |
| Self-hosted nodes | Public RPC only | op-geth (Base/OP) + Nitro (Arbitrum) — eliminates rate-limit work entirely |

---

## 16. References

1. Maymounkov, P., Mazières, D. (2002). *Kademlia: A Peer-to-peer Information System Based on the XOR Metric*. IPTPS.
2. Ethereum Foundation. *devp2p discv4 specification*. https://github.com/ethereum/devp2p/blob/master/discv4.md
3. EIP-778: Ethereum Node Records (ENR). https://eips.ethereum.org/EIPS/eip-778
4. EIP-868: Node Discovery Protocol v4 – ENR Extension. https://eips.ethereum.org/EIPS/eip-868
5. EIP-2124: Fork Identifier for Chain Compatibility Checks. https://eips.ethereum.org/EIPS/eip-2124
6. EIP-7642: eth/69 — Eliminate GetReceipts. https://eips.ethereum.org/EIPS/eip-7642
7. EIP-1459: Node Discovery via DNS. https://eips.ethereum.org/EIPS/eip-1459
8. Uniswap V2 Core — Sync event spec. https://github.com/Uniswap/v2-core
9. Uniswap V3 Core — Swap event + sqrtPriceX96 math. https://github.com/Uniswap/v3-core
10. go-ethereum `p2p/discover` package. https://github.com/ethereum/go-ethereum/tree/master/p2p/discover
11. Reth `reth-network` crate. https://github.com/paradigmxyz/reth/tree/main/crates/net/network
