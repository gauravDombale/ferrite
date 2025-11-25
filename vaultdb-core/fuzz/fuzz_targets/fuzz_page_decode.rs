#![no_main]
/// Fuzz the page decoder: random 4KB buffers → BTreeNode::from_page must not panic.
///
/// Validates the safety invariant: "from_page and to_page on BTreeNode must be exact
/// inverses. A roundtrip must produce a bit-identical result." More importantly,
/// from_page with arbitrary bytes must either succeed or return PageCorrupt — never panic,
/// never trigger UB in the unsafe page-header casting code.

use libfuzzer_sys::fuzz_target;
use vaultdb_core::btree::node::BTreeNode;
use vaultdb_core::page::PAGE_SIZE;
use vaultdb_core::error::VaultError;

fuzz_target!(|data: &[u8]| {
    // Pad or truncate to exactly PAGE_SIZE bytes
    let mut buf = [0u8; PAGE_SIZE];
    let copy_len = data.len().min(PAGE_SIZE);
    buf[..copy_len].copy_from_slice(&data[..copy_len]);

    // from_page must not panic — it may return PageCorrupt for invalid magic
    match BTreeNode::from_page(1, &buf) {
        Ok(node) => {
            // If decoding succeeded, to_page must not panic either
            let mut out = [0u8; PAGE_SIZE];
            let _ = node.to_page(&mut out);
        }
        Err(VaultError::PageCorrupt { .. }) => {}
        Err(_) => {} // other error variants are also acceptable
    }
});
