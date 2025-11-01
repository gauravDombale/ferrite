/// A read-only snapshot of the database at a particular sequence number.
/// All reads through this snapshot see only versions with seq <= self.seq.
///
/// The epoch_guard keeps the crossbeam epoch open for the lifetime of this snapshot,
/// preventing GC from reclaiming versions that this snapshot might still read.
pub struct ReadSnapshot {
    pub seq: u64,
    // Holds the epoch guard open until this snapshot is dropped.
    // When dropped, the epoch advances and GC may collect old versions.
    _epoch_guard: crossbeam_epoch::Guard,
}

impl ReadSnapshot {
    pub fn new(seq: u64) -> Self {
        ReadSnapshot {
            seq,
            _epoch_guard: crossbeam_epoch::pin(),
        }
    }

    /// Returns true if a version with `version_seq` is visible to this snapshot.
    pub fn visible(&self, version_seq: u64) -> bool {
        version_seq <= self.seq
    }
}

// ReadSnapshot is Send (can be moved to another thread) but not Sync
// (two threads must not share the same snapshot reference due to epoch guard semantics).
unsafe impl Send for ReadSnapshot {}
