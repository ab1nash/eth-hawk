//! Shared connection-management helpers for the WS-driven tasks (`ingest`, `resolver`).
//!
//! Three primitives live here, all small and dependency-free:
//!
//!   * **`EndpointPool`** — a cyclic list of WebSocket URLs per chain. Advances on session
//!     failure so the next reconnect tries a different provider; resets to the head after a
//!     session lasts long enough to count as healthy. This is how we ride through a single
//!     provider rate-limiting us without manual intervention.
//!
//!   * **`jittered_backoff`** — exponential backoff with ±25% randomness, capped. The naive
//!     `1s→2s→4s→…→30s` schedule lock-steps multiple chains' retries; jitter spreads them out
//!     so we don't synchronize across a rate-limit window.
//!
//!   * **`parse_scope_rotation`** — read `OBSERVER_WS_SCOPE_ROTATION=<unfiltered>:<filtered>`
//!     (e.g. `50:10`) → `Some((50s, 10s))`, or `None` if unset/invalid. Wires the ingester's
//!     periodic subscription-scope flip; see `ingest::session` for use.

use std::time::Duration;

/// A small cycling list of endpoint URLs. Designed for "advance on failure" semantics — call
/// `advance()` after a session fails, then `current()` for the next attempt. `reset()` puts the
/// cursor back at the head, which the outer loop calls when a session was healthy for long
/// enough to count as a recovery (we prefer our primary endpoint when it's working).
pub struct EndpointPool {
    urls: Vec<String>,
    cursor: usize,
}

impl EndpointPool {
    pub fn new(urls: Vec<String>) -> Self {
        let urls = if urls.is_empty() { vec!["ws://127.0.0.1:8546".into()] } else { urls };
        Self { urls, cursor: 0 }
    }

    pub fn current(&self) -> &str {
        &self.urls[self.cursor]
    }

    pub fn advance(&mut self) {
        self.cursor = (self.cursor + 1) % self.urls.len();
    }

    pub fn reset(&mut self) {
        self.cursor = 0;
    }

    pub fn len(&self) -> usize {
        self.urls.len()
    }
}

/// Exponential backoff with ±25% jitter, capped. The cap lives here so all tasks agree on the
/// ceiling without each importing a copy. Jitter is bounded to keep the schedule predictable.
pub fn jittered_backoff(base: Duration, cap: Duration) -> Duration {
    use rand::Rng;
    let base_ms = base.min(cap).as_millis() as f64;
    let factor: f64 = rand::thread_rng().gen_range(0.75..1.25);
    Duration::from_millis((base_ms * factor) as u64)
}

/// Bump a backoff geometrically (×2), capped, for the next attempt. Kept as a helper so callers
/// don't drift on the exact growth rate / cap.
pub fn next_backoff(current: Duration, cap: Duration) -> Duration {
    (current * 2).min(cap)
}

/// Parse `OBSERVER_WS_SCOPE_ROTATION=<unfiltered_s>:<filtered_s>` into a (unfiltered, filtered)
/// pair of `Duration`s. Returns `None` if unset, malformed, or either side is 0 (operator opt-out).
pub fn parse_scope_rotation() -> Option<(Duration, Duration)> {
    let raw = std::env::var("OBSERVER_WS_SCOPE_ROTATION").ok()?;
    let mut parts = raw.split(':');
    let a: u64 = parts.next()?.trim().parse().ok()?;
    let b: u64 = parts.next()?.trim().parse().ok()?;
    if a == 0 || b == 0 {
        return None;
    }
    Some((Duration::from_secs(a), Duration::from_secs(b)))
}
