//! Per-chain token + pool metadata resolver. Once a discovered pool crosses an activity
//! threshold (Phase-1 census decides it's worth naming), this task answers four questions about
//! it on-chain via Multicall3: `token0()`, `token1()`, `fee()`, then `decimals()` / `symbol()`
//! for any token we haven't already cached. The answers feed back into `PoolState`'s layered
//! catalog so the next `Sync` / V3-`Swap` on that pool gets priced normally — the existing curated
//! path stays unchanged, the resolver just fills in the missing rows at runtime.
//!
//! Two design choices worth highlighting:
//!
//!   * **Dedicated WebSocket.** A second connection per chain (separate from `ingest::run`)
//!     keeps subscriptions and request/response on independent sockets. If the resolver socket
//!     drops, prices keep flowing on the ingester; the reconnect logic is independent and simple.
//!
//!   * **Multicall3, `aggregate3` with `allowFailure=true`.** One eth_call replaces N round-trips;
//!     `allowFailure` lets V2 pools (no `fee()`) and bytes32-symbol tokens fail per-element
//!     instead of aborting the whole batch. Multicall3 is at the same address on every chain we
//!     run, so we don't need per-chain config for it.
//!
//! The disk cache (one file per chain) makes resolution survive restarts — we don't replay the
//! same 100+ pools every dev run.

use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::stream::SplitSink;
use futures_util::stream::SplitStream;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::time::sleep;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use crate::eth::abi::{self, selectors, Call3};
use crate::eth::chains::ChainSpec;
use crate::eth::endpoint::{jittered_backoff, next_backoff, EndpointPool};
use crate::eth::pool::PoolState;

/// Canonical Multicall3 deployment, identical across every EVM chain we run (Eth mainnet, Base,
/// Arbitrum, Optimism, …). One constant, no per-chain table needed.
pub const MULTICALL3: [u8; 20] = [
    0xca, 0x11, 0xbd, 0xe0, 0x59, 0x77, 0xb3, 0x63, 0x11, 0x67, 0x02, 0x88, 0x62, 0xbe, 0x2a, 0x17,
    0x39, 0x76, 0xca, 0x11,
];

const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// A resolver session that runs at least this long is "healthy" — reset endpoint pool to head.
const HEALTHY_SESSION: Duration = Duration::from_secs(300);

/// One resolution job: an address PoolState wants metadata for. Sent over the resolve channel
/// `PoolState::observe()` installs; resolver dedupes against its own pending+done sets so the
/// same pool isn't re-queued every swap.
pub type ResolveSender = mpsc::UnboundedSender<[u8; 20]>;
pub type ResolveReceiver = mpsc::UnboundedReceiver<[u8; 20]>;

/// All knobs tuned per chain at runtime via env. Defaults are conservative for free public RPCs.
pub struct ResolveConfig {
    /// Pause between batches — rate-limit so we don't get throttled by drpc/tenderly.
    pub interval: Duration,
    /// Cap on pools resolved per batch (Multicall3 docs recommend 10-50 to stay under RPC gas limits).
    pub batch: usize,
    /// Retry cooldown for a pool that just failed, in number of subsequent batches.
    pub retry_cooldown: usize,
    /// Path of the per-chain on-disk cache file.
    pub cache_path: String,
}

impl ResolveConfig {
    pub fn from_env(chain_name: &str) -> Self {
        let parse_ms = |k: &str, default| {
            std::env::var(k).ok().and_then(|s| s.parse::<u64>().ok()).map(Duration::from_millis).unwrap_or(default)
        };
        let parse_usize = |k: &str, default| {
            std::env::var(k).ok().and_then(|s| s.parse::<usize>().ok()).unwrap_or(default)
        };
        let cache_dir = std::env::var("OBSERVER_RESOLVE_CACHE_DIR").unwrap_or_else(|_| "cache".to_string());
        let cache_path = format!("{cache_dir}/resolved-{}.txt", chain_name.to_ascii_lowercase());
        Self {
            // 2s default = ~15 resolutions/sec sustained (batch=30 ÷ interval=2s). Conservative
            // for free public RPC; eats well under a typical 30 req/s anon limit. The trade-off
            // is a small extra delay (≈ 2-3 s typical) before a newly-observed pool gets its
            // metadata — irrelevant for measurement, irrelevant for long-tail edges, and only
            // mildly relevant for sub-second blue-chip races we explicitly don't compete in.
            interval: parse_ms("OBSERVER_RESOLVE_INTERVAL_MS", Duration::from_millis(2000)),
            batch: parse_usize("OBSERVER_RESOLVE_BATCH", 30),
            retry_cooldown: parse_usize("OBSERVER_RESOLVE_RETRY_COOLDOWN", 20),
            cache_path,
        }
    }
}

/// Load any previously-resolved (token, pool) records and register them with `state` *before*
/// the ingester or resolver task starts. Returns the count loaded (purely for the startup log).
pub fn warm_state_from_cache(spec: &ChainSpec, state: &Arc<Mutex<PoolState>>) -> usize {
    let cfg = ResolveConfig::from_env(spec.name);
    let entries = load_cache(&cfg.cache_path);
    if entries.tokens.is_empty() && entries.pools.is_empty() {
        return 0;
    }
    let mut s = state.lock().unwrap();
    for (addr, sym, dec) in &entries.tokens {
        s.register_token(*addr, sym.clone(), *dec);
    }
    for (addr, t0, t1, fee, label) in &entries.pools {
        s.register_pool(*addr, *t0, *t1, *fee, label.clone());
    }
    entries.tokens.len() + entries.pools.len()
}

/// Run the resolver for one chain until shutdown, reconnecting with capped exponential backoff.
/// Mirror of `ingest::run` — same shape, different role.
pub async fn run(
    spec: &'static ChainSpec,
    state: Arc<Mutex<PoolState>>,
    mut rx: ResolveReceiver,
    mut shutdown: watch::Receiver<bool>,
) {
    let cfg = ResolveConfig::from_env(spec.name);
    let mut pool = EndpointPool::new(spec.ws_urls());
    let mut backoff = Duration::from_secs(1);

    // Queue of addresses to resolve, plus a "do not bother again until cooldown" map for failures.
    let mut queue: VecDeque<[u8; 20]> = VecDeque::new();
    let mut pending: HashSet<[u8; 20]> = HashSet::new();
    let mut cooldown: HashMap<[u8; 20], usize> = HashMap::new();
    // A "do not retry this chain again" cap — if a pool fails three times, leave it alone.
    let mut permafail: HashSet<[u8; 20]> = HashSet::new();
    let mut fail_count: HashMap<[u8; 20], u8> = HashMap::new();

    while !*shutdown.borrow() {
        let url = pool.current().to_string();
        let started = Instant::now();
        // Inline match — see ingest::run for why the result isn't bound to a named local.
        let mut done = false;
        match session(spec, &url, &state, &cfg, &mut rx, &mut queue, &mut pending, &mut cooldown, &mut permafail, &mut fail_count, &mut shutdown).await {
            Ok(()) => done = true,
            Err(e) => eprintln!("[{}] resolver ({url}): {e}", spec.name),
        }
        if done { break; }

        let lived = started.elapsed();
        if lived >= HEALTHY_SESSION {
            pool.reset();
            backoff = Duration::from_secs(1);
        } else if pool.len() > 1 {
            pool.advance();
        }

        let delay = jittered_backoff(backoff, MAX_BACKOFF);
        eprintln!("[{}] resolver: reconnecting in {delay:?}", spec.name);
        tokio::select! {
            _ = shutdown.changed() => {}
            _ = sleep(delay) => {}
        }
        backoff = next_backoff(backoff, MAX_BACKOFF);
    }
}

type WsWrite = SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, Message>;
type WsRead = SplitStream<WebSocketStream<MaybeTlsStream<TcpStream>>>;

#[allow(clippy::too_many_arguments)]
async fn session(
    spec: &'static ChainSpec,
    url: &str,
    state: &Arc<Mutex<PoolState>>,
    cfg: &ResolveConfig,
    rx: &mut ResolveReceiver,
    queue: &mut VecDeque<[u8; 20]>,
    pending: &mut HashSet<[u8; 20]>,
    cooldown: &mut HashMap<[u8; 20], usize>,
    permafail: &mut HashSet<[u8; 20]>,
    fail_count: &mut HashMap<[u8; 20], u8>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(), Box<dyn Error>> {
    let (ws, _) = connect_async(url).await?;
    let (mut write, mut read) = ws.split();
    println!("[{}] resolver connected: {url}", spec.name);

    let mut tick = tokio::time::interval(cfg.interval);
    // The interval fires immediately on first poll otherwise — eat the first tick so we don't
    // hit the endpoint before we've drained pending requests at least once.
    tick.tick().await;

    let mut next_req_id: u64 = 100_000;

    loop {
        tokio::select! {
            _ = shutdown.changed() => return Ok(()),
            addr = rx.recv() => {
                let Some(addr) = addr else { return Ok(()) };
                enqueue(addr, queue, pending, permafail);
            }
            _ = tick.tick() => {
                // Decrement cooldowns each tick; pools whose cooldown reaches zero are eligible again.
                cooldown.retain(|addr, n| {
                    if *n <= 1 {
                        enqueue(*addr, queue, pending, permafail);
                        false
                    } else {
                        *n -= 1;
                        true
                    }
                });

                if queue.is_empty() { continue; }
                let batch_size = queue.len().min(cfg.batch);
                let batch: Vec<[u8; 20]> = queue.drain(..batch_size).collect();
                for a in &batch { pending.remove(a); }

                let outcome = resolve_batch(spec, &batch, state, cfg, &mut next_req_id, &mut write, &mut read).await;
                match outcome {
                    Ok(failed) => {
                        for addr in failed {
                            let n = fail_count.entry(addr).or_insert(0);
                            *n += 1;
                            if *n >= 3 {
                                permafail.insert(addr);
                                eprintln!("[{}] resolver: giving up on {} after {n} failures", spec.name, hex20(&addr));
                            } else {
                                cooldown.insert(addr, cfg.retry_cooldown);
                            }
                        }
                    }
                    Err(e) => {
                        // Connection-level failure: re-queue everything, bail out so the outer
                        // loop reconnects with backoff.
                        for addr in batch { enqueue(addr, queue, pending, permafail); }
                        return Err(e);
                    }
                }
            }
        }
    }
}

fn enqueue(addr: [u8; 20], queue: &mut VecDeque<[u8; 20]>, pending: &mut HashSet<[u8; 20]>, permafail: &HashSet<[u8; 20]>) {
    if permafail.contains(&addr) { return; }
    if pending.insert(addr) {
        queue.push_back(addr);
    }
}

/// Resolve a batch of pool addresses. Returns the set of addresses that failed for retryable
/// reasons (RPC said the call failed). A connection-level error bubbles up as `Err`.
async fn resolve_batch(
    spec: &'static ChainSpec,
    batch: &[[u8; 20]],
    state: &Arc<Mutex<PoolState>>,
    cfg: &ResolveConfig,
    next_id: &mut u64,
    write: &mut WsWrite,
    read: &mut WsRead,
) -> Result<Vec<[u8; 20]>, Box<dyn Error>> {
    let sels = selectors();
    let mut calls: Vec<Call3<'_>> = Vec::with_capacity(batch.len() * 3);
    for addr in batch {
        calls.push(Call3 { target: *addr, allow_failure: true, call_data: &sels.token0 });
        calls.push(Call3 { target: *addr, allow_failure: true, call_data: &sels.token1 });
        calls.push(Call3 { target: *addr, allow_failure: true, call_data: &sels.fee });
    }
    let encoded = abi::encode_aggregate3(&calls);

    let pool_meta = match eth_call(&MULTICALL3, &encoded, next_id, write, read).await? {
        Some(bytes) => bytes,
        None => return Ok(batch.to_vec()), // entire call reverted — try again later
    };
    let results = match abi::decode_aggregate3_result(&pool_meta) {
        Some(r) => r,
        None => {
            eprintln!("[{}] resolver: failed to decode aggregate3 return ({} bytes)", spec.name, pool_meta.len());
            return Ok(batch.to_vec());
        }
    };

    // Walk results in groups of three (token0, token1, fee) and decide what to do per pool.
    let mut failed: Vec<[u8; 20]> = Vec::new();
    let mut tentative: Vec<TentativePool> = Vec::new();
    let mut new_tokens: HashSet<[u8; 20]> = HashSet::new();

    {
        let st = state.lock().unwrap();
        for (i, addr) in batch.iter().enumerate() {
            let t0_res = results.get(i * 3).and_then(Option::as_ref).and_then(|b| abi::decode_address(b));
            let t1_res = results.get(i * 3 + 1).and_then(Option::as_ref).and_then(|b| abi::decode_address(b));
            let fee_res = results.get(i * 3 + 2).and_then(Option::as_ref).and_then(|b| abi::decode_uint(b));

            let (Some(t0), Some(t1)) = (t0_res, t1_res) else {
                failed.push(*addr);
                continue;
            };
            // V3 `fee()` returns hundredths of a basis point (500 = 0.05% = 5bps). V2 pools
            // don't implement it (the per-call result is None); fall back to 30bps, the V2/Sushi
            // standard.
            let fee_bps: u16 = match fee_res {
                Some(raw) => ((raw / 100).min(u16::MAX as u64)) as u16,
                None => 30,
            };

            tentative.push(TentativePool { address: *addr, token0: t0, token1: t1, fee_bps });
            // Skip the eth_call for any token whose (symbol, decimals) we already have — saves
            // a slot in the next Multicall3 batch for tokens we genuinely don't know yet.
            if st.token_meta(&t0).is_none() { new_tokens.insert(t0); }
            if st.token_meta(&t1).is_none() { new_tokens.insert(t1); }
        }
    }

    // Phase B: resolve every token we haven't seen before. One more Multicall3 batch.
    if !new_tokens.is_empty() {
        let token_list: Vec<[u8; 20]> = new_tokens.iter().copied().collect();
        let mut token_calls: Vec<Call3<'_>> = Vec::with_capacity(token_list.len() * 2);
        for t in &token_list {
            token_calls.push(Call3 { target: *t, allow_failure: true, call_data: &sels.decimals });
            token_calls.push(Call3 { target: *t, allow_failure: true, call_data: &sels.symbol });
        }
        let token_encoded = abi::encode_aggregate3(&token_calls);
        let token_meta = eth_call(&MULTICALL3, &token_encoded, next_id, write, read).await?;
        if let Some(bytes) = token_meta {
            if let Some(token_results) = abi::decode_aggregate3_result(&bytes) {
                let mut st = state.lock().unwrap();
                for (i, t) in token_list.iter().enumerate() {
                    let dec_res = token_results.get(i * 2).and_then(Option::as_ref).and_then(|b| abi::decode_uint(b));
                    let sym_res = token_results.get(i * 2 + 1).and_then(Option::as_ref).and_then(|b| abi::decode_symbol(b));
                    let (Some(decimals), Some(symbol)) = (dec_res, sym_res) else { continue };
                    // ERC-20 says decimals fits in a uint8; reject obvious garbage.
                    if decimals > 30 { continue; }
                    st.register_token(*t, symbol, decimals as u8);
                }
            }
        }
    }

    // Now register every pool whose tokens are *both* known (curated table + just-resolved).
    {
        let mut st = state.lock().unwrap();
        for tp in &tentative {
            let Some((sym0, _)) = st.token_meta(&tp.token0) else {
                failed.push(tp.address);
                continue;
            };
            let Some((sym1, _)) = st.token_meta(&tp.token1) else {
                failed.push(tp.address);
                continue;
            };
            let kind = if tp.fee_bps == 30 { "V2" } else { "V3" };
            let label = format!("{kind} {}/{} {}bps", sym0, sym1, tp.fee_bps);
            st.register_pool(tp.address, tp.token0, tp.token1, tp.fee_bps, label.clone());
            println!("  [{}] resolved {} as {}", spec.name, hex20(&tp.address), label);
        }
    }

    // Snapshot the cache file after a successful batch. Cheap (tens of KB), simple recovery story.
    persist_cache(state, &cfg.cache_path);

    Ok(failed)
}

struct TentativePool {
    address: [u8; 20],
    token0: [u8; 20],
    token1: [u8; 20],
    fee_bps: u16,
}

/// One JSON-RPC `eth_call` on the resolver socket. Strict request/response: send, then read until
/// we see a message with the matching `id`. Non-matching messages (e.g. unsolicited pong frames)
/// are skipped. Returns `Ok(None)` if the call itself reverted, `Err` for transport-level issues.
async fn eth_call(
    to: &[u8; 20],
    data: &[u8],
    next_id: &mut u64,
    write: &mut WsWrite,
    read: &mut WsRead,
) -> Result<Option<Vec<u8>>, Box<dyn Error>> {
    let id = *next_id;
    *next_id += 1;
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "eth_call",
        "params": [
            { "to": hex20(to), "data": hex_bytes(data) },
            "latest",
        ],
    });
    write.send(Message::text(body.to_string())).await?;

    loop {
        let Some(msg) = read.next().await else { return Err("resolver ws stream ended".into()) };
        match msg? {
            Message::Text(txt) => {
                let Ok(v) = serde_json::from_str::<Value>(txt.as_str()) else { continue };
                if v.get("id").and_then(Value::as_u64) != Some(id) { continue; }
                if v.get("error").is_some() {
                    // Provider says the eth_call reverted (or rejected the request). Not fatal.
                    return Ok(None);
                }
                let Some(result) = v.get("result").and_then(Value::as_str) else { return Ok(None) };
                let Some(bytes) = decode_hex(result) else { return Ok(None) };
                return Ok(Some(bytes));
            }
            Message::Ping(p) => write.send(Message::Pong(p)).await?,
            Message::Close(_) => return Err("resolver ws closed by server".into()),
            _ => {}
        }
    }
}

// --- disk cache ---

struct LoadedCache {
    tokens: Vec<([u8; 20], String, u8)>,
    pools: Vec<([u8; 20], [u8; 20], [u8; 20], u16, String)>,
}

fn load_cache(path: &str) -> LoadedCache {
    let mut out = LoadedCache { tokens: Vec::new(), pools: Vec::new() };
    let Ok(text) = std::fs::read_to_string(path) else { return out };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        if let Some(rest) = line.strip_prefix("token ") {
            let mut parts = rest.splitn(3, ' ');
            let (Some(addr), Some(sym), Some(dec)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let (Some(addr), Ok(dec)) = (parse_addr(addr), dec.parse::<u8>()) else { continue };
            out.tokens.push((addr, sym.to_string(), dec));
        } else if let Some(rest) = line.strip_prefix("pool ") {
            let mut parts = rest.splitn(5, ' ');
            let (Some(addr), Some(t0), Some(t1), Some(fee), Some(label)) =
                (parts.next(), parts.next(), parts.next(), parts.next(), parts.next()) else { continue };
            let (Some(addr), Some(t0), Some(t1), Ok(fee)) =
                (parse_addr(addr), parse_addr(t0), parse_addr(t1), fee.parse::<u16>()) else { continue };
            out.pools.push((addr, t0, t1, fee, label.to_string()));
        }
    }
    out
}

fn persist_cache(state: &Arc<Mutex<PoolState>>, path: &str) {
    let (tokens, pools) = {
        let st = state.lock().unwrap();
        (st.dump_resolved_tokens(), st.dump_resolved_pools())
    };
    if let Some(parent) = std::path::Path::new(path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut buf = String::with_capacity(64 * (tokens.len() + pools.len()));
    buf.push_str("# auto-generated by the resolver. token <addr> <symbol> <decimals>; pool <addr> <token0> <token1> <fee_bps> <label>\n");
    for (addr, sym, dec) in &tokens {
        buf.push_str(&format!("token {} {} {}\n", hex20(addr), sym, dec));
    }
    for (addr, t0, t1, fee, label) in &pools {
        buf.push_str(&format!("pool {} {} {} {} {}\n", hex20(addr), hex20(t0), hex20(t1), fee, label));
    }
    if let Err(e) = std::fs::write(path, buf) {
        eprintln!("resolver: failed to write cache {path}: {e}");
    }
}

// --- hex helpers (kept local; ingester has its own, this avoids creating a leaky shared module) ---

fn hex20(addr: &[u8; 20]) -> String {
    let mut s = String::with_capacity(42);
    s.push_str("0x");
    for b in addr {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("0x");
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.strip_prefix("0x")?;
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()).collect()
}

fn parse_addr(s: &str) -> Option<[u8; 20]> {
    let bytes = decode_hex(s)?;
    bytes.try_into().ok()
}
