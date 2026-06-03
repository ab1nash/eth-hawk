//! Append-only per-chain raw-reserves ledger. Every Sync / V3 Swap event we observe writes one
//! row to a CSV file via a background task, regardless of whether the pool has been resolved by
//! the catalog or the resolver — the whole point of this log is replay across the *full* census,
//! not just the curated subset that the price ledger covers.
//!
//! Schema (single flat layout for both event kinds; unused columns stay empty):
//!   `ts_ms,block,chain,pool,kind,reserve0,reserve1,sqrt_price_x96,liquidity,tick`
//!
//! V2 rows fill `reserve0,reserve1`; V3 rows fill `sqrt_price_x96,liquidity,tick`.
//!
//! Cyclic-arb replay (Algorithm 1 from Wang et al. 2022) needs the *reserves* of every pool in
//! a candidate cycle. For V2 pools those are emitted directly by `Sync`; for V3 pools the active
//! liquidity + tick + sqrt-price are the inputs to the swap quote function. Logging both kinds
//! into one file keeps later replay code simple.

use std::fs::OpenOptions;
use std::io::Write as _;

use tokio::sync::mpsc;

/// One row's worth of raw post-event pool state. The address is included on every row so a
/// single file per chain can hold the whole census; the consumer can group by pool later.
pub enum ReservesEvent {
    V2 {
        ts_ms: u64,
        block: u64,
        pool: [u8; 20],
        reserve0: u128,
        reserve1: u128,
    },
    V3 {
        ts_ms: u64,
        block: u64,
        pool: [u8; 20],
        sqrt_price_x96: f64,
        liquidity: u128,
        tick: i32,
    },
}

/// Spawn the background writer task for `chain`. Returns the sender side; the task exits when
/// the sender is dropped (clean shutdown). The directory is created if it doesn't exist.
///
/// Volume is much higher than the price ledger (every census event, not just resolved pools), so
/// the flush cadence is coarser — fsync after every batch keeps the open-file overhead bounded
/// without losing more than ~a second of writes on crash.
pub fn spawn(chain: &'static str, dir: &str) -> mpsc::UnboundedSender<ReservesEvent> {
    let slug = chain.to_lowercase().replace(' ', "_");
    let path = format!("{}/{slug}.csv", dir.trim_end_matches('/'));
    let (tx, mut rx) = mpsc::unbounded_channel::<ReservesEvent>();

    tokio::spawn(async move {
        let needs_header = !std::path::Path::new(&path).exists()
            || std::fs::metadata(&path).map(|m| m.len() == 0).unwrap_or(true);

        if let Some(parent) = std::path::Path::new(&path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let mut file = match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("[reserves/{chain}] cannot open {path}: {e}");
                return;
            }
        };

        if needs_header {
            let _ = writeln!(
                file,
                "ts_ms,block,chain,pool,kind,reserve0,reserve1,sqrt_price_x96,liquidity,tick"
            );
        }

        let mut rows_since_flush: usize = 0;
        while let Some(ev) = rx.recv().await {
            match ev {
                ReservesEvent::V2 { ts_ms, block, pool, reserve0, reserve1 } => {
                    let _ = writeln!(
                        file,
                        "{ts_ms},{block},{chain},{},v2,{reserve0},{reserve1},,,",
                        addr_hex(&pool),
                    );
                }
                ReservesEvent::V3 { ts_ms, block, pool, sqrt_price_x96, liquidity, tick } => {
                    let _ = writeln!(
                        file,
                        "{ts_ms},{block},{chain},{},v3,,,{sqrt_price_x96:.0},{liquidity},{tick}",
                        addr_hex(&pool),
                    );
                }
            }
            rows_since_flush += 1;
            if rows_since_flush >= 256 {
                let _ = file.flush();
                rows_since_flush = 0;
            }
        }
        let _ = file.flush();
    });

    tx
}

fn addr_hex(addr: &[u8; 20]) -> String {
    let mut s = String::with_capacity(42);
    s.push_str("0x");
    for b in addr {
        s.push_str(&format!("{b:02x}"));
    }
    s
}
