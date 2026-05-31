//! The p2p base protocol carried over RLPx: capability message framing (msg-id + Snappy)
//! and the reserved Hello/Disconnect/Ping/Pong messages.

use crate::rlp::{self};

// p2p capability message ids (reserved 0x00-0x0f)
pub const HELLO: u8 = 0x00;
pub const DISCONNECT: u8 = 0x01;
pub const PING: u8 = 0x02;
pub const PONG: u8 = 0x03;

/// Assemble a frame body: RLP(id) followed by the payload (Snappy-compressed unless Hello).
pub fn encode_message(id: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = rlp::encode_uint(id as u64);
    if id == HELLO {
        out.extend_from_slice(payload);
    } else {
        let compressed = snap::raw::Encoder::new()
            .compress_vec(payload)
            .expect("snappy compress");
        out.extend_from_slice(&compressed);
    }
    out
}

/// Split a frame body into (id, decompressed payload).
pub fn decode_message(frame: &[u8]) -> Option<(u8, Vec<u8>)> {
    let (id_item, consumed) = rlp::decode(frame)?;
    let id_bytes = id_item.as_bytes()?;
    let id = match id_bytes {
        [] => 0u8,
        [b] => *b,
        _ => return None,
    };
    let rest = &frame[consumed..];
    if id == HELLO {
        Some((id, rest.to_vec()))
    } else {
        let payload = snap::raw::Decoder::new().decompress_vec(rest).ok()?;
        Some((id, payload))
    }
}

/// Hello payload: `[version, clientId, [[cap, ver]], listenPort, nodeId]`.
pub fn hello_payload(node_id: &[u8; 64]) -> Vec<u8> {
    let caps = rlp::encode_list(&[rlp::encode_list(&[
        rlp::encode_bytes(b"eth"),
        rlp::encode_uint(69),
    ])]);
    rlp::encode_list(&[
        rlp::encode_uint(5),
        rlp::encode_bytes(b"hello-eth/0.1.0"),
        caps,
        rlp::encode_uint(0),
        rlp::encode_bytes(node_id),
    ])
}

/// Ping/Pong carry an empty RLP list payload.
pub fn ping_payload() -> Vec<u8> {
    rlp::encode_list(&[])
}

/// Parse a peer Hello, returning (clientId, capabilities).
pub fn parse_hello(payload: &[u8]) -> Option<(String, Vec<(String, u64)>)> {
    let (msg, _) = rlp::decode(payload)?;
    let items = msg.as_list()?;
    let client = String::from_utf8_lossy(items.get(1)?.as_bytes()?).into_owned();
    let mut caps = Vec::new();
    for cap in items.get(2)?.as_list()? {
        let pair = cap.as_list()?;
        let name = String::from_utf8_lossy(pair.first()?.as_bytes()?).into_owned();
        let version = pair.get(1)?.as_bytes()?.iter().fold(0u64, |a, &b| (a << 8) | b as u64);
        caps.push((name, version));
    }
    Some((client, caps))
}
