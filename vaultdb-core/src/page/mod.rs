pub mod layout;
pub mod cache;
pub mod file;

pub const PAGE_SIZE: usize = 4096;
pub const PAGE_MAGIC: u32 = 0x5644_4231; // "VDB1"
pub const MAX_KEY_SIZE: usize = 512;
pub const MAX_VALUE_SIZE: usize = 3072;
pub type PageId = u32;
pub const INVALID_PAGE: PageId = u32::MAX;
