//! eth/69 protocol messages: msg-id constants, Status/fork-id, and the header and
//! transaction-pool message payloads we build or parse.

use crate::rlp::{self, Rlp};

// eth/69 message ids (offset past the reserved p2p range)
pub const STATUS: u8 = 0x10;
pub const TRANSACTIONS: u8 = 0x12;
pub const GET_BLOCK_HEADERS: u8 = 0x13;
pub const BLOCK_HEADERS: u8 = 0x14;
pub const NEW_POOLED_TX_HASHES: u8 = 0x18;
pub const GET_POOLED_TX: u8 = 0x19;
pub const POOLED_TX: u8 = 0x1a;
pub const GET_RECEIPTS: u8 = 0x1f;
pub const RECEIPTS: u8 = 0x20;
pub const BLOCK_RANGE_UPDATE: u8 = 0x21;

/// Geth-style cap on how many hashes a single GetPooledTransactions may request.
pub const MAX_POOLED_REQUEST: usize = 256;

pub const MAINNET_GENESIS: [u8; 32] =
    hex32("d4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3");

/// Status payload (eth/69): `[version, networkId, genesis, forkid, earliest, latest, latestHash]`.
/// TD was dropped post-merge; the block-range fields are advertised as empty (we serve nothing).
pub fn status_payload() -> Vec<u8> {
    let fork_id = rlp::encode_list(&[
        rlp::encode_bytes(&mainnet_fork_hash()),
        rlp::encode_uint(0),
    ]);
    rlp::encode_list(&[
        rlp::encode_uint(69),
        rlp::encode_uint(1),
        rlp::encode_bytes(&MAINNET_GENESIS),
        fork_id,
        rlp::encode_uint(0),
        rlp::encode_uint(0),
        rlp::encode_bytes(&MAINNET_GENESIS),
    ])
}

/// Reply to GetBlockHeaders with an empty header list, echoing the request id.
pub fn empty_block_headers(request: &[u8]) -> Option<Vec<u8>> {
    let (req, _) = rlp::decode(request)?;
    let items = req.as_list()?;
    let request_id = items.first()?.as_bytes()?;
    Some(rlp::encode_list(&[
        rlp::encode_bytes(request_id),
        rlp::encode_list(&[]),
    ]))
}

/// Extract the announced 32-byte hashes from a NewPooledTransactionHashes (eth/68) message.
/// Layout: `[types, [sizes...], [hashes...]]`.
pub fn pooled_hashes(payload: &[u8]) -> Vec<[u8; 32]> {
    let Some((msg, _)) = rlp::decode(payload) else { return Vec::new() };
    let Some(items) = msg.as_list() else { return Vec::new() };
    let Some(list) = items.get(2).and_then(Rlp::as_list) else { return Vec::new() };
    list.iter()
        .filter_map(|h| h.as_bytes()?.try_into().ok())
        .collect()
}

/// Build a GetPooledTransactions request body: `[request-id, [hash, ...]]`.
pub fn build_get_pooled(request_id: u64, hashes: &[[u8; 32]]) -> Vec<u8> {
    let encoded: Vec<Vec<u8>> = hashes.iter().map(|h| rlp::encode_bytes(h)).collect();
    rlp::encode_list(&[rlp::encode_uint(request_id), rlp::encode_list(&encoded)])
}

/// Parse a PooledTransactions reply: `[request-id, [tx, ...]]`. Returns the request id and the
/// raw tx RLP items (legacy tx = list, typed tx = `type || payload` byte string).
pub fn parse_pooled_transactions(payload: &[u8]) -> Option<(u64, Vec<Rlp>)> {
    let (msg, _) = rlp::decode(payload)?;
    let items = msg.as_list()?;
    let request_id = be_u64(items.first()?.as_bytes()?);
    let txs = items.get(1)?.as_list()?.to_vec();
    Some((request_id, txs))
}

/// Parse a Transactions broadcast: `[tx, ...]` (full txs, no request id).
pub fn parse_transactions(payload: &[u8]) -> Option<Vec<Rlp>> {
    let (msg, _) = rlp::decode(payload)?;
    Some(msg.as_list()?.to_vec())
}

pub struct StatusSummary {
    pub network_id: u64,
    pub head: u64,
    pub is_mainnet: bool,
}

/// Parse any peer's eth/69 Status: `[version, networkId, genesis, forkid, earliest, latest,
/// latestHash]`. Returns None only if the RLP is malformed. `is_mainnet` is true iff networkId
/// is 1 and the genesis hash matches Ethereum mainnet — non-mainnet peers are still registered
/// in the peer registry but cannot claim the chain-follower slot.
pub fn parse_status(payload: &[u8]) -> Option<StatusSummary> {
    let (msg, _) = rlp::decode(payload)?;
    let items = msg.as_list()?;
    let network_id = be_u64(items.get(1)?.as_bytes()?);
    let genesis = items.get(2)?.as_bytes()?;
    let head = be_u64(items.get(5)?.as_bytes()?);
    let is_mainnet = network_id == 1 && genesis == MAINNET_GENESIS.as_slice();
    Some(StatusSummary { network_id, head, is_mainnet })
}

/// Convenience wrapper: returns the chain head only for confirmed-mainnet peers.
pub fn parse_status_head(payload: &[u8]) -> Option<u64> {
    let s = parse_status(payload)?;
    s.is_mainnet.then_some(s.head)
}

/// Build a GetBlockHeaders request for a single header at `block_number`:
/// `[request-id, [origin, limit, skip, reverse]]`.
pub fn build_get_block_headers(request_id: u64, block_number: u64) -> Vec<u8> {
    let query = rlp::encode_list(&[
        rlp::encode_uint(block_number),
        rlp::encode_uint(1),
        rlp::encode_uint(0),
        rlp::encode_uint(0),
    ]);
    rlp::encode_list(&[rlp::encode_uint(request_id), query])
}

/// Parse a BlockHeaders reply: `[request-id, [header, ...]]`. An empty header list means the
/// peer does not have that block yet (we have caught up to its head).
pub fn parse_block_headers(payload: &[u8]) -> Option<(u64, Vec<Rlp>)> {
    let (msg, _) = rlp::decode(payload)?;
    let items = msg.as_list()?;
    let request_id = be_u64(items.first()?.as_bytes()?);
    Some((request_id, items.get(1)?.as_list()?.to_vec()))
}

/// A block header's number lives at field index 8.
pub fn header_number(header: &Rlp) -> Option<u64> {
    Some(be_u64(header.as_list()?.get(8)?.as_bytes()?))
}

/// Build a GetReceipts request for one block: `[request-id, [block-hash]]`.
pub fn build_get_receipts(request_id: u64, block_hash: &[u8; 32]) -> Vec<u8> {
    rlp::encode_list(&[
        rlp::encode_uint(request_id),
        rlp::encode_list(&[rlp::encode_bytes(block_hash)]),
    ])
}

fn be_u64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |acc, &b| (acc << 8) | b as u64)
}

/// EIP-2124 fork hash for mainnet: CRC32(genesis || each passed fork as u64 BE).
pub fn mainnet_fork_hash() -> [u8; 4] {
    const BLOCK_FORKS: &[u64] = &[
        1_150_000, 1_920_000, 2_463_000, 2_675_000, 4_370_000, 7_280_000, 9_069_000, 9_200_000,
        12_244_000, 12_965_000, 13_773_000, 15_050_000,
    ];
    const TIME_FORKS: &[u64] = &[
        1_681_338_455, // Shanghai
        1_710_338_135, // Cancun
        1_746_612_311, // Prague
        1_764_798_551, // Fusaka
        1_765_290_071, // Fusaka BPO1
        1_767_747_671, // Fusaka BPO2
    ];

    let mut buf = Vec::new();
    buf.extend_from_slice(&MAINNET_GENESIS);
    for fork in BLOCK_FORKS.iter().chain(TIME_FORKS) {
        buf.extend_from_slice(&fork.to_be_bytes());
    }
    crc32(&buf).to_be_bytes()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

const fn hex32(s: &str) -> [u8; 32] {
    let bytes = s.as_bytes();
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = nibble(bytes[i * 2]) << 4 | nibble(bytes[i * 2 + 1]);
        i += 1;
    }
    out
}

const fn nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_genesis_matches_known_forkhash() {
        // Frontier/genesis fork hash is the well-known 0xfc64ec04.
        assert_eq!(crc32(&MAINNET_GENESIS), 0xfc64_ec04);
    }

    #[test]
    fn current_fork_hash_is_bpo2() {
        // Latest activated mainnet fork (Fusaka BPO2) fork id per EIP-7607.
        assert_eq!(mainnet_fork_hash(), [0x07, 0xc9, 0x46, 0x2e]);
    }
}
