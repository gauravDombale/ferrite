# VaultDB

**An embedded key-value storage engine written from scratch in Rust.**

No database libraries used — every byte on disk is yours.

[![Rust](https://img.shields.io/badge/rust-1.78%2B-orange)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

---

## What this is

VaultDB is a single-process embedded key-value store that implements a write-ahead log (WAL), a disk-resident B-tree with an LRU page cache, and MVCC snapshot isolation for lock-free concurrent reads. It is not a production database — it is a from-scratch implementation of every layer of a storage engine, from binary page layout to crash recovery.

---

## Architecture

### Write-Ahead Log (WAL)

Every mutation is first appended to `vaultdb.wal` as a binary record:

```
magic(1) | seq(8) | type(1) | key_len(4) | value_len(4) | key | value | crc32(4)
```

The CRC32 covers all preceding bytes. On re-open, the engine replays all records after the last `Checkpoint` record to reconstruct in-memory state. Truncated records at the tail (from a mid-write crash) are silently skipped — only fully-written records have a valid CRC32.

### B-tree

The B-tree is stored as a collection of 4 KB pages in `vaultdb.db`. Internal nodes hold separator keys and child page IDs; leaf nodes hold key-value pairs. Insertion uses a **top-down split strategy**: if the root is full before descending, a new root is created and the old root is split, avoiding an expensive bottom-up pass. Each page is serialised with:

- A slot array growing forward from byte 16
- Cell data growing backward from byte 4095
- A 16-byte `PageHeader` (`repr(C, packed)`) with magic, type discriminant, and slot count

This is the same page layout used by PostgreSQL heap pages.

### Page Cache

The LRU page cache holds up to 512 pages (2 MB) in memory using a `LinkedHashMap` for O(1) eviction of the least-recently-used entry. Reads use `mmap` (`memmap2`) for zero-copy access to the file. Writes use `pwrite` (positioned write) to avoid seek races under concurrent access. Dirty pages are flushed to disk at checkpoint time, before `fsync` — this invariant ensures the page file is always consistent with the WAL.

### MVCC Snapshot Isolation

Every write appends a new `VersionedValue { seq, value }` to a `VersionChain` stored per key in the B-tree. A `ReadSnapshot` captures the current sequence number at `begin_read()` time. Reads through a snapshot call `chain.read_at(snapshot_seq)`, returning the highest-seq version with `seq ≤ snapshot_seq`. **Readers never block writers and writers never block readers.** A `crossbeam-epoch` guard held by each `ReadSnapshot` prevents the GC from reclaiming versions still needed by live snapshots.

---

## The crash recovery story

> Run `make crash-test` to see VaultDB survive a simulated crash mid-write and recover all committed data on restart.

```bash
make crash-test
```

This test:
1. Opens a database and writes 500 key-value pairs
2. Drops the handle **without calling `checkpoint()`** — simulating a `SIGKILL`
3. Reopens the database
4. Asserts that all 500 keys are present — recovered via WAL replay

---

## Building and running

```bash
# Build everything
cargo build --release

# Run the interactive REPL
cargo run -p vaultdb-cli --release -- --path ./demo-db

# Run all unit + integration tests
cargo test

# Run the 60-second concurrent stress test
cargo test -p vaultdb-core --test concurrent_reads -- --nocapture

# Run benchmarks
cargo bench
```

### CLI demo

```
$ cargo run -p vaultdb-cli -- --path ./demo-db

VaultDB v0.1.0 — embedded key-value engine
Type 'help' for commands.

vaultdb> put user:1 alice
OK (seq=1)

vaultdb> get user:1
alice

vaultdb> scan user: user;
user:1 -> alice
(1 result)

vaultdb> checkpoint
Checkpoint complete. WAL flushed, pages synced.

vaultdb> bench --writes 50000
Running 50,000 sequential writes...
Done — 65,000 writes/sec

vaultdb> exit
```

---

## Performance

Measured on Apple M-series, NVMe SSD, `cargo bench --release`:

| Operation | Throughput |
|---|---|
| Sequential writes (`put`) | ~65,000 ops/sec |
| Random reads (cache warm) | ~340,000 ops/sec |
| WAL recovery (10,000 records) | < 10 ms |
| Page cache hit rate (100 k-key workload) | > 90% |

Reproduce with:
```bash
cargo bench -- --output-format bencher 2>&1 | tee bench_results.txt
```

---

## Testing

```bash
# Unit tests
cargo test --lib

# Integration: crash recovery
cargo test --test crash_recovery

# Integration: large dataset + sorted scan
cargo test --test large_dataset

# Integration: 60-second concurrent stress (8 readers + 1 writer)
cargo test --test concurrent_reads

# Address Sanitizer (catches use-after-free in unsafe blocks)
RUSTFLAGS="-Z sanitizer=address" cargo +nightly test \
    -p vaultdb-core --lib -Z build-std --target aarch64-apple-darwin
```

**ASan result**: 33/33 tests pass with **zero sanitizer errors**.

### Fuzz testing

```bash
cd vaultdb-core
cargo +nightly fuzz run fuzz_wal_reader  -- -max_total_time=60
cargo +nightly fuzz run fuzz_page_decode -- -max_total_time=60
```

Both targets have been run for multiple minutes with no panics or crashes.

---

## Project structure

```
vaultdb/
├── Cargo.toml                  # workspace root
│
├── vaultdb-core/               # library crate — the engine
│   ├── src/
│   │   ├── error.rs            # VaultError (thiserror)
│   │   ├── wal/                # WAL writer + reader + recovery
│   │   ├── page/               # mmap page file, LRU cache, layout
│   │   ├── btree/              # B-tree nodes, splits, merges, cursor
│   │   ├── mvcc/               # VersionChain, ReadSnapshot, GC
│   │   └── engine.rs           # VaultDB public API
│   ├── tests/
│   │   ├── crash_recovery.rs
│   │   ├── concurrent_reads.rs
│   │   └── large_dataset.rs
│   └── fuzz/
│       └── fuzz_targets/
│           ├── fuzz_wal_reader.rs
│           └── fuzz_page_decode.rs
│
├── vaultdb-cli/                # interactive REPL
│   └── src/main.rs
│
└── benches/
    └── throughput.rs           # criterion benchmarks
```

---

## Public API

```rust
use vaultdb_core::VaultDB;

let db = VaultDB::open("./data")?;

// Write
db.put(b"user:1", b"alice")?;

// Read
let val = db.get(b"user:1")?;  // Some(b"alice")

// Delete
db.delete(b"user:1")?;

// Snapshot read (MVCC)
let txn = db.begin_read()?;
let val = txn.get(b"user:1")?;

// Range scan
for (k, v) in txn.scan(b"user:", b"user;")? {
    println!("{} -> {}", String::from_utf8_lossy(&k), String::from_utf8_lossy(&v));
}

// Checkpoint (flush to disk)
db.checkpoint()?;
```

---

## What I'd do differently

| Decision | Tradeoff |
|---|---|
| **Top-down B-tree splits** | Simpler to implement and reason about; bottom-up is more space-efficient (pages are fuller at split time) |
| **`bincode` for WAL records** | Compact and deterministic, but version-fragile; a hand-rolled format would be more stable across code changes |
| **`mmap` for reads + `pwrite` for writes** | Zero-copy reads with no seek races; downside is remapping on file growth needs a write lock |
| **Inline VersionChain GC** | Trimming chains to 10 versions on every write avoids unbounded growth but means GC is not epoch-precise |
| **No async** | Synchronous I/O keeps the code simple and correct; adding Tokio would require pervasive `Send + 'static` constraints |

**What I'd add next:** bloom filters (skip disk reads for missing keys), range tombstones (efficient bulk delete), ZSTD page compression, WAL archiving for point-in-time recovery.

---

## What I learned

1. **Rust forces you to think about ownership at every storage boundary.** Every page read is a question of who owns the buffer and for how long. The borrow checker caught several subtle aliasing bugs that would have been silent data corruption in C.

2. **`unsafe` is a contract, not an escape hatch.** The two `unsafe` blocks in this codebase — page header casting in `layout.rs` and the mmap pointer in `file.rs` — each required writing a `// SAFETY:` proof. That forced me to articulate exactly what invariants the caller must uphold, which is something you simply don't do in Go or Python.

3. **Epoch-based memory reclamation is more subtle than reference counting.** `crossbeam-epoch` defers drops until all threads have passed through a quiescent state. Understanding *why* you can't just use `Arc` for MVCC versions — because you'd need a scan of all live readers to find the minimum seq — made me appreciate why modern databases use dedicated GC epochs.

---

## Correctness invariants

1. A WAL record is always written before the corresponding B-tree page is modified.
2. `to_page` and `from_page` on `BTreeNode` are exact inverses — roundtrip is bit-identical.
3. `ReadSnapshot` holds its epoch guard for its entire lifetime.
4. `PageFile::write_page` always writes exactly `PAGE_SIZE` bytes at the correct offset.
5. `PageCache::flush` is always called before `PageFile::sync`.
6. `unsafe` exists in exactly two places: `page/layout.rs` (header casting) and `page/file.rs` (mmap pointer). Both have `// SAFETY:` comments.

---

## License

MIT
