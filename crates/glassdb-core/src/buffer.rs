//! The buffer pool: a fixed number of in-memory frames caching storage pages.
//!
//! Every page access goes through the pool. If the page is already in a frame
//! it is a *hit*; otherwise it is a *miss* and the page is read from storage
//! into a frame. When all frames are taken, the least recently used one is
//! *evicted*; if it was modified (*dirty*) it is first written back.
//!
//! Writes only touch the frame. Storage sees them on eviction, on
//! [`BufferPool::write_back`] or on [`BufferPool::flush`]. In GlassDB the
//! storage underneath is the write-ahead log (see [`crate::wal`]), so even a
//! page evicted in the middle of an operation cannot damage the data file.
//!
//! A multi-threaded pool would also *pin* frames while they are in use so
//! that they cannot be evicted underneath a reader. GlassDB is
//! single-threaded and copies data out of a frame before touching the pool
//! again, so it needs no pins yet.

use std::collections::HashMap;
use std::io;

use crate::storage::{Page, PageId, Storage, PAGE_SIZE};

/// Index of a frame in the pool.
pub type FrameId = usize;

/// Counters since the pool was created (or since [`BufferPool::reset_stats`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct PoolStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub disk_reads: u64,
    pub disk_writes: u64,
}

/// One thing the pool did, recorded so that a UI can show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "camelCase"))]
pub enum PoolEvent {
    /// `page` was already cached in `frame`.
    Hit { page: PageId, frame: FrameId },
    /// `page` was not cached and was loaded into `frame`.
    Miss { page: PageId, frame: FrameId },
    /// `page` was thrown out of `frame` to make room, and written back to
    /// storage first if it was `dirty`.
    Evict {
        page: PageId,
        frame: FrameId,
        dirty: bool,
    },
}

/// The state of one frame, for visualisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct FrameView {
    pub frame: FrameId,
    pub page: Option<PageId>,
    pub dirty: bool,
}

struct Frame {
    page: Option<PageId>,
    data: Box<Page>,
    dirty: bool,
    last_used: u64,
}

impl Frame {
    fn empty() -> Self {
        Frame {
            page: None,
            data: Box::new([0; PAGE_SIZE]),
            dirty: false,
            last_used: 0,
        }
    }
}

/// An LRU page cache in front of a [`Storage`].
pub struct BufferPool<S> {
    storage: S,
    frames: Vec<Frame>,
    table: HashMap<PageId, FrameId>,
    clock: u64,
    stats: PoolStats,
    events: Vec<PoolEvent>,
}

impl<S: Storage> BufferPool<S> {
    /// Creates a pool of `frames` frames (at least one) over `storage`.
    pub fn new(storage: S, frames: usize) -> Self {
        assert!(frames > 0, "a buffer pool needs at least one frame");
        Self {
            storage,
            frames: (0..frames).map(|_| Frame::empty()).collect(),
            table: HashMap::new(),
            clock: 0,
            stats: PoolStats::default(),
            events: Vec::new(),
        }
    }

    /// Returns the contents of page `id`, loading it if needed.
    pub fn read(&mut self, id: PageId) -> io::Result<&Page> {
        let f = self.fetch(id, true)?;
        Ok(&self.frames[f].data)
    }

    /// Replaces the contents of page `id` with `data`, zero-padded to a full
    /// page. The page is marked dirty; storage is updated later.
    pub fn write(&mut self, id: PageId, data: &[u8]) -> io::Result<()> {
        assert!(data.len() <= PAGE_SIZE, "data larger than a page");
        // The whole page is overwritten, so there is no need to read it first.
        let f = self.fetch(id, false)?;
        let frame = &mut self.frames[f];
        frame.data[..data.len()].copy_from_slice(data);
        frame.data[data.len()..].fill(0);
        frame.dirty = true;
        Ok(())
    }

    /// Appends a new zeroed page to storage and returns its id.
    pub fn allocate(&mut self) -> io::Result<PageId> {
        self.storage.allocate()
    }

    /// Reads page `id` without touching the cache, the statistics or the
    /// event log. For inspection only.
    pub fn peek(&mut self, id: PageId) -> io::Result<Box<Page>> {
        if let Some(&f) = self.table.get(&id) {
            return Ok(self.frames[f].data.clone());
        }
        let mut page = Box::new([0; PAGE_SIZE]);
        self.storage.read_page(id, &mut page)?;
        Ok(page)
    }

    /// Writes every dirty frame back to storage, without syncing it.
    pub fn write_back(&mut self) -> io::Result<()> {
        for frame in &mut self.frames {
            if let (Some(page), true) = (frame.page, frame.dirty) {
                self.storage.write_page(page, &frame.data)?;
                self.stats.disk_writes += 1;
                frame.dirty = false;
            }
        }
        Ok(())
    }

    /// Writes every dirty frame back and syncs storage.
    pub fn flush(&mut self) -> io::Result<()> {
        self.write_back()?;
        self.storage.sync()
    }

    /// Empties every frame without writing anything back.
    pub fn discard(&mut self) {
        self.frames.fill_with(Frame::empty);
        self.table.clear();
    }

    pub fn storage(&self) -> &S {
        &self.storage
    }

    pub fn storage_mut(&mut self) -> &mut S {
        &mut self.storage
    }

    /// Flushes, then replaces the frames with `frames` empty ones.
    pub fn resize(&mut self, frames: usize) -> io::Result<()> {
        assert!(frames > 0, "a buffer pool needs at least one frame");
        self.flush()?;
        self.frames = (0..frames).map(|_| Frame::empty()).collect();
        self.table.clear();
        Ok(())
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn page_count(&self) -> u32 {
        self.storage.page_count()
    }

    pub fn is_cached(&self, id: PageId) -> bool {
        self.table.contains_key(&id)
    }

    pub fn frames(&self) -> Vec<FrameView> {
        self.frames
            .iter()
            .enumerate()
            .map(|(frame, f)| FrameView {
                frame,
                page: f.page,
                dirty: f.dirty,
            })
            .collect()
    }

    pub fn stats(&self) -> PoolStats {
        self.stats
    }

    pub fn reset_stats(&mut self) {
        self.stats = PoolStats::default();
    }

    /// Events recorded since the last [`Self::clear_events`].
    pub fn events(&self) -> &[PoolEvent] {
        &self.events
    }

    pub fn clear_events(&mut self) {
        self.events.clear();
    }

    /// Finds or loads page `id` and returns its frame. With `load == false`
    /// a miss skips the storage read because the caller overwrites the page.
    fn fetch(&mut self, id: PageId, load: bool) -> io::Result<FrameId> {
        self.clock += 1;
        if let Some(&f) = self.table.get(&id) {
            self.frames[f].last_used = self.clock;
            self.stats.hits += 1;
            self.events.push(PoolEvent::Hit { page: id, frame: f });
            return Ok(f);
        }

        self.stats.misses += 1;
        let f = self.victim()?;
        let frame = &mut self.frames[f];
        if load {
            self.storage.read_page(id, &mut frame.data)?;
            self.stats.disk_reads += 1;
        }
        frame.page = Some(id);
        frame.dirty = false;
        frame.last_used = self.clock;
        self.table.insert(id, f);
        self.events.push(PoolEvent::Miss { page: id, frame: f });
        Ok(f)
    }

    /// Picks a free frame, or evicts the least recently used one.
    fn victim(&mut self) -> io::Result<FrameId> {
        if let Some(f) = self.frames.iter().position(|f| f.page.is_none()) {
            return Ok(f);
        }
        let (f, frame) = self
            .frames
            .iter_mut()
            .enumerate()
            .min_by_key(|(_, frame)| frame.last_used)
            .expect("pool has at least one frame");
        let page = frame.page.expect("full frames hold a page");
        if frame.dirty {
            // If this fails the frame stays as it was.
            self.storage.write_page(page, &frame.data)?;
            self.stats.disk_writes += 1;
        }
        frame.page = None;
        self.table.remove(&page);
        self.stats.evictions += 1;
        self.events.push(PoolEvent::Evict {
            page,
            frame: f,
            dirty: frame.dirty,
        });
        frame.dirty = false;
        Ok(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::MemoryStorage;

    fn pool(pages: u32, frames: usize) -> BufferPool<MemoryStorage> {
        let mut storage = MemoryStorage::new();
        for i in 0..pages {
            storage.allocate().unwrap();
            let mut page = [0; PAGE_SIZE];
            page[0] = i as u8;
            storage.write_page(i, &page).unwrap();
        }
        BufferPool::new(storage, frames)
    }

    #[test]
    fn hits_and_misses() {
        let mut p = pool(3, 2);
        assert_eq!(p.read(0).unwrap()[0], 0);
        assert_eq!(p.read(1).unwrap()[0], 1);
        assert_eq!(p.read(0).unwrap()[0], 0);
        let s = p.stats();
        assert_eq!((s.hits, s.misses, s.disk_reads, s.evictions), (1, 2, 2, 0));
    }

    #[test]
    fn evicts_least_recently_used() {
        let mut p = pool(3, 2);
        p.read(0).unwrap();
        p.read(1).unwrap();
        p.read(0).unwrap(); // 1 is now the least recently used
        p.read(2).unwrap();
        assert!(p.is_cached(0));
        assert!(!p.is_cached(1));
        assert!(p.is_cached(2));
        assert!(p.events().contains(&PoolEvent::Evict {
            page: 1,
            frame: 1,
            dirty: false
        }));
    }

    #[test]
    fn dirty_pages_are_written_back_on_eviction() {
        let mut p = pool(3, 1);
        p.write(0, &[42]).unwrap();
        assert_eq!(p.stats().disk_writes, 0, "writes stay in the frame");
        p.read(1).unwrap(); // evicts page 0
        assert_eq!(p.stats().disk_writes, 1);
        assert_eq!(p.read(0).unwrap()[0], 42, "the write survived eviction");
    }

    #[test]
    fn write_pads_with_zeros_and_skips_the_read() {
        let mut p = pool(1, 1);
        p.write(0, &[1, 2]).unwrap();
        assert_eq!(p.stats().disk_reads, 0);
        let page = p.read(0).unwrap();
        assert_eq!(&page[..3], &[1, 2, 0]);
    }

    #[test]
    fn flush_and_peek() {
        let mut p = pool(2, 2);
        p.write(1, &[9]).unwrap();
        p.clear_events();
        let before = p.stats();
        assert_eq!(p.peek(1).unwrap()[0], 9, "peek sees cached data");
        assert_eq!(p.peek(0).unwrap()[0], 0, "peek reads uncached pages");
        assert_eq!(p.stats(), before);
        assert!(p.events().is_empty());
        assert!(!p.is_cached(0));

        p.flush().unwrap();
        assert_eq!(p.stats().disk_writes, 1);
        assert!(p.frames().iter().all(|f| !f.dirty));
        p.flush().unwrap();
        assert_eq!(p.stats().disk_writes, 1, "clean frames are not rewritten");
    }

    #[test]
    fn resize_keeps_data() {
        let mut p = pool(2, 2);
        p.write(1, &[5]).unwrap();
        p.resize(1).unwrap();
        assert_eq!(p.frame_count(), 1);
        assert!(!p.is_cached(1));
        assert_eq!(p.read(1).unwrap()[0], 5);
    }
}
