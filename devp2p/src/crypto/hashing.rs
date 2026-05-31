//! Hashing primitives shared across the handshake.

use hmac::{Mac, SimpleHmac};
use secp256k1::{ecdh, PublicKey, SecretKey};
use sha2::{Digest, Sha256};
use sha3::Keccak256;

pub fn keccak256(data: &[u8]) -> [u8; 32] {
    let mut h = Keccak256::new();
    h.update(data);
    h.finalize().into()
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

/// HMAC-SHA256 over the concatenated `parts`, with `auth_data` appended (RLPx tag scheme).
pub fn hmac_sha256(key: &[u8], parts: &[&[u8]], auth_data: &[u8]) -> [u8; 32] {
    let mut mac = SimpleHmac::<Sha256>::new_from_slice(key).expect("hmac accepts any key length");
    for part in parts {
        mac.update(part);
    }
    mac.update(auth_data);
    mac.finalize().into_bytes().into()
}

/// ECDH shared secret: the x-coordinate of `pubkey * seckey`, no hashing applied.
pub fn ecdh_x(pubkey: &PublicKey, seckey: &SecretKey) -> [u8; 32] {
    let point = ecdh::shared_secret_point(pubkey, seckey);
    let mut x = [0u8; 32];
    x.copy_from_slice(&point[..32]);
    x
}

/// NIST SP 800-56 Concatenation KDF using SHA-256, with empty SharedInfo.
pub fn concat_kdf(z: &[u8; 32], dest: &mut [u8]) {
    let mut counter: u32 = 1;
    let mut written = 0;
    while written < dest.len() {
        let mut h = Sha256::new();
        h.update(counter.to_be_bytes());
        h.update(z);
        let block = h.finalize();
        let take = (dest.len() - written).min(block.len());
        dest[written..written + take].copy_from_slice(&block[..take]);
        written += take;
        counter += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secp256k1::{PublicKey, SecretKey};

    #[test]
    fn ecdh_matches_reth_vector() {
        let sk = SecretKey::from_slice(
            &hex(b"202a36e24c3eb39513335ec99a7619bad0e7dc68d69401b016253c7d26dc92f8"),
        )
        .unwrap();
        let mut pk_bytes = [0u8; 65];
        pk_bytes[0] = 4;
        pk_bytes[1..].copy_from_slice(&hex(b"d860a01f9722d78051619d1e2351aba3f43f943f6f00718d1b9baa4101932a1f5011f16bb2b1bb35db20d6fe28fa0bf09636d26a87d31de9ec6203eeedb1f666"));
        let pk = PublicKey::from_slice(&pk_bytes).unwrap();
        assert_eq!(
            ecdh_x(&pk, &sk),
            hex32(b"821ce7e01ea11b111a52b2dafae8a3031a372d83bdf1a78109fa0783c2b9d5d3"),
        );
    }

    fn hex(s: &[u8]) -> Vec<u8> {
        s.chunks(2)
            .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
            .collect()
    }

    fn hex32(s: &[u8]) -> [u8; 32] {
        hex(s).try_into().unwrap()
    }
}
