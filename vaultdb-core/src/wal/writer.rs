use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::Result;
use super::record::WalRecord;

/// Append-only WAL writer. Thread-safe via atomic seq counter and append semantics.
pub struct WalWriter {
    file: parking_lot::Mutex<File>,
    seq: AtomicU64,
}

impl WalWriter {
    /// Open or create a WAL file for appending. The sequence counter is initialised
    /// to 0; the caller is responsible for setting it to the recovered max seq after
    /// WAL replay.
    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;

        Ok(WalWriter {
            file: parking_lot::Mutex::new(file),
            seq: AtomicU64::new(0),
        })
    }

    /// Set the starting sequence number (called after WAL recovery).
    pub fn set_seq(&self, seq: u64) {
        self.seq.store(seq, Ordering::SeqCst);
    }

    /// Append a WAL record. Allocates a monotonically increasing sequence number,
    /// encodes the record, and writes it. Does NOT call fsync — use `sync()` for that.
    /// Returns the sequence number assigned to this record.
    pub fn append(&self, record: &WalRecord) -> Result<u64> {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;

        // Build a correctly-sequenced record
        let mut buf = Vec::with_capacity(64);
        let sequenced = match record {
            WalRecord::Put { key, value, .. } => WalRecord::Put { seq, key, value },
            WalRecord::Delete { key, .. } => WalRecord::Delete { seq, key },
            WalRecord::Checkpoint { .. } => WalRecord::Checkpoint { seq },
        };
        sequenced.encode(&mut buf);

        let mut file = self.file.lock();
        file.write_all(&buf)?;
        Ok(seq)
    }

    /// Append a Checkpoint record and return its sequence number.
    pub fn checkpoint(&self) -> Result<u64> {
        let dummy = WalRecord::Checkpoint { seq: 0 };
        self.append(&dummy)
    }

    /// fsync the WAL file to disk. Must be called after checkpoint to ensure durability.
    pub fn sync(&self) -> Result<()> {
        let file = self.file.lock();
        file.sync_all()?;
        Ok(())
    }

    /// Return the current sequence counter value.
    pub fn current_seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }
}
