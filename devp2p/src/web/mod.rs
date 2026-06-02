//! Snapshot-driven SSE data server. Runs as a separate tokio task; reads the shared aggregates
//! once per second and emits a JSON event to every connected browser. The core hot paths
//! (per-tx, per-block) are never touched by this module.

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

use crate::eth::chains::Registry;
use crate::eth::observer::Activity;
use crate::eth::pool::PoolState;
use crate::eth::timesync::TimeSync;

pub mod json;
pub mod server;

pub struct PeerInfo {
    pub client: String,
    pub chain: &'static str,
    pub network_id: u64,
}

pub type Peers = Arc<Mutex<HashMap<String, PeerInfo>>>;

pub struct DiscoveryStats {
    pub active: AtomicUsize,
    pub queued: AtomicUsize,
    pub dialed: AtomicUsize,
}

impl Default for DiscoveryStats {
    fn default() -> Self {
        Self {
            active: AtomicUsize::new(0),
            queued: AtomicUsize::new(0),
            dialed: AtomicUsize::new(0),
        }
    }
}

#[derive(Clone)]
pub struct WebShared {
    pub activity: Arc<Mutex<Activity>>,
    pub timesync: Arc<Mutex<TimeSync>>,
    pub pools: Arc<Mutex<PoolState>>,
    pub peers: Peers,
    pub discovery: Arc<DiscoveryStats>,
    /// Non-mainnet chains observed over WebSocket RPC; each carries its own `PoolState`.
    pub chains: Registry,
}
