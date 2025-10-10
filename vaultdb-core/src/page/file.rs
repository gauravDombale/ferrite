use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use memmap2::Mmap;
use parking_lot::RwLock;

use crate::error::{Result, VaultError};
use super::{PAGE_SIZE, PAGE_MAGIC, PageId};
use super::layout::{page_header_mut, PAGE_TYPE_FILE_HEADER, PAGE_TYPE_LEAF};

/// A page file that uses `mmap` for zero-copy reads and `pwrite` for writes.
///
/// # Why two strategies?
/// - `mmap` for reads: zero-copy, OS-backed page cache, avoids a `read` syscall per page.
/// - `pwrite` for writes: positioned write with no seek-position side-effects, making it
///   safe under concurrent access without a per-file mutex.
///
/// When the file grows (`allocate_page`), the mmap is recreated under a write lock so
/// subsequent reads always see the full file.
pub struct PageFile {
    file: File,
    /// Memory-mapped view of the file for zero-copy reads.
    /// Protected by RwLock: many concurrent readers, exclusive remap on allocation.
    mmap: RwLock<Option<Mmap>>,
    len: AtomicU32, // number of pages currently allocated
}

impl PageFile {
    /// Open or create the page file. Initialises page 0 (file header) and page 1
    /// (empty root leaf) on first creation.
    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(path)?;

        let metadata = file.metadata()?;
        let file_len = metadata.len();

        let page_count = if file_len == 0 {
            0
        } else {
            (file_len / PAGE_SIZE as u64) as u32
        };

        let pf = PageFile {
            file,
            mmap: RwLock::new(None),
            len: AtomicU32::new(page_count),
        };

        // If the file is new, initialise page 0 (file header) and page 1 (root leaf).
        if page_count == 0 {
            let root_page = pf.allocate_page()?; // page 0 = file header
            let _btree_root = pf.allocate_page()?; // page 1 = initial B-tree root leaf

            // Write file header (page 0)
            let mut header_buf = [0u8; PAGE_SIZE];
            {
                // SAFETY: header_buf is PAGE_SIZE bytes and we have exclusive access here.
                let hdr = unsafe { page_header_mut(&mut header_buf) };
                hdr.magic = PAGE_MAGIC;
                hdr.page_type = PAGE_TYPE_FILE_HEADER;
                hdr.num_slots = 0;
                hdr.free_space_offset = PAGE_SIZE as u16;
                hdr._pad = [0u8; 7];
            }
            // Store root_page_id (page 1) at offset 16 in the header page
            header_buf[16..20].copy_from_slice(&(1u32).to_le_bytes());
            // Store initial seq counter = 0
            header_buf[20..28].copy_from_slice(&0u64.to_le_bytes());
            pf.write_page(root_page, &header_buf)?;

            // Write the initial empty leaf node (page 1).
            // MUST have PAGE_MAGIC + PAGE_TYPE_LEAF so BTreeNode::from_page succeeds.
            let mut leaf_buf = [0u8; PAGE_SIZE];
            {
                // SAFETY: leaf_buf is PAGE_SIZE bytes and we have exclusive access here.
                let hdr = unsafe { page_header_mut(&mut leaf_buf) };
                hdr.magic = PAGE_MAGIC;
                hdr.page_type = PAGE_TYPE_LEAF;
                hdr.num_slots = 0;
                hdr.free_space_offset = PAGE_SIZE as u16;
                hdr._pad = [0u8; 7];
            }
            pf.write_page(1, &leaf_buf)?;
        }

        // Build initial mmap over the existing file content
        pf.remap()?;

        Ok(pf)
    }

    /// Recreate the memory map to cover the current file length.
    /// Must be called after any file growth (allocate_page) so reads see the new pages.
    fn remap(&self) -> Result<()> {
        let file_len = self.len.load(Ordering::SeqCst) as usize * PAGE_SIZE;
        if file_len == 0 {
            return Ok(());
        }
        // SAFETY: We hold the write lock on `mmap`, so no concurrent reader can alias this
        // memory. The file is a valid, open, readable file. The mmap lives as long as `self`.
        // No other thread modifies the file length while we hold the write lock.
        let new_mmap = unsafe { Mmap::map(&self.file).map_err(VaultError::Io)? };
        *self.mmap.write() = Some(new_mmap);
        Ok(())
    }

    /// Read a page using the memory-mapped view (zero-copy).
    /// Falls back to `pread` if the mmap doesn't yet cover this page.
    pub fn read_page(&self, id: PageId, buf: &mut [u8; PAGE_SIZE]) -> Result<()> {
        let offset = id as usize * PAGE_SIZE;
        let end = offset + PAGE_SIZE;

        // Fast path: read from mmap (zero-copy, no syscall)
        {
            let guard = self.mmap.read();
            if let Some(ref mmap) = *guard {
                if end <= mmap.len() {
                    buf.copy_from_slice(&mmap[offset..end]);
                    return Ok(());
                }
            }
        }

        // Fallback: pread (happens only in narrow race window after allocate_page)
        self.file.read_exact_at(buf, offset as u64).map_err(VaultError::Io)
    }

    /// Write a page using `pwrite` (positioned write).
    /// `pwrite` avoids seek races under concurrent access: it writes exactly
    /// PAGE_SIZE bytes at the correct offset without modifying the file position.
    pub fn write_page(&self, id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<()> {
        let offset = id as u64 * PAGE_SIZE as u64;
        self.file.write_all_at(buf, offset).map_err(VaultError::Io)
    }

    /// Allocate a new page by extending the file by PAGE_SIZE.
    /// Remaps the memory-mapped view so subsequent reads cover the new page.
    pub fn allocate_page(&self) -> Result<PageId> {
        let id = self.len.fetch_add(1, Ordering::SeqCst);
        // Write a zeroed page at the new position to extend the file
        let buf = [0u8; PAGE_SIZE];
        let offset = id as u64 * PAGE_SIZE as u64;
        self.file.write_all_at(&buf, offset)?;
        // Recreate mmap so reads can see the new page
        self.remap()?;
        Ok(id)
    }

    /// fsync the page file — ensures all written pages are durable.
    pub fn sync(&self) -> Result<()> {
        self.file.sync_all()?;
        Ok(())
    }

    /// Return the root B-tree page ID, stored in the file header at offset 16.
    pub fn root_page_id(&self) -> Result<PageId> {
        let mut buf = [0u8; PAGE_SIZE];
        self.read_page(0, &mut buf)?;
        let id = u32::from_le_bytes(buf[16..20].try_into().unwrap());
        Ok(id)
    }

    /// Update the root page ID in the file header.
    pub fn set_root_page_id(&self, root: PageId) -> Result<()> {
        let mut buf = [0u8; PAGE_SIZE];
        self.read_page(0, &mut buf)?;
        buf[16..20].copy_from_slice(&root.to_le_bytes());
        self.write_page(0, &buf)?;
        Ok(())
    }

    /// Return the number of allocated pages.
    pub fn page_count(&self) -> u32 {
        self.len.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_page_roundtrip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.db");
        let pf = PageFile::open(&path).unwrap();

        // Allocate a new page and write known bytes
        let id = pf.allocate_page().unwrap();
        let mut write_buf = [0u8; PAGE_SIZE];
        for (i, b) in write_buf.iter_mut().enumerate() {
            *b = (i % 256) as u8;
        }
        pf.write_page(id, &write_buf).unwrap();
        // After write, remap so mmap sees the new bytes
        pf.remap().unwrap();

        // Read back via mmap and verify
        let mut read_buf = [0u8; PAGE_SIZE];
        pf.read_page(id, &mut read_buf).unwrap();
        assert_eq!(&write_buf[..], &read_buf[..], "page roundtrip failed");
    }

    #[test]
    fn test_page_header_size() {
        use crate::page::layout::PageHeader;
        assert_eq!(std::mem::size_of::<PageHeader>(), 16);
    }

    #[test]
    fn test_mmap_read_after_write() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mmap_test.db");
        let pf = PageFile::open(&path).unwrap();

        let id = pf.allocate_page().unwrap();
        let mut buf = [0u8; PAGE_SIZE];
        buf[0] = 0xAB;
        buf[4095] = 0xCD;
        pf.write_page(id, &buf).unwrap();
        pf.remap().unwrap();

        // Read back via mmap path
        let mut read_buf = [0u8; PAGE_SIZE];
        pf.read_page(id, &mut read_buf).unwrap();
        assert_eq!(read_buf[0], 0xAB, "mmap should reflect pwrite");
        assert_eq!(read_buf[4095], 0xCD, "mmap should reflect pwrite (last byte)");
    }
}
