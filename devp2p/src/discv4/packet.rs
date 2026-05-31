//! discv4 packet framing: `hash(32) || signature(65) || packet-type(1) || packet-data`, where
//! `hash = keccak256(signature || type || data)` and the recoverable secp256k1 `signature` is
//! over `keccak256(type || data)`. The sender's node id is recovered from that signature.

use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
use secp256k1::{Message, PublicKey, Secp256k1, SecretKey};

use crate::crypto::hashing::keccak256;

/// discv4 datagrams must not exceed 1280 bytes (larger ones are cut and fail the hash check).
pub const MAX_PACKET: usize = 1280;
const HASH_LEN: usize = 32;
const SIG_LEN: usize = 65;
const HEADER_LEN: usize = HASH_LEN + SIG_LEN + 1;

pub struct Packet {
    pub sender: PublicKey,
    pub kind: u8,
    pub data: Vec<u8>,
    /// The packet hash, echoed back in a Pong's `ping-hash`.
    pub hash: [u8; 32],
}

/// Sign and frame a packet of the given type.
pub fn encode(
    secp: &Secp256k1<secp256k1::All>,
    secret: &SecretKey,
    kind: u8,
    data: &[u8],
) -> Vec<u8> {
    let mut typed = Vec::with_capacity(1 + data.len());
    typed.push(kind);
    typed.extend_from_slice(data);

    let sig = secp.sign_ecdsa_recoverable(&Message::from_digest(keccak256(&typed)), secret);
    let (rec_id, compact) = sig.serialize_compact();
    let mut body = Vec::with_capacity(SIG_LEN + typed.len());
    body.extend_from_slice(&compact);
    body.push(rec_id.to_i32() as u8);
    body.extend_from_slice(&typed);

    let hash = keccak256(&body);
    let mut out = Vec::with_capacity(HASH_LEN + body.len());
    out.extend_from_slice(&hash);
    out.extend_from_slice(&body);
    out
}

/// Verify the hash and recover the sender pubkey from a received datagram.
pub fn decode(secp: &Secp256k1<secp256k1::All>, datagram: &[u8]) -> Option<Packet> {
    if datagram.len() < HEADER_LEN || datagram.len() > MAX_PACKET {
        return None;
    }
    let computed = keccak256(&datagram[HASH_LEN..]);
    if computed[..] != datagram[..HASH_LEN] {
        return None;
    }

    let sig_bytes = &datagram[HASH_LEN..HASH_LEN + SIG_LEN];
    let typed = &datagram[HASH_LEN + SIG_LEN..];
    let kind = typed[0];

    let rec_id = RecoveryId::from_i32(sig_bytes[64] as i32).ok()?;
    let rsig = RecoverableSignature::from_compact(&sig_bytes[..64], rec_id).ok()?;
    let sender = secp.recover_ecdsa(&Message::from_digest(keccak256(typed)), &rsig).ok()?;

    let mut hash = [0u8; 32];
    hash.copy_from_slice(&datagram[..HASH_LEN]);
    Some(Packet { sender, kind, data: typed[1..].to_vec(), hash })
}

/// A node's 64-byte id is its uncompressed public key without the `0x04` tag.
pub fn node_id(pubkey: &PublicKey) -> [u8; 64] {
    let mut id = [0u8; 64];
    id.copy_from_slice(&pubkey.serialize_uncompressed()[1..]);
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_recovers_sender() {
        let secp = Secp256k1::new();
        let secret = SecretKey::new(&mut rand::thread_rng());
        let expected = PublicKey::from_secret_key(&secp, &secret);

        let datagram = encode(&secp, &secret, 0x01, b"hello discovery");
        let pkt = decode(&secp, &datagram).unwrap();

        assert_eq!(pkt.sender, expected);
        assert_eq!(pkt.kind, 0x01);
        assert_eq!(pkt.data, b"hello discovery");
    }

    #[test]
    fn tampered_hash_rejected() {
        let secp = Secp256k1::new();
        let secret = SecretKey::new(&mut rand::thread_rng());
        let mut datagram = encode(&secp, &secret, 0x02, b"x");
        datagram[0] ^= 0xff; // corrupt the hash
        assert!(decode(&secp, &datagram).is_none());
    }

    #[test]
    fn oversized_rejected() {
        let secp = Secp256k1::new();
        assert!(decode(&secp, &vec![0u8; MAX_PACKET + 1]).is_none());
    }
}
