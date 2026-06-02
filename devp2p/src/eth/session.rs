//! Post-handshake session: keep the peer happy (ping/pong, answer header requests), observe
//! mempool gossip into a shared activity tally, and close gracefully on a shutdown signal.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::watch;
use tokio::time::{interval, timeout};

use crate::eth::observer::{describe, Activity};
use crate::eth::timesync::TimeSync;
use crate::eth::protocol::{
    build_get_pooled, empty_block_headers, parse_pooled_transactions, parse_transactions,
    pooled_hashes, BLOCK_HEADERS, GET_BLOCK_HEADERS, GET_POOLED_TX, MAX_POOLED_REQUEST,
    NEW_POOLED_TX_HASHES, POOLED_TX, TRANSACTIONS,
};
use crate::eth::transaction;
use crate::rlp::{self, Rlp};
use crate::rlpx::framing::{Egress, Ingress};
use crate::rlpx::message::{decode_message, encode_message, ping_payload, DISCONNECT, PING, PONG};

const PING_INTERVAL: Duration = Duration::from_secs(15);
const REASON_CLIENT_QUITTING: u64 = 0x08;
/// Bound on how long we'll wait to push a Disconnect during graceful shutdown.
const DISCONNECT_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// Per-batch cap on printed tx lines, so the console stays readable while the tally sees all.
const PRINT_CAP: usize = 6;

pub async fn run(
    mut egress: Egress,
    mut ingress: Ingress,
    mut reader: OwnedReadHalf,
    mut writer: OwnedWriteHalf,
    activity: Arc<Mutex<Activity>>,
    timesync: Arc<Mutex<TimeSync>>,
    peer: String,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let mut ping = interval(PING_INTERVAL);
    ping.tick().await; // consume the immediate first tick

    let mut req_id: u64 = 0;

    loop {
        tokio::select! {
            _ = ping.tick() => {
                egress.write(&mut writer, &encode_message(PING, &ping_payload())).await?;
            }
            _ = shutdown.changed() => {
                // Graceful close: tell the peer we're leaving, but never let a slow socket hang us.
                let bye = rlp::encode_list(&[rlp::encode_uint(REASON_CLIENT_QUITTING)]);
                let _ = timeout(
                    DISCONNECT_WRITE_TIMEOUT,
                    egress.write(&mut writer, &encode_message(DISCONNECT, &bye)),
                ).await;
                break;
            }
            frame = ingress.read(&mut reader) => {
                let frame = match frame {
                    Ok(f) => f,
                    Err(_) => break,
                };
                let Some((id, payload)) = decode_message(&frame) else { continue };
                if !handle(id, &payload, &mut egress, &mut writer, &mut req_id, &activity, &timesync, &peer).await? {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// Returns false when the session should end.
#[allow(clippy::too_many_arguments)]
async fn handle(
    id: u8,
    payload: &[u8],
    egress: &mut Egress,
    writer: &mut OwnedWriteHalf,
    req_id: &mut u64,
    activity: &Arc<Mutex<Activity>>,
    timesync: &Arc<Mutex<TimeSync>>,
    peer: &str,
) -> io::Result<bool> {
    match id {
        PING => {
            egress.write(writer, &encode_message(PONG, &ping_payload())).await?;
        }
        PONG => {}
        DISCONNECT => return Ok(false),
        NEW_POOLED_TX_HASHES => {
            let hashes = pooled_hashes(payload);
            if !hashes.is_empty() {
                // Stamp first-seen times. observe() returns true if this peer has passed the
                // burn-in threshold without ever being first with a fresh hash — drop it so
                // the slot opens for a better-connected peer.
                let now = Instant::now();
                let should_drop = {
                    let mut ts = timesync.lock().unwrap();
                    hashes.iter().any(|h| ts.observe(*h, peer, now))
                };
                if should_drop {
                    println!("  [{peer}] stale mempool — dropping to free slot");
                    return Ok(false);
                }
                let take = hashes.len().min(MAX_POOLED_REQUEST);
                *req_id += 1;
                let req = build_get_pooled(*req_id, &hashes[..take]);
                egress.write(writer, &encode_message(GET_POOLED_TX, &req)).await?;
            }
        }
        POOLED_TX => {
            if let Some((_, items)) = parse_pooled_transactions(payload) {
                observe_batch(&items, activity, peer);
            }
        }
        TRANSACTIONS => {
            if let Some(items) = parse_transactions(payload) {
                observe_batch(&items, activity, peer);
            }
        }
        GET_BLOCK_HEADERS => {
            if let Some(reply) = empty_block_headers(payload) {
                egress.write(writer, &encode_message(BLOCK_HEADERS, &reply)).await?;
            }
        }
        _ => {}
    }
    Ok(true)
}

/// Decode each tx in a batch into the shared tally, printing the first few newly-seen ones.
fn observe_batch(items: &[Rlp], activity: &Arc<Mutex<Activity>>, peer: &str) {
    let mut printed = 0;
    let mut tally = activity.lock().unwrap();
    for item in items {
        let Some(summary) = transaction::decode(item) else { continue };
        let is_new = tally.record(transaction::tx_hash(item), &summary, peer);
        if is_new && printed < PRINT_CAP {
            println!("  [{peer}] {}", describe(&summary));
            printed += 1;
        }
    }
}
