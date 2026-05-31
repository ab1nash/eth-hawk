//! discv4 message payloads (RLP): Ping/Pong/FindNode/Neighbors and the shared Endpoint shape.
//! Parsers tolerate extra trailing list elements and version mismatches, per the spec.

use std::net::Ipv4Addr;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::rlp::{self, Rlp};

pub const PING: u8 = 1;
pub const PONG: u8 = 2;
pub const FINDNODE: u8 = 3;
pub const NEIGHBORS: u8 = 4;
pub const ENR_REQUEST: u8 = 5;
pub const ENR_RESPONSE: u8 = 6;

const PING_VERSION: u64 = 4;
/// Outbound packets expire 20s in the future (mirrors go-ethereum).
const EXPIRATION_SECS: u64 = 20;

/// A node entry from a Neighbors packet.
pub struct Node {
    pub ip: Ipv4Addr,
    pub udp: u16,
    pub tcp: u16,
    pub id: [u8; 64],
}

/// Ping: `[version, from, to, expiration]`. Endpoints are `[ip, udp, tcp]`.
pub fn ping(from: (Ipv4Addr, u16, u16), to: (Ipv4Addr, u16)) -> Vec<u8> {
    rlp::encode_list(&[
        rlp::encode_uint(PING_VERSION),
        endpoint(from.0, from.1, from.2),
        endpoint(to.0, to.1, 0),
        rlp::encode_uint(expiration()),
    ])
}

/// Pong: `[to, ping-hash, expiration]`.
pub fn pong(to: (Ipv4Addr, u16), ping_hash: &[u8; 32]) -> Vec<u8> {
    rlp::encode_list(&[
        endpoint(to.0, to.1, 0),
        rlp::encode_bytes(ping_hash),
        rlp::encode_uint(expiration()),
    ])
}

/// FindNode: `[target(64-byte pubkey), expiration]`.
pub fn findnode(target: &[u8; 64]) -> Vec<u8> {
    rlp::encode_list(&[rlp::encode_bytes(target), rlp::encode_uint(expiration())])
}

/// Pull the echoed `ping-hash` out of a Pong, so we can match it to our last ping.
pub fn pong_ping_hash(data: &[u8]) -> Option<[u8; 32]> {
    let (msg, _) = rlp::decode(data)?;
    let items = msg.as_list()?;
    items.get(1)?.as_bytes()?.try_into().ok()
}

/// ENRRequest (EIP-868): `[expiration]`. Sent to a bonded peer to fetch its signed ENR.
pub fn enr_request() -> Vec<u8> {
    rlp::encode_list(&[rlp::encode_uint(expiration())])
}

/// Extract the EIP-2124 fork-hash from an ENRResponse, the cheap chain fingerprint we filter on.
/// Layout: `[request-hash, ENR]`, where ENR is `[signature, seq, k, v, ...]` and the `eth` entry's
/// value is `[[fork_hash(4), fork_next], ...]`. A node on a different chain has a different
/// genesis and therefore a different fork-hash, so this distinguishes mainnet from Polygon/Ronin/etc.
pub fn parse_enr_fork_hash(data: &[u8]) -> Option<[u8; 4]> {
    let (msg, _) = rlp::decode(data)?;
    let items = msg.as_list()?;
    let enr = items.get(1)?.as_list()?;
    // Key/value pairs start after [signature, seq]; keys are sorted byte strings.
    let mut i = 2;
    while i + 1 < enr.len() {
        if enr[i].as_bytes() == Some(b"eth") {
            let fork_id = enr[i + 1].as_list()?.first()?.as_list()?;
            return fork_id.first()?.as_bytes()?.try_into().ok();
        }
        i += 2;
    }
    None
}

/// Parse the node list from a Neighbors packet: `[[ip, udp, tcp, id], ...]`. IPv6 entries skipped.
pub fn parse_neighbors(data: &[u8]) -> Vec<Node> {
    let Some((msg, _)) = rlp::decode(data) else { return Vec::new() };
    let Some(items) = msg.as_list() else { return Vec::new() };
    let Some(nodes) = items.first().and_then(Rlp::as_list) else { return Vec::new() };
    nodes.iter().filter_map(parse_node).collect()
}

fn parse_node(node: &Rlp) -> Option<Node> {
    let fields = node.as_list()?;
    let ip = parse_ipv4(fields.first()?.as_bytes()?)?;
    let udp = be_u16(fields.get(1)?.as_bytes()?);
    let tcp = be_u16(fields.get(2)?.as_bytes()?);
    let id: [u8; 64] = fields.get(3)?.as_bytes()?.try_into().ok()?;
    Some(Node { ip, udp, tcp, id })
}

fn endpoint(ip: Ipv4Addr, udp: u16, tcp: u16) -> Vec<u8> {
    rlp::encode_list(&[
        rlp::encode_bytes(&ip.octets()),
        rlp::encode_uint(udp as u64),
        rlp::encode_uint(tcp as u64),
    ])
}

fn parse_ipv4(bytes: &[u8]) -> Option<Ipv4Addr> {
    let octets: [u8; 4] = bytes.try_into().ok()?;
    Some(Ipv4Addr::from(octets))
}

fn be_u16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0u16, |acc, &b| (acc << 8) | b as u16)
}

fn expiration() -> u64 {
    now() + EXPIRATION_SECS
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbors_roundtrip() {
        let id = [7u8; 64];
        let node = rlp::encode_list(&[
            rlp::encode_bytes(&[1, 2, 3, 4]),
            rlp::encode_uint(30303),
            rlp::encode_uint(30304),
            rlp::encode_bytes(&id),
        ]);
        let payload = rlp::encode_list(&[
            rlp::encode_list(&[node]),
            rlp::encode_uint(expiration()),
        ]);

        let nodes = parse_neighbors(&payload);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].ip, Ipv4Addr::new(1, 2, 3, 4));
        assert_eq!(nodes[0].udp, 30303);
        assert_eq!(nodes[0].tcp, 30304);
        assert_eq!(nodes[0].id, id);
    }

    #[test]
    fn pong_hash_extracted() {
        let h = [9u8; 32];
        let payload = pong((Ipv4Addr::new(5, 6, 7, 8), 30303), &h);
        assert_eq!(pong_ping_hash(&payload), Some(h));
    }

    #[test]
    fn enr_fork_hash_extracted() {
        // ENR = [sig, seq, "eth", [[forkhash, next]], "id", "v4"]
        let eth_val = rlp::encode_list(&[rlp::encode_list(&[
            rlp::encode_bytes(&[0x07, 0xc9, 0x46, 0x2e]),
            rlp::encode_uint(0),
        ])]);
        let enr = rlp::encode_list(&[
            rlp::encode_bytes(&[0u8; 64]),
            rlp::encode_uint(1),
            rlp::encode_bytes(b"eth"),
            eth_val,
            rlp::encode_bytes(b"id"),
            rlp::encode_bytes(b"v4"),
        ]);
        let response = rlp::encode_list(&[rlp::encode_bytes(&[0u8; 32]), enr]);
        assert_eq!(parse_enr_fork_hash(&response), Some([0x07, 0xc9, 0x46, 0x2e]));
    }

    #[test]
    fn enr_without_eth_entry_is_none() {
        let enr = rlp::encode_list(&[
            rlp::encode_bytes(&[0u8; 64]),
            rlp::encode_uint(1),
            rlp::encode_bytes(b"id"),
            rlp::encode_bytes(b"v4"),
        ]);
        let response = rlp::encode_list(&[rlp::encode_bytes(&[0u8; 32]), enr]);
        assert_eq!(parse_enr_fork_hash(&response), None);
    }

    #[test]
    fn ipv6_node_skipped() {
        let node = rlp::encode_list(&[
            rlp::encode_bytes(&[0u8; 16]), // IPv6
            rlp::encode_uint(30303),
            rlp::encode_uint(30303),
            rlp::encode_bytes(&[1u8; 64]),
        ]);
        let payload = rlp::encode_list(&[rlp::encode_list(&[node]), rlp::encode_uint(0)]);
        assert!(parse_neighbors(&payload).is_empty());
    }
}
