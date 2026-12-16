//! Byte storage for the write-ahead log.
//!
//! A [`Log`] is a growable array of bytes. It knows nothing about records;
//! that is the job of [`crate::wal`].

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub trait Log {
    /// Length in bytes.
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fills `buf` with the bytes starting at `offset`.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()>;

    /// Writes `bytes` at `offset`, which is at most the current length,
    /// growing the log if needed.
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()>;

    /// Shortens the log to `len` bytes.
    fn truncate(&mut self, len: u64) -> io::Result<()>;

    /// Makes every change so far durable.
    fn sync(&mut self) -> io::Result<()>;
}

/// A log kept in memory.
#[derive(Debug, Default, Clone)]
pub struct MemoryLog {
    bytes: Vec<u8>,
}

impl MemoryLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl From<Vec<u8>> for MemoryLog {
    fn from(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }
}

impl Log for MemoryLog {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let start = offset as usize;
        let bytes = self
            .bytes
            .get(start..start + buf.len())
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(bytes);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let start = offset as usize;
        let end = start + bytes.len();
        if end > self.bytes.len() {
            self.bytes.resize(end, 0);
        }
        self.bytes[start..end].copy_from_slice(bytes);
        Ok(())
    }

    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.bytes.truncate(len as usize);
        Ok(())
    }

    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A log kept in a file.
#[derive(Debug)]
pub struct FileLog {
    file: File,
    len: u64,
}

impl FileLog {
    /// Opens `path`, creating an empty file if it does not exist.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let len = file.metadata()?.len();
        Ok(Self { file, len })
    }
}

impl Log for FileLog {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(buf)
    }

    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(bytes)?;
        self.len = self.len.max(offset + bytes.len() as u64);
        Ok(())
    }

    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.file.set_len(len)?;
        self.len = len;
        Ok(())
    }

    fn sync(&mut self) -> io::Result<()> {
        self.file.sync_data()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exercise(log: &mut impl Log) {
        assert!(log.is_empty());
        log.write_at(0, b"hello").unwrap();
        log.write_at(3, b"p me").unwrap();
        assert_eq!(log.len(), 7);
        let mut buf = [0; 7];
        log.read_at(0, &mut buf).unwrap();
        assert_eq!(&buf, b"help me");
        assert!(log.read_at(1, &mut buf).is_err());
        log.truncate(4).unwrap();
        log.sync().unwrap();
        assert_eq!(log.len(), 4);
    }

    #[test]
    fn memory_log() {
        exercise(&mut MemoryLog::new());
    }

    #[test]
    fn file_log() {
        let path = crate::test_util::temp_path("log");
        exercise(&mut FileLog::open(&path).unwrap());
        assert_eq!(FileLog::open(&path).unwrap().len(), 4);
        std::fs::remove_file(path).unwrap();
    }
}
