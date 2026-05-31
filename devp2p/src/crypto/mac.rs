//! The RLPx "Ethereum MAC" — a nonstandard construction using Keccak-256 as a rolling
//! accumulator and AES-256 as a single-block (ECB) cipher over the running digest.

use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
use aes::Aes256;
use sha3::{Digest, Keccak256};

pub struct Mac {
    secret: [u8; 32],
    hasher: Keccak256,
}

impl Mac {
    pub fn new(secret: [u8; 32]) -> Self {
        Self { secret, hasher: Keccak256::new() }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.hasher.update(data);
    }

    /// First 16 bytes of the current Keccak digest.
    pub fn digest(&self) -> [u8; 16] {
        let full = self.hasher.clone().finalize();
        let mut out = [0u8; 16];
        out.copy_from_slice(&full[..16]);
        out
    }

    /// Fold a 16-byte (already encrypted) header into the MAC state.
    pub fn update_header(&mut self, header: &[u8; 16]) {
        let mut seed = self.aes_block(self.digest());
        for i in 0..16 {
            seed[i] ^= header[i];
        }
        self.hasher.update(seed);
    }

    /// Fold a frame body (already encrypted) into the MAC state.
    pub fn update_body(&mut self, data: &[u8]) {
        self.hasher.update(data);
        let prev = self.digest();
        let mut seed = self.aes_block(prev);
        for i in 0..16 {
            seed[i] ^= prev[i];
        }
        self.hasher.update(seed);
    }

    fn aes_block(&self, input: [u8; 16]) -> [u8; 16] {
        let cipher = Aes256::new_from_slice(&self.secret).expect("32-byte key");
        let mut block = GenericArray::clone_from_slice(&input);
        cipher.encrypt_block(&mut block);
        block.into()
    }
}
