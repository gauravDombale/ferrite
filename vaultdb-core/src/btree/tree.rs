use std::sync::Arc;

use parking_lot::RwLock;

use crate::error::{Result, VaultError};
use crate::page::{PAGE_SIZE, MAX_KEY_SIZE, MAX_VALUE_SIZE, PageId};
use crate::page::cache::PageCache;
use crate::page::file::PageFile;
use super::node::{BTreeNode, NodeType};

/// A B+ tree stored across multiple page-file pages.
/// Concurrency: RwLock on root, per-operation page loads.
pub struct BTree {
    root: RwLock<PageId>,
    cache: Arc<PageCache>,
    file: Arc<PageFile>,
}

impl BTree {
    /// Open a BTree with an existing root page.
    pub fn open(root_page_id: PageId, cache: Arc<PageCache>, file: Arc<PageFile>) -> Self {
        BTree {
            root: RwLock::new(root_page_id),
            cache,
            file,
        }
    }

    /// Get the current root page ID.
    pub fn root_id(&self) -> PageId {
        *self.root.read()
    }

    /// Get mutable access to the root page ID (used during crash recovery to reset the root).
    pub fn root_write(&self) -> parking_lot::RwLockWriteGuard<'_, PageId> {
        self.root.write()
    }

    /// Load a BTreeNode from a page.
    pub fn load_node(&self, page_id: PageId) -> Result<BTreeNode> {
        let buf = self.cache.get_or_read(page_id, &self.file)?;
        BTreeNode::from_page(page_id, &buf)
    }

    /// Write a BTreeNode to a page (marks dirty in cache).
    fn write_node(&self, node: &BTreeNode) -> Result<()> {
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        node.to_page(buf.as_mut())?;
        self.cache.mark_dirty(node.page_id, buf);
        Ok(())
    }

    /// Allocate a new page and create an empty BTreeNode of the given type.
    /// Immediately writes the initial (empty) node header to the page cache
    /// so that any subsequent load_node call finds a valid page.
    fn new_page(&self, node_type: NodeType) -> Result<BTreeNode> {
        let page_id = self.file.allocate_page()?;
        let node = BTreeNode {
            page_id,
            node_type,
            keys: Vec::new(),
            values: Vec::new(),
            children: Vec::new(),
        };
        // Pre-initialize the page in cache so load_node never reads a zeroed page.
        self.write_node(&node)?;
        Ok(node)
    }

    /// Search for the leaf page_id that should contain `key`.
    fn search_leaf(&self, key: &[u8]) -> Result<PageId> {
        let mut page_id = *self.root.read();
        loop {
            let node = self.load_node(page_id)?;
            if node.is_leaf() {
                return Ok(page_id);
            }
            // Find child index: upper_bound on keys
            let idx = node.keys.partition_point(|k| k.as_slice() <= key);
            if node.children.is_empty() {
                return Ok(page_id);
            }
            page_id = node.children[idx.min(node.children.len().saturating_sub(1))];
        }
    }

    /// Public version for cursor.
    pub fn search_leaf_pub(&self, key: &[u8]) -> Result<PageId> {
        self.search_leaf(key)
    }

    /// Look up a key. Returns the raw value bytes (may include MVCC VersionChain).
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if key.len() > MAX_KEY_SIZE {
            return Err(VaultError::KeyTooLarge { size: key.len(), max: MAX_KEY_SIZE });
        }
        let leaf_id = self.search_leaf(key)?;
        let leaf = self.load_node(leaf_id)?;
        match leaf.keys.binary_search_by(|k| k.as_slice().cmp(key)) {
            Ok(idx) => Ok(Some(leaf.values[idx].clone())),
            Err(_) => Ok(None),
        }
    }

    /// Insert or update a key-value pair. Uses top-down split strategy.
    pub fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        if key.len() > MAX_KEY_SIZE {
            return Err(VaultError::KeyTooLarge { size: key.len(), max: MAX_KEY_SIZE });
        }
        if value.len() > MAX_VALUE_SIZE {
            return Err(VaultError::ValueTooLarge { size: value.len(), max: MAX_VALUE_SIZE });
        }

        // Check if root is full — if so, split it before descending.
        // But only split if the key is NEW. An overwrite of an existing key does not
        // change the number of slots, so no split is needed even if is_full() is true.
        let root_id = *self.root.read();
        let root_node = self.load_node(root_id)?;
        let key_exists_in_root = root_node.is_leaf()
            && root_node.keys.binary_search_by(|k| k.as_slice().cmp(key)).is_ok();

        if root_node.is_full() && !key_exists_in_root {
            // Create a new root
            let mut new_root = self.new_page(NodeType::Internal)?;
            new_root.children.push(root_id);
            self.split_child(&mut new_root, 0)?;
            let new_root_id = new_root.page_id;
            self.write_node(&new_root)?;

            // Update root
            *self.root.write() = new_root_id;
            self.file.set_root_page_id(new_root_id)?;

            self.insert_non_full(new_root_id, key, value)?;
        } else {
            self.insert_non_full(root_id, key, value)?;
        }
        Ok(())
    }

    /// Recursive insert into a node that is guaranteed not to be full.
    fn insert_non_full(&self, page_id: PageId, key: &[u8], value: &[u8]) -> Result<()> {
        let mut node = self.load_node(page_id)?;

        if node.is_leaf() {
            // Binary search for insertion position (sorted order)
            match node.keys.binary_search_by(|k| k.as_slice().cmp(key)) {
                Ok(idx) => {
                    // Update existing key
                    node.values[idx] = value.to_vec();
                }
                Err(idx) => {
                    // Insert in sorted position
                    node.keys.insert(idx, key.to_vec());
                    node.values.insert(idx, value.to_vec());
                }
            }
            self.write_node(&node)?;
        } else {
            // Find child index: upper_bound on keys
            let mut i = node.keys.partition_point(|k| k.as_slice() <= key);
            i = i.min(node.children.len() - 1);

            let child_id = node.children[i];
            let child = self.load_node(child_id)?;

            // Only split the child if it is full AND the key does not already exist there.
            // An overwrite does not add a new slot, so no split is needed.
            let key_exists_in_child = child.is_leaf()
                && child.keys.binary_search_by(|k| k.as_slice().cmp(key)).is_ok();

            if child.is_full() && !key_exists_in_child {
                self.split_child(&mut node, i)?;
                // After split, re-determine which child to descend into
                if key > node.keys[i].as_slice() {
                    i += 1;
                }
                let page_id_next = node.children[i];
                self.insert_non_full(page_id_next, key, value)?;
            } else {
                self.insert_non_full(child_id, key, value)?;
            }
        }
        Ok(())
    }

    /// Split child at index `child_index` within `parent`.
    /// The child must be full. This promotes the median key into the parent.
    fn split_child(&self, parent: &mut BTreeNode, child_index: usize) -> Result<()> {
        let child_id = parent.children[child_index];
        let child = self.load_node(child_id)?;

        let mid = child.keys.len() / 2;
        let median_key = child.keys[mid].clone();

        // Create the new right sibling
        let mut right = self.new_page(child.node_type)?;

        if child.is_leaf() {
            // Leaf split: right gets keys[mid..], left keeps keys[..mid]
            right.keys = child.keys[mid..].to_vec();
            right.values = child.values[mid..].to_vec();

            let mut left = child;
            left.keys.truncate(mid);
            left.values.truncate(mid);
            self.write_node(&left)?;
        } else {
            // Internal split: median key goes up, right gets keys[mid+1..] and children[mid+1..]
            right.keys = child.keys[mid + 1..].to_vec();
            right.children = child.children[mid + 1..].to_vec();

            let mut left = child;
            left.children.truncate(mid + 1);
            left.keys.truncate(mid);
            self.write_node(&left)?;
        }

        let right_id = right.page_id;
        self.write_node(&right)?;

        // Insert median key into parent
        parent.keys.insert(child_index, median_key);
        parent.children.insert(child_index + 1, right_id);
        self.write_node(parent)?;

        Ok(())
    }

    /// Delete a key from the B-tree. Implements proper node merging.
    pub fn delete(&self, key: &[u8]) -> Result<()> {
        if key.len() > MAX_KEY_SIZE {
            return Err(VaultError::KeyTooLarge { size: key.len(), max: MAX_KEY_SIZE });
        }

        let root_id = *self.root.read();
        self.delete_from(root_id, key, None, 0)?;

        // If root became empty and is an internal node, shrink the tree
        let root = self.load_node(root_id)?;
        if !root.is_leaf() && root.keys.is_empty() && !root.children.is_empty() {
            let new_root = root.children[0];
            *self.root.write() = new_root;
            self.file.set_root_page_id(new_root)?;
        }

        Ok(())
    }

    /// Recursive delete. Returns whether the node underflowed.
    fn delete_from(
        &self,
        page_id: PageId,
        key: &[u8],
        _parent_id: Option<PageId>,
        _child_index: usize,
    ) -> Result<bool> {
        let mut node = self.load_node(page_id)?;

        if node.is_leaf() {
            // Find and remove the key
            match node.keys.binary_search_by(|k| k.as_slice().cmp(key)) {
                Ok(idx) => {
                    node.keys.remove(idx);
                    node.values.remove(idx);
                    self.write_node(&node)?;
                }
                Err(_) => {
                    // Key not found — not an error
                    return Ok(false);
                }
            }
            return Ok(node.is_underflow());
        } else {
            // Internal node: find child
            if node.children.is_empty() {
                return Ok(false);
            }
            let i = node.keys.partition_point(|k| k.as_slice() <= key);
            let i = i.min(node.children.len().saturating_sub(1));
            let child_id = node.children[i];

            let underflow = self.delete_from(child_id, key, Some(page_id), i)?;

            if underflow {
                self.fix_underflow(page_id, i)?;
            }

            return Ok(node.is_underflow());
        }
    }

    /// Fix underflow in child at index `child_idx` of parent at `parent_id`.
    fn fix_underflow(&self, parent_id: PageId, child_idx: usize) -> Result<()> {
        let parent = self.load_node(parent_id)?;
        let n_children = parent.children.len();

        // Try to borrow from left sibling
        if child_idx > 0 {
            let left_id = parent.children[child_idx - 1];
            let left = self.load_node(left_id)?;
            let child_id = parent.children[child_idx];
            let _child = self.load_node(child_id)?;

            if !left.is_underflow() && left.keys.len() > 1 {
                // Borrow last key from left sibling
                return self.borrow_from_left(parent_id, child_idx, left_id, child_id);
            }
        }

        // Try to borrow from right sibling
        if child_idx + 1 < n_children {
            let right_id = parent.children[child_idx + 1];
            let right = self.load_node(right_id)?;
            let child_id = parent.children[child_idx];

            if !right.is_underflow() && right.keys.len() > 1 {
                return self.borrow_from_right(parent_id, child_idx, child_id, right_id);
            }
        }

        // Must merge: prefer merging with right sibling, fall back to left
        if child_idx + 1 < n_children {
            let child_id = parent.children[child_idx];
            let right_id = parent.children[child_idx + 1];
            self.merge_nodes(parent_id, child_idx, child_id, right_id)?;
        } else if child_idx > 0 {
            let left_id = parent.children[child_idx - 1];
            let child_id = parent.children[child_idx];
            self.merge_nodes(parent_id, child_idx - 1, left_id, child_id)?;
        }

        Ok(())
    }

    fn borrow_from_left(
        &self,
        parent_id: PageId,
        child_idx: usize,
        left_id: PageId,
        child_id: PageId,
    ) -> Result<()> {
        let mut parent = self.load_node(parent_id)?;
        let mut left = self.load_node(left_id)?;
        let mut child = self.load_node(child_id)?;

        // Move separator key from parent into child
        let sep = parent.keys[child_idx - 1].clone();

        if child.is_leaf() {
            // Leaf: take last key from left, use it as separator too
            let borrow_key = left.keys.pop().unwrap();
            let borrow_val = left.values.pop().unwrap();
            parent.keys[child_idx - 1] = borrow_key.clone();
            child.keys.insert(0, borrow_key);
            child.values.insert(0, borrow_val);
        } else {
            child.keys.insert(0, sep);
            parent.keys[child_idx - 1] = left.keys.pop().unwrap();
            let borrow_child = left.children.pop().unwrap();
            child.children.insert(0, borrow_child);
        }

        self.write_node(&parent)?;
        self.write_node(&left)?;
        self.write_node(&child)?;
        Ok(())
    }

    fn borrow_from_right(
        &self,
        parent_id: PageId,
        child_idx: usize,
        child_id: PageId,
        right_id: PageId,
    ) -> Result<()> {
        let mut parent = self.load_node(parent_id)?;
        let mut child = self.load_node(child_id)?;
        let mut right = self.load_node(right_id)?;

        let sep = parent.keys[child_idx].clone();

        if child.is_leaf() {
            let borrow_key = right.keys.remove(0);
            let borrow_val = right.values.remove(0);
            parent.keys[child_idx] = right.keys[0].clone();
            child.keys.push(borrow_key);
            child.values.push(borrow_val);
        } else {
            child.keys.push(sep);
            parent.keys[child_idx] = right.keys.remove(0);
            let borrow_child = right.children.remove(0);
            child.children.push(borrow_child);
        }

        self.write_node(&parent)?;
        self.write_node(&child)?;
        self.write_node(&right)?;
        Ok(())
    }

    fn merge_nodes(
        &self,
        parent_id: PageId,
        sep_idx: usize,
        left_id: PageId,
        right_id: PageId,
    ) -> Result<()> {
        let mut parent = self.load_node(parent_id)?;
        let mut left = self.load_node(left_id)?;
        let right = self.load_node(right_id)?;

        if left.is_leaf() {
            left.keys.extend(right.keys);
            left.values.extend(right.values);
        } else {
            let sep = parent.keys[sep_idx].clone();
            left.keys.push(sep);
            left.keys.extend(right.keys);
            left.children.extend(right.children);
        }

        // Remove separator from parent and the right child pointer
        parent.keys.remove(sep_idx);
        parent.children.remove(sep_idx + 1);

        self.write_node(&left)?;
        self.write_node(&parent)?;
        Ok(())
    }

    /// Flush all dirty pages to the page file.
    pub fn flush(&self) -> Result<()> {
        self.cache.flush(&self.file)?;
        Ok(())
    }

    /// Traverse every leaf key-value pair in the tree, calling `f(key, raw_value)`.
    /// Used by the garbage collector to scan all keys and GC old VersionChain entries.
    /// The traversal is a DFS over all pages; results are NOT in sorted order.
    pub fn for_each_leaf_kv(&self, mut f: impl FnMut(&[u8], &[u8])) -> Result<()> {
        fn visit(
            btree: &BTree,
            page_id: PageId,
            f: &mut impl FnMut(&[u8], &[u8]),
        ) -> Result<()> {
            let node = btree.load_node(page_id)?;
            if node.is_leaf() {
                for (k, v) in node.keys.iter().zip(node.values.iter()) {
                    f(k.as_slice(), v.as_slice());
                }
            } else {
                for child_id in &node.children {
                    visit(btree, *child_id, f)?;
                }
            }
            Ok(())
        }
        let root = self.root_id();
        visit(self, root, &mut f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::file::PageFile;
    use crate::page::cache::PageCache;
    use tempfile::tempdir;

    fn open_tree(dir: &tempfile::TempDir) -> BTree {
        let path = dir.path().join("test.db");
        let file = Arc::new(PageFile::open(&path).unwrap());
        let cache = Arc::new(PageCache::new(512));
        let root = file.root_page_id().unwrap();
        BTree::open(root, cache, file)
    }

    #[test]
    fn test_put_get_single() {
        let dir = tempdir().unwrap();
        let tree = open_tree(&dir);
        tree.put(b"foo", b"bar").unwrap();
        let v = tree.get(b"foo").unwrap();
        assert_eq!(v.as_deref(), Some(b"bar".as_slice()));
    }

    #[test]
    fn test_put_get_many() {
        let dir = tempdir().unwrap();
        let tree = open_tree(&dir);
        for i in 0..100u32 {
            let key = format!("key:{i:08}");
            let val = format!("val:{i}");
            tree.put(key.as_bytes(), val.as_bytes()).unwrap();
        }
        for i in 0..100u32 {
            let key = format!("key:{i:08}");
            let val = format!("val:{i}");
            let v = tree.get(key.as_bytes()).unwrap();
            assert_eq!(v.as_deref(), Some(val.as_bytes()), "missing key {key}");
        }
    }

    #[test]
    fn test_get_missing() {
        let dir = tempdir().unwrap();
        let tree = open_tree(&dir);
        assert_eq!(tree.get(b"nonexistent").unwrap(), None);
    }

    #[test]
    fn test_put_overwrite() {
        let dir = tempdir().unwrap();
        let tree = open_tree(&dir);
        tree.put(b"k", b"v1").unwrap();
        tree.put(b"k", b"v2").unwrap();
        assert_eq!(tree.get(b"k").unwrap().as_deref(), Some(b"v2".as_slice()));
    }

    #[test]
    fn test_split_trigger() {
        let dir = tempdir().unwrap();
        let tree = open_tree(&dir);
        // Insert enough keys to force splits
        for i in 0..200u32 {
            let key = format!("split:{i:08}");
            tree.put(key.as_bytes(), b"data").unwrap();
        }
        for i in 0..200u32 {
            let key = format!("split:{i:08}");
            let v = tree.get(key.as_bytes()).unwrap();
            assert!(v.is_some(), "missing key after split: {key}");
        }
    }

    #[test]
    fn test_sorted_order() {
        let dir = tempdir().unwrap();
        let tree = open_tree(&dir);
        // Insert keys out of order
        let keys: Vec<String> = (0..50u32).map(|i| format!("ord:{i:04}")).collect();
        // Shuffle via a deterministic permutation
        let shuffled: Vec<usize> = (0..50).map(|i| (i * 17 + 3) % 50).collect();
        for &i in &shuffled {
            tree.put(keys[i].as_bytes(), b"v").unwrap();
        }
        // Verify all keys are retrievable
        for k in &keys {
            assert!(tree.get(k.as_bytes()).unwrap().is_some(), "missing: {k}");
        }
    }

    #[test]
    fn test_delete_existing() {
        let dir = tempdir().unwrap();
        let tree = open_tree(&dir);
        for i in 0..100u32 {
            tree.put(format!("k:{i:04}").as_bytes(), b"v").unwrap();
        }
        // Delete even keys
        for i in (0..100u32).step_by(2) {
            tree.delete(format!("k:{i:04}").as_bytes()).unwrap();
        }
        // Odd keys should still be present
        for i in (1..100u32).step_by(2) {
            let k = format!("k:{i:04}");
            assert!(tree.get(k.as_bytes()).unwrap().is_some(), "missing: {k}");
        }
        // Even keys should be gone
        for i in (0..100u32).step_by(2) {
            let k = format!("k:{i:04}");
            assert!(tree.get(k.as_bytes()).unwrap().is_none(), "should be deleted: {k}");
        }
    }

    #[test]
    fn test_delete_nonexistent() {
        let dir = tempdir().unwrap();
        let tree = open_tree(&dir);
        // Should not panic
        tree.delete(b"ghost").unwrap();
    }

    #[test]
    fn test_delete_all() {
        let dir = tempdir().unwrap();
        let tree = open_tree(&dir);
        for i in 0..50u32 {
            tree.put(format!("k:{i:04}").as_bytes(), b"v").unwrap();
        }
        for i in 0..50u32 {
            tree.delete(format!("k:{i:04}").as_bytes()).unwrap();
        }
        for i in 0..50u32 {
            let k = format!("k:{i:04}");
            assert!(tree.get(k.as_bytes()).unwrap().is_none(), "should be empty: {k}");
        }
    }

    /// Spec Step 6: insert exactly min_keys+1 into two sibling leaves,
    /// delete until a merge is forced, then verify the tree is still correct.
    #[test]
    fn test_delete_triggers_merge() {
        let dir = tempdir().unwrap();
        let tree = open_tree(&dir);

        // order ≈ PAGE_SIZE / (MAX_KEY_SIZE + 8) = 4096 / 520 ≈ 7
        // min_keys = (7-1)/2 = 3
        // Insert enough keys to create at least two sibling leaf nodes.
        // With is_full triggering a split and a small key set, inserting ~14 keys
        // forces at least one split into two siblings.
        for i in 0..14u32 {
            let key = format!("mg:{i:04}");
            tree.put(key.as_bytes(), b"val").unwrap();
        }

        // Verify all 14 keys are present
        for i in 0..14u32 {
            assert!(tree.get(format!("mg:{i:04}").as_bytes()).unwrap().is_some(),
                "key mg:{i:04} missing before delete");
        }

        // Delete keys from one sibling until it underflows and a merge is forced.
        // Deleting 10 of 14 keys leaves only 4 — below min_keys*2 siblings → merge.
        for i in 0..10u32 {
            tree.delete(format!("mg:{i:04}").as_bytes()).unwrap();
        }

        // Remaining 4 keys must still be readable (tree is consistent after merge)
        for i in 10..14u32 {
            assert!(tree.get(format!("mg:{i:04}").as_bytes()).unwrap().is_some(),
                "key mg:{i:04} missing after merge");
        }
        // Deleted keys must be gone
        for i in 0..10u32 {
            assert!(tree.get(format!("mg:{i:04}").as_bytes()).unwrap().is_none(),
                "key mg:{i:04} should be deleted");
        }
    }
}
