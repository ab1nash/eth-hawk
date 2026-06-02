//! Append-only per-chain price ledger. Every resolved price update from `PoolState::apply()`
//! writes one row to a CSV file via a background task so the hot path never blocks on I/O.
//!
//! Schema: `ts_ms,block,chain,pair,address,price,fee_bps`
//! One file per chain at `<dir>/<chain>.csv`; all lower-cased, spaces → underscores.
//!
//! The Python script `analysis/decay.py` reads these files to measure how long cross-venue
//! spreads persist (the "decay" / half-life per pair and chain).

use std::fs::OpenOptions;
use std::io::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc;

pub struct LedgerEvent {
    pub ts_ms: u64,
    pub block: u64,
    /// Human label for the pair, e.g. `"WETH/USDC"`. Oriented the same as `PoolLens` (base/quote).
    pub pair: String,
    pub address: [u8; 20],
    pub price: f64,
    pub fee_bps: u16,
}

/// Current wall-clock time in milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

/// Spawn the background writer task for `chain`. Returns the sender side; the task exits when the
/// sender is dropped (clean shutdown). The directory is created if it doesn't exist.
pub fn spawn(chain: &'static str, dir: &str) -> mpsc::UnboundedSender<LedgerEvent> {
    let slug = chain.to_lowercase().replace(' ', "_");
    let path = format!("{}/{slug}.csv", dir.trim_end_matches('/'));
    let (tx, mut rx) = mpsc::unbounded_channel::<LedgerEvent>();

    tokio::spawn(async move {
        let needs_header = !std::path::Path::new(&path).exists()
            || std::fs::metadata(&path).map(|m| m.len() == 0).unwrap_or(true);

        if let Some(parent) = std::path::Path::new(&path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let mut file = match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("[ledger/{chain}] cannot open {path}: {e}");
                return;
            }
        };

        if needs_header {
            let _ = writeln!(file, "ts_ms,block,chain,pair,address,price,fee_bps");
        }

        let mut rows_since_flush: usize = 0;
        while let Some(ev) = rx.recv().await {
            let addr = addr_hex(&ev.address);
            let _ = writeln!(
                file,
                "{},{},{},{},{},{:.8},{}",
                ev.ts_ms, ev.block, chain, ev.pair, addr, ev.price, ev.fee_bps,
            );
            rows_since_flush += 1;
            if rows_since_flush >= 64 {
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
