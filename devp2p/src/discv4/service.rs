//! The discv4 service: a UDP loop that bonds with seed nodes (Ping/Pong endpoint proof),
//! harvests peers via FindNode -> Neighbors, and emits dialable candidates. It is a leaf — it
//! never answers inbound FindNode, so it cannot be abused as a traffic-amplification vector.
//!
//! Peer endpoints are taken from the UDP envelope source address rather than self-reported
//! `from`/`to` fields, which also means we never need to discover our own public address.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant};

use secp256k1::{Secp256k1, SecretKey};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::interval;

use crate::discv4::message::{self, ENR_REQUEST, ENR_RESPONSE, FINDNODE, NEIGHBORS, PING, PONG};
use crate::discv4::packet;

const QUERY_INTERVAL: Duration = Duration::from_secs(2);
const FINDNODE_COOLDOWN: Duration = Duration::from_secs(5);
const MAX_QUERIES_PER_TICK: usize = 8;
const MAX_PEERS: usize = 4000;
const MAX_FINDNODE_FAILURES: u32 = 5;

/// A seed node (bootnode) used to enter the DHT.
pub struct Seed {
    pub id: [u8; 64],
    pub ip: Ipv4Addr,
    pub udp: u16,
    pub tcp: u16,
}

/// A discovered, dialable peer.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub id: [u8; 64],
    pub ip: Ipv4Addr,
    pub tcp: u16,
}

struct PeerState {
    addr: SocketAddrV4,
    /// RLPx (TCP) port from a Neighbors entry; 0 if the peer was only learned via an inbound Ping.
    tcp: u16,
    last_ping_hash: Option<[u8; 32]>,
    got_pong: bool,
    ponged_them: bool,
    last_findnode: Option<Instant>,
    findnode_failures: u32,
    /// We have sent this peer an ENRRequest (only used when the fork filter is on).
    enr_requested: bool,
    /// The peer's ENR advertised a fork-hash matching our target chain.
    fork_ok: bool,
    /// We have already emitted this peer as a dialable candidate.
    emitted: bool,
}

impl PeerState {
    fn new(addr: SocketAddrV4) -> Self {
        Self {
            addr,
            tcp: 0,
            last_ping_hash: None,
            got_pong: false,
            ponged_them: false,
            last_findnode: None,
            findnode_failures: 0,
            enr_requested: false,
            fork_ok: false,
            emitted: false,
        }
    }

    fn bonded(&self) -> bool {
        self.got_pong && self.ponged_them
    }
}

/// Run discovery until aborted. Discovered peers are sent on `out` (errors ignored when the
/// receiver is gone). UDP is connectionless, so there is no graceful close to perform.
///
/// `fork_filter` toggles EIP-2124 chain filtering: when `Some(hash)`, we ENRRequest each bonded
/// peer, only emit candidates whose ENR fork-hash matches, and crawl (FindNode) exclusively
/// through fork-matched peers — keeping the search on the target chain's subgraph. When `None`,
/// every discovered node is emitted immediately (no ENR step), the original harvester behaviour.
pub async fn run(
    seeds: Vec<Seed>,
    secret: SecretKey,
    out: mpsc::Sender<Candidate>,
    fork_filter: Option<[u8; 4]>,
) -> std::io::Result<()> {
    let secp = Secp256k1::new();
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let our_ep = (Ipv4Addr::UNSPECIFIED, socket.local_addr()?.port(), 0u16);

    let mut peers: HashMap<[u8; 64], PeerState> = HashMap::new();
    for seed in &seeds {
        let addr = SocketAddrV4::new(seed.ip, seed.udp);
        let hash = send_ping(&socket, &secp, &secret, our_ep, addr).await;
        let mut st = PeerState::new(addr);
        st.tcp = seed.tcp;
        st.last_ping_hash = Some(hash);
        peers.insert(seed.id, st);
    }

    let mut buf = vec![0u8; packet::MAX_PACKET];
    let mut tick = interval(QUERY_INTERVAL);
    tick.tick().await;

    loop {
        tokio::select! {
            recv = socket.recv_from(&mut buf) => {
                let Ok((n, SocketAddr::V4(src))) = recv else { continue };
                handle(&buf[..n], src, &socket, &secp, &secret, our_ep, &mut peers, &out, fork_filter).await;
            }
            _ = tick.tick() => {
                maintenance(&socket, &secp, &secret, our_ep, &mut peers, fork_filter).await;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle(
    datagram: &[u8],
    src: SocketAddrV4,
    socket: &UdpSocket,
    secp: &Secp256k1<secp256k1::All>,
    secret: &SecretKey,
    our_ep: (Ipv4Addr, u16, u16),
    peers: &mut HashMap<[u8; 64], PeerState>,
    out: &mpsc::Sender<Candidate>,
    fork_filter: Option<[u8; 4]>,
) {
    let Some(pkt) = packet::decode(secp, datagram) else { return };
    let id = packet::node_id(&pkt.sender);

    match pkt.kind {
        PING => {
            let pong = message::pong((*src.ip(), src.port()), &pkt.hash);
            send(socket, secp, secret, src, PONG, &pong).await;

            let need_ping = {
                let st = peers.entry(id).or_insert_with(|| PeerState::new(src));
                st.addr = src;
                st.ponged_them = true;
                !st.got_pong
            };
            if need_ping {
                let hash = send_ping(socket, secp, secret, our_ep, src).await;
                if let Some(st) = peers.get_mut(&id) {
                    st.last_ping_hash = Some(hash);
                }
            }
        }
        PONG => {
            if let Some(hash) = message::pong_ping_hash(&pkt.data) {
                if let Some(st) = peers.get_mut(&id) {
                    if st.last_ping_hash == Some(hash) {
                        st.got_pong = true;
                    }
                }
            }
        }
        NEIGHBORS => {
            if let Some(st) = peers.get_mut(&id) {
                st.findnode_failures = 0;
            }
            for node in message::parse_neighbors(&pkt.data) {
                if node.tcp == 0 || peers.contains_key(&node.id) {
                    continue;
                }
                if peers.len() >= MAX_PEERS {
                    break;
                }
                let addr = SocketAddrV4::new(node.ip, node.udp);
                let hash = send_ping(socket, secp, secret, our_ep, addr).await;
                let mut st = PeerState::new(addr);
                st.tcp = node.tcp;
                st.last_ping_hash = Some(hash);
                // With no filter, emit right away; with a filter, wait for the ENR fork check.
                if fork_filter.is_none() {
                    st.emitted = true;
                    let _ = out.send(Candidate { id: node.id, ip: node.ip, tcp: node.tcp }).await;
                }
                peers.insert(node.id, st);
            }
        }
        ENR_RESPONSE => {
            let Some(expected) = fork_filter else { return };
            let matches = message::parse_enr_fork_hash(&pkt.data) == Some(expected);
            if let Some(st) = peers.get_mut(&id) {
                st.fork_ok = matches;
                if matches && !st.emitted && st.tcp != 0 {
                    st.emitted = true;
                    let cand = Candidate { id, ip: *st.addr.ip(), tcp: st.tcp };
                    let _ = out.send(cand).await;
                }
            }
        }
        // FindNode and anything else: ignored (leaf node, never serves Neighbors).
        _ => {}
    }
}

async fn maintenance(
    socket: &UdpSocket,
    secp: &Secp256k1<secp256k1::All>,
    secret: &SecretKey,
    our_ep: (Ipv4Addr, u16, u16),
    peers: &mut HashMap<[u8; 64], PeerState>,
    fork_filter: Option<[u8; 4]>,
) {
    peers.retain(|_, st| st.findnode_failures <= MAX_FINDNODE_FAILURES);

    // When filtering, ENRRequest freshly-bonded peers so we can learn their chain fork-hash.
    if fork_filter.is_some() {
        let enr_due: Vec<[u8; 64]> = peers
            .iter()
            .filter(|(_, st)| st.bonded() && !st.enr_requested)
            .map(|(id, _)| *id)
            .take(MAX_QUERIES_PER_TICK)
            .collect();
        for id in enr_due {
            if let Some(st) = peers.get_mut(&id) {
                st.enr_requested = true;
                send(socket, secp, secret, st.addr, ENR_REQUEST, &message::enr_request()).await;
            }
        }
    }

    // Crawl outward via FindNode. With a filter on, only fork-matched peers are used, so the
    // search stays on the target chain's subgraph instead of drifting into other networks.
    let now = Instant::now();
    let due: Vec<[u8; 64]> = peers
        .iter()
        .filter(|(_, st)| {
            st.bonded()
                && (fork_filter.is_none() || st.fork_ok)
                && st.last_findnode.is_none_or(|t| now.duration_since(t) >= FINDNODE_COOLDOWN)
        })
        .map(|(id, _)| *id)
        .take(MAX_QUERIES_PER_TICK)
        .collect();
    for id in due {
        if let Some(st) = peers.get_mut(&id) {
            let addr = st.addr;
            st.last_findnode = Some(now);
            st.findnode_failures += 1;
            let target: [u8; 64] = std::array::from_fn(|_| rand::random());
            send(socket, secp, secret, addr, FINDNODE, &message::findnode(&target)).await;
        }
    }

    let unbonded: Vec<[u8; 64]> = peers
        .iter()
        .filter(|(_, st)| !st.bonded())
        .map(|(id, _)| *id)
        .take(MAX_QUERIES_PER_TICK)
        .collect();
    for id in unbonded {
        if let Some(st) = peers.get_mut(&id) {
            let addr = st.addr;
            let hash = send_ping(socket, secp, secret, our_ep, addr).await;
            st.last_ping_hash = Some(hash);
        }
    }
}

async fn send(
    socket: &UdpSocket,
    secp: &Secp256k1<secp256k1::All>,
    secret: &SecretKey,
    addr: SocketAddrV4,
    kind: u8,
    data: &[u8],
) {
    let pkt = packet::encode(secp, secret, kind, data);
    let _ = socket.send_to(&pkt, addr).await;
}

/// Send a Ping and return its packet hash, so the caller can match the eventual Pong.
async fn send_ping(
    socket: &UdpSocket,
    secp: &Secp256k1<secp256k1::All>,
    secret: &SecretKey,
    our_ep: (Ipv4Addr, u16, u16),
    addr: SocketAddrV4,
) -> [u8; 32] {
    let data = message::ping(our_ep, (*addr.ip(), addr.port()));
    let pkt = packet::encode(secp, secret, PING, &data);
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&pkt[..32]);
    let _ = socket.send_to(&pkt, addr).await;
    hash
}
