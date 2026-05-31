//! ECIES asymmetric encryption as used by the RLPx auth/ack handshake messages.
//! Layout of an encrypted message: `R(65) || iv(16) || ciphertext || tag(32)`.

use aes::Aes128;
use ctr::cipher::{KeyIvInit, StreamCipher};
use ctr::Ctr64BE;
use secp256k1::{PublicKey, Secp256k1, SecretKey};

use crate::crypto::hashing::{concat_kdf, ecdh_x, hmac_sha256, sha256};

const PUBKEY_LEN: usize = 65;
const IV_LEN: usize = 16;
const TAG_LEN: usize = 32;

/// Encrypt `plaintext` to `remote_pub`. `auth_data` is authenticated but not encrypted
/// (RLPx uses the 2-byte big-endian message size here).
pub fn encrypt(remote_pub: &PublicKey, plaintext: &[u8], auth_data: &[u8]) -> Vec<u8> {
    let secp = Secp256k1::new();
    let eph_sec = SecretKey::new(&mut rand::thread_rng());
    let eph_pub = PublicKey::from_secret_key(&secp, &eph_sec);

    let x = ecdh_x(remote_pub, &eph_sec);
    let mut key = [0u8; 32];
    concat_kdf(&x, &mut key);
    let enc_key = &key[..16];
    let mac_key = sha256(&key[16..32]);

    let iv: [u8; IV_LEN] = rand::random();
    let mut ciphertext = plaintext.to_vec();
    Ctr64BE::<Aes128>::new(enc_key.into(), (&iv).into()).apply_keystream(&mut ciphertext);

    let tag = hmac_sha256(&mac_key, &[&iv, &ciphertext], auth_data);

    let mut out = Vec::with_capacity(PUBKEY_LEN + IV_LEN + ciphertext.len() + TAG_LEN);
    out.extend_from_slice(&eph_pub.serialize_uncompressed());
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ciphertext);
    out.extend_from_slice(&tag);
    out
}

/// Decrypt a message addressed to `our_sec`. `auth_data` must match what the sender authenticated.
pub fn decrypt(our_sec: &SecretKey, msg: &[u8], auth_data: &[u8]) -> Option<Vec<u8>> {
    if msg.len() < PUBKEY_LEN + IV_LEN + TAG_LEN {
        return None;
    }
    let remote_pub = PublicKey::from_slice(&msg[..PUBKEY_LEN]).ok()?;
    let iv = &msg[PUBKEY_LEN..PUBKEY_LEN + IV_LEN];
    let tag = &msg[msg.len() - TAG_LEN..];
    let ciphertext = &msg[PUBKEY_LEN + IV_LEN..msg.len() - TAG_LEN];

    let x = ecdh_x(&remote_pub, our_sec);
    let mut key = [0u8; 32];
    concat_kdf(&x, &mut key);
    let enc_key = &key[..16];
    let mac_key = sha256(&key[16..32]);

    let expected = hmac_sha256(&mac_key, &[iv, ciphertext], auth_data);
    if expected != tag {
        return None;
    }

    let mut plaintext = ciphertext.to_vec();
    let iv_arr: [u8; IV_LEN] = iv.try_into().ok()?;
    Ctr64BE::<Aes128>::new(enc_key.into(), (&iv_arr).into()).apply_keystream(&mut plaintext);
    Some(plaintext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let secp = Secp256k1::new();
        let sec = SecretKey::new(&mut rand::thread_rng());
        let pubk = PublicKey::from_secret_key(&secp, &sec);

        let msg = b"hello ethereum";
        let size = (PUBKEY_LEN + IV_LEN + msg.len() + TAG_LEN) as u16;
        let auth = size.to_be_bytes();

        let ct = encrypt(&pubk, msg, &auth);
        let pt = decrypt(&sec, &ct, &auth).unwrap();
        assert_eq!(pt, msg);
    }

    #[test]
    fn wrong_auth_data_fails() {
        let secp = Secp256k1::new();
        let sec = SecretKey::new(&mut rand::thread_rng());
        let pubk = PublicKey::from_secret_key(&secp, &sec);
        let ct = encrypt(&pubk, b"x", &[0, 10]);
        assert!(decrypt(&sec, &ct, &[0, 11]).is_none());
    }
}
