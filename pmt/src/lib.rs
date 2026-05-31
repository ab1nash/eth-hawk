//! Authenticated key -> value map.
//!
//! Forced by the requirement (one fingerprint + provable entries):
//!   hash, a tree, parent-hash-binds-children (Merkle), prove/verify.
//! Everything else is a choice: trie layout, Patricia compression,
//! branching factor (256 here, 16 in Ethereum), SHA-256, byte encoding.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

pub type Hash = [u8; 32];

pub struct Trie {
    root: Node,
}

#[derive(Default)]
struct Node {
    prefix: Vec<u8>, // compressed run of key bytes on the edge into this node
    value: Option<Vec<u8>>,
    children: BTreeMap<u8, Node>, // sorted keys => reproducible hash
}

/// One proof layer: a node minus the child we descend into.
pub struct Step {
    prefix: Vec<u8>,
    value: Option<Vec<u8>>,
    siblings: Vec<(u8, Hash)>,
    descend: Option<u8>,
}

pub type Proof = Vec<Step>;

impl Trie {
    pub fn new() -> Self {
        Trie { root: Node::default() }
    }

    pub fn insert(&mut self, key: &[u8], value: &[u8]) {
        self.root.insert(key, value.to_vec());
    }

    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        self.root.get(key)
    }

    pub fn root_hash(&self) -> Hash {
        self.root.hash()
    }

    pub fn prove(&self, key: &[u8]) -> Option<Proof> {
        let mut steps = Vec::new();
        self.root.prove(key, &mut steps).then_some(steps)
    }
}

impl Node {
    fn leaf(prefix: Vec<u8>, value: Vec<u8>) -> Self {
        Node { prefix, value: Some(value), children: BTreeMap::new() }
    }

    fn insert(&mut self, key: &[u8], value: Vec<u8>) {
        if key.is_empty() {
            self.value = Some(value);
            return;
        }
        let first = key[0];
        if !self.children.contains_key(&first) {
            self.children.insert(first, Node::leaf(key.to_vec(), value));
            return;
        }
        let child = self.children.get_mut(&first).unwrap();
        let common = common_prefix_len(&child.prefix, key);
        if common != child.prefix.len() {
            child.split(common);
        }
        child.insert(&key[common..], value);
    }

    /// Break this edge at `at`, pushing the tail into a new child.
    fn split(&mut self, at: usize) {
        let tail = self.prefix.split_off(at);
        let moved = Node {
            prefix: tail,
            value: self.value.take(),
            children: std::mem::take(&mut self.children),
        };
        let branch_byte = moved.prefix[0];
        self.children.insert(branch_byte, moved);
    }

    fn get(&self, key: &[u8]) -> Option<&[u8]> {
        if key.is_empty() {
            return self.value.as_deref();
        }
        let child = self.children.get(&key[0])?;
        let common = common_prefix_len(&child.prefix, key);
        (common == child.prefix.len())
            .then(|| child.get(&key[common..]))
            .flatten()
    }

    fn hash(&self) -> Hash {
        node_hash(&self.prefix, self.value.as_deref(), &self.child_hashes())
    }

    fn child_hashes(&self) -> Vec<(u8, Hash)> {
        self.children.iter().map(|(b, c)| (*b, c.hash())).collect()
    }

    fn prove(&self, key: &[u8], steps: &mut Proof) -> bool {
        let mut kids = self.child_hashes();
        if key.is_empty() {
            if self.value.is_none() {
                return false;
            }
            steps.push(Step { prefix: self.prefix.clone(), value: self.value.clone(), siblings: kids, descend: None });
            return true;
        }
        let first = key[0];
        let Some(child) = self.children.get(&first) else { return false };
        let common = common_prefix_len(&child.prefix, key);
        if common != child.prefix.len() {
            return false;
        }
        kids.retain(|(b, _)| *b != first);
        steps.push(Step { prefix: self.prefix.clone(), value: self.value.clone(), siblings: kids, descend: Some(first) });
        child.prove(&key[common..], steps)
    }
}

/// Check a proof using only the root fingerprint.
pub fn verify(root: Hash, key: &[u8], value: &[u8], proof: &Proof) -> bool {
    let Some(leaf) = proof.last() else { return false };

    let spelled: Vec<u8> = proof.iter().flat_map(|s| s.prefix.iter().copied()).collect();
    if spelled != key {
        return false;
    }
    if leaf.descend.is_some() || leaf.value.as_deref() != Some(value) {
        return false;
    }

    let mut cur = node_hash(&leaf.prefix, leaf.value.as_deref(), &sorted(leaf.siblings.clone()));
    for step in proof.iter().rev().skip(1) {
        let Some(byte) = step.descend else { return false };
        let mut kids = step.siblings.clone();
        kids.push((byte, cur));
        cur = node_hash(&step.prefix, step.value.as_deref(), &sorted(kids));
    }
    cur == root
}

/// Single hashing rule shared by builder and verifier.
fn node_hash(prefix: &[u8], value: Option<&[u8]>, children: &[(u8, Hash)]) -> Hash {
    let mut h = Sha256::new();
    h.update((prefix.len() as u64).to_le_bytes());
    h.update(prefix);
    match value {
        Some(v) => {
            h.update([1]);
            h.update((v.len() as u64).to_le_bytes());
            h.update(v);
        }
        None => h.update([0]),
    }
    for (byte, child) in children {
        h.update([*byte]);
        h.update(child);
    }
    h.finalize().into()
}

fn sorted(mut kids: Vec<(u8, Hash)>) -> Vec<(u8, Hash)> {
    kids.sort_by_key(|(b, _)| *b);
    kids
}

fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Trie {
        let mut t = Trie::new();
        t.insert(b"cat", b"42");
        t.insert(b"car", b"99");
        t.insert(b"dog", b"7");
        t
    }

    #[test]
    fn insert_and_get() {
        let t = sample();
        assert_eq!(t.get(b"cat"), Some(&b"42"[..]));
        assert_eq!(t.get(b"car"), Some(&b"99"[..]));
        assert_eq!(t.get(b"dog"), Some(&b"7"[..]));
        assert_eq!(t.get(b"cow"), None);
        assert_eq!(t.get(b"ca"), None);
    }

    #[test]
    fn order_independent_root() {
        let mut b = Trie::new();
        b.insert(b"dog", b"7");
        b.insert(b"car", b"99");
        b.insert(b"cat", b"42");
        assert_eq!(sample().root_hash(), b.root_hash());
    }

    #[test]
    fn proof_verifies_against_root() {
        let t = sample();
        let root = t.root_hash();
        let proof = t.prove(b"cat").unwrap();
        assert!(verify(root, b"cat", b"42", &proof));
    }

    #[test]
    fn proof_rejects_wrong_value() {
        let t = sample();
        let root = t.root_hash();
        let proof = t.prove(b"cat").unwrap();
        assert!(!verify(root, b"cat", b"43", &proof));
        assert!(!verify(root, b"car", b"42", &proof));
    }

    #[test]
    fn no_proof_for_absent_key() {
        assert!(sample().prove(b"cow").is_none());
    }
}
