/// A single version of a value, associated with a write sequence number.
/// `value == None` represents a tombstone (key was deleted at this seq).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VersionedValue {
    pub seq: u64,
    pub value: Option<Vec<u8>>, // None = tombstone
}

/// A chain of versions for a single key, most recent first.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct VersionChain {
    /// Versions ordered from most recent (highest seq) to oldest (lowest seq).
    versions: Vec<VersionedValue>,
}

impl VersionChain {
    /// Return the latest version (highest seq), if any.
    pub fn latest(&self) -> Option<&VersionedValue> {
        self.versions.first()
    }

    /// Return the value visible to a snapshot at `snapshot_seq`.
    /// Returns the value of the highest-seq version with seq <= snapshot_seq.
    /// Returns None if no such version exists or the visible version is a tombstone.
    pub fn read_at(&self, snapshot_seq: u64) -> Option<&[u8]> {
        for v in &self.versions {
            if v.seq <= snapshot_seq {
                return v.value.as_deref();
            }
        }
        None
    }

    /// Push a new version at the front (most recent).
    pub fn push(&mut self, seq: u64, value: Option<Vec<u8>>) {
        // Insert at front to maintain most-recent-first order
        self.versions.insert(0, VersionedValue { seq, value });
    }

    /// Remove all versions with seq < min_visible_seq (called by GC).
    pub fn gc(&mut self, min_visible_seq: u64) {
        // Keep at least one version
        if self.versions.len() <= 1 {
            return;
        }
        // Find the first version that is visible at min_visible_seq
        // and keep everything from that version onward (retain most recent visible)
        let keep_from = self.versions.iter().position(|v| v.seq < min_visible_seq);
        if let Some(pos) = keep_from {
            // Keep versions[0..=pos] (the one at pos is the oldest visible), remove the rest
            if pos + 1 < self.versions.len() {
                self.versions.truncate(pos + 1);
            }
        }
    }

    /// Serialize the chain to bytes using bincode.
    pub fn to_bytes(&self) -> crate::error::Result<Vec<u8>> {
        bincode::serialize(self).map_err(|e| crate::error::VaultError::Serialize(e.to_string()))
    }

    /// Deserialize a chain from bytes.
    pub fn from_bytes(data: &[u8]) -> crate::error::Result<Self> {
        bincode::deserialize(data).map_err(|e| crate::error::VaultError::Serialize(e.to_string()))
    }

    pub fn is_empty(&self) -> bool {
        self.versions.is_empty()
    }

    /// Return the number of versions in the chain (used by GC to detect compaction).
    pub fn version_count(&self) -> usize {
        self.versions.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_chain_basic() {
        let mut chain = VersionChain::default();
        chain.push(1, Some(b"v1".to_vec()));
        chain.push(2, Some(b"v2".to_vec()));
        chain.push(3, None); // tombstone

        assert_eq!(chain.read_at(1), Some(b"v1".as_slice()));
        assert_eq!(chain.read_at(2), Some(b"v2".as_slice()));
        assert_eq!(chain.read_at(3), None); // tombstone at seq 3
        assert_eq!(chain.read_at(10), None); // latest is tombstone
    }

    #[test]
    fn test_gc() {
        let mut chain = VersionChain::default();
        for i in 1..=10u64 {
            chain.push(i, Some(format!("v{i}").into_bytes()));
        }
        chain.gc(5); // remove versions older than 5
        assert!(chain.versions.len() <= 7, "GC should have removed old versions");
    }

    #[test]
    fn test_roundtrip_serde() {
        let mut chain = VersionChain::default();
        chain.push(1, Some(b"hello".to_vec()));
        chain.push(2, None);
        let bytes = chain.to_bytes().unwrap();
        let recovered = VersionChain::from_bytes(&bytes).unwrap();
        assert_eq!(recovered.versions.len(), chain.versions.len());
        assert_eq!(recovered.versions[0].seq, 2);
    }
}
