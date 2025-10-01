use thiserror::Error;

#[derive(Debug, Error)]
pub enum VaultError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Corrupted WAL record at offset {offset}: checksum mismatch")]
    WalCorrupt { offset: u64 },

    #[error("Corrupted page {page_id}: bad magic")]
    PageCorrupt { page_id: u32 },

    #[error("Key too large: {size} bytes (max {max})")]
    KeyTooLarge { size: usize, max: usize },

    #[error("Value too large: {size} bytes (max {max})")]
    ValueTooLarge { size: usize, max: usize },

    #[error("Database is read-only")]
    ReadOnly,

    #[error("Serialization error: {0}")]
    Serialize(String),
}

pub type Result<T> = std::result::Result<T, VaultError>;
