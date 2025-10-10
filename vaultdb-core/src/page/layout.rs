use super::PAGE_SIZE;

/// Raw page header — exactly 16 bytes.
/// Uses repr(C, packed) to guarantee exact binary layout on disk.
#[repr(C, packed)]
pub struct PageHeader {
    pub magic: u32,
    pub page_type: u8,
    pub num_slots: u16,
    pub free_space_offset: u16,
    pub _pad: [u8; 7],
}

// Compile-time size assertion — must be exactly 16 bytes
const _: () = assert!(std::mem::size_of::<PageHeader>() == 16);

/// Page type discriminants
pub const PAGE_TYPE_LEAF: u8 = 0;
pub const PAGE_TYPE_INTERNAL: u8 = 1;
pub const PAGE_TYPE_FREE: u8 = 2;
pub const PAGE_TYPE_FILE_HEADER: u8 = 3;

/// Cast a raw page buffer to an immutable PageHeader reference.
///
/// # Safety
/// - `buf` must be at least PAGE_SIZE (4096) bytes.
/// - `buf` must be valid memory for the duration of the returned reference.
/// - The caller must ensure the buffer contains a valid page (magic check happens after).
pub unsafe fn page_header(buf: &[u8]) -> &PageHeader {
    debug_assert!(buf.len() >= PAGE_SIZE);
    // SAFETY: PageHeader is repr(C, packed), the buffer is PAGE_SIZE bytes,
    // and we are only creating a shared reference — no aliasing concerns.
    &*(buf.as_ptr() as *const PageHeader)
}

/// Cast a raw page buffer to a mutable PageHeader reference.
///
/// # Safety
/// - `buf` must be at least PAGE_SIZE (4096) bytes.
/// - `buf` must be valid memory for the duration of the returned reference.
/// - The caller must ensure no other reference to this buffer exists simultaneously.
pub unsafe fn page_header_mut(buf: &mut [u8]) -> &mut PageHeader {
    debug_assert!(buf.len() >= PAGE_SIZE);
    // SAFETY: PageHeader is repr(C, packed), the buffer is PAGE_SIZE bytes,
    // and we hold a unique mutable reference — no aliasing.
    &mut *(buf.as_mut_ptr() as *mut PageHeader)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_page_header_size() {
        // Runtime check in addition to the compile-time assert
        assert_eq!(std::mem::size_of::<PageHeader>(), 16,
            "PageHeader must be exactly 16 bytes");
    }
}
