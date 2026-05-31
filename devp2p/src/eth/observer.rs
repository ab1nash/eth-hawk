//! A running tally of observed mempool transactions — a lightweight "heatmap" of where flow
//! and fees concentrate. This is the point of the thin observer: build market intuition and a
//! target list of active venues, without deep per-tx decoding.

use std::collections::{HashMap, HashSet};

use crate::eth::labels;
use crate::eth::transaction::{eth, gwei, type_name, TxSummary};

/// Tip buckets in gwei: [<1, 1-3, 3-10, 10-50, 50+].
const TIP_EDGES_GWEI: [f64; 4] = [1.0, 3.0, 10.0, 50.0];
pub const TIP_LABELS: [&str; 5] = ["<1", "1-3", "3-10", "10-50", "50+"];
/// Bound the dedup set's memory; cleared wholesale when exceeded (occasional re-count is fine).
const SEEN_CAP: usize = 200_000;

#[derive(Default)]
pub struct Activity {
    total: u64,
    by_venue: HashMap<String, u64>,
    by_type: HashMap<&'static str, u64>,
    tip_buckets: [u64; 5],
    total_value_wei: u128,
    by_peer: HashMap<String, u64>,
    seen: HashSet<[u8; 32]>,
}

/// Owned snapshot of the activity heatmap; cheap to clone and serialize.
pub struct ActivitySnapshot {
    pub total: u64,
    pub total_eth: f64,
    pub by_venue: Vec<(String, u64)>,
    pub by_type: Vec<(String, u64)>,
    pub tips: [u64; 5],
    pub by_peer: Vec<(String, u64)>,
}

impl Activity {
    /// Record a tx keyed by its hash. Returns false if this hash was already counted (a
    /// cross-peer duplicate), so callers can avoid double-printing.
    pub fn record(&mut self, hash: [u8; 32], tx: &TxSummary, peer: &str) -> bool {
        if !self.seen.insert(hash) {
            return false;
        }
        if self.seen.len() > SEEN_CAP {
            self.seen.clear();
        }
        self.total += 1;
        self.total_value_wei = self.total_value_wei.saturating_add(tx.value);
        *self.by_venue.entry(target_label(tx)).or_default() += 1;
        *self.by_type.entry(type_name(tx.tx_type)).or_default() += 1;
        self.tip_buckets[tip_bucket(tx.tip)] += 1;
        *self.by_peer.entry(peer.to_string()).or_default() += 1;
        true
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    /// Snapshot the current state for serialization; O(n venues+types+peers), runs off the hot path.
    pub fn snapshot(&self) -> ActivitySnapshot {
        let mut by_venue: Vec<_> = self.by_venue.iter().map(|(k, v)| (k.clone(), *v)).collect();
        by_venue.sort_by_key(|b| std::cmp::Reverse(b.1));
        let mut by_type: Vec<_> = self.by_type.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        by_type.sort_by_key(|b| std::cmp::Reverse(b.1));
        let mut by_peer: Vec<_> = self.by_peer.iter().map(|(k, v)| (k.clone(), *v)).collect();
        by_peer.sort_by_key(|b| std::cmp::Reverse(b.1));
        ActivitySnapshot {
            total: self.total,
            total_eth: self.total_value_wei as f64 / 1e18,
            by_venue,
            by_type,
            tips: self.tip_buckets,
            by_peer,
        }
    }

    /// Print a compact heatmap of activity seen so far.
    pub fn print_summary(&self) {
        if self.total == 0 {
            return;
        }
        println!(
            "\n--- activity: {} txs, {} total value ---",
            self.total,
            eth(self.total_value_wei)
        );

        let mut venues: Vec<_> = self.by_venue.iter().collect();
        venues.sort_by(|a, b| b.1.cmp(a.1));
        print!("  venues:");
        for (name, count) in venues.iter().take(8) {
            print!(" {name}={count}");
        }
        println!();

        let mut types: Vec<_> = self.by_type.iter().collect();
        types.sort_by(|a, b| b.1.cmp(a.1));
        print!("  types: ");
        for (name, count) in types {
            print!(" {name}={count}");
        }
        println!();

        print!("  tips:  ");
        for (i, label) in TIP_LABELS.iter().enumerate() {
            print!(" {label}gwei={}", self.tip_buckets[i]);
        }
        println!();

        let mut peers: Vec<_> = self.by_peer.iter().collect();
        peers.sort_by(|a, b| b.1.cmp(a.1));
        print!("  peers: ");
        for (peer, count) in peers.iter().take(6) {
            print!(" {peer}={count}");
        }
        println!("\n");
    }
}

/// One-line, human-readable description of a single transaction.
pub fn describe(tx: &TxSummary) -> String {
    let to = match tx.to {
        None => "(contract-creation)".to_string(),
        Some(addr) => labels::name(&addr),
    };
    let sel = tx
        .selector
        .map(|s| format!("sel=0x{}", hex(&s)))
        .unwrap_or_else(|| "(no calldata)".to_string());
    format!(
        "{} to={} {} gas={} tip={} {}",
        type_name(tx.tx_type),
        to,
        eth(tx.value),
        tx.gas_limit,
        gwei(tx.tip),
        sel,
    )
}

fn target_label(tx: &TxSummary) -> String {
    match tx.to {
        None => "(contract-creation)".to_string(),
        Some(addr) => labels::venue(&addr)
            .map(str::to_string)
            .or_else(|| labels::token(&addr).map(|(s, _)| s.to_string()))
            .unwrap_or_else(|| "(other)".to_string()),
    }
}

fn tip_bucket(tip_wei: u128) -> usize {
    let g = tip_wei as f64 / 1e9;
    TIP_EDGES_GWEI.iter().position(|&edge| g < edge).unwrap_or(4)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
