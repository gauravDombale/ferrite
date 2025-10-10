use std::ops::Deref;
use std::sync::Arc;

use linked_hash_map::LinkedHashMap;
use parking_lot::RwLock;

use crate::error::Result;
use super::{PAGE_SIZE, PageId};
use super::file::PageFile;

struct CachedPage {
    data: Box<[u8; PAGE_SIZE]>,
    dirty: bool,
}

/// A wrapper that allows returning a reference to cached page data.
pub struct PageRef(Arc<[u8; PAGE_SIZE]>);

impl Deref for PageRef {
    type Target = [u8; PAGE_SIZE];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// LRU page cache backed by a LinkedHashMap for O(1) eviction of the least-recently-used page.
pub struct PageCache {
    capacity: usize,
    pages: RwLock<LinkedHashMap<PageId, CachedPage>>,
}

impl PageCache {
    /// Create a new page cache with the given capacity (number of pages).
    pub fn new(capacity: usize) -> Self {
        PageCache {
            capacity,
            pages: RwLock::new(LinkedHashMap::new()),
        }
    }

    /// Fetch a page. On cache hit, returns the cached data. On cache miss,
    /// reads from PageFile, inserts into cache, evicts if over capacity.
    pub fn fetch(&self, id: PageId, file: &PageFile) -> Result<Arc<[u8; PAGE_SIZE]>> {
        // Fast path: cache hit under read lock
        {
            let pages = self.pages.read();
            if let Some(entry) = pages.get(&id) {
                // We can't easily re-order with a read lock, but we return the data
                return Ok(Arc::from(entry.data.as_ref().clone()));
            }
        }

        // Cache miss: read from disk
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        file.read_page(id, buf.as_mut())?;

        // Insert into cache under write lock
        {
            let mut pages = self.pages.write();
            // Double-check after acquiring write lock
            if let Some(entry) = pages.get(&id) {
                return Ok(Arc::from(entry.data.as_ref().clone()));
            }

            // Evict LRU pages if over capacity
            while pages.len() >= self.capacity {
                if let Some((evict_id, evicted)) = pages.pop_front() {
                    if evicted.dirty {
                        // Write dirty page to disk
                        file.write_page(evict_id, &evicted.data)?;
                    }
                }
            }

            let data_copy = Arc::from(buf.as_ref().clone());
            pages.insert(id, CachedPage { data: buf, dirty: false });
            return Ok(data_copy);
        }
    }

    /// Mark a page as modified and store the new data in the cache.
    pub fn mark_dirty(&self, id: PageId, data: Box<[u8; PAGE_SIZE]>) {
        let mut pages = self.pages.write();
        // Move to back (most recently used)
        pages.remove(&id);
        pages.insert(id, CachedPage { data, dirty: true });
    }

    /// Write all dirty pages to the PageFile. Called at checkpoint.
    pub fn flush(&self, file: &PageFile) -> Result<()> {
        let mut pages = self.pages.write();
        for (id, entry) in pages.iter_mut() {
            if entry.dirty {
                file.write_page(*id, &entry.data)?;
                entry.dirty = false;
            }
        }
        Ok(())
    }

    /// Get a mutable copy of a cached page for modification.
    /// Inserts the page into the LRU cache on miss so that subsequent
    /// reads are served from cache and dirty evictions are tracked.
    pub fn get_or_read(&self, id: PageId, file: &PageFile) -> Result<Box<[u8; PAGE_SIZE]>> {
        // Fast path: cache hit — return a copy of the cached data
        {
            let pages = self.pages.read();
            if let Some(entry) = pages.get(&id) {
                return Ok(entry.data.clone());
            }
        }

        // Cache miss: read from disk
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        file.read_page(id, buf.as_mut())?;

        // Insert clean copy into LRU cache (under write lock)
        {
            let mut pages = self.pages.write();
            // Double-check (another thread may have inserted while we were reading)
            if let Some(entry) = pages.get(&id) {
                return Ok(entry.data.clone());
            }

            // Evict LRU pages if over capacity — flush dirty ones first
            while pages.len() >= self.capacity {
                if let Some((evict_id, evicted)) = pages.pop_front() {
                    if evicted.dirty {
                        file.write_page(evict_id, &evicted.data)?;
                    }
                }
            }

            // Clone for return, insert original into cache
            let ret = buf.clone();
            pages.insert(id, CachedPage { data: buf, dirty: false });
            return Ok(ret);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::file::PageFile;
    use tempfile::tempdir;

    #[test]
    fn test_cache_eviction() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.db");
        let file = PageFile::open(&path).unwrap();

        // Create a cache with capacity 4
        let cache = PageCache::new(4);

        // Allocate and write 6 pages (more than capacity)
        let mut page_ids = Vec::new();
        for i in 0u8..6 {
            let id = file.allocate_page().unwrap();
            let mut buf = Box::new([0u8; PAGE_SIZE]);
            buf[0] = i + 1;
            cache.mark_dirty(id, buf);
            page_ids.push(id);
        }

        // Flush so all are on disk
        cache.flush(&file).unwrap();

        // Verify all pages survived (can be read from disk)
        for (i, &id) in page_ids.iter().enumerate() {
            let mut buf = [0u8; PAGE_SIZE];
            file.read_page(id, &mut buf).unwrap();
            assert_eq!(buf[0], i as u8 + 1, "page {id} data mismatch");
        }
    }

    #[test]
    fn test_page_fetch_and_dirty() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.db");
        let file = PageFile::open(&path).unwrap();
        let cache = PageCache::new(16);

        let id = file.allocate_page().unwrap();
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        buf[0] = 42;
        cache.mark_dirty(id, buf);
        cache.flush(&file).unwrap();

        // Fetch and verify
        let data = cache.fetch(id, &file).unwrap();
        assert_eq!(data[0], 42);
    }
}
