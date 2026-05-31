//! Tier 0 transaction decoding: pull the fields that come for free from the RLP bytes of a
//! signed transaction. Deliberately shallow — no ABI/calldata decoding, no signature recovery.
//! Just enough to tag and tally mempool flow.

use crate::crypto::hashing::keccak256;
use crate::rlp::{self, Rlp};

/// The cheap, no-state fields of a transaction.
pub struct TxSummary {
    /// 0 = legacy, otherwise the EIP-2718 type byte (1, 2, 3, 4).
    pub tx_type: u8,
    pub nonce: u64,
    /// Destination, or `None` for a contract-creation tx.
    pub to: Option<[u8; 20]>,
    /// Transferred ETH, in wei.
    pub value: u128,
    pub gas_limit: u64,
    /// `gasPrice` (legacy/2930) or `maxFeePerGas` (1559/4844/7702), in wei.
    pub max_fee: u128,
    /// Priority fee (tip): `gasPrice` for legacy/2930, `maxPriorityFeePerGas` otherwise, in wei.
    pub tip: u128,
    /// First four bytes of calldata (the function selector), if any.
    pub selector: Option<[u8; 4]>,
    pub input_len: usize,
}

/// Decode one tx item out of a PooledTransactions / Transactions list. The item is either an
/// RLP list (legacy) or a byte string `type || rlp(payload)` (typed, EIP-2718).
pub fn decode(item: &Rlp) -> Option<TxSummary> {
    match item {
        Rlp::List(fields) => decode_fields(0, fields),
        Rlp::Bytes(bytes) => {
            let tx_type = *bytes.first()?;
            let (decoded, _) = rlp::decode(&bytes[1..])?;
            let mut fields = decoded.as_list()?;
            // Blob (type 3) txs travel wrapped in the mempool: [tx_body, blobs, commitments, proofs].
            if tx_type == 0x03 {
                if let Some(Rlp::List(body)) = fields.first() {
                    fields = body;
                }
            }
            decode_fields(tx_type, fields)
        }
    }
}

fn decode_fields(tx_type: u8, fields: &[Rlp]) -> Option<TxSummary> {
    // Field offsets differ by type; map them to a common shape.
    // legacy:  [nonce, gasPrice, gas, to, value, data, ...]
    // type 1:  [chainId, nonce, gasPrice, gas, to, value, data, ...]
    // type 2+: [chainId, nonce, maxPriorityFee, maxFee, gas, to, value, data, ...]
    let (nonce_i, gas_i, to_i, value_i, data_i, max_fee, tip) = match tx_type {
        0 => {
            let price = field_u128(fields, 1);
            (0, 2, 3, 4, 5, price, price)
        }
        1 => {
            let price = field_u128(fields, 2);
            (1, 3, 4, 5, 6, price, price)
        }
        _ => (1, 4, 5, 6, 7, field_u128(fields, 3), field_u128(fields, 2)),
    };

    let (selector, input_len) = field_input(fields, data_i);
    Some(TxSummary {
        tx_type,
        nonce: field_u64(fields, nonce_i),
        to: field_to(fields, to_i),
        value: field_u128(fields, value_i),
        gas_limit: field_u64(fields, gas_i),
        max_fee,
        tip,
        selector,
        input_len,
    })
}

fn field_u64(fields: &[Rlp], i: usize) -> u64 {
    fields.get(i).and_then(Rlp::as_bytes).map_or(0, |b| {
        b.iter().fold(0u64, |acc, &x| (acc << 8) | x as u64)
    })
}

fn field_u128(fields: &[Rlp], i: usize) -> u128 {
    fields.get(i).and_then(Rlp::as_bytes).map_or(0, |b| {
        b.iter().fold(0u128, |acc, &x| (acc << 8) | x as u128)
    })
}

/// `to`: empty bytes means contract creation; otherwise a 20-byte address.
fn field_to(fields: &[Rlp], i: usize) -> Option<[u8; 20]> {
    let bytes = fields.get(i).and_then(Rlp::as_bytes)?;
    bytes.try_into().ok()
}

fn field_input(fields: &[Rlp], i: usize) -> (Option<[u8; 4]>, usize) {
    let Some(data) = fields.get(i).and_then(Rlp::as_bytes) else {
        return (None, 0);
    };
    let selector = data.get(..4).and_then(|s| s.try_into().ok());
    (selector, data.len())
}

/// A hash to deduplicate a tx across peers: `keccak256` of the typed bytes (`type || payload`)
/// or of the re-encoded legacy list. For blob (type 3) pooled txs this hashes the network
/// wrapper rather than the canonical tx, which is fine and consistent for dedup purposes.
pub fn tx_hash(item: &Rlp) -> [u8; 32] {
    match item {
        Rlp::Bytes(bytes) => keccak256(bytes),
        Rlp::List(_) => keccak256(&rlp::encode_value(item)),
    }
}

/// Short human name for a tx type.
pub fn type_name(tx_type: u8) -> &'static str {
    match tx_type {
        0 => "legacy",
        1 => "2930",
        2 => "1559",
        3 => "blob",
        4 => "7702",
        _ => "?",
    }
}

/// Format wei as a trimmed ETH string.
pub fn eth(wei: u128) -> String {
    format!("{:.4} ETH", wei as f64 / 1e18)
}

/// Format wei as gwei (for fees/tips).
pub fn gwei(wei: u128) -> String {
    format!("{:.2} gwei", wei as f64 / 1e9)
}
