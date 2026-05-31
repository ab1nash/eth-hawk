//! discv4 node discovery (UDP): a minimal harvester that bonds with seed nodes and collects
//! dialable peer candidates via FindNode/Neighbors. No Kademlia routing table yet.
//!
//! TODO(discv4-table): replace random-target harvesting with a proper 256-bucket Kademlia table
//! (distance = keccak256(id_a) XOR keccak256(id_b)) doing iterative alpha=3 lookups + refresh,
//! and pre-filter non-mainnet nodes via EIP-2124 fork-id (ENR) / EIP-1459 dnsdisc.

pub mod message;
pub mod packet;
pub mod service;

pub use service::{run, Candidate, Seed};
