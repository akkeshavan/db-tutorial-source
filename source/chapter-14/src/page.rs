// https://github.com/akkeshavan/db-tutorial-source/chapter-14

/// The size of every page in bytes. Must be a power of 2.
/// 4 KiB matches the OS virtual-memory page size, which keeps
/// read/write syscalls aligned with the kernel's own I/O unit.
pub const PAGE_SIZE: usize = 4096;

/// A fixed-size block of raw bytes that mirrors one "page" on disk.
/// Keeping the data heap-allocated (via `Box`) prevents blowing the
/// call-stack when pages are passed around.
#[derive(Clone)]
pub struct Page {
    pub data: Box<[u8; PAGE_SIZE]>,
}

impl Page {
    pub fn new() -> Self {
        Page {
            data: Box::new([0u8; PAGE_SIZE]),
        }
    }

    /// Zero out every byte, turning this into a blank page.
    pub fn clear(&mut self) {
        self.data.iter_mut().for_each(|b| *b = 0);
    }
}

impl Default for Page {
    fn default() -> Self {
        Self::new()
    }
}
