//! Minimal RLP (Recursive Length Prefix) codec — only the subset devp2p needs.
//! Spec: https://ethereum.org/en/developers/docs/data-structures-and-encoding/rlp/

#[derive(Debug, Clone, PartialEq)]
pub enum Rlp {
    Bytes(Vec<u8>),
    List(Vec<Rlp>),
}

impl Rlp {
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Rlp::Bytes(b) => Some(b),
            Rlp::List(_) => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Rlp]> {
        match self {
            Rlp::List(items) => Some(items),
            Rlp::Bytes(_) => None,
        }
    }
}

/// Encode a byte string with its RLP length prefix.
pub fn encode_bytes(data: &[u8]) -> Vec<u8> {
    if data.len() == 1 && data[0] < 0x80 {
        return vec![data[0]];
    }
    let mut out = encode_length(data.len(), 0x80);
    out.extend_from_slice(data);
    out
}

/// Wrap already-encoded items into an RLP list.
pub fn encode_list(items: &[Vec<u8>]) -> Vec<u8> {
    let payload_len: usize = items.iter().map(Vec::len).sum();
    let mut out = encode_length(payload_len, 0xc0);
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

/// Re-encode a decoded `Rlp` value back into its canonical byte form.
pub fn encode_value(value: &Rlp) -> Vec<u8> {
    match value {
        Rlp::Bytes(bytes) => encode_bytes(bytes),
        Rlp::List(items) => {
            let encoded: Vec<Vec<u8>> = items.iter().map(encode_value).collect();
            encode_list(&encoded)
        }
    }
}

/// Encode an unsigned integer as a minimal big-endian byte string (no leading zeros).
pub fn encode_uint(value: u64) -> Vec<u8> {
    if value == 0 {
        return encode_bytes(&[]);
    }
    let bytes = value.to_be_bytes();
    let first = bytes.iter().position(|&b| b != 0).unwrap();
    encode_bytes(&bytes[first..])
}

fn encode_length(len: usize, offset: u8) -> Vec<u8> {
    if len <= 55 {
        vec![offset + len as u8]
    } else {
        let len_bytes = len.to_be_bytes();
        let first = len_bytes.iter().position(|&b| b != 0).unwrap();
        let len_be = &len_bytes[first..];
        let mut out = vec![offset + 55 + len_be.len() as u8];
        out.extend_from_slice(len_be);
        out
    }
}

/// Decode a single RLP item at the start of `data`, returning it and the bytes consumed.
pub fn decode(data: &[u8]) -> Option<(Rlp, usize)> {
    let prefix = *data.first()?;
    match prefix {
        0x00..=0x7f => Some((Rlp::Bytes(vec![prefix]), 1)),
        0x80..=0xb7 => {
            let len = (prefix - 0x80) as usize;
            let body = data.get(1..1 + len)?;
            Some((Rlp::Bytes(body.to_vec()), 1 + len))
        }
        0xb8..=0xbf => {
            let len_len = (prefix - 0xb7) as usize;
            let len = read_be(data.get(1..1 + len_len)?);
            let start = 1 + len_len;
            let body = data.get(start..start + len)?;
            Some((Rlp::Bytes(body.to_vec()), start + len))
        }
        0xc0..=0xf7 => {
            let len = (prefix - 0xc0) as usize;
            let body = data.get(1..1 + len)?;
            Some((Rlp::List(decode_items(body)?), 1 + len))
        }
        0xf8..=0xff => {
            let len_len = (prefix - 0xf7) as usize;
            let len = read_be(data.get(1..1 + len_len)?);
            let start = 1 + len_len;
            let body = data.get(start..start + len)?;
            Some((Rlp::List(decode_items(body)?), start + len))
        }
    }
}

fn decode_items(mut body: &[u8]) -> Option<Vec<Rlp>> {
    let mut items = Vec::new();
    while !body.is_empty() {
        let (item, consumed) = decode(body)?;
        items.push(item);
        body = &body[consumed..];
    }
    Some(items)
}

fn read_be(bytes: &[u8]) -> usize {
    bytes.iter().fold(0usize, |acc, &b| (acc << 8) | b as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_bytes() {
        let cases: &[&[u8]] = &[b"", b"a", b"dog", &[0x80], &[0u8; 100]];
        for case in cases {
            let encoded = encode_bytes(case);
            let (decoded, n) = decode(&encoded).unwrap();
            assert_eq!(n, encoded.len());
            assert_eq!(decoded.as_bytes().unwrap(), *case);
        }
    }

    #[test]
    fn roundtrip_list() {
        let items = vec![encode_bytes(b"cat"), encode_bytes(b"dog"), encode_uint(42)];
        let encoded = encode_list(&items);
        let (decoded, n) = decode(&encoded).unwrap();
        assert_eq!(n, encoded.len());
        let list = decoded.as_list().unwrap();
        assert_eq!(list[0].as_bytes().unwrap(), b"cat");
        assert_eq!(list[2].as_bytes().unwrap(), &[42]);
    }

    #[test]
    fn uint_minimal() {
        assert_eq!(encode_uint(0), vec![0x80]);
        assert_eq!(encode_uint(15), vec![0x0f]);
        assert_eq!(encode_uint(1024), vec![0x82, 0x04, 0x00]);
    }

    #[test]
    fn encode_value_roundtrips() {
        let nested = encode_list(&[
            encode_bytes(b"cat"),
            encode_list(&[encode_uint(1), encode_bytes(&[0u8; 40])]),
            encode_uint(1024),
        ]);
        let (decoded, _) = decode(&nested).unwrap();
        assert_eq!(encode_value(&decoded), nested);
    }
}
