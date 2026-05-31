//! A file-based record of known-good (confirmed mainnet) peers, stored as enode URLs — one per
//! line, the same `enode://<id>@<ip>:<port>` form geth uses. On startup we reseed the dial queue
//! and the discovery crawl from this file, so a restart fills mainnet slots in seconds instead of
//! waiting to rediscover them. It is also just a readable local record of who we've talked to.

use std::io::Write;
use std::net::Ipv4Addr;

/// A cached peer: node id, IPv4, and TCP (RLPx) port. We assume udp == tcp when reseeding.
pub type CachedPeer = ([u8; 64], Ipv4Addr, u16);

/// Cap how many peers we keep, so the file can't grow without bound.
pub const MAX_CACHED: usize = 1024;

/// Path of the cache file: `OBSERVER_PEER_CACHE` env override, else `peers_cache.txt` in the cwd.
pub fn default_path() -> String {
    std::env::var("OBSERVER_PEER_CACHE").unwrap_or_else(|_| "peers_cache.txt".to_string())
}

/// Load cached peers. A missing or unreadable file simply yields an empty list.
pub fn load(path: &str) -> Vec<CachedPeer> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    text.lines().filter_map(parse_enode).take(MAX_CACHED).collect()
}

/// Overwrite the cache file with the given peers (atomic-ish: write then rename is overkill here).
pub fn save(path: &str, peers: &[CachedPeer]) -> std::io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    for (id, ip, tcp) in peers.iter().take(MAX_CACHED) {
        writeln!(file, "{}", format_enode(id, ip, *tcp))?;
    }
    Ok(())
}

fn format_enode(id: &[u8; 64], ip: &Ipv4Addr, tcp: u16) -> String {
    let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
    format!("enode://{hex}@{ip}:{tcp}")
}

fn parse_enode(line: &str) -> Option<CachedPeer> {
    let line = line.trim();
    let body = line.strip_prefix("enode://")?;
    let (hex, endpoint) = body.split_once('@')?;
    if hex.len() != 128 {
        return None;
    }
    let mut id = [0u8; 64];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        id[i] = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
    }
    let (ip, port) = endpoint.rsplit_once(':')?;
    Some((id, ip.parse().ok()?, port.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enode_roundtrip() {
        let id = [0xabu8; 64];
        let ip: Ipv4Addr = "18.138.108.67".parse().unwrap();
        let line = format_enode(&id, &ip, 30303);
        let (pid, pip, ptcp) = parse_enode(&line).unwrap();
        assert_eq!(pid, id);
        assert_eq!(pip, ip);
        assert_eq!(ptcp, 30303);
    }

    #[test]
    fn rejects_malformed() {
        assert!(parse_enode("not-an-enode").is_none());
        assert!(parse_enode("enode://short@1.2.3.4:30303").is_none());
    }
}
