//! Multi-chain price ingester over public WebSocket RPC. For a given `ChainSpec` we open one
//! WebSocket, `eth_subscribe` to `newHeads` (the block clock) and to `logs` filtered to the
//! chain's tracked pool addresses, then decode each log with the same `receipt::decode_event`
//! the eth/69 receipt path uses and feed the chain's `PoolState`. (We filter by address, not
//! topic, because several public providers ignore topic filters on log subscriptions; the
//! decoder discards anything that isn't a `Sync` / V3 `Swap` anyway.)
//!
//! This is the architectural pivot for L2s: they have no p2p mempool, so confirmed state over
//! `eth_subscribe` is the free, public signal. Self-hosting a node only changes the endpoint
//! (`ws_env`), not this code.

use std::error::Error;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio::time::sleep;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

use crate::eth::chains::ChainSpec;
use crate::eth::pool::PoolState;
use crate::eth::receipt::{self, PoolUpdate};

const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// rustls needs a process-wide crypto provider chosen explicitly (we pull only `ring`). Install
/// it once, before the first `wss://` handshake; idempotent across all chain ingesters.
static CRYPTO_PROVIDER: Once = Once::new();

fn install_crypto_provider() {
    CRYPTO_PROVIDER.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Run the ingester for one chain until shutdown, reconnecting with capped exponential backoff.
pub async fn run(spec: &'static ChainSpec, state: Arc<Mutex<PoolState>>, mut shutdown: watch::Receiver<bool>) {
    install_crypto_provider();
    let url = spec.ws_url();
    let mut backoff = Duration::from_secs(1);

    while !*shutdown.borrow() {
        match session(spec, &url, &state, &mut shutdown).await {
            Ok(()) => break, // graceful shutdown
            Err(e) => eprintln!("[{}] ws ingester: {e}; reconnecting in {backoff:?}", spec.name),
        }
        tokio::select! {
            _ = shutdown.changed() => {}
            _ = sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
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

    let heads = json!({"jsonrpc":"2.0","id":1,"method":"eth_subscribe","params":["newHeads"]});
    // Scan everything by default: subscribe to *all* logs (no filter) and let `decode_event` keep
    // only Sync / V3-Swap. This is the "census first, filter later" stance — every AMM pool active
    // on the chain shows up, not just the curated handful. (Topic filters are unreliable on public
    // providers like publicnode anyway, which silently ignore them.) `OBSERVER_WS_FILTER` (raw
    // JSON) narrows this without a rebuild, e.g. `{"address":[...]}` for a low-bandwidth curated run.
    let filter = match std::env::var("OBSERVER_WS_FILTER") {
        Ok(raw) => serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({})),
        Err(_) => json!({}),
    };
    let logs = json!({"jsonrpc":"2.0","id":2,"method":"eth_subscribe","params":["logs", filter]});
    write.send(Message::text(heads.to_string())).await?;
    write.send(Message::text(logs.to_string())).await?;

    // The node assigns an opaque id to each subscription; learn which is heads vs logs from the
    // request-id echoed in the response, so notifications can be routed.
    let mut heads_sub = String::new();
    let mut logs_sub = String::new();

    loop {
        tokio::select! {
            _ = shutdown.changed() => return Ok(()),
            msg = read.next() => {
                let Some(msg) = msg else { return Err("ws stream ended".into()) };
                match msg? {
                    Message::Text(txt) => {
                        handle_text(txt.as_str(), spec, state, &mut heads_sub, &mut logs_sub);
                    }
                    Message::Ping(p) => write.send(Message::Pong(p)).await?,
                    Message::Close(_) => return Err("ws closed by server".into()),
                    _ => {}
                }
            }
        }
    }
}

/// Route one text frame: either a subscription-id response or an `eth_subscription` notification.
fn handle_text(
    txt: &str,
    spec: &'static ChainSpec,
    state: &Arc<Mutex<PoolState>>,
    heads_sub: &mut String,
    logs_sub: &mut String,
) {
    let Ok(v) = serde_json::from_str::<Value>(txt) else { return };

    // A subscribe request that failed comes back as `{"id":N,"error":{...}}`; surface it so a
    // chain that silently won't serve `logs`/`newHeads` is visible rather than just inert.
    if let Some(id) = v.get("id").and_then(Value::as_u64) {
        if let Some(err) = v.get("error") {
            let stream = if id == 1 { "newHeads" } else { "logs" };
            eprintln!("[{}] {stream} subscribe rejected: {err}", spec.name);
            return;
        }
        // Subscribe response: `{"id":N,"result":"0x<subId>"}` — bind the id to a stream kind.
        if let Some(res) = v.get("result").and_then(Value::as_str) {
            match id {
                1 => *heads_sub = res.to_string(),
                2 => *logs_sub = res.to_string(),
                _ => {}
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
        eprintln!("[{}] log {} (tracked={known})", spec.name, to_hex(&pool));
    }
    let hit = {
        let mut st = state.lock().unwrap();
        match update {
            PoolUpdate::Sync { pool, reserve0, reserve1 } => st.update_v2(pool, reserve0, reserve1, block),
            PoolUpdate::V3Swap { pool, sqrt_price_x96 } => st.update_v3(pool, sqrt_price_x96, block),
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

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + bytes.len() * 2);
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
