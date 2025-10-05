pub mod record;
pub mod writer;
pub mod reader;

pub const WAL_MAGIC: u8 = 0xDB;
pub const RECORD_PUT: u8 = 0;
pub const RECORD_DELETE: u8 = 1;
pub const RECORD_CHECKPOINT: u8 = 2;
