use super::{WAL_MAGIC, RECORD_PUT, RECORD_DELETE, RECORD_CHECKPOINT};

/// A WAL record. The lifetime parameter allows zero-copy borrows from the WAL buffer.
#[derive(Debug)]
pub enum WalRecord<'a> {
    Put {
        seq: u64,
        key: &'a [u8],
        value: &'a [u8],
    },
    Delete {
        seq: u64,
        key: &'a [u8],
    },
    Checkpoint {
        seq: u64,
    },
}

impl<'a> WalRecord<'a> {
    /// Encode the record into `buf` using the binary layout:
    /// magic(1) | seq(8) | type(1) | key_len(4) | value_len(4) | key | value | crc32(4)
    /// CRC32 covers all bytes before the checksum field.
    pub fn encode(&self, buf: &mut Vec<u8>) {
        let start = buf.len();

        // magic
        buf.push(WAL_MAGIC);

        // seq and type
        match self {
            WalRecord::Put { seq, key, value } => {
                buf.extend_from_slice(&seq.to_le_bytes());
                buf.push(RECORD_PUT);
                buf.extend_from_slice(&(key.len() as u32).to_le_bytes());
                buf.extend_from_slice(&(value.len() as u32).to_le_bytes());
                buf.extend_from_slice(key);
                buf.extend_from_slice(value);
            }
            WalRecord::Delete { seq, key } => {
                buf.extend_from_slice(&seq.to_le_bytes());
                buf.push(RECORD_DELETE);
                buf.extend_from_slice(&(key.len() as u32).to_le_bytes());
                buf.extend_from_slice(&0u32.to_le_bytes()); // value_len = 0
                buf.extend_from_slice(key);
            }
            WalRecord::Checkpoint { seq } => {
                buf.extend_from_slice(&seq.to_le_bytes());
                buf.push(RECORD_CHECKPOINT);
                buf.extend_from_slice(&0u32.to_le_bytes()); // key_len = 0
                buf.extend_from_slice(&0u32.to_le_bytes()); // value_len = 0
            }
        }

        // CRC32 over all bytes added for this record
        let checksum = crc32fast::hash(&buf[start..]);
        buf.extend_from_slice(&checksum.to_le_bytes());
    }

    /// Return the sequence number of this record.
    pub fn seq(&self) -> u64 {
        match self {
            WalRecord::Put { seq, .. } => *seq,
            WalRecord::Delete { seq, .. } => *seq,
            WalRecord::Checkpoint { seq } => *seq,
        }
    }
}
