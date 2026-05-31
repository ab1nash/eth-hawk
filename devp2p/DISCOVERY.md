# Peer Discovery Backend — Low-Level Design

*hello-eth · devp2p crate · `src/discv4/`*

---

## Abstract

This document describes the design and implementation of the peer discovery subsystem used by the hello-eth Ethereum mempool observer. The subsystem implements the discv4 protocol (EIP-778 / go-ethereum spec) over UDP to locate and vet Ethereum mainnet nodes. It is deliberately scoped as a *leaf harvester*: it bonds with known seed nodes, crawls outward via random-target FindNode queries, and emits dialable candidates to an async channel for the RLPx supervisor. An optional EIP-868 / EIP-2124 fork-id filter restricts the crawl to the mainnet subgraph. This document covers the wire protocol, internal state machine, cryptographic framing, filter design, operational observations, and known limitations.

> **Scope note.** This document covers the mainnet discovery path only. L2 chains (Base, Arbitrum, Optimism, …) have no p2p mempool and therefore need no discovery: the observer connects directly to a public WebSocket RPC endpoint and subscribes via `eth_subscribe`. That ingestion path is implemented in `eth/ingest.rs` and is architecturally independent of everything described here.

---

## 1. Introduction

To observe the Ethereum mempool, a node must first establish RLPx TCP sessions with mainnet peers. Finding those peers requires participating in discv4, the Kademlia-based UDP discovery network that every Ethereum node joins.

The challenge is that discv4 is *chain-agnostic*: the same DHT carries Ethereum mainnet nodes, Polygon (bor), Ronin, PulseChain, Arbitrum, and countless testnets. Without active filtering, a random walk through discv4 will return mostly non-mainnet nodes, each of which either disconnects immediately when we send a mainnet Status message or holds a session slot open while never delivering useful transactions.

This document describes how the discovery backend solves three problems:

1. **Finding peers** — crawling the DHT breadth-first from seed nodes.
2. **Proving liveness** — the two-way Ping/Pong bonding required before querying.
3. **Filtering to mainnet** — using EIP-868 ENRRequest to check a peer's chain fork-hash before promoting it to a dial candidate, keeping the crawl on the mainnet subgraph.

---

## 2. Background and Related Work

### 2.1 Kademlia DHT

discv4 is rooted in the Kademlia distributed hash table [Maymounkov & Mazières, 2002]. Nodes are identified by 256-bit keys (their keccak256-hashed public key), and distance is the XOR metric. A full Kademlia implementation maintains a 256-bucket routing table and performs iterative alpha=3 parallel lookups. The current implementation is a *minimal harvester* that skips the routing table and instead queries random targets, trading lookup efficiency for implementation simplicity. See §6 for the resulting trade-off.

### 2.2 discv4 Protocol

discv4 is defined in the go-ethereum `p2p/discover` package and referenced in the Ethereum devp2p specification. Key properties:

- **Transport**: UDP, connectionless. Datagrams up to 1280 bytes.
- **Framing**: `hash(32) || sig(65) || type(1) || data`. Hash is `keccak256(sig || type || data)`. Signature is a recoverable secp256k1 ECDSA signature over `keccak256(type || data)`, from which the sender's node ID is recovered.
- **Node identity**: the 64-byte uncompressed secp256k1 public key (without `0x04` prefix).
- **Endpoint proof**: before answering a FindNode, a node requires two-way Ping/Pong — a liveness and anti-amplification measure.

### 2.3 EIP-778 (Ethereum Node Records)

EIP-778 defines the Ethereum Node Record (ENR) format: a signed key-value list carried over discv4 via EIP-868 ENRRequest / ENRResponse messages. Each ENR includes identity scheme, IP/port, and optional protocol entries. For Ethereum nodes, an `eth` key holds the EIP-2124 fork-id.

### 2.4 EIP-2124 (Fork Identifier)

EIP-2124 defines a 4-byte fork hash: `CRC32(genesis_hash || fork_block_1 || fork_block_2 || ...)` over all activated hard-fork block numbers and, after the Merge, activation timestamps. Every mainnet node shares the same fork hash; a Polygon node's genesis is different, so its fork hash differs. This is the chain fingerprint used in the ENR filter.

---

## 3. System Architecture

The discovery subsystem runs as a single tokio task, isolated from the RLPx supervisor by an async MPSC channel. It communicates results by sending `Candidate` structs (node id + IPv4 + TCP port); the supervisor independently dials each candidate.

```mermaid
flowchart LR
    subgraph discovery ["discv4 task (UDP)"]
        seeds["Seed nodes\n(bootnodes + peer cache)"]
        loop["Event loop\ntokio::select!"]
        peers["PeerState\nHashMap<id, PeerState>"]
        maint["Maintenance tick\nevery 2s"]
        seeds --> loop
        loop --> peers
        maint --> peers
    end
    subgraph supervisor ["RLPx supervisor (TCP)"]
        cand_rx["Candidate receiver"]
        sessions["JoinSet\n≤40 sessions"]
        cand_rx --> sessions
    end
    loop -->|"mpsc::Sender<Candidate>"| cand_rx
    internet["Ethereum\nDHT peers"] <-->|UDP| loop
```

### 3.1 Module Structure

| File | Responsibility |
|------|---------------|
| `discv4/packet.rs` | Datagram framing: sign, hash, verify, recover sender pubkey |
| `discv4/message.rs` | RLP payload builders and parsers for each message type |
| `discv4/service.rs` | Event loop, per-peer state machine, bonding, crawl, ENR filter |
| `peer_cache.rs` | File-based enode URL cache (load on startup, save on shutdown) |

---

## 4. Protocol Details

### 4.1 Packet Framing

Every UDP datagram has the fixed layout:

```
 0                  32               97      98
 ┌──────────────────┬────────────────┬───────────────────┐
 │  hash (32 bytes) │  sig (65 bytes)│ type │   data      │
 └──────────────────┴────────────────┴───────────────────┘
```

- **hash** = `keccak256(sig || type || data)` — an integrity check, not authentication.
- **sig** = 64-byte compact secp256k1 ECDSA + 1-byte recovery ID, over `keccak256(type || data)`. The sender's node ID is recovered (not transmitted explicitly), so identity is implicit in every packet.
- **type** = 1 byte identifying the message kind.
- **data** = RLP-encoded payload.

Maximum datagram size is 1280 bytes. Larger datagrams fail the hash check and are silently dropped.

Encoding path (`packet::encode`):

```
typed  = [type] ++ data
sig    = secp256k1_sign_recoverable(keccak256(typed), secret)
body   = sig_compact(64) ++ recovery_id(1) ++ typed
hash   = keccak256(body)
output = hash ++ body
```

Decoding path (`packet::decode`):

```
1. len check: HEADER_LEN ≤ n ≤ MAX_PACKET
2. verify: keccak256(datagram[32:]) == datagram[:32]
3. recover: sender = ecrecover(keccak256(type || data), sig)
4. return Packet { sender, kind: type, data, hash }
```

### 4.2 Message Types

| Type byte | Name | Direction | Purpose |
|-----------|------|-----------|---------|
| `0x01` | Ping | Out & In | Start bonding; prove we exist at this address |
| `0x02` | Pong | Out & In | Reply to Ping; proves they received it |
| `0x03` | FindNode | Out | Ask a bonded peer for up to 16 nodes near a target |
| `0x04` | Neighbors | In | Reply with up to 16 node entries `[ip, udp, tcp, id]` |
| `0x05` | ENRRequest | Out | Ask a bonded peer for its signed ENR (EIP-868) |
| `0x06` | ENRResponse | In | Reply with `[request-hash, ENR]` |

All payloads are RLP-encoded. Expiration fields (Unix timestamp + 20 seconds) are included in every outbound message; expired inbound messages should be dropped (we rely on the peer to enforce this, as we don't maintain inbound clocks).

**Ping payload**: `[version=4, from=[ip, udp, tcp], to=[ip, udp, 0], expiration]`

**FindNode payload**: `[target(64-byte random pubkey), expiration]` — the target is random, making this a randomised walk rather than a directed Kademlia lookup.

**ENRRequest payload**: `[expiration]`

**ENRResponse payload**: `[request-hash(32), ENR]` where ENR is `[signature(64), seq, k1, v1, k2, v2, ...]` with keys sorted as byte strings.

### 4.3 ENR Fork-Hash Extraction

The `eth` key in an ENR carries the EIP-2124 fork-id as `[[fork_hash(4), fork_next(8)]]`. The parser walks the key-value pairs (starting at index 2, past signature and sequence number) looking for the key `"eth"`:

```
parse_enr_fork_hash(data):
  msg = RLP.decode(data)
  enr = msg[1]           // [sig, seq, k, v, ...]
  i = 2
  while i+1 < len(enr):
    if enr[i] == "eth":
      fork_id = enr[i+1][0]   // first ForkID entry
      return fork_id[0]        // first 4 bytes = fork_hash
    i += 2
  return None
```

The mainnet fork hash for the current highest activated fork (Fusaka BPO2) is `0x07c9462e`. A non-mainnet peer returns a different value or no `eth` entry, both of which fail the filter.

---

## 5. State Machine

Each discovered peer is tracked as a `PeerState` in a `HashMap<[u8;64], PeerState>`. The state machine has these fields and transitions:

```mermaid
stateDiagram-v2
    [*] --> Unbonded : Ping sent on discovery
    Unbonded --> HalfBonded_A : we receive their Pong\n(got_pong = true)
    Unbonded --> HalfBonded_B : we receive their Ping\n(ponged_them = true)
    HalfBonded_A --> Bonded : we receive their Ping\n(ponged_them = true)
    HalfBonded_B --> Bonded : we receive their Pong\n(got_pong = true)
    Bonded --> ENR_Requested : [filter on]\nENRRequest sent
    ENR_Requested --> Fork_OK : ENRResponse fork_hash == expected
    ENR_Requested --> Fork_Failed : fork_hash mismatch or no eth entry
    Fork_OK --> Emitted : Candidate sent to supervisor
    Bonded --> Emitted : [filter off]\nimmediate emit
    Emitted --> Crawling : FindNode sent\nNeighbors -> more Unbonded peers
    Fork_Failed --> Discarded : excluded from FindNode crawl
    Crawling --> [*] : findnode_failures > 5 → evicted
```

**Bonding** (`bonded()` = `got_pong && ponged_them`):
- We consider a peer bonded only when *both* directions have confirmed liveness. This is the discv4 endpoint proof requirement — a one-sided Pong is not sufficient.
- When we receive a Ping from a previously-unseen peer, we insert it into the map and send both a Pong (reply) and a Ping (to collect their Pong). This handles the symmetric case where they initiate.

**Failure tracking**:
- Each FindNode sent to a peer increments `findnode_failures`. A successful Neighbors reply resets it to zero. After 5 unanswered FindNodes the peer is evicted from the map (`peers.retain`).

---

## 6. Operational Flow

### 6.1 Startup

```mermaid
sequenceDiagram
    participant M as main.rs
    participant S as service::run
    participant Cache as peers_cache.txt
    participant Seed as Bootnode / cached peer

    M->>Cache: peer_cache::load("peers_cache.txt")
    Cache-->>M: Vec<CachedPeer> (may be empty)
    M->>S: discv4::run(seeds, secret, cand_tx, fork_filter)
    S->>S: UdpSocket::bind(0.0.0.0:0)
    loop for each seed
        S->>Seed: Ping
        S->>S: PeerState::new(), last_ping_hash = hash
    end
    S->>S: interval(2s) tick started
```

Seeds come from two sources in order:
1. The on-disk peer cache (`peers_cache.txt`, enode URLs, up to 1024 entries). These are previously confirmed mainnet peers, so on a restart they immediately dial into the mainnet subgraph.
2. The four Ethereum Foundation bootnodes hard-coded in `main.rs`.

### 6.2 Bonding Sequence

```mermaid
sequenceDiagram
    participant Us as Our Node
    participant P as Remote Peer

    Us->>P: Ping [version, from, to, expiry]
    Note over Us: store ping hash H in PeerState
    P-->>Us: Pong [to, H, expiry]
    Note over Us: got_pong = true; hash matches H ✓
    P->>Us: Ping [version, from, to, expiry]
    Us-->>P: Pong [to, ping_hash, expiry]
    Note over Us: ponged_them = true
    Note over Us,P: bonded() == true
```

The endpoint proof is asymmetric in timing — we might receive their Ping first (before our own Pong arrives). The handler checks `!st.got_pong` and issues a back-Ping in that case, covering both orderings.

### 6.3 Crawl Loop (Filter Off)

```mermaid
sequenceDiagram
    participant Us as Our Node
    participant B as Bonded Peer
    participant Nx as Neighbor Nodes
    participant Sup as RLPx Supervisor

    loop every 2s maintenance tick
        Us->>B: FindNode [random_target, expiry]
        Note over B: looks up 16 nodes near target
        B-->>Us: Neighbors [[ip, udp, tcp, id], ...]
        loop for each new node in Neighbors
            Us->>Nx: Ping
            Note over Us: PeerState::new(), emitted=true
            Us-)Sup: mpsc: Candidate {id, ip, tcp}
        end
    end
```

With the filter off (`fork_filter = None`), candidates are emitted immediately when a Neighbors entry is processed — no waiting for ENR. This maximises candidate throughput at the cost of including non-mainnet nodes, which are then discarded at the Status step.

### 6.4 Crawl Loop (Filter On)

```mermaid
sequenceDiagram
    participant Us as Our Node
    participant B as Bonded Peer
    participant Nx as Neighbor Nodes
    participant Sup as RLPx Supervisor

    loop every 2s maintenance tick
        Note over Us: ENR phase — freshly bonded peers only
        Us->>B: ENRRequest [expiry]
        B-->>Us: ENRResponse [req_hash, ENR]
        alt fork_hash == mainnet (0x07c9462e)
            Note over Us: fork_ok = true, emitted = true
            Us-)Sup: mpsc: Candidate {id, ip, tcp}
            Note over Us: FindNode eligible
            Us->>B: FindNode [random_target, expiry]
            B-->>Us: Neighbors [...]
            loop new nodes
                Us->>Nx: Ping
                Note over Us: await Pong, then ENRRequest next tick
            end
        else fork_hash mismatch or no eth entry
            Note over Us: fork_ok = false\nexcluded from FindNode crawl
        end
    end
```

With the filter on, the crawl is self-reinforcing on the mainnet subgraph: only fork-matched peers issue FindNode queries. Nodes without an `eth` ENR entry (which in practice is many discv4 nodes — see §7) are not promoted, starving the candidate pool.

### 6.5 Maintenance Tick Phases

The maintenance function runs every 2 seconds (`QUERY_INTERVAL`) and executes three phases in order:

1. **Eviction** — `peers.retain(|_, st| st.findnode_failures <= 5)`. Removes unresponsive peers.
2. **ENR phase** (filter-on only) — send ENRRequest to each bonded peer that hasn't been asked yet, up to 8 per tick.
3. **FindNode phase** — send FindNode to eligible bonded peers (filter-off: all bonded; filter-on: only `fork_ok`), up to 8 per tick, respecting a 5-second cooldown per peer.
4. **Re-ping phase** — re-ping unbonded peers to retry liveness, up to 8 per tick.

The cap of 8 per tick (`MAX_QUERIES_PER_TICK`) prevents UDP burst that would overwhelm NAT tables or remote nodes.

---

## 7. Experiments and Observations

### 7.1 Baseline: No Filter

**Setup**: 40 session slots, 4 bootnodes + whatever the peer cache contained (0 on first run). Run duration ~12 minutes.

**Observations**:
- Discovery crawl immediately exploded in breadth: 12 dialed → 900+ in the first 2 minutes. Most candidates came from Polygon (bor), Ronin, PulseChain, and miscellaneous forks.
- Without fast-drop on non-mainnet Status, all 12 slots (old cap) were saturated by non-mainnet peers. Zero mempool transactions observed.
- After adding fast-drop + raising the cap to 40: a real mainnet Geth/reth peer appeared within ~10 seconds and immediately delivered 266 transactions in one report window.
- The peer cache file was written with 2 confirmed mainnet peers after the first run; a restart reseeded them instantly.

**Key finding**: raw candidate throughput is not the bottleneck. Peer *quality* is. Non-mainnet peers consume a connection slot, a full ECIES handshake, a Hello, and a Status round-trip before we can drop them — each consuming ~2–3 seconds of real time and a slot.

### 7.2 ENR Filter On

**Setup**: same configuration, ENR filter enabled (`OBSERVER_ENR_FILTER=1`).

**Observations**:
- After bonding with ~25 peers in the first minute, fewer than 2 returned an ENRResponse with an `eth` entry at all. The rest either timed out silently or returned an ENR without the `eth` key.
- Candidate pool dropped to near zero. Only the single bootnode that also happened to answer ENRRequest made it through.
- The crawl contracted rather than expanded: FindNode was only sent to fork-matched peers, and since almost none matched, the discovery graph stopped growing.

**Root cause**: ENR support in discv4 requires EIP-778 implementation, which many older or non-Ethereum-fork nodes do not have. The discv4 spec requires answering ENRRequest for bonded nodes, but enforcement is weak and implementation is uneven.

**Conclusion**: the ENR filter is architecturally correct but currently too strict. It requires a fallback path: if a peer bonds but never replies to ENRRequest within a timeout, emit it anyway and rely on Status-level filtering. Default is now off.

### 7.3 Peer Cache Effectiveness

After a single run in filter-off mode, the cache file contained 2 mainnet enode entries. On restart:
- Both resolved immediately (they were bootnodes, always online).
- First mainnet RLPx session established in < 5 seconds vs. ~60 seconds cold.
- The cache grows with each run as more mainnet peers are confirmed via Status.

---

## 8. Design Decisions and Trade-offs

| Decision | Alternative | Reason chosen |
|----------|-------------|---------------|
| Single UDP socket, single event loop | Per-peer sockets | Simpler; UDP is connectionless; discv4 traffic volume is low |
| Recover sender from signature instead of trusting `from` field | Trust self-reported source | Spec-mandated; prevents spoofing |
| Source address from UDP envelope, not RLP `from` field | Trust self-reported source | Avoids needing our own public IP; simpler |
| Random-target FindNode (not Kademlia lookup) | Full 256-bucket routing table | Sufficient for harvesting; avoids routing table complexity |
| Leaf node: never answer inbound FindNode | Full DHT participant | Cannot be used as a traffic-amplification reflector |
| max 4000 peers in map | Unbounded | Memory bound; at ~200 bytes per PeerState, 4000 ≈ 800 KB |
| Emit on Neighbors (filter off) vs. wait for ENR | Always wait for ENR | ENR non-response is too common; Status filtering is a reliable fallback |
| Persist cache as enode:// text | Binary format | Human-readable; standard Ethereum format; easy to edit or inspect |

---

## 9. Known Limitations and Future Work

**Routing table (Kademlia)** — the current random-target walk is inefficient: it does not focus queries on the part of the keyspace nearest to our own node ID, and it may revisit the same region repeatedly. A proper 256-bucket Kademlia table with iterative lookup would find closer peers faster and fill the routing table more uniformly. This is noted as a `TODO(discv4-table)` in `discv4/mod.rs`.

**ENR filter hardening** — the ENR path needs:
- A per-peer ENRRequest timeout (e.g., 5 seconds).
- A fallback: if a peer bonds but never replies to ENRRequest, emit it as a candidate anyway and let Status do the final filter.
- Counting non-`eth` ENR replies as "no chain info" rather than "wrong chain", so nodes that support ENR but aren't Ethereum don't block the crawl.

**IPv6** — Neighbors entries with 16-byte IP fields are silently skipped. IPv6 discv4 peers are excluded until we add dual-stack support.

**EIP-1459 (DNS Discovery)** — Ethereum Foundation publishes a signed node list over DNS (`enrtree://...`). Seeding from DNS in addition to bootnodes would give a richer, chain-filtered starting set, especially useful for faster cold-start.

**Inbound Ping handling for cache** — when an inbound Ping arrives from an unknown mainnet peer, we bond with it but don't currently persist it to the peer cache (only peers confirmed via RLPx Status are cached). Storing bonded-and-fork-verified ENR responders would further enrich the cache.

---

## 10. Conclusions

The discv4 harvester provides a steady stream of dialable peer candidates by crawling the Ethereum DHT from a small set of seed nodes. The core bonding protocol (Ping/Pong endpoint proof) is correctly implemented with both-direction verification. The ENR/fork-id filter is implemented and functional but too strict for current network conditions, where ENR adoption is incomplete. The practical solution — fast-drop on Status mismatch with a raised session cap — is more reliable and is now the default. The file-based peer cache eliminates cold-start latency on subsequent runs. The main evolutionary path is a proper Kademlia routing table and a more tolerant ENR filter, both of which are deferred to the next phase.

---

## References

1. Maymounkov, P., Mazières, D. (2002). *Kademlia: A Peer-to-peer Information System Based on the XOR Metric*. IPTPS.
2. Ethereum Foundation. *devp2p discv4 specification*. https://github.com/ethereum/devp2p/blob/master/discv4.md
3. EIP-778: Ethereum Node Records (ENR). https://eips.ethereum.org/EIPS/eip-778
4. EIP-868: Node Discovery Protocol v4 – ENR Extension. https://eips.ethereum.org/EIPS/eip-868
5. EIP-2124: Fork Identifier for Chain Compatibility Checks. https://eips.ethereum.org/EIPS/eip-2124
6. EIP-1459: Node Discovery via DNS. https://eips.ethereum.org/EIPS/eip-1459
7. go-ethereum `p2p/discover` package. https://github.com/ethereum/go-ethereum/tree/master/p2p/discover
8. Reth `reth-network` crate. https://github.com/paradigmxyz/reth/tree/main/crates/net/network
