use std::sync::Arc;
use crate::error::Result;
use super::node::BTreeNode;
use super::tree::BTree;

/// A range scan cursor that iterates over key-value pairs in lexicographic order.
/// Holds a snapshot of leaf pages as it traverses.
pub struct ScanCursor {
    tree: Arc<BTree>,
    start: Vec<u8>,
    end: Vec<u8>,
    current_leaf: Option<BTreeNode>,
    current_idx: usize,
    done: bool,
}

impl ScanCursor {
    pub fn new(tree: Arc<BTree>, start: &[u8], end: &[u8]) -> Result<Self> {
        let mut cursor = ScanCursor {
            tree,
            start: start.to_vec(),
            end: end.to_vec(),
            current_leaf: None,
            current_idx: 0,
            done: false,
        };
        cursor.seek_to_start()?;
        Ok(cursor)
    }

    fn seek_to_start(&mut self) -> Result<()> {
        // Find the leaf containing the start key
        let leaf_id = self.tree.search_leaf_pub(&self.start)?;
        let leaf = self.tree.load_node(leaf_id)?;

        // Find the position of the first key >= start
        let idx = leaf.keys.partition_point(|k| k.as_slice() < self.start.as_slice());
        self.current_leaf = Some(leaf);
        self.current_idx = idx;
        Ok(())
    }
}

impl Iterator for ScanCursor {
    type Item = Result<(Vec<u8>, Vec<u8>)>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }

        loop {
            let leaf = self.current_leaf.as_ref()?;

            if self.current_idx < leaf.keys.len() {
                let key = &leaf.keys[self.current_idx];
                let value = &leaf.values[self.current_idx];

                // Stop if key >= end
                if key.as_slice() >= self.end.as_slice() {
                    self.done = true;
                    return None;
                }

                // Check key >= start
                if key.as_slice() >= self.start.as_slice() {
                    let result = (key.clone(), value.clone());
                    self.current_idx += 1;
                    return Some(Ok(result));
                }

                self.current_idx += 1;
            } else {
                // TODO: traverse to next leaf (for now, done)
                self.done = true;
                return None;
            }
        }
    }
}
