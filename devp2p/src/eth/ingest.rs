//! Multi-chain price ingester over public WebSocket RPC. For a given `ChainSpec` we open one
//! WebSocket, `eth_subscribe` to `newHeads` (the block clock) and to `logs` (unfiltered by
//! default, the "census first" stance), then decode each log with the same `receipt::decode_event`
//! the eth/69 receipt path uses and feed the chain's `PoolState`.
//!
//! This is the architectural pivot for L2s: they have no p2p mempool, so confirmed state over
//! `eth_subscribe` is the free, public signal. Self-hosting a node only changes the endpoint
//! list, not this code.
//!
//! Three reliability features live here, all addressing public-RPC reality:
//!
//!   * **Endpoint rotation** — each `ChainSpec` carries 1+ URLs; we advance on session failure
//!     and reset to the primary after a healthy session. One provider rate-limiting doesn't kill
//!     the chain.
//!   * **Jittered backoff** — reconnect delay has ±25% randomness, so multiple chains' retries
//!     don't lock-step and arrive at a provider in the same 30s window.
//!   * **Subscription scope rotation (optional)** — set `OBSERVER_WS_SCOPE_ROTATION=50:10` to
//!     spend 50s on the full firehose, then 10s on a curated-pool-only filtered subscription.
//!     Trades discovery latency for sustained traffic; unset = always unfiltered (default).

use std::collections::HashMap;
use std::error::Error;
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio::time::sleep;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

use crate::eth::chains::ChainSpec;
use crate::eth::endpoint::{jittered_backoff, next_backoff, parse_scope_rotation, EndpointPool};
use crate::eth::pool::PoolState;
use crate::eth::receipt::{self, PoolUpdate};

const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Session lasting at least this long is considered "healthy" — reset backoff and prefer the
/// primary endpoint again on the next failure.
const HEALTHY_SESSION: Duration = Duration::from_secs(300);

/// rustls needs a process-wide crypto provider chosen explicitly (we pull only `ring`). Install
/// it once, before the first `wss://` handshake; idempotent across all chain ingesters.
static CRYPTO_PROVIDER: Once = Once::new();

fn install_crypto_provider() {
    CRYPTO_PROVIDER.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Run the ingester for one chain until shutdown, rotating endpoints and reconnecting with
/// jittered exponential backoff.
pub async fn run(spec: &'static ChainSpec, state: Arc<Mutex<PoolState>>, mut shutdown: watch::Receiver<bool>) {
    install_crypto_provider();
    let mut pool = EndpointPool::new(spec.ws_urls());
    let mut backoff = Duration::from_secs(1);

    while !*shutdown.borrow() {
        let url = pool.current().to_string();
        let started = Instant::now();
        // Consume the session result inline — keeping it in a named local would make the
        // returned future hold a `Box<dyn Error>` across the next await (not Send).
        let mut done = false;
        match session(spec, &url, &state, &mut shutdown).await {
            Ok(()) => done = true,
            Err(e) => eprintln!("[{}] ws ingester ({url}): {e}", spec.name),
        }
        if done { break; }

        let lived = started.elapsed();
        if lived >= HEALTHY_SESSION {
            // The endpoint was working; just a transient drop. Reset to head and clear backoff.
            pool.reset();
            backoff = Duration::from_secs(1);
        } else if pool.len() > 1 {
            // Quick failure; try the next endpoint on the next loop iteration.
            pool.advance();
        }

        let delay = jittered_backoff(backoff, MAX_BACKOFF);
        eprintln!("[{}] ws ingester: reconnecting in {delay:?}", spec.name);
        tokio::select! {
            _ = shutdown.changed() => {}
            _ = sleep(delay) => {}
        }
        backoff = next_backoff(backoff, MAX_BACKOFF);
    }
}

/// Subscription scope. Unfiltered = whole-chain log firehose (the census). Filtered = only the
/// curated pool address list from `ChainSpec` (tight, low-bandwidth).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Unfiltered,
    Filtered,
}

impl Scope {
    fn flip(self) -> Self {
        match self {
            Scope::Unfiltered => Scope::Filtered,
            Scope::Filtered => Scope::Unfiltered,
        }
    }
}

/// One connection: subscribe, then pump notifications into `state` until the socket drops or we
/// are asked to shut down.
async fn session(
    spec: &'static ChainSpec,
    url: &str,
    state: &Arc<Mutex<PoolState>>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(), Box<dyn Error>> {
    let (ws, _) = connect_async(url).await?;
    let (mut write, mut read) = ws.split();
    println!("[{}] ws connected: {url}", spec.name);

    // Tracks which JSON-RPC request id corresponds to which subscription kind. We can re-subscribe
    // logs mid-session (scope rotation), so the id-to-kind mapping grows over time.
    let mut next_req_id: u64 = 1;
    let mut pending_subs: HashMap<u64, &'static str> = HashMap::new();
    let mut heads_sub = String::new();
    let mut logs_sub = String::new();

    // Initial subscriptions: heads always, logs starts unfiltered.
    subscribe(&mut write, &mut next_req_id, "heads", &json!(["newHeads"]), &mut pending_subs).await?;

    let rotation = parse_scope_rotation();
    let initial_scope = Scope::Unfiltered;
    let initial_filter = build_log_params(spec, initial_scope);
    subscribe(&mut write, &mut next_req_id, "logs", &initial_filter, &mut pending_subs).await?;
    if rotation.is_some() {
        println!("[{}] scope rotation: {:?}", spec.name, rotation.unwrap());
    }

    let mut current_scope = initial_scope;
    // When `rotation` is `Some`, this fires periodically and we flip the logs subscription.
    let mut next_flip = rotation.map(|(unf, _)| Instant::now() + unf);

    loop {
        // Time until the next scope flip (only meaningful when rotation is enabled).
        let now = Instant::now();
        let flip_in: Option<Duration> = next_flip.map(|t| t.saturating_duration_since(now));

        tokio::select! {
            _ = shutdown.changed() => return Ok(()),

            // Wake up exactly when the next flip is due; do nothing here if disabled.
            _ = sleep(flip_in.unwrap_or(Duration::from_secs(86_400))), if flip_in.is_some() => {
                if let Some((unf, filt)) = rotation {
                    rotate_scope(
                        spec,
                        &mut write,
                        &mut next_req_id,
                        &mut pending_subs,
                        &mut logs_sub,
                        &mut current_scope,
                    ).await?;
                    let dwell = match current_scope { Scope::Unfiltered => unf, Scope::Filtered => filt };
                    next_flip = Some(Instant::now() + dwell);
                }
            }

            msg = read.next() => {
                let Some(msg) = msg else { return Err("ws stream ended".into()) };
                match msg? {
                    Message::Text(txt) => {
                        handle_text(txt.as_str(), spec, state, &mut pending_subs, &mut heads_sub, &mut logs_sub);
                    }
                    Message::Ping(p) => write.send(Message::Pong(p)).await?,
                    Message::Close(_) => return Err("ws closed by server".into()),
                    _ => {}
                }
            }
        }
    }
}

/// Send a subscribe request and remember which kind ("heads" / "logs") the response id should bind to.
async fn subscribe<W>(
    write: &mut W,
    next_id: &mut u64,
    kind: &'static str,
    params: &Value,
    pending: &mut HashMap<u64, &'static str>,
) -> Result<(), Box<dyn Error>>
where
    W: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let id = *next_id;
    *next_id += 1;
    pending.insert(id, kind);
    let body = json!({ "jsonrpc": "2.0", "id": id, "method": "eth_subscribe", "params": params });
    write.send(Message::text(body.to_string())).await?;
    Ok(())
}

/// Flip the logs subscription from unfiltered <-> filtered. Sends `eth_unsubscribe` for the
/// current sub then `eth_subscribe` with the new scope. We don't wait for the unsub response —
/// the new sub id will overwrite `logs_sub` once handle_text sees it.
async fn rotate_scope<W>(
    spec: &'static ChainSpec,
    write: &mut W,
    next_id: &mut u64,
    pending: &mut HashMap<u64, &'static str>,
    logs_sub: &mut String,
    current_scope: &mut Scope,
) -> Result<(), Box<dyn Error>>
where
    W: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    if !logs_sub.is_empty() {
        let unsub_id = *next_id;
        *next_id += 1;
        let body = json!({ "jsonrpc": "2.0", "id": unsub_id, "method": "eth_unsubscribe", "params": [logs_sub.clone()] });
        write.send(Message::text(body.to_string())).await?;
        logs_sub.clear();
    }
    *current_scope = current_scope.flip();
    let params = build_log_params(spec, *current_scope);
    subscribe(write, next_id, "logs", &params, pending).await?;
    println!(
        "[{}] scope -> {}",
        spec.name,
        match *current_scope { Scope::Unfiltered => "unfiltered", Scope::Filtered => "filtered" },
    );
    Ok(())
}

/// JSON-RPC params for a logs subscription in the given scope. Filtered uses the curated address
/// list from the chain spec — small enough that any provider will accept it as a filter.
fn build_log_params(spec: &ChainSpec, scope: Scope) -> Value {
    match scope {
        Scope::Unfiltered => json!(["logs", {}]),
        Scope::Filtered => {
            let addrs: Vec<String> = spec.pools.iter().map(|p| addr_to_hex(&p.address)).collect();
            json!(["logs", { "address": addrs }])
        }
    }
}

/// Route one text frame: either a subscription-id response or an `eth_subscription` notification.
fn handle_text(
    txt: &str,
    spec: &'static ChainSpec,
    state: &Arc<Mutex<PoolState>>,
    pending: &mut HashMap<u64, &'static str>,
    heads_sub: &mut String,
    logs_sub: &mut String,
) {
    let Ok(v) = serde_json::from_str::<Value>(txt) else { return };

    // A subscribe request that failed comes back as `{"id":N,"error":{...}}`; surface it so a
    // chain that silently won't serve `logs`/`newHeads` is visible rather than just inert.
    if let Some(id) = v.get("id").and_then(Value::as_u64) {
        let kind = pending.remove(&id);
        if let Some(err) = v.get("error") {
            let stream = kind.unwrap_or("call");
            eprintln!("[{}] {stream} subscribe rejected: {err}", spec.name);
            return;
        }
        // Subscribe response: `{"id":N,"result":"0x<subId>"}` — bind the id to its stream kind.
        if let Some(res) = v.get("result").and_then(Value::as_str) {
            match kind {
                Some("heads") => *heads_sub = res.to_string(),
                Some("logs") => *logs_sub = res.to_string(),
                _ => {} // e.g. an `eth_unsubscribe` ack (kind not stored)
            }
        }
        return;
    }

    if v.get("method").and_then(Value::as_str) != Some("eth_subscription") {
        return;
    }
    let Some(params) = v.get("params") else { return };
    let sub = params.get("subscription").and_then(Value::as_str).unwrap_or_default();
    let Some(result) = params.get("result") else { return };

    if sub == heads_sub {
        if let Some(n) = result.get("number").and_then(Value::as_str).and_then(hex_to_u64) {
            state.lock().unwrap().note_block(n);
        }
    } else if sub == logs_sub {
        apply_log(result, spec, state);
    }
}

/// Decode one `logs` notification and apply it to the chain's pool state.
fn apply_log(log: &Value, spec: &'static ChainSpec, state: &Arc<Mutex<PoolState>>) {
    let Some(pool) = log.get("address").and_then(Value::as_str).and_then(hex_to_addr) else { return };
    let Some(topic0) = log
        .get("topics")
        .and_then(Value::as_array)
        .and_then(|t| t.first())
        .and_then(Value::as_str)
        .and_then(hex_to_vec)
    else {
        return;
    };
    let Some(data) = log.get("data").and_then(Value::as_str).and_then(hex_to_vec) else { return };
    let block = log.get("blockNumber").and_then(Value::as_str).and_then(hex_to_u64).unwrap_or(0);

    let Some(update) = receipt::decode_event(pool, &topic0, &data) else { return };
    if debug_enabled() {
        let known = spec.pools.iter().any(|p| p.address == pool);
        eprintln!("[{}] log {} (tracked={known})", spec.name, addr_to_hex(&pool));
    }
    let hit = {
        let mut st = state.lock().unwrap();
        match update {
            PoolUpdate::Sync { pool, reserve0, reserve1 } => st.update_v2(pool, reserve0, reserve1, block),
            PoolUpdate::V3Swap { pool, sqrt_price_x96, liquidity, tick } => {
                st.update_v3(pool, sqrt_price_x96, liquidity, tick, block)
            }
        }
    };
    if hit {
        let label = spec.pools.iter().find(|p| p.address == pool).map(|p| p.label).unwrap_or("?");
        println!("  [{}] {label} update @ #{block}", spec.name);
    }
}

fn debug_enabled() -> bool {
    matches!(std::env::var("OBSERVER_WS_DEBUG").as_deref(), Ok("1") | Ok("on") | Ok("true"))
}

fn addr_to_hex(bytes: &[u8; 20]) -> String {
    let mut s = String::with_capacity(42);
    s.push_str("0x");
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn hex_to_vec(s: &str) -> Option<Vec<u8>> {
    let s = s.strip_prefix("0x")?;
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()).collect()
}

fn hex_to_addr(s: &str) -> Option<[u8; 20]> {
    hex_to_vec(s)?.try_into().ok()
}

fn hex_to_u64(s: &str) -> Option<u64> {
    u64::from_str_radix(s.strip_prefix("0x")?, 16).ok()
}
