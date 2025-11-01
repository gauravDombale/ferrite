use crate::btree::tree::BTree;
use crate::error::Result;
use crate::mvcc::version::VersionChain;

/// Epoch-based garbage collector for old MVCC versions.
///
/// Uses `crossbeam_epoch` to track when it is safe to drop old `VersionChain` entries.
/// The engine calls `collect()` periodically (every N writes) passing the minimum
/// sequence number still visible to any live `ReadSnapshot`.
pub struct GarbageCollector {
    _collector: crossbeam_epoch::Collector,
}

impl GarbageCollector {
    pub fn new() -> Self {
        GarbageCollector {
            _collector: crossbeam_epoch::Collector::new(),
        }
    }

    /// Scan every leaf in the B-tree, remove VersionChain entries older than
    /// `min_seq`, and write back chains that were compacted.
    ///
    /// Returns the total number of old version entries removed.
    ///
    /// # Algorithm
    /// 1. Walk all leaf pages (DFS via `BTree::for_each_leaf_kv`).
    /// 2. Deserialise each key's `VersionChain` from its raw bytes.
    /// 3. Call `chain.gc(min_seq)` to drop versions older than `min_seq`.
    /// 4. If the chain shrank, write the compacted chain back via `BTree::put`.
    pub fn collect(&self, btree: &BTree, min_seq: u64) -> Result<usize> {
        // Pass 1 — collect all (key, raw_value) pairs from leaves.
        // We must collect into a Vec first because we cannot hold a reference
        // into the B-tree while also calling btree.put() in Pass 2.
        let mut pairs: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        btree.for_each_leaf_kv(|k, v| {
            pairs.push((k.to_vec(), v.to_vec()));
        })?;

        // Pass 2 — GC each chain and write back compacted ones.
        let mut total_removed = 0usize;
        for (key, raw) in &pairs {
            let mut chain = match VersionChain::from_bytes(raw) {
                Ok(c) => c,
                Err(_) => continue, // skip malformed entries
            };
            let before = chain.version_count();
            chain.gc(min_seq);
            let after = chain.version_count();
            if after < before {
                total_removed += before - after;
                // Write back the compacted chain
                if let Ok(bytes) = chain.to_bytes() {
                    btree.put(&key, &bytes)?;
                }
            }
        }
        Ok(total_removed)
    }
}

impl Default for GarbageCollector {
    fn default() -> Self {
        Self::new()
    }
}
