use pmt::{verify, Hash, Trie};

fn hex(h: Hash) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

fn main() {
    let mut trie = Trie::new();
    trie.insert(b"cat", b"42");
    trie.insert(b"car", b"99");
    trie.insert(b"dog", b"7");

    let root = trie.root_hash();
    println!("root: {}", hex(root));

    let proof = trie.prove(b"cat").expect("cat is present");
    println!("proof for `cat`: {} steps", proof.len());
    println!("verify(cat -> 42): {}", verify(root, b"cat", b"42", &proof));
    println!("verify(cat -> 43): {}", verify(root, b"cat", b"43", &proof));
}
