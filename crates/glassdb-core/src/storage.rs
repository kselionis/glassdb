//! Page storage: the "disk" underneath the buffer pool.
//!
//! A [`Storage`] is an array of fixed-size pages addressed by [`PageId`]. It
//! knows nothing about what is inside a page. Two implementations ship:
//!
//! * [`MemoryStorage`] keeps pages in a `Vec`. It is what the browser
//!   playground uses, and it makes tests fast.
//! * [`FileStorage`] keeps pages in a file, at offset `id * PAGE_SIZE`.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Size of every page in bytes. 4 KiB matches the page size of most
/// operating systems and SSDs, so one page is one I/O.
pub const PAGE_SIZE: usize = 4096;

/// Number of a page in storage.
pub type PageId = u32;

/// The bytes of one page.
pub type Page = [u8; PAGE_SIZE];

/// An array of pages that can grow by one page at a time.
pub trait Storage {
    /// Number of pages allocated so far.
    fn page_count(&self) -> u32;

    /// Reads page `id` into `buf`.
    fn read_page(&mut self, id: PageId, buf: &mut Page) -> io::Result<()>;

    /// Overwrites page `id` with `buf`.
    fn write_page(&mut self, id: PageId, buf: &Page) -> io::Result<()>;

    /// Appends a zeroed page and returns its id.
    fn allocate(&mut self) -> io::Result<PageId>;

    /// Makes every write so far durable.
    fn sync(&mut self) -> io::Result<()>;
}

fn out_of_range(id: PageId, count: u32) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("page {id} is out of range (storage has {count} pages)"),
    )
}

/// Pages kept in memory.
#[derive(Debug, Default, Clone)]
pub struct MemoryStorage {
    pages: Vec<Box<Page>>,
}

impl MemoryStorage {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Storage for MemoryStorage {
    fn page_count(&self) -> u32 {
        self.pages.len() as u32
    }

    fn read_page(&mut self, id: PageId, buf: &mut Page) -> io::Result<()> {
        let page = self
            .pages
            .get(id as usize)
            .ok_or_else(|| out_of_range(id, self.page_count()))?;
        buf.copy_from_slice(&page[..]);
        Ok(())
    }

    fn write_page(&mut self, id: PageId, buf: &Page) -> io::Result<()> {
        let count = self.page_count();
        let page = self
            .pages
            .get_mut(id as usize)
            .ok_or_else(|| out_of_range(id, count))?;
        page.copy_from_slice(buf);
        Ok(())
    }

    fn allocate(&mut self) -> io::Result<PageId> {
        self.pages.push(Box::new([0; PAGE_SIZE]));
        Ok(self.page_count() - 1)
    }

    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Pages kept in a file.
#[derive(Debug)]
pub struct FileStorage {
    file: File,
    pages: u32,
}

impl FileStorage {
    /// Opens `path`, creating an empty file if it does not exist.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let len = file.metadata()?.len();
        if len % PAGE_SIZE as u64 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("file size {len} is not a multiple of the page size {PAGE_SIZE}"),
            ));
        }
        let pages = u32::try_from(len / PAGE_SIZE as u64)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "file has too many pages"))?;
        Ok(Self { file, pages })
    }

    fn seek_to(&mut self, id: PageId) -> io::Result<()> {
        if id >= self.pages {
            return Err(out_of_range(id, self.pages));
        }
        self.file
            .seek(SeekFrom::Start(id as u64 * PAGE_SIZE as u64))
            .map(drop)
    }
}

impl Storage for FileStorage {
    fn page_count(&self) -> u32 {
        self.pages
    }

    fn read_page(&mut self, id: PageId, buf: &mut Page) -> io::Result<()> {
        self.seek_to(id)?;
        self.file.read_exact(buf)
    }

    fn write_page(&mut self, id: PageId, buf: &Page) -> io::Result<()> {
        self.seek_to(id)?;
        self.file.write_all(buf)
    }

    fn allocate(&mut self) -> io::Result<PageId> {
        let id = self.pages;
        self.file.set_len((id as u64 + 1) * PAGE_SIZE as u64)?;
        self.pages += 1;
        Ok(id)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.file.sync_data()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exercise(storage: &mut impl Storage) {
        assert_eq!(storage.page_count(), 0);
        assert_eq!(storage.allocate().unwrap(), 0);
        assert_eq!(storage.allocate().unwrap(), 1);

        let mut page = [0; PAGE_SIZE];
        page[0] = 7;
        page[PAGE_SIZE - 1] = 9;
        storage.write_page(1, &page).unwrap();

        let mut back = [1; PAGE_SIZE];
        storage.read_page(0, &mut back).unwrap();
        assert!(back.iter().all(|&b| b == 0), "new pages are zeroed");
        storage.read_page(1, &mut back).unwrap();
        assert_eq!(back, page);

        assert!(storage.read_page(2, &mut back).is_err());
        assert!(storage.write_page(2, &page).is_err());
        storage.sync().unwrap();
    }

    #[test]
    fn memory_storage() {
        exercise(&mut MemoryStorage::new());
    }

    #[test]
    fn file_storage() {
        let path = crate::test_util::temp_path("storage");
        exercise(&mut FileStorage::open(&path).unwrap());
        let reopened = FileStorage::open(&path).unwrap();
        assert_eq!(reopened.page_count(), 2);
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }
}
