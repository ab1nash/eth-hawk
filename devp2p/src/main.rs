//! Discover Ethereum mainnet peers over discv4 (UDP) and run several concurrent RLPx sessions,
//! feeding all observed mempool traffic into one shared activity heatmap.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::error::Error;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use secp256k1::{PublicKey, Secp256k1, SecretKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{interval, timeout};

use devp2p::discv4::{self, Candidate, Seed};
use devp2p::eth::observer::Activity;
use devp2p::eth::pool::PoolState;
use devp2p::eth::timesync::TimeSync;
use devp2p::eth::window;
use devp2p::eth::protocol::{mainnet_fork_hash, status_payload, STATUS};
use devp2p::dotenv;
use devp2p::eth::{chain, chains, ingest, ledger, reserves, resolver, session};
use devp2p::peer_cache::{self, CachedPeer};
use devp2p::rlp;
use devp2p::rlpx::handshake::Handshake;
use devp2p::rlpx::message::{
    decode_message, encode_message, hello_payload, parse_hello, DISCONNECT, HELLO,
};
use devp2p::web::{self, DiscoveryStats, PeerInfo, WebShared};

/// Map of confirmed-mainnet peers we've talked to, keyed by node id, persisted to the peer cache.
type GoodPeers = Arc<Mutex<BTreeMap<[u8; 64], (Ipv4Addr, u16)>>>;

/// Shared state every session is handed; the role is decided from the peer's Status.
#[derive(Clone)]
struct Shared {
    activity: Arc<Mutex<Activity>>,
    /// First-seen latency gauge over mempool announcements (observational only).
    timesync: Arc<Mutex<TimeSync>>,
    pools: Arc<Mutex<PoolState>>,
    /// True while some session is acting as the (single) chain follower.
    chain_taken: Arc<AtomicBool>,
    peers: web::Peers,
    discovery: Arc<DiscoveryStats>,
    /// Confirmed-mainnet peers, accumulated for the on-disk cache.
    good_peers: GoodPeers,
}

/// Disconnect reason 0x03 ("useless peer") — sent when a peer is not on Ethereum mainnet.
const REASON_USELESS_PEER: u64 = 0x03;

// Ethereum Foundation mainnet bootnodes (pubkey, addr): the discv4 seeds we crawl outward from.
//
// TODO(discv4): discovery is a minimal harvester (random-target FindNode, no routing table). The
// next step is a proper Kademlia table + EIP-2124/EIP-1459 pre-filtering of non-mainnet nodes.
const BOOTNODES: &[(&str, &str)] = &[
    ("d860a01f9722d78051619d1e2351aba3f43f943f6f00718d1b9baa4101932a1f5011f16bb2b1bb35db20d6fe28fa0bf09636d26a87d31de9ec6203eeedb1f666", "18.138.108.67:30303"),
    ("22a8232c3abc76a16ae9d6c3b164f98775fe226f0917b0ca871128a74a8e9630b458460865bab457221f1d448dd9791d24c4e5d88786180ac185df813a68d4de", "3.209.45.79:30303"),
    ("2b252ab6a1d0f971d9722cb839a42cb81db019ba44c08754628ab4a823487071b5695317c8ccd085219c3a03af063495b2f1da8d18218da2d6a82981b45e6ffc", "65.108.70.101:30303"),
    ("4aeb4ab6c14b23e2c4cfdce879c04b0748a20d8e9b59e25ded2a08143e265c6c25936e74cbc8e641e3312ca288673d91f2f93f8e277de3cfa444ecdaaf982052", "157.90.35.166:30303"),
];

const MAX_SESSIONS: usize = 32;
const REPORT_INTERVAL: Duration = Duration::from_secs(20);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    // Load .env / .env.local before reading any OBSERVER_* knob below. Shell vars keep priority.
    dotenv::load();

    let secp = Secp256k1::new();
    let static_sec = SecretKey::new(&mut rand::thread_rng());
    let static_pub = PublicKey::from_secret_key(&secp, &static_sec);
    let mut node_id = [0u8; 64];
    node_id.copy_from_slice(&static_pub.serialize_uncompressed()[1..]);

    // Cached mainnet peers (if any) seed both the crawl and the dial queue first, so a restart
    // refills mainnet slots immediately instead of waiting to rediscover them.
    let cache_path = peer_cache::default_path();
    let cached = peer_cache::load(&cache_path);
    if !cached.is_empty() {
        println!("loaded {} cached mainnet peers from {cache_path}", cached.len());
    }

    // Bootnodes seed both the discovery crawl and the initial dial queue.
    let mut seeds = Vec::new();
    let mut pending: VecDeque<Candidate> = VecDeque::new();
    for (id, ip, tcp) in &cached {
        seeds.push(Seed { id: *id, ip: *ip, udp: *tcp, tcp: *tcp });
        pending.push_back(Candidate { id: *id, ip: *ip, tcp: *tcp });
    }
    for (pubkey_hex, addr) in BOOTNODES {
        let (Ok(id), Ok((ip, port))) = (parse_id(pubkey_hex), parse_addr(addr)) else {
            eprintln!("skip bootnode {addr}: malformed");
            continue;
        };
        seeds.push(Seed { id, ip, udp: port, tcp: port });
        pending.push_back(Candidate { id, ip, tcp: port });
    }

    // EIP-2124 fork-id filter at discovery: opt-in via OBSERVER_ENR_FILTER=1. When on, the crawl
    // follows only the mainnet subgraph and emits only mainnet candidates — but many discv4 nodes
    // don't answer ENRRequest yet, so it currently starves peer supply (see RUNNING.md). Default
    // off; mainnet-only is still enforced by dropping non-mainnet peers at the Status step.
    let enr_filter = matches!(
        std::env::var("OBSERVER_ENR_FILTER").as_deref(),
        Ok("1") | Ok("on") | Ok("true")
    );
    let fork_filter = enr_filter.then(mainnet_fork_hash);
    println!("discv4 ENR mainnet filter: {}", if enr_filter { "on" } else { "off" });

    let (cand_tx, mut cand_rx) = mpsc::channel::<Candidate>(1024);
    let discovery = tokio::spawn(discv4::run(seeds, static_sec, cand_tx, fork_filter));

    let shared = Shared {
        activity: Arc::new(Mutex::new(Activity::default())),
        timesync: Arc::new(Mutex::new(TimeSync::default())),
        pools: Arc::new(Mutex::new(PoolState::default())),
        chain_taken: Arc::new(AtomicBool::new(false)),
        peers: Arc::new(Mutex::new(std::collections::HashMap::new())),
        discovery: Arc::new(DiscoveryStats::default()),
        good_peers: Arc::new(Mutex::new(BTreeMap::new())),
    };
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Non-mainnet chains observed over public WebSocket RPC (eth_subscribe). One ingester task per
    // chain feeds its own PoolState; mainnet keeps flowing through the devp2p chain-follower above.
    //
    // Each chain also spawns a `resolver` task that fills in tokens/decimals/fee via Multicall3
    // for pools the static catalog doesn't know — populated lazily as the census discovers them.
    // Disabled via `OBSERVER_RESOLVE=0` (rolls back to static-only behavior).
    let resolve_enabled = !matches!(std::env::var("OBSERVER_RESOLVE").as_deref(), Ok("0") | Ok("off") | Ok("false"));
    let resolve_threshold: u64 = std::env::var("OBSERVER_RESOLVE_MIN_UPDATES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2);

    // Price ledger: opt-out via OBSERVER_LEDGER=0; directory via OBSERVER_LEDGER_DIR (default "ledger/").
    let ledger_enabled = !matches!(std::env::var("OBSERVER_LEDGER").as_deref(), Ok("0") | Ok("off") | Ok("false"));
    let ledger_dir: String = std::env::var("OBSERVER_LEDGER_DIR").unwrap_or_else(|_| "ledger".into());
    if ledger_enabled {
        println!("price ledger: writing to {ledger_dir}/<chain>.csv  (OBSERVER_LEDGER=0 to disable)");
    }

    // Reserves ledger: opt-IN (much higher volume than the price ledger; logs every census event).
    // Enable with OBSERVER_RESERVES_LEDGER=1; directory via OBSERVER_RESERVES_DIR (default "reserves/").
    let reserves_enabled = matches!(std::env::var("OBSERVER_RESERVES_LEDGER").as_deref(), Ok("1") | Ok("on") | Ok("true"));
    let reserves_dir: String = std::env::var("OBSERVER_RESERVES_DIR").unwrap_or_else(|_| "reserves".into());
    if reserves_enabled {
        println!("reserves ledger: writing to {reserves_dir}/<chain>.csv  (every Sync / V3 Swap)");
    }

    let chains = chains::init();
    for chain_pools in chains.iter() {
        let spec = chain_pools.spec;
        let state = chain_pools.state.clone();

        // Warm the pool/token caches *before* the ingester starts firing, so we don't re-resolve
        // pools we've already seen on previous runs.
        let warmed = resolver::warm_state_from_cache(spec, &state);
        if warmed > 0 {
            println!("ws ingester: {} cache restored {warmed} resolved entries", spec.name);
        }

        {
            let mut s = state.lock().unwrap();
            s.set_chain_name(spec.name);
            if ledger_enabled {
                s.install_ledger(ledger::spawn(spec.name, &ledger_dir));
            }
            if reserves_enabled {
                s.install_reserves_ledger(reserves::spawn(spec.name, &reserves_dir));
            }
        }

        if resolve_enabled {
            let (tx, rx) = mpsc::unbounded_channel::<[u8; 20]>();
            state.lock().unwrap().install_resolver(tx, resolve_threshold);
            let resolver_state = state.clone();
            let resolver_shutdown = shutdown_rx.clone();
            tokio::spawn(resolver::run(spec, resolver_state, rx, resolver_shutdown));
        }

        let ingest_shutdown = shutdown_rx.clone();
        println!("ws ingester: {} -> {}", spec.name, spec.ws_url_summary());
        tokio::spawn(ingest::run(spec, state, ingest_shutdown));
    }

    // Mainnet's PoolState benefits from the same warm-cache + resolver pipeline (the devp2p
    // chain-follower discovers tons of unknown pools via receipts). We use a synthetic chain
    // name "Ethereum" for the cache file and skip the WebSocket-ingester wiring above.
    let window_ms: u64 = std::env::var("OBSERVER_WINDOW_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(window::WINDOW_MS_DEFAULT);
    let (mainnet_win_tx, mainnet_win) = window::spawn(window_ms);
    {
        let mut s = shared.pools.lock().unwrap();
        s.set_chain_name("Ethereum");
        s.install_window(mainnet_win_tx);
        if ledger_enabled {
            s.install_ledger(ledger::spawn("Ethereum", &ledger_dir));
        }
        if reserves_enabled {
            s.install_reserves_ledger(reserves::spawn("Ethereum", &reserves_dir));
        }
    }
    if resolve_enabled {
        let mainnet_spec: &'static chains::ChainSpec = chains::mainnet_spec();
        let warmed = resolver::warm_state_from_cache(mainnet_spec, &shared.pools);
        if warmed > 0 {
            println!("mainnet: cache restored {warmed} resolved entries");
        }
        let (tx, rx) = mpsc::unbounded_channel::<[u8; 20]>();
        shared.pools.lock().unwrap().install_resolver(tx, resolve_threshold);
        let resolver_state = shared.pools.clone();
        let resolver_shutdown = shutdown_rx.clone();
        tokio::spawn(resolver::run(mainnet_spec, resolver_state, rx, resolver_shutdown));
    }

    // Start the dashboard data server (non-fatal if port is unavailable).
    let bridge_fee_bps: u16 = std::env::var("OBSERVER_BRIDGE_FEE_BPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    let web_shared = WebShared {
        activity:       shared.activity.clone(),
        timesync:       shared.timesync.clone(),
        pools:          shared.pools.clone(),
        peers:          shared.peers.clone(),
        discovery:      shared.discovery.clone(),
        chains:         chains.clone(),
        mainnet_window: mainnet_win,
        bridge_fee_bps,
    };
    tokio::spawn(web::server::serve(web_shared, shutdown_rx.clone()));

    let mut sessions: JoinSet<()> = JoinSet::new();
    let mut dialed: HashSet<[u8; 64]> = HashSet::new();

    let mut report = interval(REPORT_INTERVAL);
    report.tick().await;

    // Catch both Ctrl-C (SIGINT) and SIGTERM (what `kill`, `timeout`, and IDE stop send) so we
    // always run the graceful shutdown path instead of being killed mid-session.
    let mut sigterm = signal(SignalKind::terminate())?;

    println!("discovery started; up to {MAX_SESSIONS} concurrent sessions (ctrl-c/SIGTERM to quit)\n");

    loop {
        while sessions.len() < MAX_SESSIONS {
            let Some(cand) = pending.pop_front() else { break };
            if !dialed.insert(cand.id) {
                continue;
            }
            if pubkey_from_id(&cand.id).is_err() {
                continue;
            }
            let shared = shared.clone();
            let shutdown = shutdown_rx.clone();
            sessions.spawn(async move {
                let _ = connect(cand, static_sec, node_id, shared, shutdown).await;
            });
        }

        // Keep discovery stats fresh for the dashboard (cheap stores each loop iteration).
        shared.discovery.active.store(sessions.len(), Ordering::Relaxed);
        shared.discovery.queued.store(pending.len(), Ordering::Relaxed);
        shared.discovery.dialed.store(dialed.len(), Ordering::Relaxed);

        tokio::select! {
            cand = cand_rx.recv() => {
                if let Some(c) = cand {
                    pending.push_back(c);
                }
            }
            Some(_) = sessions.join_next() => {}
            _ = report.tick() => {
                shared.activity.lock().unwrap().print_summary();
                shared.timesync.lock().unwrap().print_summary();
                shared.pools.lock().unwrap().print_summary();
                let saved = persist_peer_cache(&shared, &cache_path);
                println!(
                    "[{} active sessions, {} queued, {} dialed, {saved} mainnet cached]",
                    sessions.len(), pending.len(), dialed.len(),
                );
            }
            _ = tokio::signal::ctrl_c() => {
                graceful_shutdown(&shutdown_tx, &discovery, &mut sessions, &shared, &cache_path).await;
                break;
            }
            _ = sigterm.recv() => {
                graceful_shutdown(&shutdown_tx, &discovery, &mut sessions, &shared, &cache_path).await;
                break;
            }
        }
    }
    Ok(())
}

async fn connect(
    cand: Candidate,
    static_sec: SecretKey,
    node_id: [u8; 64],
    shared: Shared,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), Box<dyn Error>> {
    let addr = format!("{}:{}", cand.ip, cand.tcp);
    let remote_pub = pubkey_from_id(&cand.id)?;

    let mut stream = timeout(Duration::from_secs(8), TcpStream::connect(&addr)).await??;

    let mut hs = Handshake::new(static_sec, remote_pub);
    stream.write_all(&hs.auth()).await?;

    let mut size_buf = [0u8; 2];
    timeout(Duration::from_secs(8), stream.read_exact(&mut size_buf)).await??;
    let size = u16::from_be_bytes(size_buf) as usize;
    let mut ack = vec![0u8; 2 + size];
    ack[..2].copy_from_slice(&size_buf);
    stream.read_exact(&mut ack[2..]).await?;
    hs.read_ack(&ack).map_err(|e| format!("ack: {e}"))?;

    let (mut egress, mut ingress) = hs.into_secrets();
    let (mut reader, mut writer) = stream.into_split();

    egress.write(&mut writer, &encode_message(HELLO, &hello_payload(&node_id))).await?;

    let frame = timeout(Duration::from_secs(8), ingress.read(&mut reader)).await??;
    let (id, payload) = decode_message(&frame)
        .ok_or_else(|| format!("undecodable first frame ({} bytes)", frame.len()))?;
    let client_name = match id {
        HELLO => {
            let (client, _caps) = parse_hello(&payload).ok_or("malformed Hello")?;
            client
        }
        DISCONNECT => return Err(format!("peer sent Disconnect: {payload:02x?}").into()),
        other => return Err(format!("unexpected first message id {other:#04x}").into()),
    };

    egress.write(&mut writer, &encode_message(STATUS, &status_payload())).await?;

    // Read the peer's Status to learn its chain. We are a mainnet-only observer: non-mainnet
    // peers (and silent ones) are dropped immediately so the slot frees for a mainnet peer.
    let status_opt =
        chain::read_peer_head(&mut ingress, &mut reader, &mut egress, &mut writer, &mut shutdown)
            .await?;
    let Some(status) = status_opt.filter(|s| s.is_mainnet) else {
        let bye = rlp::encode_list(&[rlp::encode_uint(REASON_USELESS_PEER)]);
        let _ = egress.write(&mut writer, &encode_message(DISCONNECT, &bye)).await;
        return Ok(());
    };

    println!("[{addr}] mainnet peer: {client_name}");

    // Record for the dashboard and the on-disk cache (both keyed so duplicates collapse).
    shared.peers.lock().unwrap().insert(
        addr.clone(),
        PeerInfo { client: client_name, chain: network_name(status.network_id), network_id: status.network_id },
    );
    shared.good_peers.lock().unwrap().insert(cand.id, (cand.ip, cand.tcp));

    // A mainnet peer atomically claims the single chain-follower slot (if free); else it observes
    // the mempool. Either way, on exit we deregister it from the live peer list.
    let claim_chain = shared
        .chain_taken
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok();

    let result = if claim_chain {
        println!("[{addr}] chain-follower at head #{}", status.head);
        let r = chain::run(
            egress, ingress, reader, writer, shared.pools.clone(), addr.clone(), shutdown,
            status.head,
        )
        .await;
        shared.chain_taken.store(false, Ordering::SeqCst);
        r
    } else {
        session::run(
            egress, ingress, reader, writer, shared.activity.clone(), shared.timesync.clone(),
            addr.clone(), shutdown,
        )
        .await
    };

    shared.peers.lock().unwrap().remove(&addr);
    result?;
    Ok(())
}

/// Coordinated graceful shutdown: signal all sessions to send their Disconnect, drain them within
/// a grace window (force-aborting stragglers), print a final report, and persist the peer cache.
async fn graceful_shutdown(
    shutdown_tx: &watch::Sender<bool>,
    discovery: &JoinHandle<std::io::Result<()>>,
    sessions: &mut JoinSet<()>,
    shared: &Shared,
    cache_path: &str,
) {
    println!("\nshutting down (graceful)...");
    let _ = shutdown_tx.send(true);
    discovery.abort();
    let drain = async { while sessions.join_next().await.is_some() {} };
    if timeout(SHUTDOWN_GRACE, drain).await.is_err() {
        sessions.abort_all();
        while sessions.join_next().await.is_some() {}
    }
    shared.activity.lock().unwrap().print_summary();
    shared.timesync.lock().unwrap().print_summary();
    shared.pools.lock().unwrap().print_summary();
    let saved = persist_peer_cache(shared, cache_path);
    println!("saved {saved} mainnet peers to {cache_path}");
}

/// Snapshot the confirmed-mainnet peer set to the cache file. Returns the number written.
fn persist_peer_cache(shared: &Shared, path: &str) -> usize {
    let peers: Vec<CachedPeer> = shared
        .good_peers
        .lock()
        .unwrap()
        .iter()
        .map(|(id, (ip, tcp))| (*id, *ip, *tcp))
        .collect();
    if let Err(e) = peer_cache::save(path, &peers) {
        eprintln!("peer cache: save to {path} failed: {e}");
    }
    peers.len()
}

fn network_name(id: u64) -> &'static str {
    match id {
        1 => "Ethereum",
        56 => "BSC",
        137 => "Polygon",
        100 => "Gnosis",
        8453 => "Base",
        42161 => "Arbitrum",
        10 => "Optimism",
        369 => "PulseChain",
        2020 => "Ronin",
        _ => "other",
    }
}

fn parse_id(hex: &str) -> Result<[u8; 64], Box<dyn Error>> {
    if hex.len() != 128 {
        return Err("node id must be 64 bytes".into());
    }
    let mut id = [0u8; 64];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        id[i] = u8::from_str_radix(std::str::from_utf8(chunk)?, 16)?;
    }
    Ok(id)
}

fn pubkey_from_id(id: &[u8; 64]) -> Result<PublicKey, Box<dyn Error>> {
    let mut buf = [0u8; 65];
    buf[0] = 0x04;
    buf[1..].copy_from_slice(id);
    Ok(PublicKey::from_slice(&buf)?)
}

fn parse_addr(addr: &str) -> Result<(Ipv4Addr, u16), Box<dyn Error>> {
    let (ip, port) = addr.rsplit_once(':').ok_or("missing port")?;
    Ok((ip.parse()?, port.parse()?))
}
