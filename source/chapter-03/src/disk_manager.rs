// https://github.com/akkeshavan/db-tutorial-source/chapter-03

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::page::{Page, PAGE_SIZE};

/// Owns the single database file and handles raw page I/O.
/// Every other subsystem goes through `BufferPool`; only the
/// buffer pool calls `DiskManager` directly.
pub struct DiskManager {
    file: File,
    num_pages: u32,
}

impl DiskManager {
    /// Open (or create) the database file at `path`.
    /// The page count is inferred from the file size.
    pub fn new(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(path)?;
        let len = file.metadata()?.len();
        let num_pages = (len / PAGE_SIZE as u64) as u32;
        Ok(DiskManager { file, num_pages })
    }

    /// Read page `page_id` from disk into `page`.
    pub fn read_page(&mut self, page_id: u32, page: &mut Page) -> io::Result<()> {
        let offset = page_id as u64 * PAGE_SIZE as u64;
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(page.data.as_mut())?;
        Ok(())
    }

    /// Write `page` to its slot on disk.
    pub fn write_page(&mut self, page_id: u32, page: &Page) -> io::Result<()> {
        let offset = page_id as u64 * PAGE_SIZE as u64;
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(page.data.as_ref())?;
        self.file.flush()?;
        Ok(())
    }

    /// Reserve the next sequential page id. The physical bytes are
    /// written later, when the buffer pool flushes the dirty frame.
    pub fn allocate_page(&mut self) -> u32 {
        let id = self.num_pages;
        self.num_pages += 1;
        id
    }

    pub fn num_pages(&self) -> u32 {
        self.num_pages
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_multi_page_write_read() {
        // Allocate 3 pages, write distinct byte patterns to each, read back and verify.
        let path = "/tmp/rustdb_ch03_multi.db";
        let _ = std::fs::remove_file(path);
        let mut dm = DiskManager::new(path).unwrap();
        let mut pages: Vec<Page> = (0..3).map(|_| Page::new()).collect();
        for (i, pg) in pages.iter_mut().enumerate() {
            pg.data.fill(i as u8 + 1);
            let pid = dm.allocate_page();
            dm.write_page(pid, pg).unwrap();
        }
        let mut read_pg = Page::new();
        for i in 0u32..3 {
            dm.read_page(i, &mut read_pg).unwrap();
            assert!(read_pg.data.iter().all(|&b| b == i as u8 + 1));
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn page_roundtrip() {
        let path = "/tmp/ch03_test.db";
        let _ = fs::remove_file(path);

        let mut dm = DiskManager::new(path).unwrap();
        let pid = dm.allocate_page();

        let mut page = Page::new();
        page.data[0] = 42;
        page.data[4095] = 99;
        dm.write_page(pid, &page).unwrap();

        let mut page2 = Page::new();
        dm.read_page(pid, &mut page2).unwrap();
        assert_eq!(page2.data[0], 42);
        assert_eq!(page2.data[4095], 99);

        fs::remove_file(path).unwrap();
    }
}
