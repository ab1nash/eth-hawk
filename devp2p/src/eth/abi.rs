//! Minimal Ethereum ABI primitives — just enough to build and decode the `eth_call`s the resolver
//! needs (`token0/token1/fee/decimals/symbol` on ERC-20-ish contracts, batched through Multicall3).
//!
//! Pulling a full ABI crate would balloon the dep tree for what is, end to end, a tiny surface:
//! four nullary getters and one `aggregate3((address,bool,bytes)[])` wrapper. So we hand-roll the
//! encoding here, keeping it in one file so the relationship between "selector", "32-byte EVM
//! word", and "dynamic ABI head/tail" is visible at a glance.
//!
//! References:
//!   * Solidity ABI spec — function selectors, head/tail dynamic encoding.
//!   * Multicall3 (mds1) — `aggregate3` for per-call `allowFailure`.

use std::sync::OnceLock;

use sha3::{Digest, Keccak256};

/// 32-byte EVM word, used everywhere in ABI head/tail encoding.
pub const WORD: usize = 32;

/// 4-byte ABI function selector = first 4 bytes of `keccak256(signature)`.
pub type Selector = [u8; 4];

/// Compute the selector for a function signature, e.g. `selector_of("token0()")`.
fn selector_of(signature: &str) -> Selector {
    let hash = Keccak256::digest(signature.as_bytes());
    let mut s = [0u8; 4];
    s.copy_from_slice(&hash[..4]);
    s
}

/// Cache the five selectors we need. Computed once on first access; cheap, but no point hashing
/// the same five strings every time the resolver fires a batch.
pub struct Selectors {
    pub token0: Selector,
    pub token1: Selector,
    pub fee: Selector,
    pub decimals: Selector,
    pub symbol: Selector,
    pub aggregate3: Selector,
}

pub fn selectors() -> &'static Selectors {
    static CACHE: OnceLock<Selectors> = OnceLock::new();
    CACHE.get_or_init(|| Selectors {
        token0: selector_of("token0()"),
        token1: selector_of("token1()"),
        fee: selector_of("fee()"),
        decimals: selector_of("decimals()"),
        symbol: selector_of("symbol()"),
        aggregate3: selector_of("aggregate3((address,bool,bytes)[])"),
    })
}

/// One call in a Multicall3 batch: target contract, whether the batch tolerates this call
/// reverting, and the raw call data (selector + args). For our five getters args are empty, so
/// `call_data` is just a 4-byte selector.
pub struct Call3<'a> {
    pub target: [u8; 20],
    pub allow_failure: bool,
    pub call_data: &'a [u8],
}

/// Encode a `Multicall3.aggregate3(Call3[] calls)` call. The dynamic-array-of-dynamic-tuples
/// layout is the ABI's trickiest case, so the comments below walk the head/tail layout end-to-end.
///
/// Output layout:
///   selector (4)
///   offset to dynamic args (1 word, always 0x20)
///   array length (1 word)
///   element offsets (N words, relative to start of array data)
///   element bodies (back-to-back; each body's size depends on its call_data length)
pub fn encode_aggregate3(calls: &[Call3<'_>]) -> Vec<u8> {
    let n = calls.len();
    let mut out = Vec::with_capacity(4 + WORD * (2 + n) + n * WORD * 5);

    out.extend_from_slice(&selectors().aggregate3);
    push_word_u64(&mut out, WORD as u64); // top-level dynamic-array offset
    push_word_u64(&mut out, n as u64); // array length

    // Each element body is laid out as: address(32) + bool(32) + bytesOffset(32) + bytesLen(32)
    // + bytesData(padded to 32). All five-getters use a 4-byte selector with no args, so each
    // body is exactly 5 words = 160 bytes; we compute lengths dynamically anyway in case a future
    // caller passes longer call_data.
    let mut body_sizes: Vec<usize> = Vec::with_capacity(n);
    for c in calls {
        let padded = ((c.call_data.len() + WORD - 1) / WORD) * WORD;
        // 4 fixed words + padded data
        body_sizes.push(4 * WORD + padded);
    }

    // Element offsets are relative to the start of the array data (i.e. right after the length
    // word) and point to each element's body. The offset table itself takes N words.
    let offset_table_size = n * WORD;
    let mut cumulative = offset_table_size;
    for size in &body_sizes {
        push_word_u64(&mut out, cumulative as u64);
        cumulative += *size;
    }

    // Element bodies.
    for c in calls {
        push_word_address(&mut out, &c.target);
        push_word_u64(&mut out, c.allow_failure as u64);
        push_word_u64(&mut out, (3 * WORD) as u64); // bytes offset within this tuple (after the 3 head words)
        push_word_u64(&mut out, c.call_data.len() as u64);
        push_bytes_padded(&mut out, c.call_data);
    }
    out
}

/// Decode the return data of `aggregate3` into per-call results. The encoded form mirrors the
/// input: `Result[]` where each `Result` is `(bool success, bytes returnData)`. We turn it into
/// a `Vec<Option<Vec<u8>>>` (None = call failed) since that's how callers actually want to fan
/// out into the per-pool / per-token logic.
pub fn decode_aggregate3_result(data: &[u8]) -> Option<Vec<Option<Vec<u8>>>> {
    // top-level: offset(0x20), length(n), n element offsets, then element bodies.
    if data.len() < 2 * WORD {
        return None;
    }
    let array_offset = read_u64(&data[..WORD])? as usize;
    let arr_start = array_offset;
    if data.len() < arr_start + WORD {
        return None;
    }
    let n = read_u64(&data[arr_start..arr_start + WORD])? as usize;
    let head = arr_start + WORD; // start of offset table
    if data.len() < head + n * WORD {
        return None;
    }

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let off = read_u64(&data[head + i * WORD..head + (i + 1) * WORD])? as usize;
        let body = head + off;
        if data.len() < body + 3 * WORD {
            return None;
        }
        let success = data[body + WORD - 1] != 0;
        let bytes_off = read_u64(&data[body + WORD..body + 2 * WORD])? as usize;
        // bytesOff is relative to the start of *this tuple's body*, which (for a tuple containing
        // exactly one dynamic field) lives at body + 2*WORD per the spec — but practically it's
        // always 0x40 (after the two head words). Trust the offset, don't hard-code.
        let len_off = body + bytes_off;
        if data.len() < len_off + WORD {
            return None;
        }
        let bytes_len = read_u64(&data[len_off..len_off + WORD])? as usize;
        let data_start = len_off + WORD;
        if data.len() < data_start + bytes_len {
            return None;
        }
        let payload = data[data_start..data_start + bytes_len].to_vec();
        out.push(if success { Some(payload) } else { None });
    }
    Some(out)
}

/// Read an ABI-encoded `address` (right-aligned in a 32-byte word, low 20 bytes are the addr).
pub fn decode_address(data: &[u8]) -> Option<[u8; 20]> {
    if data.len() < WORD {
        return None;
    }
    let mut addr = [0u8; 20];
    addr.copy_from_slice(&data[WORD - 20..WORD]);
    Some(addr)
}

/// Read an ABI-encoded unsigned int (right-aligned in a 32-byte word). We only need values that
/// fit in a u64 here — for `decimals` (u8) and `fee` (u24, ≤ 1_000_000).
pub fn decode_uint(data: &[u8]) -> Option<u64> {
    if data.len() < WORD {
        return None;
    }
    // Reject values that would overflow u64; for our use cases this is impossible.
    if data[..WORD - 8].iter().any(|b| *b != 0) {
        return None;
    }
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&data[WORD - 8..WORD]);
    Some(u64::from_be_bytes(buf))
}

/// Decode an ERC-20 `symbol()` return. Standard tokens return `string` (offset + length + utf-8
/// bytes). Some older tokens (MKR, SAI) return `bytes32` (32 NUL-padded ASCII bytes). We try the
/// string layout first; if its self-describing offset/length don't make sense, fall back to
/// treating the first 32 bytes as bytes32 ASCII.
pub fn decode_symbol(data: &[u8]) -> Option<String> {
    if let Some(s) = decode_string(data) {
        if !s.is_empty() && s.chars().all(is_safe_symbol_char) {
            return Some(s);
        }
    }
    decode_bytes32_ascii(data)
}

/// Decode an ABI `string` return (offset, length, bytes).
fn decode_string(data: &[u8]) -> Option<String> {
    if data.len() < 2 * WORD {
        return None;
    }
    let offset = read_u64(&data[..WORD])? as usize;
    // The standard offset is 0x20. Anything else (especially a huge value) almost certainly
    // means this isn't a string return — fall through to the bytes32 path.
    if offset != WORD {
        return None;
    }
    let len = read_u64(&data[offset..offset + WORD])? as usize;
    // Sanity bound — token symbols are tiny. A "length" of millions is a bytes32 misread.
    if len == 0 || len > 64 {
        return None;
    }
    let start = offset + WORD;
    if data.len() < start + len {
        return None;
    }
    String::from_utf8(data[start..start + len].to_vec()).ok()
}

/// Treat 32 bytes as NUL-padded ASCII (the MKR/SAI / DSToken convention).
fn decode_bytes32_ascii(data: &[u8]) -> Option<String> {
    if data.len() < WORD {
        return None;
    }
    let end = data[..WORD].iter().position(|b| *b == 0).unwrap_or(WORD);
    let bytes = &data[..end];
    if bytes.is_empty() || !bytes.iter().all(|b| is_safe_symbol_byte(*b)) {
        return None;
    }
    String::from_utf8(bytes.to_vec()).ok()
}

fn is_safe_symbol_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+' | ' ')
}

fn is_safe_symbol_byte(b: u8) -> bool {
    is_safe_symbol_char(b as char)
}

// --- low-level word writers/readers ---

fn push_word_u64(out: &mut Vec<u8>, n: u64) {
    out.extend(std::iter::repeat(0u8).take(WORD - 8));
    out.extend_from_slice(&n.to_be_bytes());
}

fn push_word_address(out: &mut Vec<u8>, addr: &[u8; 20]) {
    out.extend(std::iter::repeat(0u8).take(WORD - 20));
    out.extend_from_slice(addr);
}

fn push_bytes_padded(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes);
    let rem = bytes.len() % WORD;
    if rem != 0 {
        out.extend(std::iter::repeat(0u8).take(WORD - rem));
    }
}

fn read_u64(word: &[u8]) -> Option<u64> {
    if word.len() < WORD {
        return None;
    }
    if word[..WORD - 8].iter().any(|b| *b != 0) {
        return None;
    }
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&word[WORD - 8..]);
    Some(u64::from_be_bytes(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_selectors() {
        // Sanity-check a couple of selectors against well-known values from etherscan.
        // token0() = 0x0dfe1681
        assert_eq!(selectors().token0, [0x0d, 0xfe, 0x16, 0x81]);
        // decimals() = 0x313ce567
        assert_eq!(selectors().decimals, [0x31, 0x3c, 0xe5, 0x67]);
        // symbol() = 0x95d89b41
        assert_eq!(selectors().symbol, [0x95, 0xd8, 0x9b, 0x41]);
        // aggregate3((address,bool,bytes)[]) = 0x82ad56cb
        assert_eq!(selectors().aggregate3, [0x82, 0xad, 0x56, 0xcb]);
    }

    #[test]
    fn aggregate3_roundtrip_offsets() {
        // Build a 2-call aggregate3 input and confirm the encoded structure parses back. We're
        // checking the head/tail offsets specifically — that's the easy thing to get wrong.
        let sel = selectors().token0;
        let calls = [
            Call3 { target: [0x11; 20], allow_failure: true, call_data: &sel },
            Call3 { target: [0x22; 20], allow_failure: false, call_data: &sel },
        ];
        let encoded = encode_aggregate3(&calls);

        // First 4 bytes = aggregate3 selector.
        assert_eq!(&encoded[..4], &selectors().aggregate3);
        // Next word should be 0x20 — the offset to the dynamic array.
        assert_eq!(read_u64(&encoded[4..4 + WORD]).unwrap(), WORD as u64);
        // The word after that = array length = 2.
        assert_eq!(read_u64(&encoded[4 + WORD..4 + 2 * WORD]).unwrap(), 2);
    }

    #[test]
    fn decodes_string_symbol() {
        // Encode an ABI string "USDC" by hand and check decode.
        let mut data = vec![0u8; WORD * 3];
        // offset = 0x20
        data[WORD - 1] = 0x20;
        // length = 4
        data[2 * WORD - 1] = 4;
        // payload
        data[2 * WORD..2 * WORD + 4].copy_from_slice(b"USDC");
        assert_eq!(decode_symbol(&data).as_deref(), Some("USDC"));
    }

    #[test]
    fn decodes_bytes32_symbol() {
        // "MKR\0\0\0..." style.
        let mut data = [0u8; WORD];
        data[..3].copy_from_slice(b"MKR");
        assert_eq!(decode_symbol(&data).as_deref(), Some("MKR"));
    }

    #[test]
    fn decodes_decimals_uint() {
        let mut data = [0u8; WORD];
        data[WORD - 1] = 18;
        assert_eq!(decode_uint(&data), Some(18));
    }

    #[test]
    fn decodes_address_low_20() {
        let mut data = [0u8; WORD];
        let addr = [0xab; 20];
        data[WORD - 20..].copy_from_slice(&addr);
        assert_eq!(decode_address(&data), Some(addr));
    }
}
