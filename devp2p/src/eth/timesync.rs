//! Mempool first-seen clock — a purely observational latency gauge, off the hot path.
//!
//! Pending txs carry no timestamp, so there is no absolute chain clock to diff against. Instead we
//! stamp the backend's monotonic instant the first time any peer announces a tx hash; when another
//! peer re-announces the same hash we record how far behind it was. The spread of those gaps is a
//! sane-check on two things: that our observation pipeline timestamps events tightly, and that we
//! sit near the network frontier (we are often the first, and laggards trail by little).

use std::collections::HashMap;
use std::time::Instant;

/// Gap buckets in milliseconds: [<50, 50-150, 150-500, 500-1500, 1500+].
const GAP_EDGES_MS: [f64; 4] = [50.0, 150.0, 500.0, 1500.0];
pub const GAP_LABELS: [&str; 5] = ["<50", "50-150", "150-500", "500-1500", "1500+"];
/// Only record a gap if the first-seen happened within this window. Beyond it the repeat is a
/// slow peer re-gossiping a stale tx — that measures mempool retention time, not propagation.
const FRESHNESS_MS: f64 = 2_000.0;
/// Bound the first-seen map; cleared wholesale when exceeded.
const SEEN_CAP: usize = 200_000;

/// After this many announcements from a peer without a single fresh lead, the peer is considered
/// purely stale and the session should be dropped to free the slot.
pub const STALE_THRESHOLD: u64 = 500;

#[derive(Default)]
pub struct TimeSync {
    first_seen: HashMap<[u8; 32], Instant>,
    announcements: u64,
    unique: u64,
    repeats: u64,
    stale_repeats: u64,
    gap_sum_ms: f64,
    gap_min_ms: f64,
    gap_max_ms: f64,
    buckets: [u64; 5],
    /// Hashes scored as a fresh first-announcer, keyed by peer address.
    lead_by_peer: HashMap<String, u64>,
    /// Total announcements seen from each peer (fresh + stale).
    seen_by_peer: HashMap<String, u64>,
}

/// Owned snapshot of the time-sync gauge; cheap to clone and serialize.
pub struct TimeSyncSnapshot {
    pub announcements: u64,
    pub unique: u64,
    pub repeats: u64,
    pub stale_repeats: u64,
    pub mean_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
    pub buckets: [u64; 5],
    pub lead_by_peer: Vec<(String, u64)>,
}

impl TimeSync {
    /// Stamp one announced hash from `peer` at `now`. The first peer to bring us a hash scores a
    /// "lead"; any later peer's gap (now - first_seen) feeds the latency distribution.
    /// Returns `true` when the caller should drop this peer: it has sent enough hashes to judge,
    /// but has never been first with a fresh one — it is purely a stale-mempool laggard.
    pub fn observe(&mut self, hash: [u8; 32], peer: &str, now: Instant) -> bool {
        self.announcements += 1;
        let peer_seen = self.seen_by_peer.entry(peer.to_string()).or_default();
        *peer_seen += 1;
        let peer_total = *peer_seen;

        if let Some(&t0) = self.first_seen.get(&hash) {
            let gap_ms = now.saturating_duration_since(t0).as_secs_f64() * 1000.0;
            // Discard stale repeats — they measure how long a tx lingers in a slow peer's mempool,
            // not how quickly our peers hear about a new transaction.
            if gap_ms <= FRESHNESS_MS {
                self.record_gap(gap_ms);
            } else {
                self.stale_repeats += 1;
            }
        } else {
            if self.first_seen.len() >= SEEN_CAP {
                self.first_seen.clear();
            }
            self.first_seen.insert(hash, now);
            self.unique += 1;
            *self.lead_by_peer.entry(peer.to_string()).or_default() += 1;
        }

        // Drop verdict: peer has passed the burn-in threshold but has zero fresh leads.
        let leads = self.lead_by_peer.get(peer).copied().unwrap_or(0);
        peer_total >= STALE_THRESHOLD && leads == 0
    }

    fn record_gap(&mut self, gap_ms: f64) {
        if self.repeats == 0 || gap_ms < self.gap_min_ms {
            self.gap_min_ms = gap_ms;
        }
        if gap_ms > self.gap_max_ms {
            self.gap_max_ms = gap_ms;
        }
        self.repeats += 1;
        self.gap_sum_ms += gap_ms;
        let bucket = GAP_EDGES_MS.iter().position(|&edge| gap_ms < edge).unwrap_or(4);
        self.buckets[bucket] += 1;
    }

    /// Snapshot the current gauge for serialization; runs off the hot path.
    pub fn snapshot(&self) -> TimeSyncSnapshot {
        let mut lead_by_peer: Vec<_> =
            self.lead_by_peer.iter().map(|(k, v)| (k.clone(), *v)).collect();
        lead_by_peer.sort_by_key(|b| std::cmp::Reverse(b.1));
        TimeSyncSnapshot {
            announcements: self.announcements,
            unique: self.unique,
            repeats: self.repeats,
            stale_repeats: self.stale_repeats,
            mean_ms: if self.repeats > 0 { self.gap_sum_ms / self.repeats as f64 } else { 0.0 },
            min_ms: if self.repeats > 0 { self.gap_min_ms } else { 0.0 },
            max_ms: self.gap_max_ms,
            buckets: self.buckets,
            lead_by_peer,
        }
    }

    /// Print a compact one-line summary of the gap distribution seen so far.
    pub fn print_summary(&self) {
        if self.repeats == 0 {
            return;
        }
        let mean = self.gap_sum_ms / self.repeats as f64;
        println!(
            "--- time-sync: {} announced, {} unique, {} fresh repeats, {} stale | gap min {:.0}ms mean {:.0}ms max {:.0}ms ---",
            self.announcements, self.unique, self.repeats, self.stale_repeats,
            self.gap_min_ms, mean, self.gap_max_ms,
        );
    }
}
