//! The write-ahead log: atomic, durable groups of page writes.
//!
//! [`Wal`] is a [`Storage`] that wraps the real one (the *data file*) and a
//! [`Log`]. Page writes never touch the data file directly:
//!
//! * **Write**: the new page image is appended to the log.
//! * **Read**: the newest image in the log wins; otherwise the data file is
//!   read.
//! * **Commit**: a commit record is appended and the log is synced. From then
//!   on, everything written since the previous commit survives a crash.
//! * **Rollback**: everything since the last commit is forgotten.
//! * **Checkpoint**: committed images are copied into the data file, which is
//!   synced, and only then is the log emptied. A crash half-way is harmless:
//!   the log is still complete, so the copy is simply done again.
//!
//! Because uncommitted pages only ever reach the log, recovery never has to
//! undo anything. It scans the log from the start, stops at the first record
//! that is torn or corrupt, and keeps what precedes the last commit record.
//!
//! ```text
//! log record
//!   checksum    u32   CRC-32 of everything below, continued from the
//!                     previous record's checksum
//!   lsn         u64   log sequence number, increasing by one
//!   kind        u8    1 = page image, 2 = commit
//!   argument    u32   page number, or number of pages in the database
//!   length n    u16
//!   n bytes           the page, without its trailing zeros
//! ```
//!
//! Chaining the checksums means a record is only valid after exactly the
//! records it was written after, so leftovers of a rolled-back transaction
//! can never be mistaken for part of a newer one.

use std::collections::HashMap;
use std::io;

use crate::log::Log;
use crate::storage::{Page, PageId, Storage, PAGE_SIZE};

/// Bytes before the page image in a log record.
pub const RECORD_HEADER_LEN: usize = 4 + 8 + 1 + 4 + 2;

const KIND_PAGE: u8 = 1;
const KIND_COMMIT: u8 = 2;

/// Checksum "before" the first record.
const SEED: u32 = crc32(0, b"GLASSWAL");

const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// CRC-32 (the zlib one) of `bytes`, continuing from an earlier `crc`.
const fn crc32(crc: u32, bytes: &[u8]) -> u32 {
    let mut crc = !crc;
    let mut i = 0;
    while i < bytes.len() {
        crc = (crc >> 8) ^ CRC_TABLE[((crc ^ bytes[i] as u32) & 0xff) as usize];
        i += 1;
    }
    !crc
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "camelCase"))]
pub enum RecordKind {
    /// A new image of `page`.
    Page { page: PageId },
    /// Everything before this record is committed; the database then had
    /// `pages` pages.
    Commit { pages: u32 },
}

/// Where a record is in the log and what it says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct LogRecord {
    pub lsn: u64,
    /// Position of the record in the log.
    pub offset: u64,
    /// Size of the record in bytes, header included.
    pub size: usize,
    pub kind: RecordKind,
}

/// What recovery found when the log was opened.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct RecoveryReport {
    /// Size of the log in bytes.
    pub log_bytes: u64,
    /// Committed transactions recovered.
    pub transactions: usize,
    /// Distinct pages whose newest version came from the log.
    pub pages: usize,
    /// Intact records thrown away because no commit record followed them.
    pub uncommitted_records: usize,
    /// Bytes at the end that were not an intact record.
    pub torn_bytes: u64,
}

/// What a commit wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitInfo {
    pub lsn: u64,
    /// Distinct pages changed by the transaction.
    pub pages: usize,
}

/// The end of the log: where the next record goes and what it continues from.
#[derive(Debug, Clone, Copy)]
struct Tail {
    offset: u64,
    lsn: u64,
    crc: u32,
    page_count: u32,
    records: usize,
}

/// Crash-safe storage: a data file plus a write-ahead log.
pub struct Wal<S, L> {
    data: S,
    log: L,
    /// Newest committed image of each logged page.
    committed: HashMap<PageId, LogRecord>,
    /// Newest image of each page written by the current transaction.
    pending: HashMap<PageId, LogRecord>,
    records: Vec<LogRecord>,
    tail: Tail,
    last_commit: Tail,
    recovery: RecoveryReport,
}

impl<S: Storage, L: Log> Wal<S, L> {
    /// Opens the log and recovers every committed transaction in it.
    pub fn open(data: S, mut log: L) -> io::Result<Self> {
        if data.page_count() == 0 {
            // A database is checkpointed right after it is created, so this
            // log is either from an unfinished creation or from another file.
            log.truncate(0)?;
        }
        let start = Tail {
            offset: 0,
            lsn: 1,
            crc: SEED,
            page_count: data.page_count(),
            records: 0,
        };
        let mut wal = Self {
            data,
            log,
            committed: HashMap::new(),
            pending: HashMap::new(),
            records: Vec::new(),
            tail: start,
            last_commit: start,
            recovery: RecoveryReport::default(),
        };
        wal.recover()?;
        Ok(wal)
    }

    fn recover(&mut self) -> io::Result<()> {
        let log_bytes = self.log.len();
        let mut transactions = 0;
        while let Some((record, crc)) = self.read_record()? {
            self.advance(record, crc);
            match record.kind {
                RecordKind::Page { page } => {
                    self.pending.insert(page, record);
                }
                RecordKind::Commit { pages } => {
                    self.tail.page_count = pages;
                    self.seal();
                    transactions += 1;
                }
            }
        }
        self.recovery = RecoveryReport {
            log_bytes,
            transactions,
            pages: self.committed.len(),
            uncommitted_records: self.records.len() - self.last_commit.records,
            torn_bytes: log_bytes - self.tail.offset,
        };
        if log_bytes > self.last_commit.offset {
            self.log.truncate(self.last_commit.offset)?;
            self.log.sync()?;
        }
        self.reset_to_last_commit();
        Ok(())
    }

    /// Reads the record at the tail, or returns `None` if there is no intact
    /// record there.
    fn read_record(&mut self) -> io::Result<Option<(LogRecord, u32)>> {
        let left = self.log.len() - self.tail.offset;
        if left < RECORD_HEADER_LEN as u64 {
            return Ok(None);
        }
        let mut header = [0; RECORD_HEADER_LEN];
        self.log.read_at(self.tail.offset, &mut header)?;
        let checksum = u32::from_le_bytes(header[0..4].try_into().unwrap());
        let lsn = u64::from_le_bytes(header[4..12].try_into().unwrap());
        let argument = u32::from_le_bytes(header[13..17].try_into().unwrap());
        let len = u16::from_le_bytes(header[17..19].try_into().unwrap()) as usize;
        let size = RECORD_HEADER_LEN + len;
        if len > PAGE_SIZE || left < size as u64 {
            return Ok(None);
        }
        let mut body = vec![0; len];
        self.log
            .read_at(self.tail.offset + RECORD_HEADER_LEN as u64, &mut body)?;
        let crc = crc32(crc32(self.tail.crc, &header[4..]), &body);
        // The first record may have any number: a checkpoint empties the log
        // without restarting the count.
        let expected = self.records.is_empty() || lsn == self.tail.lsn;
        if crc != checksum || !expected {
            return Ok(None);
        }
        let kind = match header[12] {
            KIND_PAGE => RecordKind::Page { page: argument },
            KIND_COMMIT => RecordKind::Commit { pages: argument },
            _ => return Ok(None),
        };
        let record = LogRecord {
            lsn,
            offset: self.tail.offset,
            size,
            kind,
        };
        Ok(Some((record, crc)))
    }

    fn append(&mut self, kind: RecordKind, body: &[u8]) -> io::Result<LogRecord> {
        let (tag, argument) = match kind {
            RecordKind::Page { page } => (KIND_PAGE, page),
            RecordKind::Commit { pages } => (KIND_COMMIT, pages),
        };
        let mut bytes = vec![0; 4];
        bytes.extend_from_slice(&self.tail.lsn.to_le_bytes());
        bytes.push(tag);
        bytes.extend_from_slice(&argument.to_le_bytes());
        bytes.extend_from_slice(&(body.len() as u16).to_le_bytes());
        bytes.extend_from_slice(body);
        let crc = crc32(self.tail.crc, &bytes[4..]);
        bytes[..4].copy_from_slice(&crc.to_le_bytes());

        let record = LogRecord {
            lsn: self.tail.lsn,
            offset: self.tail.offset,
            size: bytes.len(),
            kind,
        };
        // The tail only moves once the write succeeded, so a failed write is
        // overwritten by the next one.
        self.log.write_at(self.tail.offset, &bytes)?;
        self.advance(record, crc);
        Ok(record)
    }

    fn advance(&mut self, record: LogRecord, crc: u32) {
        self.records.push(record);
        self.tail.offset += record.size as u64;
        self.tail.lsn = record.lsn + 1;
        self.tail.crc = crc;
        self.tail.records += 1;
    }

    /// Marks everything up to the tail as committed.
    fn seal(&mut self) {
        self.committed.extend(self.pending.drain());
        self.last_commit = self.tail;
    }

    fn reset_to_last_commit(&mut self) {
        self.pending.clear();
        self.tail = self.last_commit;
        self.records.truncate(self.tail.records);
    }

    /// Atomically makes every write since the last commit durable. Returns
    /// `None` if there were none. After an error, call [`Self::rollback`].
    pub fn commit(&mut self) -> io::Result<Option<CommitInfo>> {
        if self.pending.is_empty() && self.tail.page_count == self.last_commit.page_count {
            return Ok(None);
        }
        let pages = self.pending.len();
        let record = self.append(
            RecordKind::Commit {
                pages: self.tail.page_count,
            },
            &[],
        )?;
        self.log.sync()?;
        self.seal();
        Ok(Some(CommitInfo {
            lsn: record.lsn,
            pages,
        }))
    }

    /// Forgets every write since the last commit.
    ///
    /// If a commit failed while syncing, its record may already be on disk.
    /// Truncating the log removes it, but should that fail too and the
    /// process die before the next commit, the transaction can reappear.
    pub fn rollback(&mut self) {
        self.reset_to_last_commit();
        let _ = self.log.truncate(self.tail.offset);
    }

    /// Copies committed pages into the data file and empties the log. Must
    /// not be called in the middle of a transaction. If it fails, nothing is
    /// lost and it can be retried.
    pub fn checkpoint(&mut self) -> io::Result<()> {
        assert!(self.pending.is_empty(), "checkpoint inside a transaction");
        if self.records.is_empty() {
            return Ok(());
        }
        while self.data.page_count() < self.last_commit.page_count {
            self.data.allocate()?;
        }
        let mut images: Vec<_> = self.committed.iter().map(|(&p, &r)| (p, r)).collect();
        images.sort_unstable_by_key(|&(page, _)| page);
        let mut buf = [0; PAGE_SIZE];
        for (page, record) in images {
            read_image(&mut self.log, record, &mut buf)?;
            self.data.write_page(page, &buf)?;
        }
        self.data.sync()?;

        // The data file is complete: the log is no longer needed.
        self.log.truncate(0)?;
        self.committed.clear();
        self.records.clear();
        self.tail = Tail {
            offset: 0,
            crc: SEED,
            records: 0,
            ..self.tail
        };
        self.last_commit = self.tail;
        self.log.sync()
    }

    /// Records currently in the log, oldest first.
    pub fn records(&self) -> &[LogRecord] {
        &self.records
    }

    /// Size of the log in bytes.
    pub fn log_len(&self) -> u64 {
        self.tail.offset
    }

    /// Pages whose newest committed version is only in the log, sorted.
    pub fn logged_pages(&self) -> Vec<PageId> {
        let mut pages: Vec<_> = self.committed.keys().copied().collect();
        pages.sort_unstable();
        pages
    }

    /// What recovery found when this log was opened.
    pub fn recovery(&self) -> RecoveryReport {
        self.recovery
    }

    /// The data file, as of the last checkpoint.
    pub fn data(&self) -> &S {
        &self.data
    }

    pub fn log(&self) -> &L {
        &self.log
    }
}

fn read_image(log: &mut impl Log, record: LogRecord, buf: &mut Page) -> io::Result<()> {
    let len = record.size - RECORD_HEADER_LEN;
    log.read_at(record.offset + RECORD_HEADER_LEN as u64, &mut buf[..len])?;
    buf[len..].fill(0);
    Ok(())
}

impl<S: Storage, L: Log> Storage for Wal<S, L> {
    fn page_count(&self) -> u32 {
        self.tail.page_count
    }

    fn read_page(&mut self, id: PageId, buf: &mut Page) -> io::Result<()> {
        if let Some(&record) = self.pending.get(&id).or_else(|| self.committed.get(&id)) {
            return read_image(&mut self.log, record, buf);
        }
        if id >= self.data.page_count() && id < self.tail.page_count {
            buf.fill(0); // allocated but never written
            return Ok(());
        }
        self.data.read_page(id, buf)
    }

    fn write_page(&mut self, id: PageId, buf: &Page) -> io::Result<()> {
        if id >= self.tail.page_count {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("page {id} is out of range"),
            ));
        }
        let used = buf.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        let record = self.append(RecordKind::Page { page: id }, &buf[..used])?;
        self.pending.insert(id, record);
        Ok(())
    }

    /// Reserves a page number. The data file grows at the next checkpoint.
    fn allocate(&mut self) -> io::Result<PageId> {
        let id = self.tail.page_count;
        self.tail.page_count += 1;
        Ok(id)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.log.sync()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::MemoryLog;
    use crate::storage::MemoryStorage;

    type MemWal = Wal<MemoryStorage, MemoryLog>;

    fn page(byte: u8) -> Page {
        let mut p = [0; PAGE_SIZE];
        p[..10].fill(byte);
        p
    }

    fn read(wal: &mut MemWal, id: PageId) -> u8 {
        let mut p = [0; PAGE_SIZE];
        wal.read_page(id, &mut p).unwrap();
        p[0]
    }

    /// A two-page database holding 1 and 2, already checkpointed.
    fn fresh() -> MemWal {
        let mut wal = Wal::open(MemoryStorage::new(), MemoryLog::new()).unwrap();
        for byte in [1, 2] {
            let id = wal.allocate().unwrap();
            wal.write_page(id, &page(byte)).unwrap();
        }
        wal.commit().unwrap();
        wal.checkpoint().unwrap();
        wal
    }

    fn crash(wal: &MemWal) -> MemWal {
        Wal::open(wal.data.clone(), wal.log.clone()).unwrap()
    }

    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(crc32(0, b"12345"), b"6789"), 0xCBF4_3926);
    }

    #[test]
    fn committed_writes_survive_a_crash() {
        let mut wal = fresh();
        wal.write_page(0, &page(7)).unwrap();
        let info = wal.commit().unwrap().unwrap();
        assert_eq!(info.pages, 1);
        assert_eq!(wal.commit().unwrap(), None, "nothing new to commit");

        let mut data = wal.data.clone();
        let mut raw = [0; PAGE_SIZE];
        data.read_page(0, &mut raw).unwrap();
        assert_eq!(raw[0], 1, "the data file is untouched until a checkpoint");

        let mut back = crash(&wal);
        assert_eq!((read(&mut back, 0), read(&mut back, 1)), (7, 2));
        assert_eq!(back.recovery().transactions, 1);
        assert_eq!(back.logged_pages(), [0]);
    }

    #[test]
    fn uncommitted_writes_do_not() {
        let mut wal = fresh();
        wal.write_page(0, &page(7)).unwrap();
        assert_eq!(read(&mut wal, 0), 7, "visible to the transaction itself");
        let mut back = crash(&wal);
        assert_eq!(read(&mut back, 0), 1);
        assert_eq!(back.recovery().uncommitted_records, 1);
        assert_eq!(back.log_len(), 0);
    }

    #[test]
    fn rollback_forgets_writes_and_allocations() {
        let mut wal = fresh();
        let id = wal.allocate().unwrap();
        wal.write_page(id, &page(3)).unwrap();
        wal.write_page(0, &page(7)).unwrap();
        wal.rollback();
        assert_eq!(wal.page_count(), 2);
        assert_eq!(read(&mut wal, 0), 1);
        wal.write_page(1, &page(9)).unwrap();
        wal.commit().unwrap();
        let mut back = crash(&wal);
        assert_eq!((read(&mut back, 0), read(&mut back, 1)), (1, 9));
    }

    #[test]
    fn leftovers_of_a_failed_transaction_are_not_adopted() {
        let mut wal = fresh();
        // Transaction A is fully on disk when it is rolled back...
        wal.write_page(0, &page(7)).unwrap();
        wal.write_page(1, &page(7)).unwrap();
        wal.append(RecordKind::Commit { pages: 2 }, &[]).unwrap();
        let old = wal.log.bytes().to_vec();
        wal.rollback();
        // ...and B, with records of the same size, overwrites all but A's
        // commit record before the crash.
        wal.write_page(0, &page(8)).unwrap();
        wal.write_page(1, &page(8)).unwrap();
        let mut bytes = wal.log.bytes().to_vec();
        bytes.extend_from_slice(&old[bytes.len()..]);
        let mut back = Wal::open(wal.data.clone(), MemoryLog::from(bytes)).unwrap();
        assert_eq!((read(&mut back, 0), read(&mut back, 1)), (1, 2));
        assert_eq!(back.recovery().torn_bytes, RECORD_HEADER_LEN as u64);
    }

    #[test]
    fn a_flipped_bit_ends_the_log() {
        let mut wal = fresh();
        wal.write_page(0, &page(7)).unwrap();
        wal.commit().unwrap();
        let first = wal.log_len() as usize;
        wal.write_page(0, &page(8)).unwrap();
        wal.commit().unwrap();
        for i in 0..wal.log.bytes().len() {
            let mut bytes = wal.log.bytes().to_vec();
            bytes[i] ^= 0x10;
            let mut back = Wal::open(wal.data.clone(), MemoryLog::from(bytes)).unwrap();
            assert_eq!(read(&mut back, 0), if i < first { 1 } else { 7 });
        }
    }

    #[test]
    fn checkpoint_moves_pages_to_the_data_file() {
        let mut wal = fresh();
        let id = wal.allocate().unwrap();
        wal.write_page(id, &page(3)).unwrap();
        wal.write_page(0, &page(7)).unwrap();
        wal.commit().unwrap();
        let lsn = wal.records().last().unwrap().lsn;
        wal.checkpoint().unwrap();
        assert_eq!(wal.log_len(), 0);
        assert!(wal.records().is_empty() && wal.logged_pages().is_empty());
        assert_eq!(wal.data.page_count(), 3);

        wal.write_page(1, &page(9)).unwrap();
        wal.commit().unwrap();
        assert!(wal.records()[0].lsn > lsn, "numbering continues");
        let mut back = crash(&wal);
        let got = [0, 1, 2].map(|i| read(&mut back, i));
        assert_eq!(got, [7, 9, 3]);
    }
}
