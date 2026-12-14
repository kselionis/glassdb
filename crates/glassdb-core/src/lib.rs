//! # glassdb-core
//!
//! The storage engine of GlassDB — a small relational database written from
//! scratch to be *seen through*. Every operation records a trace of what it
//! did (which nodes it visited, which nodes split or merged, which pages hit
//! or missed the cache) so that a UI can replay it step by step.
//!
//! Layers, bottom to top:
//!
//! 1. [`storage`]: an array of 4 KiB pages, in memory or in a file.
//! 2. [`buffer`]: an LRU cache of pages with dirty tracking and write-back.
//! 3. [`node`] and [`codec`]: the byte layout of tree nodes inside a page.
//! 4. [`btree`]: a B+tree whose nodes are pages.

pub mod btree;
pub mod buffer;
pub mod codec;
pub mod error;
pub mod node;
pub mod storage;

pub use btree::{BTree, Event, NodeId, NodeKind, NodeView, MAX_MAX_KEYS, MIN_MAX_KEYS};
pub use buffer::{BufferPool, FrameView, PoolEvent, PoolStats};
pub use codec::Codec;
pub use error::{Error, Result};
pub use storage::{FileStorage, MemoryStorage, PageId, Storage, PAGE_SIZE};

#[cfg(test)]
pub(crate) mod test_util {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A fresh path in the system temp directory.
    pub fn temp_path(name: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("glassdb-{name}-{}-{n}.db", std::process::id()))
    }
}
