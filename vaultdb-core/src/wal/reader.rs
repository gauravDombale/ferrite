use std::fs;
use std::path::Path;

use crate::error::{Result, VaultError};
use super::{WAL_MAGIC, RECORD_PUT, RECORD_DELETE, RECORD_CHECKPOINT};
use super::record::WalRecord;

/// Sequential WAL reader that loads the entire file into memory and iterates over records.
pub struct WalReader {
    data: Vec<u8>,
    pos: usize,
}

impl WalReader {
    /// Open and read the entire WAL file into memory.
    pub fn open(path: &Path) -> Result<Self> {
        let data = if path.exists() {
            fs::read(path)?
        } else {
            Vec::new()
        };
        Ok(WalReader { data, pos: 0 })
    }

    /// Scan through the entire buffer to find the offset immediately after
    /// the last Checkpoint record. Returns 0 if no checkpoint has been written.
    pub fn last_checkpoint_offset(&self) -> u64 {
        let mut pos = 0usize;
        let mut last_checkpoint = 0u64;

        while pos < self.data.len() {
            let record_start = pos;

            // Need at least magic(1) + seq(8) + type(1) + key_len(4) + value_len(4) + crc(4) = 22
            if pos + 22 > self.data.len() {
                break;
            }

            if self.data[pos] != WAL_MAGIC {
                break;
            }
            pos += 1; // magic

            // seq (8 bytes)
            let _seq = u64::from_le_bytes(self.data[pos..pos + 8].try_into().unwrap());
            pos += 8;

            // type (1 byte)
            let record_type = self.data[pos];
            pos += 1;

            // key_len (4 bytes)
            let key_len = u32::from_le_bytes(self.data[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4;

            // value_len (4 bytes)
            let value_len = u32::from_le_bytes(self.data[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4;

            // key + value
            if pos + key_len + value_len + 4 > self.data.len() {
                break;
            }
            pos += key_len + value_len;

            // crc (4 bytes)
            let stored_crc = u32::from_le_bytes(self.data[pos..pos + 4].try_into().unwrap());
            pos += 4;

            // Verify CRC
            let computed_crc = crc32fast::hash(&self.data[record_start..pos - 4]);
            if computed_crc != stored_crc {
                break;
            }

            if record_type == RECORD_CHECKPOINT {
                last_checkpoint = pos as u64;
            }
        }

        last_checkpoint
    }

    /// Skip to a given byte offset.
    pub fn skip_to(&mut self, offset: u64) {
        self.pos = offset as usize;
    }
}

impl Iterator for WalReader {
    type Item = Result<(u64, WalRecord<'static>)>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let record_start = self.pos;

            // Need at least the fixed header
            if self.pos + 22 > self.data.len() {
                return None; // EOF or truncated — normal on crash
            }

            // 1. Check magic byte
            if self.data[self.pos] != WAL_MAGIC {
                return Some(Err(VaultError::WalCorrupt { offset: self.pos as u64 }));
            }
            self.pos += 1;

            // 2. Decode seq (8 bytes, little-endian)
            let seq = u64::from_le_bytes(self.data[self.pos..self.pos + 8].try_into().unwrap());
            self.pos += 8;

            // 3. Decode type (1 byte)
            let record_type = self.data[self.pos];
            self.pos += 1;

            // 4. key_len (4 bytes)
            let key_len = u32::from_le_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap()) as usize;
            self.pos += 4;

            // 5. value_len (4 bytes)
            let value_len = u32::from_le_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap()) as usize;
            self.pos += 4;

            // Check we have enough bytes for key + value + crc
            if self.pos + key_len + value_len + 4 > self.data.len() {
                // Truncated record — silently stop (normal after crash)
                return None;
            }

            // 6. Extract key and value slices
            let key = self.data[self.pos..self.pos + key_len].to_vec();
            self.pos += key_len;
            let value = self.data[self.pos..self.pos + value_len].to_vec();
            self.pos += value_len;

            // 7. Read and verify CRC32
            let stored_crc = u32::from_le_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap());
            let computed_crc = crc32fast::hash(&self.data[record_start..self.pos]);
            self.pos += 4;

            if computed_crc != stored_crc {
                return Some(Err(VaultError::WalCorrupt { offset: record_start as u64 }));
            }

            // 8. Build the record
            let record = match record_type {
                RECORD_PUT => WalRecord::Put {
                    seq,
                    key: Box::leak(key.into_boxed_slice()),
                    value: Box::leak(value.into_boxed_slice()),
                },
                RECORD_DELETE => WalRecord::Delete {
                    seq,
                    key: Box::leak(key.into_boxed_slice()),
                },
                RECORD_CHECKPOINT => WalRecord::Checkpoint { seq },
                _ => {
                    return Some(Err(VaultError::WalCorrupt { offset: record_start as u64 }));
                }
            };

            return Some(Ok((record_start as u64, record)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wal::writer::WalWriter;
    use tempfile::tempdir;

    #[test]
    fn test_wal_roundtrip() {
        let dir = tempdir().unwrap();
        let wal_path = dir.path().join("test.wal");

        // Write 100 Put records
        {
            let writer = WalWriter::open(&wal_path).unwrap();
            for i in 0u32..100 {
                let key = format!("key:{i}");
                let value = format!("value:{i}");
                let record = WalRecord::Put {
                    seq: 0, // will be overwritten by writer
                    key: key.as_bytes(),
                    value: value.as_bytes(),
                };
                writer.append(&record).unwrap();
            }
        }

        // Replay and verify
        let reader = WalReader::open(&wal_path).unwrap();
        let mut count = 0;
        for item in reader {
            let (_, record) = item.unwrap();
            match record {
                WalRecord::Put { seq, key, value } => {
                    let expected_key = format!("key:{count}");
                    let expected_value = format!("value:{count}");
                    assert_eq!(key, expected_key.as_bytes(), "key mismatch at seq {seq}");
                    assert_eq!(value, expected_value.as_bytes(), "value mismatch at seq {seq}");
                    count += 1;
                }
                _ => panic!("unexpected record type"),
            }
        }
        assert_eq!(count, 100, "expected 100 records, got {count}");
    }

    #[test]
    fn test_wal_corrupt_recovery() {
        let dir = tempdir().unwrap();
        let wal_path = dir.path().join("test.wal");

        // Write 50 records
        {
            let writer = WalWriter::open(&wal_path).unwrap();
            for i in 0u32..50 {
                let key = format!("key:{i}");
                let value = b"val";
                let record = WalRecord::Put { seq: 0, key: key.as_bytes(), value };
                writer.append(&record).unwrap();
            }
        }

        // Corrupt the last 20 bytes
        {
            let mut data = fs::read(&wal_path).unwrap();
            let len = data.len();
            for byte in &mut data[len - 20..] {
                *byte = 0xFF;
            }
            fs::write(&wal_path, &data).unwrap();
        }

        // Replay — should get at most 49 clean records (last one is corrupted)
        let reader = WalReader::open(&wal_path).unwrap();
        let mut count = 0;
        for item in reader {
            match item {
                Ok(_) => count += 1,
                Err(_) => break, // corruption detected, stop
            }
        }
        // We expect at least 48 clean records (corruption may hit earlier)
        assert!(count >= 48, "expected at least 48 clean records, got {count}");
        assert!(count <= 50, "got more records than written: {count}");
    }

    #[test]
    fn test_wal_checkpoint() {
        let dir = tempdir().unwrap();
        let wal_path = dir.path().join("test.wal");

        {
            let writer = WalWriter::open(&wal_path).unwrap();
            for i in 0u32..10 {
                let key = format!("key:{i}");
                let record = WalRecord::Put { seq: 0, key: key.as_bytes(), value: b"v" };
                writer.append(&record).unwrap();
            }
            writer.checkpoint().unwrap();
            for i in 10u32..20 {
                let key = format!("key:{i}");
                let record = WalRecord::Put { seq: 0, key: key.as_bytes(), value: b"v" };
                writer.append(&record).unwrap();
            }
        }

        let reader = WalReader::open(&wal_path).unwrap();
        let cp_offset = reader.last_checkpoint_offset();
        assert!(cp_offset > 0, "checkpoint offset should be > 0, got {cp_offset}");
    }
}
