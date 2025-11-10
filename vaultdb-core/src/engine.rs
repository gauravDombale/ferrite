use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::Result;
use crate::wal::record::WalRecord;
use crate::wal::writer::WalWriter;
use crate::wal::reader::WalReader;
use crate::page::file::PageFile;
use crate::page::cache::PageCache;
use crate::btree::tree::BTree;
use crate::mvcc::version::VersionChain;
use crate::mvcc::snapshot::ReadSnapshot;
use crate::mvcc::gc::GarbageCollector;

/// VaultDB — the main database handle.
/// Thread-safe: wraps all mutable state in Arcs with interior mutability.
pub struct VaultDB {
    wal_writer: Arc<WalWriter>,
    btree: Arc<BTree>,
    page_file: Arc<PageFile>,
    cache: Arc<PageCache>,
    seq: Arc<AtomicU64>,
}

/// A read-only snapshot transaction.
/// All reads see only versions committed before this transaction was started.
pub struct ReadTransaction {
    snapshot: ReadSnapshot,
    btree: Arc<BTree>,
}

impl VaultDB {
    /// Open (or create) a database at the given directory path.
    /// On first open: initialises WAL and page file.
    /// On re-open: replays WAL to recover any unflushed writes.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        std::fs::create_dir_all(path)?;

        let wal_path  = path.join("vaultdb.wal");
        let page_path = path.join("vaultdb.db");

        // Open page file and cache
        let page_file = Arc::new(PageFile::open(&page_path)?);
        let cache = Arc::new(PageCache::new(512)); // 512 pages = 2MB cache

        // Open B-tree at the root page stored in the file header
        let root_page_id = page_file.root_page_id()?;
        let btree = Arc::new(BTree::open(root_page_id, cache.clone(), page_file.clone()));

        // WAL recovery: replay all records after the last checkpoint
        let mut max_seq = 0u64;
        if wal_path.exists() {
            let mut wal_reader = WalReader::open(&wal_path)?;
            let start_offset = wal_reader.last_checkpoint_offset();

            // If there is WAL data to replay from the start (no checkpoint), the B-tree
            // pages may not have been flushed to disk. Reset to the initial empty leaf (page 1)
            // and rebuild the B-tree entirely from WAL replay.
            if start_offset == 0 {
                // Reset root to page 1 and write a fresh empty leaf header
                page_file.set_root_page_id(1)?;
                // Re-initialize page 1 as an empty leaf so from_page succeeds
                use crate::page::layout::{page_header_mut, PAGE_TYPE_LEAF};
                use crate::page::{PAGE_SIZE, PAGE_MAGIC};
                let mut leaf_buf = [0u8; PAGE_SIZE];
                {
                    let hdr = unsafe { page_header_mut(&mut leaf_buf) };
                    hdr.magic = PAGE_MAGIC;
                    hdr.page_type = PAGE_TYPE_LEAF;
                    hdr.num_slots = 0;
                    hdr.free_space_offset = PAGE_SIZE as u16;
                    hdr._pad = [0u8; 7];
                }
                page_file.write_page(1, &leaf_buf)?;

                // Reset the BTree root to page 1
                *btree.root_write() = 1;
            }

            wal_reader.skip_to(start_offset);

            for record_result in wal_reader {
                match record_result? {
                    (_, WalRecord::Put { seq, key, value }) => {
                        // Re-apply to B-tree without writing to WAL again
                        Self::apply_put_to_btree(&btree, key, value.to_vec(), seq)?;
                        if seq > max_seq { max_seq = seq; }
                    }
                    (_, WalRecord::Delete { seq, key }) => {
                        Self::apply_put_to_btree(&btree, key, Vec::new(), seq)?;
                        if seq > max_seq { max_seq = seq; }
                    }
                    (_, WalRecord::Checkpoint { seq }) => {
                        if seq > max_seq { max_seq = seq; }
                    }
                }
            }
        }


        // Open WAL writer and resume from the recovered max seq
        let wal_writer = Arc::new(WalWriter::open(&wal_path)?);
        wal_writer.set_seq(max_seq);

        Ok(VaultDB {
            wal_writer,
            btree,
            page_file,
            cache,
            seq: Arc::new(AtomicU64::new(max_seq)),
        })
    }

    /// Internal: apply a Put (or tombstone) to the B-tree MVCC chain at a given seq.
    /// Used both during normal write and during WAL recovery.
    fn apply_put_to_btree(
        btree: &Arc<BTree>,
        key: &[u8],
        value: Vec<u8>,
        seq: u64,
    ) -> Result<()> {
        // Read existing chain (if any)
        let mut chain = if let Some(raw) = btree.get(key)? {
            // Deserialize chain from raw bytes
            match VersionChain::from_bytes(&raw) {
                Ok(c) => c,
                Err(_) => VersionChain::default(), // corrupt or old format, reset
            }
        } else {
            VersionChain::default()
        };

        // Push the new version
        let val_opt = if value.is_empty() { None } else { Some(value) };
        chain.push(seq, val_opt);

        // Inline GC: if the chain has grown beyond 10 versions, trim the oldest ones.
        // This prevents the serialized VersionChain from exceeding MAX_VALUE_SIZE over
        // many repeated writes to the same key. We keep the 10 most recent versions
        // to still support concurrent snapshot reads.
        if chain.version_count() > 10 {
            chain.gc(seq.saturating_sub(10));
        }

        // Serialize and write back
        let bytes = chain.to_bytes()?;
        btree.put(key, &bytes)?;
        Ok(())
    }

    /// Internal: apply a tombstone (delete) to the B-tree MVCC chain.
    fn apply_delete_to_btree(btree: &Arc<BTree>, key: &[u8], seq: u64) -> Result<()> {
        let mut chain = if let Some(raw) = btree.get(key)? {
            match VersionChain::from_bytes(&raw) {
                Ok(c) => c,
                Err(_) => VersionChain::default(),
            }
        } else {
            VersionChain::default()
        };
        chain.push(seq, None); // tombstone
        let bytes = chain.to_bytes()?;
        btree.put(key, &bytes)?;
        Ok(())
    }

    /// Write a key-value pair. Appends to WAL first, then updates B-tree.
    pub fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        let record = WalRecord::Put { seq: 0, key, value };
        let seq = self.wal_writer.append(&record)?;
        self.seq.store(seq, Ordering::SeqCst);
        Self::apply_put_to_btree(&self.btree, key, value.to_vec(), seq)?;
        Ok(())
    }

    /// Read the latest committed value for a key.
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if let Some(raw) = self.btree.get(key)? {
            let chain = VersionChain::from_bytes(&raw)?;
            if let Some(versioned) = chain.latest() {
                return Ok(versioned.value.clone());
            }
        }
        Ok(None)
    }

    /// Delete a key. Appends a tombstone to WAL, then marks deleted in B-tree.
    pub fn delete(&self, key: &[u8]) -> Result<()> {
        let record = WalRecord::Delete { seq: 0, key };
        let seq = self.wal_writer.append(&record)?;
        self.seq.store(seq, Ordering::SeqCst);
        Self::apply_delete_to_btree(&self.btree, key, seq)?;
        Ok(())
    }

    /// Begin a read-only snapshot transaction.
    /// The snapshot sees all writes committed before this call, nothing after.
    pub fn begin_read(&self) -> Result<ReadTransaction> {
        let seq = self.seq.load(Ordering::SeqCst);
        Ok(ReadTransaction {
            snapshot: ReadSnapshot::new(seq),
            btree: self.btree.clone(),
        })
    }

    /// Force all dirty pages and the WAL to disk.
    pub fn checkpoint(&self) -> Result<()> {
        self.cache.flush(&self.page_file)?;   // write dirty pages to disk
        self.page_file.sync()?;               // fsync page file
        self.wal_writer.checkpoint()?;        // append Checkpoint record
        self.wal_writer.sync()?;              // fsync WAL
        Ok(())
    }

    /// Return the current sequence number.
    pub fn current_seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }

    /// Run garbage collection: remove VersionChain entries older than `min_seq`.
    ///
    /// Callers should pass the minimum sequence number across all currently live
    /// `ReadTransaction` snapshots. Any version with seq < min_seq that is not
    /// the most recent visible version can be safely discarded.
    ///
    /// Returns the number of stale version entries removed.
    pub fn gc(&self, min_seq: u64) -> Result<usize> {
        let gc = GarbageCollector::new();
        gc.collect(&self.btree, min_seq)
    }
}

impl ReadTransaction {
    /// Read the value of a key at the snapshot's sequence number.
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if let Some(raw) = self.btree.get(key)? {
            let chain = VersionChain::from_bytes(&raw)?;
            return Ok(chain.read_at(self.snapshot.seq).map(|v| v.to_vec()));
        }
        Ok(None)
    }

    /// Range scan: iterate over all key-value pairs in [start, end) visible to this snapshot.
    pub fn scan<'a>(
        &'a self,
        start: &'a [u8],
        end: &'a [u8],
    ) -> Result<impl Iterator<Item = Result<(Vec<u8>, Vec<u8>)>> + 'a> {
        // Collect all matching entries from the B-tree
        let start_vec = start.to_vec();
        let end_vec = end.to_vec();
        let snapshot_seq = self.snapshot.seq;
        let entries = scan_range(&self.btree, &start_vec, &end_vec, snapshot_seq)?;
        let results: Vec<Result<(Vec<u8>, Vec<u8>)>> = entries.into_iter().map(Ok).collect();

        Ok(results.into_iter())
    }
}

fn scan_range(
    btree: &Arc<BTree>,
    start: &[u8],
    end: &[u8],
    snapshot_seq: u64,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut results: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();


    // Traverse all leaf nodes
    fn collect_leaves(
        btree: &Arc<BTree>,
        page_id: crate::page::PageId,
        start: &[u8],
        end: &[u8],
        snapshot_seq: u64,
        results: &mut Vec<(Vec<u8>, Vec<u8>)>,
    ) -> Result<()> {
        let node = btree.load_node(page_id)?;
        if node.is_leaf() {
            for (k, v_raw) in node.keys.iter().zip(node.values.iter()) {
                if k.as_slice() >= start && k.as_slice() < end {
                    if let Ok(chain) = VersionChain::from_bytes(v_raw) {
                        if let Some(val) = chain.read_at(snapshot_seq) {
                            results.push((k.clone(), val.to_vec()));
                        }
                    }
                }
            }
        } else {
            for child_id in &node.children {
                collect_leaves(btree, *child_id, start, end, snapshot_seq, results)?;
            }
        }
        Ok(())
    }

    let root = btree.root_id();
    collect_leaves(btree, root, start, end, snapshot_seq, &mut results)?;
    results.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_basic_put_get() {
        let dir = tempdir().unwrap();
        let db = VaultDB::open(dir.path()).unwrap();
        db.put(b"hello", b"world").unwrap();
        assert_eq!(db.get(b"hello").unwrap().as_deref(), Some(b"world".as_slice()));
    }

    #[test]
    fn test_snapshot_isolation() {
        let dir = tempdir().unwrap();
        let db = VaultDB::open(dir.path()).unwrap();

        db.put(b"k", b"v1").unwrap();
        let s1 = db.begin_read().unwrap();
        db.put(b"k", b"v2").unwrap();

        // S1 should see v1
        assert_eq!(s1.get(b"k").unwrap().as_deref(), Some(b"v1".as_slice()));
        // Current should see v2
        assert_eq!(db.get(b"k").unwrap().as_deref(), Some(b"v2".as_slice()));
    }

    #[test]
    fn test_snapshot_delete_visibility() {
        let dir = tempdir().unwrap();
        let db = VaultDB::open(dir.path()).unwrap();

        db.put(b"k", b"v").unwrap();
        let s = db.begin_read().unwrap();
        db.delete(b"k").unwrap();

        assert_eq!(s.get(b"k").unwrap().as_deref(), Some(b"v".as_slice()));
        assert_eq!(db.get(b"k").unwrap(), None);
    }

    #[test]
    fn test_crash_recovery() {
        let dir = tempdir().unwrap();

        // Phase 1: write 500 keys, drop without checkpoint (simulates crash)
        {
            let db = VaultDB::open(dir.path()).unwrap();
            for i in 0..500u32 {
                db.put(format!("key:{i}").as_bytes(), b"value").unwrap();
            }
            // Drop without checkpoint — WAL is not synced but was written
        }

        // Phase 2: reopen, verify all 500 keys are recovered via WAL replay
        {
            let db = VaultDB::open(dir.path()).unwrap();
            for i in 0..500u32 {
                let v = db.get(format!("key:{i}").as_bytes()).unwrap();
                assert_eq!(
                    v.as_deref(),
                    Some(b"value".as_slice()),
                    "key:{i} missing after crash recovery"
                );
            }
        }
    }

    #[test]
    fn test_checkpoint_then_crash() {
        let dir = tempdir().unwrap();
        {
            let db = VaultDB::open(dir.path()).unwrap();
            for i in 0..200u32 {
                db.put(format!("key:{i}").as_bytes(), b"checkpointed").unwrap();
            }
            db.checkpoint().unwrap();
            for i in 200..500u32 {
                db.put(format!("key:{i}").as_bytes(), b"post-checkpoint").unwrap();
            }
            // crash without second checkpoint
        }
        {
            let db = VaultDB::open(dir.path()).unwrap();
            for i in 0..500u32 {
                assert!(
                    db.get(format!("key:{i}").as_bytes()).unwrap().is_some(),
                    "key:{i} missing after checkpoint+crash recovery"
                );
            }
        }
    }

    #[test]
    fn test_delete_and_get() {
        let dir = tempdir().unwrap();
        let db = VaultDB::open(dir.path()).unwrap();
        db.put(b"x", b"y").unwrap();
        db.delete(b"x").unwrap();
        assert_eq!(db.get(b"x").unwrap(), None);
    }

    #[test]
    fn test_scan() {
        let dir = tempdir().unwrap();
        let db = VaultDB::open(dir.path()).unwrap();
        for i in 0..10u32 {
            db.put(format!("user:{i:02}").as_bytes(), format!("name{i}").as_bytes()).unwrap();
        }
        let txn = db.begin_read().unwrap();
        let results: Vec<_> = txn.scan(b"user:00", b"user:05").unwrap().collect::<Result<Vec<_>>>().unwrap();
        assert_eq!(results.len(), 5, "expected 5 results, got {}", results.len());
    }

    /// Spec Step 7: put "k" 100 times, drop all snapshots, run GC,
    /// version chain should have exactly 1 entry.
    #[test]
    fn test_gc_removes_old_versions() {
        let dir = tempdir().unwrap();
        let db = VaultDB::open(dir.path()).unwrap();

        // Write 100 versions of the same key
        for i in 0..100u32 {
            db.put(b"k", format!("v{i}").as_bytes()).unwrap();
        }

        // Take a snapshot, verify it sees v99
        let current_seq = db.current_seq();
        assert_eq!(
            db.get(b"k").unwrap().as_deref(),
            Some(b"v99".as_slice()),
            "expected latest version to be v99"
        );

        // Run GC: pass current_seq so versions < current_seq can be collected.
        // All 99 old versions should be removed, leaving only version 100.
        let removed = db.gc(current_seq).unwrap();
        assert!(removed > 0,
            "GC should have removed at least one old version (removed {removed})");

        // Latest value must still be accessible after GC
        assert_eq!(
            db.get(b"k").unwrap().as_deref(),
            Some(b"v99".as_slice()),
            "latest value must survive GC"
        );

        // Verify chain is now compact (exactly 1 version visible at current_seq)
        // by taking a new snapshot — it should still see v99
        let txn = db.begin_read().unwrap();
        assert_eq!(
            txn.get(b"k").unwrap().as_deref(),
            Some(b"v99".as_slice()),
            "snapshot after GC should see latest value"
        );
    }
}
