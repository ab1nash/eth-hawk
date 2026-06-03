//! Extract pool state-change events from an eth/69 Receipts message.
//!
//! Two event shapes carry a post-trade price, and both are enough to track a pool with no
//! per-pool bootstrap (the first event we see sets the state, every later one is a delta):
//!   * Uniswap-V2-style `Sync(uint112 reserve0, uint112 reserve1)` — the new reserves.
//!   * Uniswap-V3 `Swap(...,uint160 sqrtPriceX96, uint128 liquidity, int24 tick)` — the new
//!     sqrt-price. V3/forks don't emit Sync; the high-volume pools live here, so without this
//!     we are blind to the venues that actually trade.
//!
//! eth/69 simplified the receipt encoding (EIP-7642): the bloom filter is gone and the tx-type
//! is the first list element, so every receipt has the same shape regardless of type:
//!   receipt = [tx-type, post-state-or-status, cumulative-gas, [log, ...]]
//!   log     = [address(20), [topic(32), ...], data]

use crate::rlp::{self, Rlp};

/// `keccak256("Sync(uint112,uint112)")`.
pub const SYNC_TOPIC: [u8; 32] =
    hex32("1c411e9a96e071241c2f21f7726b17ae89e3cab4c78be50e062b03a9fffbbad1");

/// `keccak256("Swap(address,address,int256,int256,uint160,uint128,int24)")` — Uniswap V3 Swap.
pub const V3_SWAP_TOPIC: [u8; 32] =
    hex32("c42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67");

/// A pool state change carrying a post-trade price. V2 reports reserves; V3 reports the
/// sqrt-price (as `sqrtPriceX96`, a uint160 kept as `f64` — ~15 sig figs is ample for a price)
/// along with the active liquidity and tick — together they are the inputs to the V3 quote
/// function (size-aware pricing) used by downstream cycle/arb replay.
pub enum PoolUpdate {
    Sync { pool: [u8; 20], reserve0: u128, reserve1: u128 },
    V3Swap { pool: [u8; 20], sqrt_price_x96: f64, liquidity: u128, tick: i32 },
}

/// Parse a Receipts payload and collect every pool update across all returned blocks.
/// Layout: `[request-id, [[receipt, ...] (one list per block), ...]]`.
pub fn parse_pool_updates(payload: &[u8]) -> Vec<PoolUpdate> {
    let mut events = Vec::new();
    let Some((msg, _)) = rlp::decode(payload) else { return events };
    let Some(items) = msg.as_list() else { return events };
    let Some(blocks) = items.get(1).and_then(Rlp::as_list) else { return events };

    for block in blocks {
        let Some(receipts) = block.as_list() else { continue };
        for receipt in receipts {
            let Some(logs) = receipt.as_list().and_then(|f| f.get(3)).and_then(Rlp::as_list) else {
                continue;
            };
            events.extend(logs.iter().filter_map(parse_log));
        }
    }
    events
}

fn parse_log(log: &Rlp) -> Option<PoolUpdate> {
    let fields = log.as_list()?;
    let pool: [u8; 20] = fields.first()?.as_bytes()?.try_into().ok()?;
    let topic0 = fields.get(1)?.as_list()?.first()?.as_bytes()?;
    let data = fields.get(2)?.as_bytes()?;
    decode_event(pool, topic0, data)
}

/// Decode a single log's `topic0` + raw `data` into a pool update, if it is a `Sync` or a V3
/// `Swap`. Shared by the eth/69 receipt path (which feeds RLP-decoded bytes) and the multi-chain
/// WebSocket ingester (which feeds hex-decoded bytes from `eth_subscribe("logs")`), so both paths
/// agree on the event layout and topics.
pub(crate) fn decode_event(pool: [u8; 20], topic0: &[u8], data: &[u8]) -> Option<PoolUpdate> {
    if topic0 == SYNC_TOPIC.as_slice() {
        if data.len() < 64 {
            return None;
        }
        return Some(PoolUpdate::Sync {
            pool,
            reserve0: word_to_u128(&data[0..32]),
            reserve1: word_to_u128(&data[32..64]),
        });
    }
    if topic0 == V3_SWAP_TOPIC.as_slice() {
        // data = amount0(32) | amount1(32) | sqrtPriceX96(32) | liquidity(32) | tick(32)
        if data.len() < 160 {
            return None;
        }
        return Some(PoolUpdate::V3Swap {
            pool,
            sqrt_price_x96: word_to_f64(&data[64..96]),
            liquidity: word_to_u128(&data[96..128]),
            tick: word_to_i32(&data[128..160]),
        });
    }
    None
}

/// A 32-byte big-endian EVM word as `u128`. Reserves are `uint112`, so the high 16 bytes are
/// always zero and the low 16 hold the full value.
fn word_to_u128(word: &[u8]) -> u128 {
    word[16..32].iter().fold(0u128, |acc, &b| (acc << 8) | b as u128)
}

/// A big-endian EVM word as `f64`. Used for `sqrtPriceX96` (uint160), which overflows u128;
/// folding into an `f64` keeps ~15-16 significant figures — far more than a price needs.
fn word_to_f64(word: &[u8]) -> f64 {
    word.iter().fold(0f64, |acc, &b| acc * 256.0 + b as f64)
}

/// A 32-byte big-endian EVM word as `i32` (two's-complement). Used for V3 `tick`, declared as
/// `int24` — sign-extended to 32 bytes by Solidity, so we read the low 4 bytes as a signed int.
fn word_to_i32(word: &[u8]) -> i32 {
    let mut b = [0u8; 4];
    b.copy_from_slice(&word[28..32]);
    i32::from_be_bytes(b)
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

    fn word(value: u128) -> Vec<u8> {
        let mut w = [0u8; 32];
        w[16..32].copy_from_slice(&value.to_be_bytes());
        w.to_vec()
    }

    fn wrap(log: Vec<u8>) -> Vec<u8> {
        let receipt = rlp::encode_list(&[
            rlp::encode_uint(2),
            rlp::encode_bytes(&[1]),
            rlp::encode_uint(21000),
            rlp::encode_list(&[log]),
        ]);
        rlp::encode_list(&[
            rlp::encode_uint(7),
            rlp::encode_list(&[rlp::encode_list(&[receipt])]),
        ])
    }

    #[test]
    fn extracts_sync_reserves() {
        let mut data = word(1_000);
        data.extend(word(3_000_000));
        let log = rlp::encode_list(&[
            rlp::encode_bytes(&[0x11u8; 20]),
            rlp::encode_list(&[rlp::encode_bytes(&SYNC_TOPIC)]),
            rlp::encode_bytes(&data),
        ]);

        let events = parse_pool_updates(&wrap(log));
        assert_eq!(events.len(), 1);
        match &events[0] {
            PoolUpdate::Sync { pool, reserve0, reserve1 } => {
                assert_eq!(*pool, [0x11u8; 20]);
                assert_eq!(*reserve0, 1_000);
                assert_eq!(*reserve1, 3_000_000);
            }
            _ => panic!("expected Sync"),
        }
    }

    #[test]
    fn extracts_v3_sqrt_price() {
        // sqrtPriceX96 for price 1.0 (token1/token0 raw) is exactly 2^96.
        let two_pow_96 = 2f64.powi(96);
        let mut sqrt_word = [0u8; 32];
        // 2^96 = 0x01 followed by 12 zero bytes; place it right-aligned in the 32-byte word.
        sqrt_word[32 - 13] = 0x01;
        let mut data = word(0); // amount0
        data.extend(word(0)); // amount1
        data.extend_from_slice(&sqrt_word); // sqrtPriceX96
        data.extend(word(123)); // liquidity
        data.extend(word(0)); // tick
        let log = rlp::encode_list(&[
            rlp::encode_bytes(&[0x33u8; 20]),
            rlp::encode_list(&[rlp::encode_bytes(&V3_SWAP_TOPIC)]),
            rlp::encode_bytes(&data),
        ]);

        let events = parse_pool_updates(&wrap(log));
        assert_eq!(events.len(), 1);
        match &events[0] {
            PoolUpdate::V3Swap { pool, sqrt_price_x96, liquidity, tick } => {
                assert_eq!(*pool, [0x33u8; 20]);
                assert!((sqrt_price_x96 - two_pow_96).abs() / two_pow_96 < 1e-12);
                assert_eq!(*liquidity, 123);
                assert_eq!(*tick, 0);
            }
            _ => panic!("expected V3Swap"),
        }
    }

    fn word_signed(value: i32) -> Vec<u8> {
        // Solidity sign-extends int24 to the full 32-byte slot.
        let mut w = [0u8; 32];
        let extend = if value < 0 { 0xff } else { 0x00 };
        for byte in w.iter_mut().take(28) {
            *byte = extend;
        }
        w[28..32].copy_from_slice(&value.to_be_bytes());
        w.to_vec()
    }

    #[test]
    fn extracts_v3_negative_tick() {
        let two_pow_96 = 2f64.powi(96);
        let mut sqrt_word = [0u8; 32];
        sqrt_word[32 - 13] = 0x01; // sqrtPriceX96 = 2^96
        let mut data = word(0);
        data.extend(word(0));
        data.extend_from_slice(&sqrt_word);
        data.extend(word(1_000_000));
        data.extend(word_signed(-887272)); // min Uniswap V3 tick
        let log = rlp::encode_list(&[
            rlp::encode_bytes(&[0x44u8; 20]),
            rlp::encode_list(&[rlp::encode_bytes(&V3_SWAP_TOPIC)]),
            rlp::encode_bytes(&data),
        ]);

        let events = parse_pool_updates(&wrap(log));
        assert_eq!(events.len(), 1);
        match &events[0] {
            PoolUpdate::V3Swap { sqrt_price_x96, liquidity, tick, .. } => {
                assert!((sqrt_price_x96 - two_pow_96).abs() / two_pow_96 < 1e-12);
                assert_eq!(*liquidity, 1_000_000);
                assert_eq!(*tick, -887272);
            }
            _ => panic!("expected V3Swap"),
        }
    }

    #[test]
    fn ignores_unknown_logs() {
        let log = rlp::encode_list(&[
            rlp::encode_bytes(&[0x22u8; 20]),
            rlp::encode_list(&[rlp::encode_bytes(&[0xab; 32])]), // some other topic
            rlp::encode_bytes(&[0u8; 64]),
        ]);
        assert!(parse_pool_updates(&wrap(log)).is_empty());
    }
}
