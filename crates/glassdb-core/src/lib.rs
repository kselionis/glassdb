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
//! 2. [`wal`]: a write-ahead log (on top of [`log`]) that makes groups of page
//!    writes atomic and durable.
//! 3. [`buffer`]: an LRU cache of pages with dirty tracking and write-back.
//! 4. [`node`] and [`codec`]: the byte layout of tree nodes inside a page.
//! 5. [`btree`]: a B+tree whose nodes are pages.

pub mod btree;
pub mod buffer;
pub mod codec;
pub mod error;
pub mod log;
pub mod node;
pub mod storage;
pub mod wal;

pub use btree::{BTree, Event, FileBTree, NodeId, NodeKind, NodeView, MAX_MAX_KEYS, MIN_MAX_KEYS};
pub use buffer::{BufferPool, FrameView, PoolEvent, PoolStats};
pub use codec::Codec;
pub use error::{Error, Result};
pub use log::{FileLog, Log, MemoryLog};
pub use storage::{FileStorage, MemoryStorage, PageId, Storage, PAGE_SIZE};
pub use wal::{LogRecord, RecordKind, RecoveryReport, Wal};

/// Compiles the examples in the README.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct Readme;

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
