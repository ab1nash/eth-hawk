//! Chain-follower session: track the confirmed chain over the same eth/69 connection and feed a
//! shared `PoolState`. On mainnet (post-Merge) peers do not gossip new blocks — the consensus
//! layer drives the head — so we bootstrap from the head advertised in the peer's Status and then
//! poll forward by block number, one block at a time, at chain pace.
//!
//! For each block we fetch the header (to learn its hash), then its receipts, and extract Sync
//! events. We deliberately skip block bodies: receipts alone carry every pool state change,
//! including swaps routed through aggregators or sent straight to a pair, which a router-address
//! scan of the bodies would miss.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::watch;
use tokio::time::{interval, timeout, timeout_at, Instant};

use crate::crypto::hashing::keccak256;
use crate::eth::pool::PoolState;
use crate::eth::protocol::{
    build_get_block_headers, build_get_receipts, empty_block_headers, header_number,
    parse_block_headers, parse_status, StatusSummary, BLOCK_HEADERS, GET_BLOCK_HEADERS,
    GET_RECEIPTS, RECEIPTS, STATUS,
};
use crate::eth::receipt;
use crate::rlp;
use crate::rlpx::framing::{Egress, Ingress};
use crate::rlpx::message::{decode_message, encode_message, ping_payload, DISCONNECT, PING, PONG};

const POLL_INTERVAL: Duration = Duration::from_secs(6);
const ROUND_TRIP_TIMEOUT: Duration = Duration::from_secs(4);
const HEAD_WAIT: Duration = Duration::from_secs(10);
const REASON_CLIENT_QUITTING: u64 = 0x08;
const DISCONNECT_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Outcome of one request: a matched response, the connection ended, or we were asked to quit.
enum Reply {
    Got(Vec<u8>),
    Closed,
    Quit,
}

/// Outcome of following one block.
enum Step {
    Advanced(u64),
    Idle,
    Stop,
}

pub async fn run(
    mut egress: Egress,
    mut ingress: Ingress,
    mut reader: OwnedReadHalf,
    mut writer: OwnedWriteHalf,
    pools: Arc<Mutex<PoolState>>,
    peer: String,
    mut shutdown: watch::Receiver<bool>,
    head: u64,
) -> io::Result<()> {
    let mut cursor = head;
    let mut req_id = 0u64;
    let mut tick = interval(POLL_INTERVAL);

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                graceful_disconnect(&mut egress, &mut writer).await;
                break;
            }
            _ = tick.tick() => {
                let step = follow(
                    cursor, &mut req_id, &mut egress, &mut ingress,
                    &mut reader, &mut writer, &pools, &peer, &mut shutdown,
                ).await?;
                match step {
                    Step::Advanced(number) => cursor = number + 1,
                    Step::Idle => {}
                    Step::Stop => break,
                }
            }
        }
    }
    Ok(())
}

/// Read frames until the peer's Status arrives. Returns `None` if the peer disconnects, times
/// out, or shuts down — callers should drop the connection in that case. The returned
/// `StatusSummary` covers all peers, not just mainnet; callers use `is_mainnet` to decide
/// whether to claim the chain-follower role.
pub async fn read_peer_head(
    ingress: &mut Ingress,
    reader: &mut OwnedReadHalf,
    egress: &mut Egress,
    writer: &mut OwnedWriteHalf,
    shutdown: &mut watch::Receiver<bool>,
) -> io::Result<Option<StatusSummary>> {
    let deadline = Instant::now() + HEAD_WAIT;
    loop {
        tokio::select! {
            _ = shutdown.changed() => return Ok(None),
            frame = timeout_at(deadline, ingress.read(reader)) => {
                let Ok(Ok(frame)) = frame else { return Ok(None) };
                let Some((id, payload)) = decode_message(&frame) else { continue };
                match id {
                    STATUS => return Ok(parse_status(&payload)),
                    PING => egress.write(writer, &encode_message(PONG, &ping_payload())).await?,
                    GET_BLOCK_HEADERS => reply_empty_headers(egress, writer, &payload).await?,
                    DISCONNECT => return Ok(None),
                    _ => {}
                }
            }
        }
    }
}

/// Fetch and process the block at `cursor`: header -> hash -> receipts -> Sync events.
#[allow(clippy::too_many_arguments)]
async fn follow(
    cursor: u64,
    req_id: &mut u64,
    egress: &mut Egress,
    ingress: &mut Ingress,
    reader: &mut OwnedReadHalf,
    writer: &mut OwnedWriteHalf,
    pools: &Arc<Mutex<PoolState>>,
    peer: &str,
    shutdown: &mut watch::Receiver<bool>,
) -> io::Result<Step> {
    *req_id += 1;
    let header_request = build_get_block_headers(*req_id, cursor);
    let header_payload = match round_trip(
        egress, ingress, reader, writer, GET_BLOCK_HEADERS, BLOCK_HEADERS, header_request, shutdown,
    ).await? {
        Reply::Got(payload) => payload,
        Reply::Closed => return Ok(Step::Stop),
        Reply::Quit => {
            graceful_disconnect(egress, writer).await;
            return Ok(Step::Stop);
        }
    };

    let Some((_, headers)) = parse_block_headers(&header_payload) else { return Ok(Step::Idle) };
    // An empty list means the peer doesn't have this block yet — we've caught up to its head.
    let Some(header) = headers.into_iter().next() else { return Ok(Step::Idle) };
    let number = header_number(&header).unwrap_or(cursor);
    let block_hash = keccak256(&rlp::encode_value(&header));

    *req_id += 1;
    let receipts_request = build_get_receipts(*req_id, &block_hash);
    let receipts_payload = match round_trip(
        egress, ingress, reader, writer, GET_RECEIPTS, RECEIPTS, receipts_request, shutdown,
    ).await? {
        Reply::Got(payload) => payload,
        Reply::Closed => return Ok(Step::Stop),
        Reply::Quit => {
            graceful_disconnect(egress, writer).await;
            return Ok(Step::Stop);
        }
    };

    let events = receipt::parse_pool_updates(&receipts_payload);
    let mut tracked = 0;
    {
        let mut state = pools.lock().unwrap();
        state.note_block(number);
        for event in events {
            let hit = match event {
                receipt::PoolUpdate::Sync { pool, reserve0, reserve1 } => {
                    state.update_v2(pool, reserve0, reserve1, number)
                }
                receipt::PoolUpdate::V3Swap { pool, sqrt_price_x96, liquidity, tick } => {
                    state.update_v3(pool, sqrt_price_x96, liquidity, tick, number)
                }
            };
            if hit {
                tracked += 1;
            }
        }
    }
    if tracked > 0 {
        println!("  [{peer}] block #{number}: {tracked} tracked pool update(s)");
    }
    Ok(Step::Advanced(number))
}

/// Send a request and read frames until the matching response arrives, answering Pings and header
/// requests in the meantime. Bounded by `ROUND_TRIP_TIMEOUT`.
#[allow(clippy::too_many_arguments)]
async fn round_trip(
    egress: &mut Egress,
    ingress: &mut Ingress,
    reader: &mut OwnedReadHalf,
    writer: &mut OwnedWriteHalf,
    send_id: u8,
    response_id: u8,
    body: Vec<u8>,
    shutdown: &mut watch::Receiver<bool>,
) -> io::Result<Reply> {
    egress.write(writer, &encode_message(send_id, &body)).await?;
    let deadline = Instant::now() + ROUND_TRIP_TIMEOUT;
    loop {
        tokio::select! {
            _ = shutdown.changed() => return Ok(Reply::Quit),
            frame = timeout_at(deadline, ingress.read(reader)) => {
                let Ok(Ok(frame)) = frame else { return Ok(Reply::Closed) };
                let Some((id, payload)) = decode_message(&frame) else { continue };
                if id == response_id {
                    return Ok(Reply::Got(payload));
                }
                match id {
                    PING => egress.write(writer, &encode_message(PONG, &ping_payload())).await?,
                    GET_BLOCK_HEADERS => reply_empty_headers(egress, writer, &payload).await?,
                    DISCONNECT => return Ok(Reply::Closed),
                    _ => {}
                }
            }
        }
    }
}

async fn reply_empty_headers(
    egress: &mut Egress,
    writer: &mut OwnedWriteHalf,
    request: &[u8],
) -> io::Result<()> {
    if let Some(reply) = empty_block_headers(request) {
        egress.write(writer, &encode_message(BLOCK_HEADERS, &reply)).await?;
    }
    Ok(())
}

async fn graceful_disconnect(egress: &mut Egress, writer: &mut OwnedWriteHalf) {
    let bye = rlp::encode_list(&[rlp::encode_uint(REASON_CLIENT_QUITTING)]);
    let _ = timeout(
        DISCONNECT_WRITE_TIMEOUT,
        egress.write(writer, &encode_message(DISCONNECT, &bye)),
    )
    .await;
}
