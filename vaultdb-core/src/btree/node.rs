use crate::error::{Result, VaultError};
use crate::page::{PAGE_SIZE, PAGE_MAGIC, MAX_KEY_SIZE, MAX_VALUE_SIZE, PageId, INVALID_PAGE};
use crate::page::layout::{page_header, page_header_mut, PAGE_TYPE_LEAF, PAGE_TYPE_INTERNAL};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NodeType {
    Leaf = 0,
    Internal = 1,
}

/// A B-tree node deserialized from a 4KB page.
/// Leaf nodes store (keys, values). Internal nodes store (keys, children).
#[derive(Debug, Clone)]
pub struct BTreeNode {
    pub page_id: PageId,
    pub node_type: NodeType,
    pub keys: Vec<Vec<u8>>,
    pub values: Vec<Vec<u8>>,   // Leaf only
    pub children: Vec<PageId>,  // Internal only: len == keys.len() + 1
}

/// Slot array entry: each slot describes one key-value cell.
/// For internal nodes, val_offset/val_len encodes the child PageId.
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Slot {
    key_offset: u16,
    key_len: u16,
    val_offset: u16,
    val_len: u16,
}

const SLOT_SIZE: usize = std::mem::size_of::<Slot>(); // 8 bytes
const HEADER_SIZE: usize = 16;

impl BTreeNode {
    /// Deserialize a node from a raw 4KB page buffer.
    pub fn from_page(page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<Self> {
        // SAFETY: buf is PAGE_SIZE bytes and valid for the lifetime of this function.
        let hdr = unsafe { page_header(buf) };

        if hdr.magic != PAGE_MAGIC {
            return Err(VaultError::PageCorrupt { page_id });
        }

        let node_type = match hdr.page_type {
            PAGE_TYPE_LEAF => NodeType::Leaf,
            PAGE_TYPE_INTERNAL => NodeType::Internal,
            _ => return Err(VaultError::PageCorrupt { page_id }),
        };

        let num_slots = hdr.num_slots as usize;
        let mut keys = Vec::with_capacity(num_slots);
        let mut values = Vec::new();
        let mut children = Vec::new();

        for i in 0..num_slots {
            let slot_off = HEADER_SIZE + i * SLOT_SIZE;
            if slot_off + SLOT_SIZE > PAGE_SIZE {
                return Err(VaultError::PageCorrupt { page_id });
            }
            // Read slot
            let slot_bytes: [u8; 8] = buf[slot_off..slot_off + 8].try_into().unwrap();
            let key_offset = u16::from_le_bytes([slot_bytes[0], slot_bytes[1]]) as usize;
            let key_len = u16::from_le_bytes([slot_bytes[2], slot_bytes[3]]) as usize;
            let val_offset = u16::from_le_bytes([slot_bytes[4], slot_bytes[5]]) as usize;
            let val_len = u16::from_le_bytes([slot_bytes[6], slot_bytes[7]]) as usize;

            if key_offset + key_len > PAGE_SIZE || val_offset + val_len > PAGE_SIZE {
                return Err(VaultError::PageCorrupt { page_id });
            }

            keys.push(buf[key_offset..key_offset + key_len].to_vec());

            match node_type {
                NodeType::Leaf => {
                    values.push(buf[val_offset..val_offset + val_len].to_vec());
                }
                NodeType::Internal => {
                    // val encodes a PageId (4 bytes)
                    if val_len != 4 {
                        return Err(VaultError::PageCorrupt { page_id });
                    }
                    let child_id = u32::from_le_bytes(buf[val_offset..val_offset + 4].try_into().unwrap());
                    children.push(child_id);
                }
            }
        }

        // Internal nodes have one more child than keys
        if node_type == NodeType::Internal {
            // Read the trailing child (stored at the end of the slot array)
            let extra_off = HEADER_SIZE + num_slots * SLOT_SIZE;
            if extra_off + 4 <= PAGE_SIZE && num_slots > 0 {
                // The last child is stored as an extra 4-byte value after the slots
                let child_id = u32::from_le_bytes(buf[extra_off..extra_off + 4].try_into().unwrap());
                if child_id != INVALID_PAGE {
                    children.push(child_id);
                }
            } else if num_slots == 0 {
                // Empty internal node — no children
            }
        }

        Ok(BTreeNode {
            page_id,
            node_type,
            keys,
            values,
            children,
        })
    }

    /// Serialize the node into a raw 4KB page buffer.
    /// Returns Err if the node's data exceeds PAGE_SIZE.
    pub fn to_page(&self, buf: &mut [u8; PAGE_SIZE]) -> Result<()> {
        // Zero the buffer
        buf.fill(0);

        let num_slots = self.keys.len();

        // Calculate space needed
        let slot_array_end = HEADER_SIZE + num_slots * SLOT_SIZE
            + if self.node_type == NodeType::Internal { 4 } else { 0 }; // +4 for trailing child

        // Total cell data size
        let cell_data_size: usize = self.keys.iter().map(|k| k.len()).sum::<usize>()
            + match self.node_type {
                NodeType::Leaf => self.values.iter().map(|v| v.len()).sum::<usize>(),
                NodeType::Internal => num_slots * 4, // PageId per key + trailing
            };

        if slot_array_end + cell_data_size > PAGE_SIZE {
            return Err(VaultError::Serialize(format!(
                "Node data ({} bytes) exceeds PAGE_SIZE ({})",
                slot_array_end + cell_data_size, PAGE_SIZE
            )));
        }

        // Write header
        // SAFETY: buf is PAGE_SIZE bytes and we have exclusive access.
        {
            let hdr = unsafe { page_header_mut(buf) };
            hdr.magic = PAGE_MAGIC;
            hdr.page_type = match self.node_type {
                NodeType::Leaf => PAGE_TYPE_LEAF,
                NodeType::Internal => PAGE_TYPE_INTERNAL,
            };
            hdr.num_slots = num_slots as u16;
            hdr.free_space_offset = PAGE_SIZE as u16;
            hdr._pad = [0u8; 7];
        }

        // Cell data grows backward from the end of the page
        let mut cell_write_pos = PAGE_SIZE;

        for i in 0..num_slots {
            let key = &self.keys[i];

            // Validate key/value sizes
            if key.len() > MAX_KEY_SIZE {
                return Err(VaultError::KeyTooLarge { size: key.len(), max: MAX_KEY_SIZE });
            }

            // Write key backward
            cell_write_pos -= key.len();
            buf[cell_write_pos..cell_write_pos + key.len()].copy_from_slice(key);
            let key_offset = cell_write_pos as u16;
            let key_len = key.len() as u16;

            // Write value or child
            let (val_offset, val_len) = match self.node_type {
                NodeType::Leaf => {
                    let value = &self.values[i];
                    if value.len() > MAX_VALUE_SIZE {
                        return Err(VaultError::ValueTooLarge { size: value.len(), max: MAX_VALUE_SIZE });
                    }
                    cell_write_pos -= value.len();
                    buf[cell_write_pos..cell_write_pos + value.len()].copy_from_slice(value);
                    (cell_write_pos as u16, value.len() as u16)
                }
                NodeType::Internal => {
                    let child_id = self.children[i];
                    cell_write_pos -= 4;
                    buf[cell_write_pos..cell_write_pos + 4].copy_from_slice(&child_id.to_le_bytes());
                    (cell_write_pos as u16, 4u16)
                }
            };

            // Write slot
            let slot_off = HEADER_SIZE + i * SLOT_SIZE;
            buf[slot_off..slot_off + 2].copy_from_slice(&key_offset.to_le_bytes());
            buf[slot_off + 2..slot_off + 4].copy_from_slice(&key_len.to_le_bytes());
            buf[slot_off + 4..slot_off + 6].copy_from_slice(&val_offset.to_le_bytes());
            buf[slot_off + 6..slot_off + 8].copy_from_slice(&val_len.to_le_bytes());
        }

        // Write trailing child for internal nodes (rightmost child)
        if self.node_type == NodeType::Internal && !self.children.is_empty() {
            let last_child = *self.children.last().unwrap();
            let extra_off = HEADER_SIZE + num_slots * SLOT_SIZE;
            buf[extra_off..extra_off + 4].copy_from_slice(&last_child.to_le_bytes());
        }

        Ok(())
    }

    /// Returns true if adding another typical entry would overflow the page.
    pub fn is_full(&self) -> bool {
        // Estimate: slot array + current data + one more max-size entry
        let used = self.estimated_size();
        let max_entry = MAX_KEY_SIZE + MAX_VALUE_SIZE + SLOT_SIZE;
        used + max_entry > PAGE_SIZE
    }

    /// Estimate the serialized size of this node.
    pub fn estimated_size(&self) -> usize {
        let num_slots = self.keys.len();
        let extra_child = if self.node_type == NodeType::Internal { 4 } else { 0 };
        let slot_area = HEADER_SIZE + num_slots * SLOT_SIZE + extra_child;
        let key_data: usize = self.keys.iter().map(|k| k.len()).sum();
        let val_data: usize = match self.node_type {
            NodeType::Leaf => self.values.iter().map(|v| v.len()).sum(),
            NodeType::Internal => num_slots * 4,
        };
        slot_area + key_data + val_data
    }

    pub fn is_leaf(&self) -> bool {
        self.node_type == NodeType::Leaf
    }

    /// B-tree minimum fill check. Order ≈ PAGE_SIZE / (MAX_KEY_SIZE + 8).
    /// min_keys = (order - 1) / 2
    /// Returns false for empty nodes — an empty root is valid (tree is empty).
    pub fn is_underflow(&self) -> bool {
        if self.keys.is_empty() {
            return false; // empty root is valid
        }
        let order = PAGE_SIZE / (MAX_KEY_SIZE + 8);
        let min_keys = (order.saturating_sub(1)) / 2;
        self.keys.len() < min_keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_leaf(page_id: PageId, pairs: &[(&[u8], &[u8])]) -> BTreeNode {
        BTreeNode {
            page_id,
            node_type: NodeType::Leaf,
            keys: pairs.iter().map(|(k, _)| k.to_vec()).collect(),
            values: pairs.iter().map(|(_, v)| v.to_vec()).collect(),
            children: vec![],
        }
    }

    #[test]
    fn test_node_roundtrip() {
        let pairs: Vec<(&[u8], &[u8])> = (0..10)
            .map(|i| {
                let k: &'static [u8] = Box::leak(format!("key:{i:04}").into_bytes().into_boxed_slice());
                let v: &'static [u8] = Box::leak(format!("value:{i}").into_bytes().into_boxed_slice());
                (k, v)
            })
            .collect();
        let node = make_leaf(42, &pairs);

        let mut buf = [0u8; PAGE_SIZE];
        node.to_page(&mut buf).unwrap();

        let recovered = BTreeNode::from_page(42, &buf).unwrap();
        assert_eq!(recovered.keys, node.keys, "keys mismatch");
        assert_eq!(recovered.values, node.values, "values mismatch");
        assert_eq!(recovered.page_id, 42);
        assert!(recovered.is_leaf());
    }

    #[test]
    fn test_node_full() {
        let mut node = BTreeNode {
            page_id: 1,
            node_type: NodeType::Leaf,
            keys: vec![],
            values: vec![],
            children: vec![],
        };
        // Fill until is_full returns true
        let key = vec![b'k'; MAX_KEY_SIZE];
        let value = vec![b'v'; MAX_VALUE_SIZE];
        let mut iterations = 0;
        while !node.is_full() {
            node.keys.push(key.clone());
            node.values.push(value.clone());
            iterations += 1;
            assert!(iterations < 100, "is_full never returned true");
        }
        // Verify that serialization of the last non-full state works
        if iterations > 1 {
            let smaller = BTreeNode {
                page_id: 1,
                node_type: NodeType::Leaf,
                keys: node.keys[..iterations - 1].to_vec(),
                values: node.values[..iterations - 1].to_vec(),
                children: vec![],
            };
            let mut buf = [0u8; PAGE_SIZE];
            assert!(smaller.to_page(&mut buf).is_ok(), "non-full node should serialize");
        }
    }

    #[test]
    fn test_internal_node() {
        // 5 keys, 6 children
        let node = BTreeNode {
            page_id: 99,
            node_type: NodeType::Internal,
            keys: (0..5).map(|i| format!("sep:{i}").into_bytes()).collect(),
            values: vec![],
            children: (10..16).map(|i| i as PageId).collect(),
        };

        let mut buf = [0u8; PAGE_SIZE];
        node.to_page(&mut buf).unwrap();

        let recovered = BTreeNode::from_page(99, &buf).unwrap();
        assert_eq!(recovered.keys, node.keys, "keys mismatch");
        assert_eq!(recovered.children, node.children, "children mismatch");
        assert!(!recovered.is_leaf());
    }
}
