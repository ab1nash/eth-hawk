//! RLPx initiator handshake: send `auth`, read `ack`, derive session secrets.

use secp256k1::{Message, PublicKey, Secp256k1, SecretKey};

use crate::crypto::ecies;
use crate::crypto::hashing::{ecdh_x, keccak256};
use crate::crypto::mac::Mac;
use crate::rlp::{self, Rlp};
use crate::rlpx::framing::{Egress, Ingress};

const AUTH_VERSION: u64 = 4;

pub struct Handshake {
    secp: Secp256k1<secp256k1::All>,
    static_sec: SecretKey,
    static_pub: PublicKey,
    eph_sec: SecretKey,
    nonce: [u8; 32],
    remote_pub: PublicKey,

    remote_eph_pub: Option<PublicKey>,
    remote_nonce: Option<[u8; 32]>,
    ephemeral_shared: Option<[u8; 32]>,
    init_msg: Option<Vec<u8>>,
    remote_init_msg: Option<Vec<u8>>,
}

impl Handshake {
    pub fn new(static_sec: SecretKey, remote_pub: PublicKey) -> Self {
        let secp = Secp256k1::new();
        let static_pub = PublicKey::from_secret_key(&secp, &static_sec);
        let eph_sec = SecretKey::new(&mut rand::thread_rng());
        let nonce = rand::random();
        Self {
            secp,
            static_sec,
            static_pub,
            eph_sec,
            nonce,
            remote_pub,
            remote_eph_pub: None,
            remote_nonce: None,
            ephemeral_shared: None,
            init_msg: None,
            remote_init_msg: None,
        }
    }

    /// Build the encrypted `auth` message (with its 2-byte size prefix).
    pub fn auth(&mut self) -> Vec<u8> {
        let shared = ecdh_x(&self.remote_pub, &self.static_sec);
        let to_sign = xor32(&shared, &self.nonce);
        let recoverable = self.secp.sign_ecdsa_recoverable(
            &Message::from_digest(to_sign),
            &self.eph_sec,
        );
        let (rec_id, compact) = recoverable.serialize_compact();
        let mut sig = [0u8; 65];
        sig[..64].copy_from_slice(&compact);
        sig[64] = rec_id.to_i32() as u8;

        let pub_id = &self.static_pub.serialize_uncompressed()[1..]; // strip 0x04 tag

        let mut body = rlp::encode_list(&[
            rlp::encode_bytes(&sig),
            rlp::encode_bytes(pub_id),
            rlp::encode_bytes(&self.nonce),
            rlp::encode_uint(AUTH_VERSION),
        ]);
        body.resize(body.len() + 150, 0); // EIP-8 padding

        let ecies_len = (65 + 16 + body.len() + 32) as u16;
        let encrypted = ecies::encrypt(&self.remote_pub, &body, &ecies_len.to_be_bytes());

        let mut out = Vec::with_capacity(2 + encrypted.len());
        out.extend_from_slice(&ecies_len.to_be_bytes());
        out.extend_from_slice(&encrypted);
        self.init_msg = Some(out.clone());
        out
    }

    /// Parse the peer's `ack` (full bytes including the 2-byte size prefix).
    pub fn read_ack(&mut self, data: &[u8]) -> Result<(), String> {
        self.remote_init_msg = Some(data.to_vec());
        if data.len() < 2 {
            return Err("ack too short".into());
        }
        let size = u16::from_be_bytes([data[0], data[1]]) as usize;
        let payload = data.get(2..2 + size).ok_or("ack truncated")?;
        let plaintext = ecies::decrypt(&self.static_sec, payload, &data[..2])
            .ok_or("ack ECIES decryption/auth failed")?;

        let (rlp, _) = rlp::decode(&plaintext).ok_or("ack RLP malformed")?;
        let items = rlp.as_list().ok_or("ack not a list")?;
        let eph_id = items.first().and_then(Rlp::as_bytes).ok_or("no ephemeral pubkey")?;
        let nonce = items.get(1).and_then(Rlp::as_bytes).ok_or("no nonce")?;

        self.remote_eph_pub = Some(pubkey_from_id(eph_id).ok_or("bad ephemeral pubkey")?);
        self.remote_nonce = Some(nonce.try_into().map_err(|_| "bad nonce length")?);
        self.ephemeral_shared =
            Some(ecdh_x(self.remote_eph_pub.as_ref().unwrap(), &self.eph_sec));
        Ok(())
    }

    /// Derive the post-handshake egress/ingress framing state (initiator side).
    pub fn into_secrets(self) -> (Egress, Ingress) {
        let ephemeral = self.ephemeral_shared.expect("ack must be read first");
        let remote_nonce = self.remote_nonce.unwrap();

        let h_nonce = keccak256(&concat(&remote_nonce, &self.nonce));
        let shared_secret = keccak256(&concat(&ephemeral, &h_nonce));
        let aes_secret = keccak256(&concat(&ephemeral, &shared_secret));
        let mac_secret = keccak256(&concat(&ephemeral, &aes_secret));

        let mut egress_mac = Mac::new(mac_secret);
        egress_mac.update(&xor32(&mac_secret, &remote_nonce));
        egress_mac.update(self.init_msg.as_ref().unwrap());

        let mut ingress_mac = Mac::new(mac_secret);
        ingress_mac.update(&xor32(&mac_secret, &self.nonce));
        ingress_mac.update(self.remote_init_msg.as_ref().unwrap());

        (Egress::new(aes_secret, egress_mac), Ingress::new(aes_secret, ingress_mac))
    }
}

fn pubkey_from_id(id: &[u8]) -> Option<PublicKey> {
    if id.len() != 64 {
        return None;
    }
    let mut buf = [0u8; 65];
    buf[0] = 0x04;
    buf[1..].copy_from_slice(id);
    PublicKey::from_slice(&buf).ok()
}

fn xor32(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = a[i] ^ b[i];
    }
    out
}

fn concat(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(a.len() + b.len());
    v.extend_from_slice(a);
    v.extend_from_slice(b);
    v
}
