//! A paged B+tree that explains itself.
//!
//! * Keys are kept sorted inside every node.
//! * Internal nodes hold only separator keys and child pointers: for a
//!   separator `s`, everything in the left subtree is `< s` and everything in
//!   the right subtree is `>= s`.
//! * Leaves hold the key/value pairs and are chained left-to-right with a
//!   `next` pointer, so range scans never climb back up the tree.
//! * Every non-root node holds between `max_keys / 2` and `max_keys` keys.
//!   Inserting past the maximum *splits* a node; deleting below the minimum
//!   *borrows* from a sibling or *merges* with one.
//!
//! Every node lives in its own page (see [`crate::node`] for the byte
//! layout), and every node access goes through the [`BufferPool`]. A node id
//! *is* a page number. Freed pages go on a free list and are reused.
//!
//! Below the pool sits the write-ahead log ([`crate::wal`]). Every insert and
//! remove is a transaction: all the pages it changed become durable together,
//! or none of them do.

use std::marker::PhantomData;
use std::mem;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::Path;

use crate::buffer::BufferPool;
use crate::codec::Codec;
use crate::error::{Error, Result};
use crate::log::{FileLog, Log, MemoryLog};
use crate::node::{decode_free, encode_free, Header, Node, NODE_HEADER_LEN};
use crate::storage::{FileStorage, MemoryStorage, PageId, Storage, PAGE_SIZE};
use crate::wal::Wal;

/// A node's id, which is the number of the page it lives in.
pub type NodeId = PageId;

/// The smallest supported `max_keys`. With fewer than 3 keys per node a split
/// could leave a node below the minimum fill.
pub const MIN_MAX_KEYS: usize = 3;

/// The largest supported `max_keys`. Larger nodes leave too little room per
/// entry in a 4 KiB page.
pub const MAX_MAX_KEYS: usize = 255;

/// Buffer pool size used by [`BTree::new`].
pub const DEFAULT_POOL_FRAMES: usize = 64;

/// Log size in bytes that triggers a checkpoint by default.
pub const DEFAULT_AUTO_CHECKPOINT: u64 = 1 << 20;

const HEADER_PAGE: PageId = 0;

/// One step of an operation, recorded so that it can be replayed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "camelCase"))]
pub enum Event<K> {
    /// The operation descended into this node.
    Visit { node: NodeId },
    /// A lookup found its key in this leaf.
    Found { node: NodeId },
    /// A lookup or removal reached this leaf and the key was not there.
    NotFound { node: NodeId },
    /// A new key was inserted into this leaf.
    Inserted { node: NodeId },
    /// An existing key's value was replaced in this leaf.
    Updated { node: NodeId },
    /// A key was removed from this leaf.
    Removed { node: NodeId },
    /// `left` overflowed and was split; its upper half moved to the new node
    /// `right`, and `separator` was pushed up into the parent.
    Split {
        left: NodeId,
        right: NodeId,
        separator: K,
    },
    /// The root split, so a new root was created: the tree grew one level.
    NewRoot { root: NodeId },
    /// `to` underflowed and took one key from its left sibling `from`.
    BorrowFromLeft { from: NodeId, to: NodeId },
    /// `to` underflowed and took one key from its right sibling `from`.
    BorrowFromRight { from: NodeId, to: NodeId },
    /// Two siblings were too small to lend, so `removed` was merged into
    /// `into` and its page freed.
    Merge { into: NodeId, removed: NodeId },
    /// The root was left with a single child, which became the new root: the
    /// tree shrank one level.
    RootCollapsed { old: NodeId, new: NodeId },
    /// A range scan read this leaf.
    ScanLeaf { node: NodeId },
    /// The `pages` changed pages were logged, followed by commit record
    /// `lsn`, and the log was synced.
    Commit { lsn: u64, pages: usize },
}

/// Whether a node is internal or a leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub enum NodeKind {
    Internal,
    Leaf,
}

/// A read-only picture of one node, for visualisation and debugging.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct NodeView<K> {
    pub id: NodeId,
    pub kind: NodeKind,
    pub keys: Vec<K>,
    pub children: Vec<NodeId>,
    pub next: Option<NodeId>,
}

/// A B+tree map from `K` to `V`, stored in pages of `S`, that records a
/// trace of every operation.
///
/// When a call that changes the tree returns `Ok`, the change is durable: it
/// is in the write-ahead log and will be there after a crash. There is no
/// need to close a tree. [`BTree::checkpoint`] moves logged changes into the
/// data file; it runs by itself when the log grows large.
pub struct BTree<K, V, S = MemoryStorage, L = MemoryLog> {
    pool: BufferPool<Wal<S, L>>,
    header: Header,
    trace: Vec<Event<K>>,
    in_transaction: bool,
    /// An operation of the current transaction failed half-way.
    failed: bool,
    auto_checkpoint: Option<u64>,
    _values: PhantomData<fn() -> V>,
}

/// A [`BTree`] stored in files.
pub type FileBTree<K, V> = BTree<K, V, FileStorage, FileLog>;

/// A node that split: the separator to push up and the new right sibling.
type Split<K> = Option<(K, NodeId)>;

/// What [`BTree::remove_from`] reports back to the parent.
struct Removed<V> {
    value: V,
    keys_left: usize,
    first_child: Option<NodeId>,
}

/// Index of the child to follow for `key` in an internal node.
fn child_index<K: Ord>(keys: &[K], key: &K) -> usize {
    keys.partition_point(|k| k <= key)
}

impl<K: Codec + Ord + Clone, V: Codec> BTree<K, V> {
    /// Creates an empty in-memory tree whose nodes hold at most `max_keys`
    /// keys.
    pub fn new(max_keys: usize) -> Result<Self> {
        Self::open(
            MemoryStorage::new(),
            MemoryLog::new(),
            max_keys,
            DEFAULT_POOL_FRAMES,
        )
    }
}

impl<K: Codec + Ord + Clone, V: Codec> FileBTree<K, V> {
    /// Opens the tree in the file at `path`, creating it if needed. Its
    /// write-ahead log is next to it, in `<path>-wal`; until a checkpoint the
    /// two files belong together.
    pub fn open_file(path: impl AsRef<Path>, max_keys: usize, pool_frames: usize) -> Result<Self> {
        let path = path.as_ref();
        let mut log_path = path.as_os_str().to_owned();
        log_path.push("-wal");
        let storage = FileStorage::open(path)?;
        let log = FileLog::open(log_path)?;
        // On Unix a new file's directory entry needs its own sync.
        #[cfg(unix)]
        {
            let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
            std::fs::File::open(dir.unwrap_or(Path::new(".")))?.sync_all()?;
        }
        Self::open(storage, log, max_keys, pool_frames)
    }
}

impl<K: Codec + Ord + Clone, V: Codec, S: Storage, L: Log> BTree<K, V, S, L> {
    /// Opens the tree stored in `storage` with a pool of `pool_frames`
    /// frames, first recovering whatever `log` holds. Empty storage gets a
    /// new tree with nodes of at most `max_keys` keys; otherwise `max_keys`
    /// is read from the header.
    pub fn open(storage: S, log: L, max_keys: usize, pool_frames: usize) -> Result<Self> {
        let is_new = storage.page_count() == 0;
        if is_new && !(MIN_MAX_KEYS..=MAX_MAX_KEYS).contains(&max_keys) {
            return Err(Error::MaxKeysOutOfRange {
                got: max_keys,
                min: MIN_MAX_KEYS,
                max: MAX_MAX_KEYS,
            });
        }
        let mut pool = BufferPool::new(Wal::open(storage, log)?, pool_frames);
        let header = if is_new {
            let header_page = pool.allocate()?;
            let root = pool.allocate()?;
            debug_assert_eq!((header_page, root), (HEADER_PAGE, 1));
            let header = Header {
                max_keys: max_keys as u32,
                root,
                free_head: 0,
                free_count: 0,
                len: 0,
            };
            pool.write(root, &Node::<K, V>::empty_leaf().encode())?;
            pool.write_back()?;
            let wal = pool.storage_mut();
            write_header(wal, &header)?;
            wal.commit()?;
            // `Wal::open` relies on new databases being checkpointed.
            wal.checkpoint()?;
            header
        } else {
            Header::decode(&pool.peek(HEADER_PAGE)?[..])?.ok_or(Error::NotADatabase)?
        };
        pool.reset_stats();
        pool.clear_events();
        Ok(Self {
            pool,
            header,
            trace: Vec::new(),
            in_transaction: false,
            failed: false,
            auto_checkpoint: Some(DEFAULT_AUTO_CHECKPOINT),
            _values: PhantomData,
        })
    }

    /// The most keys a node may hold.
    pub fn max_keys(&self) -> usize {
        self.header.max_keys as usize
    }

    /// The fewest keys a non-root node may hold.
    pub fn min_keys(&self) -> usize {
        self.max_keys() / 2
    }

    /// The largest encoded key + value size accepted, chosen so that a full
    /// node always fits in one page.
    pub fn max_entry_size(&self) -> usize {
        let max = self.max_keys();
        (PAGE_SIZE - NODE_HEADER_LEN - 4 * (max + 2)) / (max + 1)
    }

    /// Number of key/value pairs.
    pub fn len(&self) -> usize {
        self.header.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.header.len == 0
    }

    /// Id of the root node.
    pub fn root(&self) -> NodeId {
        self.header.root
    }

    /// Pages in storage, including the header and free pages.
    pub fn page_count(&self) -> u32 {
        self.pool.page_count()
    }

    /// Pages on the free list, waiting to be reused.
    pub fn free_pages(&self) -> u32 {
        self.header.free_count
    }

    /// Number of live nodes.
    pub fn node_count(&self) -> usize {
        (self.page_count() - 1 - self.header.free_count) as usize
    }

    /// The buffer pool, for its statistics, frames and events.
    pub fn pool(&self) -> &BufferPool<Wal<S, L>> {
        &self.pool
    }

    /// The write-ahead log, for its records and recovery report.
    pub fn wal(&self) -> &Wal<S, L> {
        self.pool.storage()
    }

    /// Replaces the buffer pool with an empty one of `frames` frames.
    pub fn set_pool_frames(&mut self, frames: usize) -> Result<()> {
        self.pool.resize(frames)?;
        self.pool.clear_events();
        Ok(())
    }

    /// Zeroes the buffer pool's counters.
    pub fn reset_pool_stats(&mut self) {
        self.pool.reset_stats();
    }

    /// The steps taken by the most recent operation.
    pub fn trace(&self) -> &[Event<K>] {
        &self.trace
    }

    // ----- transactions --------------------------------------------------

    /// Runs `f` as one transaction: everything it changes becomes durable
    /// together when it returns `Ok`, with a single sync. If it returns `Err`
    /// or panics, all of it is undone.
    ///
    /// If an insert or remove fails for a reason such as an I/O error, the
    /// transaction is rolled back even if `f` ignores that error.
    pub fn transaction<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.in_transaction {
            return self.atomically(f);
        }
        let mut panic = None;
        let result = self.atomically(|tree| {
            tree.in_transaction = true;
            tree.failed = false;
            let result = catch_unwind(AssertUnwindSafe(|| f(tree)));
            tree.in_transaction = false;
            match result {
                Ok(Ok(_)) if tree.failed => Err(Error::TransactionAborted),
                Ok(result) => result,
                Err(payload) => {
                    panic = Some(payload);
                    Err(Error::TransactionAborted)
                }
            }
        });
        if let Some(payload) = panic {
            resume_unwind(payload);
        }
        result
    }

    /// Runs `f` and commits, or rolls back if either fails. Inside a
    /// transaction the commit is left to the transaction.
    fn atomically<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.in_transaction {
            let result = f(self);
            self.failed |= result.is_err();
            return result;
        }
        let before = self.header;
        let result = f(self).and_then(|value| {
            self.commit(&before)?;
            Ok(value)
        });
        if result.is_err() {
            self.header = before;
            self.pool.discard();
            self.pool.storage_mut().rollback();
        } else if self
            .auto_checkpoint
            .is_some_and(|limit| self.wal().log_len() >= limit)
        {
            // The change is already durable, so this is not its problem. The
            // next commit tries again.
            let _ = self.pool.storage_mut().checkpoint();
        }
        result
    }

    fn commit(&mut self, before: &Header) -> Result<()> {
        self.pool.write_back()?;
        let wal = self.pool.storage_mut();
        if self.header != *before {
            write_header(wal, &self.header)?;
        }
        if let Some(info) = wal.commit()? {
            self.trace.push(Event::Commit {
                lsn: info.lsn,
                pages: info.pages,
            });
        }
        Ok(())
    }

    /// Copies every logged change into the data file and empties the log.
    pub fn checkpoint(&mut self) -> Result<()> {
        if self.in_transaction {
            return Err(Error::InTransaction);
        }
        Ok(self.pool.storage_mut().checkpoint()?)
    }

    /// Checkpoint automatically once the log reaches `bytes`, or never.
    pub fn set_auto_checkpoint(&mut self, bytes: Option<u64>) {
        self.auto_checkpoint = bytes;
    }

    // ----- inspection of the whole tree ----------------------------------

    /// Number of levels, counting the leaves. An empty tree has height 1.
    pub fn height(&mut self) -> Result<usize> {
        let mut height = 1;
        let mut id = self.header.root;
        while let Node::Internal { children, .. } = self.inspect(id)? {
            id = children[0];
            height += 1;
        }
        Ok(height)
    }

    /// Removes every entry, freeing every page but the root's.
    pub fn clear(&mut self) -> Result<()> {
        self.begin();
        self.atomically(|tree| {
            // Uncommitted changes are visible to `snapshot`, which peeks
            // through the pool.
            let ids: Vec<NodeId> = tree.snapshot()?.into_iter().map(|n| n.id).collect();
            for id in ids {
                tree.release(id)?;
            }
            tree.header.root = tree.alloc(&Node::empty_leaf())?;
            tree.header.len = 0;
            Ok(())
        })
    }

    // ----- lookups -------------------------------------------------------

    /// Returns the value for `key`, recording the path taken.
    pub fn get(&mut self, key: &K) -> Result<Option<V>> {
        self.begin();
        let (leaf, node) = self.find_leaf(key)?;
        let Node::Leaf {
            keys, mut values, ..
        } = node
        else {
            unreachable!("find_leaf returned an internal node")
        };
        Ok(match keys.binary_search(key) {
            Ok(i) => {
                self.trace.push(Event::Found { node: leaf });
                Some(values.swap_remove(i))
            }
            Err(_) => {
                self.trace.push(Event::NotFound { node: leaf });
                None
            }
        })
    }

    pub fn contains_key(&mut self, key: &K) -> Result<bool> {
        Ok(self.get(key)?.is_some())
    }

    /// Returns every entry with `lo <= key < hi`, in order, by walking down
    /// to the first leaf and then along the leaf chain.
    pub fn range(&mut self, lo: &K, hi: &K) -> Result<Vec<(K, V)>> {
        self.begin();
        if lo >= hi {
            return Ok(Vec::new());
        }
        let (id, node) = self.find_leaf(lo)?;
        self.scan(id, node, Some(lo), Some(hi))
    }

    /// Every entry in key order.
    pub fn entries(&mut self) -> Result<Vec<(K, V)>> {
        self.begin();
        let mut id = self.header.root;
        loop {
            self.trace.push(Event::Visit { node: id });
            match self.load(id)? {
                Node::Internal { children, .. } => id = children[0],
                leaf => return self.scan(id, leaf, None, None),
            }
        }
    }

    fn scan(
        &mut self,
        mut id: NodeId,
        mut node: Node<K, V>,
        lo: Option<&K>,
        hi: Option<&K>,
    ) -> Result<Vec<(K, V)>> {
        let mut out = Vec::new();
        loop {
            self.trace.push(Event::ScanLeaf { node: id });
            let Node::Leaf { keys, values, next } = node else {
                unreachable!("leaf chain points at an internal node")
            };
            for (k, v) in keys.into_iter().zip(values) {
                if lo.is_some_and(|lo| k < *lo) {
                    continue;
                }
                if hi.is_some_and(|hi| k >= *hi) {
                    return Ok(out);
                }
                out.push((k, v));
            }
            match next {
                Some(n) => {
                    id = n;
                    node = self.load(n)?;
                }
                None => return Ok(out),
            }
        }
    }

    // ----- insert --------------------------------------------------------

    /// Inserts `key -> value`. Returns the previous value if the key existed.
    pub fn insert(&mut self, key: K, value: V) -> Result<Option<V>> {
        self.begin();
        let size = key.encoded_len() + value.encoded_len();
        if size > self.max_entry_size() {
            return Err(Error::EntryTooLarge {
                size,
                max: self.max_entry_size(),
            });
        }
        self.atomically(|tree| tree.insert_at_root(key, value))
    }

    fn insert_at_root(&mut self, key: K, value: V) -> Result<Option<V>> {
        let root = self.header.root;
        let (old, split) = self.insert_into(root, key, value)?;
        if let Some((separator, right)) = split {
            let new_root = self.alloc(&Node::Internal {
                keys: vec![separator],
                children: vec![root, right],
            })?;
            self.header.root = new_root;
            self.trace.push(Event::NewRoot { root: new_root });
        }
        if old.is_none() {
            self.header.len += 1;
        }
        Ok(old)
    }

    /// Inserts below `id`. Returns the replaced value, and — if `id` had to
    /// split — the separator and the new right sibling for the parent.
    fn insert_into(&mut self, id: NodeId, key: K, value: V) -> Result<(Option<V>, Split<K>)> {
        self.trace.push(Event::Visit { node: id });
        let mut node = self.load(id)?;
        let (i, child) = match &mut node {
            Node::Internal { keys, children } => {
                let i = child_index(keys, &key);
                (i, children[i])
            }
            Node::Leaf { keys, values, .. } => {
                match keys.binary_search(&key) {
                    Ok(i) => {
                        let old = mem::replace(&mut values[i], value);
                        self.store(id, &node)?;
                        self.trace.push(Event::Updated { node: id });
                        return Ok((Some(old), None));
                    }
                    Err(i) => {
                        keys.insert(i, key);
                        values.insert(i, value);
                    }
                }
                self.trace.push(Event::Inserted { node: id });
                return Ok((None, self.store_or_split(id, node)?));
            }
        };

        let (old, split) = self.insert_into(child, key, value)?;
        let Some((separator, right)) = split else {
            // The child absorbed the insert; this node is unchanged.
            return Ok((old, None));
        };
        if let Node::Internal { keys, children } = &mut node {
            keys.insert(i, separator);
            children.insert(i + 1, right);
        }
        Ok((None, self.store_or_split(id, node)?))
    }

    fn store_or_split(&mut self, id: NodeId, node: Node<K, V>) -> Result<Split<K>> {
        if node.keys().len() > self.max_keys() {
            self.split(id, node).map(Some)
        } else {
            self.store(id, &node)?;
            Ok(None)
        }
    }

    /// Splits an overflowing node in two and returns the separator to push up
    /// together with the new right node.
    fn split(&mut self, id: NodeId, node: Node<K, V>) -> Result<(K, NodeId)> {
        let (separator, right) = match node {
            Node::Leaf {
                mut keys,
                mut values,
                next,
            } => {
                let mid = keys.len() / 2;
                let right_keys = keys.split_off(mid);
                let right_values = values.split_off(mid);
                // In a B+tree the leaf keeps every key; the parent gets a copy.
                let separator = right_keys[0].clone();
                let right = self.alloc(&Node::Leaf {
                    keys: right_keys,
                    values: right_values,
                    next,
                })?;
                self.store(
                    id,
                    &Node::Leaf {
                        keys,
                        values,
                        next: Some(right),
                    },
                )?;
                (separator, right)
            }
            Node::Internal {
                mut keys,
                mut children,
            } => {
                let mid = keys.len() / 2;
                let mut right_keys = keys.split_off(mid);
                // In an internal node the middle key moves up and is not kept.
                let separator = right_keys.remove(0);
                let right_children = children.split_off(mid + 1);
                let right = self.alloc(&Node::Internal {
                    keys: right_keys,
                    children: right_children,
                })?;
                self.store(id, &Node::Internal { keys, children })?;
                (separator, right)
            }
        };
        self.trace.push(Event::Split {
            left: id,
            right,
            separator: separator.clone(),
        });
        Ok((separator, right))
    }

    // ----- remove --------------------------------------------------------

    /// Removes `key`, returning its value if it was present.
    pub fn remove(&mut self, key: &K) -> Result<Option<V>> {
        self.begin();
        self.atomically(|tree| tree.remove_at_root(key))
    }

    fn remove_at_root(&mut self, key: &K) -> Result<Option<V>> {
        let root = self.header.root;
        let Some(removed) = self.remove_from(root, key)? else {
            return Ok(None);
        };
        self.header.len -= 1;
        if let (0, Some(child)) = (removed.keys_left, removed.first_child) {
            self.release(root)?;
            self.header.root = child;
            self.trace.push(Event::RootCollapsed {
                old: root,
                new: child,
            });
        }
        Ok(Some(removed.value))
    }

    fn remove_from(&mut self, id: NodeId, key: &K) -> Result<Option<Removed<V>>> {
        self.trace.push(Event::Visit { node: id });
        let mut node = self.load(id)?;
        let (i, child) = match &mut node {
            Node::Leaf { keys, values, .. } => {
                let Ok(i) = keys.binary_search(key) else {
                    self.trace.push(Event::NotFound { node: id });
                    return Ok(None);
                };
                keys.remove(i);
                let value = values.remove(i);
                let keys_left = keys.len();
                self.store(id, &node)?;
                self.trace.push(Event::Removed { node: id });
                return Ok(Some(Removed {
                    value,
                    keys_left,
                    first_child: None,
                }));
            }
            Node::Internal { keys, children } => {
                let i = child_index(keys, key);
                (i, children[i])
            }
        };

        let Some(removed) = self.remove_from(child, key)? else {
            return Ok(None);
        };
        if removed.keys_left < self.min_keys() {
            self.rebalance(&mut node, i)?;
            self.store(id, &node)?;
        }
        let Node::Internal { keys, children } = &node else {
            unreachable!()
        };
        Ok(Some(Removed {
            value: removed.value,
            keys_left: keys.len(),
            first_child: Some(children[0]),
        }))
    }

    /// Fixes the underflowing child `i` of `parent`: borrow from a sibling
    /// that can spare a key, otherwise merge with one. The caller stores
    /// `parent`.
    fn rebalance(&mut self, parent: &mut Node<K, V>, i: usize) -> Result<()> {
        let Node::Internal {
            keys: seps,
            children,
        } = parent
        else {
            unreachable!("rebalance on a leaf")
        };
        let min = self.min_keys();
        let child_id = children[i];
        let mut child = self.load(child_id)?;

        let mut left = None;
        if i > 0 {
            let left_id = children[i - 1];
            let mut left_node = self.load(left_id)?;
            if left_node.keys().len() > min {
                borrow_from_left(&mut seps[i - 1], &mut left_node, &mut child);
                self.store(left_id, &left_node)?;
                self.store(child_id, &child)?;
                self.trace.push(Event::BorrowFromLeft {
                    from: left_id,
                    to: child_id,
                });
                return Ok(());
            }
            left = Some((left_id, left_node));
        }

        if let Some(&right_id) = children.get(i + 1) {
            let mut right_node = self.load(right_id)?;
            if right_node.keys().len() > min {
                borrow_from_right(&mut seps[i], &mut child, &mut right_node);
                self.store(child_id, &child)?;
                self.store(right_id, &right_node)?;
                self.trace.push(Event::BorrowFromRight {
                    from: right_id,
                    to: child_id,
                });
                return Ok(());
            }
            if left.is_none() {
                let separator = seps.remove(i);
                children.remove(i + 1);
                merge_into(&mut child, separator, right_node);
                self.store(child_id, &child)?;
                self.release(right_id)?;
                self.trace.push(Event::Merge {
                    into: child_id,
                    removed: right_id,
                });
                return Ok(());
            }
        }

        let (left_id, mut left_node) = left.expect("an internal node has at least two children");
        let separator = seps.remove(i - 1);
        children.remove(i);
        merge_into(&mut left_node, separator, child);
        self.store(left_id, &left_node)?;
        self.release(child_id)?;
        self.trace.push(Event::Merge {
            into: left_id,
            removed: child_id,
        });
        Ok(())
    }

    // ----- inspection ----------------------------------------------------

    /// Every live node, breadth-first from the root. Reads pages without
    /// touching the buffer pool's cache or statistics.
    pub fn snapshot(&mut self) -> Result<Vec<NodeView<K>>> {
        let mut out = Vec::with_capacity(self.node_count());
        let mut queue = std::collections::VecDeque::from([self.header.root]);
        while let Some(id) = queue.pop_front() {
            out.push(match self.inspect(id)? {
                Node::Internal { keys, children } => {
                    queue.extend(children.iter().copied());
                    NodeView {
                        id,
                        kind: NodeKind::Internal,
                        keys,
                        children,
                        next: None,
                    }
                }
                Node::Leaf { keys, next, .. } => NodeView {
                    id,
                    kind: NodeKind::Leaf,
                    keys,
                    children: Vec::new(),
                    next,
                },
            });
        }
        Ok(out)
    }

    /// The raw bytes of page `id`, without touching the cache.
    pub fn page_bytes(&mut self, id: PageId) -> Result<Vec<u8>> {
        Ok(self.pool.peek(id)?.to_vec())
    }

    /// Checks every structural invariant of the tree and its pages. Meant for
    /// tests and debugging; returns a description of the first violation.
    pub fn check_invariants(&mut self) -> std::result::Result<(), String> {
        let mut leaves = Vec::new();
        let mut leaf_depth = None;
        let mut reachable = 0;
        self.check_node(
            self.header.root,
            None,
            None,
            0,
            &mut leaf_depth,
            &mut leaves,
            &mut reachable,
        )?;

        let mut free = 0;
        let mut cur = self.header.free_head;
        while cur != 0 {
            free += 1;
            if free > self.page_count() {
                return Err("free list has a cycle".into());
            }
            let page = self.pool.peek(cur).map_err(|e| e.to_string())?;
            cur = decode_free(&page[..]).map_err(|e| format!("free list: {e}"))?;
        }
        if free != self.header.free_count {
            return Err(format!(
                "free list holds {free} pages, header says {}",
                self.header.free_count
            ));
        }
        if 1 + reachable + free != self.page_count() {
            return Err(format!(
                "{reachable} nodes + {free} free pages + header != {} pages: some pages leaked",
                self.page_count()
            ));
        }

        let mut chain = Vec::new();
        let mut cur = leaves.first().copied();
        while let Some(id) = cur {
            if chain.len() > leaves.len() {
                return Err("leaf chain has a cycle".into());
            }
            chain.push(id);
            let Ok(Node::Leaf { next, .. }) = self.inspect(id) else {
                return Err(format!("leaf chain points at non-leaf page {id}"));
            };
            cur = next;
        }
        if chain != leaves {
            return Err(format!(
                "leaf chain {chain:?} != leaves in order {leaves:?}"
            ));
        }

        let mut count = 0;
        for &id in &leaves {
            count += self.inspect(id).map_err(|e| e.to_string())?.keys().len();
        }
        if count != self.len() {
            return Err(format!(
                "len is {} but leaves hold {count} keys",
                self.len()
            ));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn check_node(
        &mut self,
        id: NodeId,
        lo: Option<&K>,
        hi: Option<&K>,
        depth: usize,
        leaf_depth: &mut Option<usize>,
        leaves: &mut Vec<NodeId>,
        reachable: &mut u32,
    ) -> std::result::Result<(), String> {
        if id == HEADER_PAGE || id >= self.page_count() {
            return Err(format!("pointer to invalid page {id}"));
        }
        let node = self.inspect(id).map_err(|e| format!("page {id}: {e}"))?;
        *reachable += 1;
        let keys = node.keys();

        if !keys.windows(2).all(|w| w[0] < w[1]) {
            return Err(format!("keys of node {id} are not strictly increasing"));
        }
        if keys.len() > self.max_keys() {
            return Err(format!(
                "node {id} has {} keys, max is {}",
                keys.len(),
                self.max_keys()
            ));
        }
        if id != self.header.root && keys.len() < self.min_keys() {
            return Err(format!(
                "node {id} has {} keys, min is {}",
                keys.len(),
                self.min_keys()
            ));
        }
        if let (Some(lo), Some(first)) = (lo, keys.first()) {
            if first < lo {
                return Err(format!("node {id} has a key below its lower bound"));
            }
        }
        if let (Some(hi), Some(last)) = (hi, keys.last()) {
            if last >= hi {
                return Err(format!("node {id} has a key at or above its upper bound"));
            }
        }

        match &node {
            Node::Internal { keys, children } => {
                if keys.is_empty() {
                    return Err(format!("internal node {id} has no keys"));
                }
                if children.len() != keys.len() + 1 {
                    return Err(format!(
                        "internal node {id} has {} keys but {} children",
                        keys.len(),
                        children.len()
                    ));
                }
                for (j, &child) in children.iter().enumerate() {
                    let child_lo = if j == 0 { lo } else { Some(&keys[j - 1]) };
                    let child_hi = if j == keys.len() { hi } else { Some(&keys[j]) };
                    self.check_node(
                        child,
                        child_lo,
                        child_hi,
                        depth + 1,
                        leaf_depth,
                        leaves,
                        reachable,
                    )?;
                }
            }
            Node::Leaf { .. } => {
                match *leaf_depth {
                    None => *leaf_depth = Some(depth),
                    Some(d) if d != depth => {
                        return Err(format!("leaf {id} at depth {depth}, others at {d}"))
                    }
                    Some(_) => {}
                }
                leaves.push(id);
            }
        }
        Ok(())
    }

    // ----- pages ---------------------------------------------------------

    /// Starts a new operation: clears the trace and the pool's event log.
    fn begin(&mut self) {
        self.trace.clear();
        self.pool.clear_events();
    }

    /// Reads a node through the buffer pool.
    fn load(&mut self, id: NodeId) -> Result<Node<K, V>> {
        Ok(Node::decode(&self.pool.read(id)?[..])?)
    }

    /// Reads a node without touching the cache.
    fn inspect(&mut self, id: NodeId) -> Result<Node<K, V>> {
        Ok(Node::decode(&self.pool.peek(id)?[..])?)
    }

    fn store(&mut self, id: NodeId, node: &Node<K, V>) -> Result<()> {
        Ok(self.pool.write(id, &node.encode())?)
    }

    /// Puts `node` in a page from the free list, or in a new page.
    fn alloc(&mut self, node: &Node<K, V>) -> Result<NodeId> {
        let id = if self.header.free_head != 0 {
            let id = self.header.free_head;
            self.header.free_head = decode_free(&self.pool.read(id)?[..])?;
            self.header.free_count -= 1;
            id
        } else {
            self.pool.allocate()?
        };
        self.store(id, node)?;
        Ok(id)
    }

    /// Puts page `id` on the free list.
    fn release(&mut self, id: NodeId) -> Result<()> {
        self.pool.write(id, &encode_free(self.header.free_head))?;
        self.header.free_head = id;
        self.header.free_count += 1;
        Ok(())
    }

    fn find_leaf(&mut self, key: &K) -> Result<(NodeId, Node<K, V>)> {
        let mut id = self.header.root;
        loop {
            self.trace.push(Event::Visit { node: id });
            let node = self.load(id)?;
            match &node {
                Node::Internal { keys, children } => id = children[child_index(keys, key)],
                Node::Leaf { .. } => return Ok((id, node)),
            }
        }
    }
}

/// Writes the header straight to the log: it is kept in memory anyway, so it
/// would only waste a frame.
fn write_header<S: Storage, L: Log>(wal: &mut Wal<S, L>, header: &Header) -> Result<()> {
    let mut page = [0; PAGE_SIZE];
    let bytes = header.encode();
    page[..bytes.len()].copy_from_slice(&bytes);
    Ok(wal.write_page(HEADER_PAGE, &page)?)
}

fn borrow_from_left<K: Clone, V>(separator: &mut K, left: &mut Node<K, V>, child: &mut Node<K, V>) {
    match (left, child) {
        (
            Node::Leaf {
                keys: lk,
                values: lv,
                ..
            },
            Node::Leaf {
                keys: ck,
                values: cv,
                ..
            },
        ) => {
            ck.insert(0, lk.pop().expect("lender has spare keys"));
            cv.insert(0, lv.pop().expect("lender has spare values"));
            *separator = ck[0].clone();
        }
        (
            Node::Internal {
                keys: lk,
                children: lc,
            },
            Node::Internal {
                keys: ck,
                children: cc,
            },
        ) => {
            // Rotate right through the parent.
            let lent = lk.pop().expect("lender has spare keys");
            ck.insert(0, mem::replace(separator, lent));
            cc.insert(0, lc.pop().expect("lender has spare children"));
        }
        _ => unreachable!("siblings on different levels"),
    }
}

fn borrow_from_right<K: Clone, V>(
    separator: &mut K,
    child: &mut Node<K, V>,
    right: &mut Node<K, V>,
) {
    match (child, right) {
        (
            Node::Leaf {
                keys: ck,
                values: cv,
                ..
            },
            Node::Leaf {
                keys: rk,
                values: rv,
                ..
            },
        ) => {
            ck.push(rk.remove(0));
            cv.push(rv.remove(0));
            *separator = rk[0].clone();
        }
        (
            Node::Internal {
                keys: ck,
                children: cc,
            },
            Node::Internal {
                keys: rk,
                children: rc,
            },
        ) => {
            // Rotate left through the parent.
            let lent = rk.remove(0);
            ck.push(mem::replace(separator, lent));
            cc.push(rc.remove(0));
        }
        _ => unreachable!("siblings on different levels"),
    }
}

/// Appends `right` to `left`. For internal nodes the separator between them
/// comes back down from the parent.
fn merge_into<K, V>(left: &mut Node<K, V>, separator: K, right: Node<K, V>) {
    match (left, right) {
        (
            Node::Leaf {
                keys: lk,
                values: lv,
                next: ln,
            },
            Node::Leaf {
                keys: rk,
                values: rv,
                next: rn,
            },
        ) => {
            lk.extend(rk);
            lv.extend(rv);
            *ln = rn;
        }
        (
            Node::Internal {
                keys: lk,
                children: lc,
            },
            Node::Internal {
                keys: rk,
                children: rc,
            },
        ) => {
            lk.push(separator);
            lk.extend(rk);
            lc.extend(rc);
        }
        _ => unreachable!("siblings on different levels"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::PoolEvent;
    use crate::storage::Page;
    use crate::test_util::temp_path;
    use crate::wal::RecordKind;
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::io;
    use std::rc::Rc;

    /// Small deterministic PRNG so the tests need no dependencies.
    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn check<V: Codec, S: Storage, L: Log>(tree: &mut BTree<i32, V, S, L>) {
        if let Err(e) = tree.check_invariants() {
            panic!("invariant violated: {e}\n{:#?}", tree.snapshot().unwrap());
        }
    }

    fn remove_db(path: &Path) {
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(format!("{}-wal", path.display())).unwrap();
    }

    fn tree(max_keys: usize) -> BTree<i32, i32> {
        BTree::new(max_keys).unwrap()
    }

    #[test]
    fn rejects_bad_node_sizes() {
        for bad in [2, 256] {
            assert!(matches!(
                BTree::<i32, i32>::new(bad),
                Err(Error::MaxKeysOutOfRange { got, .. }) if got == bad
            ));
        }
    }

    #[test]
    fn empty_tree() {
        let mut t = tree(4);
        assert!(t.is_empty());
        assert_eq!(t.height().unwrap(), 1);
        assert_eq!(t.get(&1).unwrap(), None);
        assert_eq!(t.remove(&1).unwrap(), None);
        assert!(t.range(&0, &10).unwrap().is_empty());
        assert_eq!(t.page_count(), 2, "header + root");
        check(&mut t);
    }

    #[test]
    fn insert_get_update() {
        let mut t = tree(3);
        for k in 0..100 {
            assert_eq!(t.insert(k, k * 10).unwrap(), None);
            check(&mut t);
        }
        assert_eq!(t.len(), 100);
        assert!(t.height().unwrap() > 3);
        for k in 0..100 {
            assert_eq!(t.get(&k).unwrap(), Some(k * 10));
        }
        assert_eq!(t.insert(42, 0).unwrap(), Some(420));
        assert_eq!(t.get(&42).unwrap(), Some(0));
        assert_eq!(t.len(), 100);
        assert_eq!(t.get(&100).unwrap(), None);
    }

    #[test]
    fn first_split_creates_root() {
        let mut t: BTree<i32, ()> = BTree::new(3).unwrap();
        for k in [10, 20, 30] {
            t.insert(k, ()).unwrap();
        }
        assert_eq!(t.height().unwrap(), 1);
        t.insert(40, ()).unwrap();
        assert_eq!(t.height().unwrap(), 2);
        assert!(t.trace().iter().any(|e| matches!(e, Event::NewRoot { .. })));
        assert!(t
            .trace()
            .iter()
            .any(|e| matches!(e, Event::Split { separator: 30, .. })));
    }

    #[test]
    fn lookups_read_one_page_per_level() {
        let mut t: BTree<i32, ()> = BTree::new(4).unwrap();
        for k in 0..500 {
            t.insert(k, ()).unwrap();
        }
        let h = t.height().unwrap();
        t.get(&250).unwrap();
        let visits = t
            .trace()
            .iter()
            .filter(|e| matches!(e, Event::Visit { .. }))
            .count();
        assert_eq!(visits, h);
        let fetches = t
            .pool()
            .events()
            .iter()
            .filter(|e| !matches!(e, PoolEvent::Evict { .. }))
            .count();
        assert_eq!(fetches, h, "one page fetch per level");
        assert!(matches!(t.trace().last(), Some(Event::Found { .. })));
    }

    #[test]
    fn remove_everything_in_every_order() {
        for max_keys in 3..=6 {
            let n = 200;
            let orders: Vec<Vec<i32>> = vec![
                (0..n).collect(),
                (0..n).rev().collect(),
                (0..n).map(|i| (i * 37) % n).collect(),
            ];
            for order in orders {
                let mut t = tree(max_keys);
                for k in 0..n {
                    t.insert(k, k).unwrap();
                }
                for &k in &order {
                    assert_eq!(t.remove(&k).unwrap(), Some(k), "max_keys={max_keys}");
                    check(&mut t);
                }
                assert!(t.is_empty());
                assert_eq!(t.height().unwrap(), 1);
                assert_eq!(t.node_count(), 1);
            }
        }
    }

    #[test]
    fn deletes_shrink_the_tree() {
        let mut t = tree(3);
        for k in 0..50 {
            t.insert(k, 0).unwrap();
        }
        let mut saw = (false, false);
        for k in 0..50 {
            t.remove(&k).unwrap();
            for e in t.trace() {
                match e {
                    Event::Merge { .. } => saw.0 = true,
                    Event::RootCollapsed { .. } => saw.1 = true,
                    _ => {}
                }
            }
        }
        assert_eq!(saw, (true, true));
    }

    #[test]
    fn freed_pages_are_reused() {
        let mut t = tree(3);
        for k in 0..300 {
            t.insert(k, k).unwrap();
        }
        let pages = t.page_count();
        for k in 0..300 {
            t.remove(&k).unwrap();
        }
        assert_eq!(t.page_count(), pages, "deleting never shrinks storage");
        assert_eq!(t.free_pages() as usize, pages as usize - 2);
        for k in 0..300 {
            t.insert(k, k).unwrap();
        }
        assert_eq!(
            t.page_count(),
            pages,
            "the free list was used instead of new pages"
        );
        check(&mut t);
    }

    #[test]
    fn clear_frees_everything() {
        let mut t = tree(3);
        for k in 0..100 {
            t.insert(k, k).unwrap();
        }
        t.clear().unwrap();
        assert!(t.is_empty());
        assert_eq!(t.node_count(), 1);
        check(&mut t);
        t.insert(1, 1).unwrap();
        assert_eq!(t.get(&1).unwrap(), Some(1));
    }

    #[test]
    fn range_scan() {
        let mut t = tree(3);
        for k in (0..100).step_by(2) {
            t.insert(k, k).unwrap();
        }
        let got: Vec<i32> = t
            .range(&11, &21)
            .unwrap()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(got, vec![12, 14, 16, 18, 20]);
        assert!(t.range(&50, &50).unwrap().is_empty());
        assert!(t.range(&60, &50).unwrap().is_empty());
        assert_eq!(t.range(&-5, &1000).unwrap().len(), 50);
        assert_eq!(t.entries().unwrap().len(), 50);
    }

    #[test]
    fn rejects_entries_that_could_overflow_a_page() {
        let mut t: BTree<i32, String> = BTree::new(8).unwrap();
        let max = t.max_entry_size();
        let fits = "x".repeat(max - 4 - 2);
        t.insert(1, fits).unwrap();
        let too_big = "x".repeat(max - 4 - 1);
        assert!(matches!(
            t.insert(2, too_big),
            Err(Error::EntryTooLarge { .. })
        ));
        assert_eq!(t.len(), 1);
        // Fill nodes with maximum-size entries: every page must still fit.
        for k in 0..200 {
            t.insert(k, "y".repeat(max - 6)).unwrap();
        }
        check(&mut t);
    }

    #[test]
    fn small_pool_evicts_and_writes_back() {
        let mut t: BTree<i32, i32> =
            BTree::open(MemoryStorage::new(), MemoryLog::new(), 3, 2).unwrap();
        for k in 0..100 {
            t.insert(k, k).unwrap();
        }
        let stats = t.pool().stats();
        assert!(stats.evictions > 0);
        assert!(stats.disk_writes > 0);
        t.get(&0).unwrap();
        assert!(t
            .pool()
            .events()
            .iter()
            .any(|e| matches!(e, PoolEvent::Miss { .. })));
        for k in 0..100 {
            assert_eq!(t.get(&k).unwrap(), Some(k));
        }
        t.set_pool_frames(16).unwrap();
        assert_eq!(t.pool().frame_count(), 16);
        check(&mut t);
    }

    #[test]
    fn persists_to_a_file() {
        let path = temp_path("btree");
        {
            let mut t: FileBTree<i32, String> = BTree::open_file(&path, 4, 8).unwrap();
            for k in 0..500 {
                t.insert(k, format!("row {k}")).unwrap();
            }
            for k in (0..500).step_by(3) {
                t.remove(&k).unwrap();
            }
            t.checkpoint().unwrap();
        }
        {
            // max_keys comes from the file, not from the argument.
            let mut t: FileBTree<i32, String> = BTree::open_file(&path, 99, 8).unwrap();
            assert_eq!(t.max_keys(), 4);
            check(&mut t);
            assert_eq!(t.len(), 500 - 167);
            assert_eq!(t.get(&1).unwrap().as_deref(), Some("row 1"));
            assert_eq!(t.get(&3).unwrap(), None);
            t.insert(3, "back".into()).unwrap();
            // No checkpoint: the change is only in the log.
        }
        let mut t: FileBTree<i32, String> = BTree::open_file(&path, 4, 8).unwrap();
        assert_eq!(t.get(&3).unwrap().as_deref(), Some("back"));
        check(&mut t);
        drop(t);
        remove_db(&path);
    }

    #[test]
    fn refuses_foreign_files() {
        let path = temp_path("foreign");
        std::fs::write(&path, vec![0u8; PAGE_SIZE]).unwrap();
        assert!(matches!(
            FileBTree::<i32, i32>::open_file(&path, 4, 8),
            Err(Error::NotADatabase)
        ));
        remove_db(&path);
    }

    #[test]
    fn matches_std_btreemap_under_random_operations() {
        for (max_keys, frames) in [(3, 1), (3, 4), (4, 64), (5, 3), (8, 2), (8, 64)] {
            let mut rng = XorShift(0x9E37_79B9_7F4A_7C15 ^ (max_keys * 31 + frames) as u64);
            let mut tree: BTree<i32, i32> =
                BTree::open(MemoryStorage::new(), MemoryLog::new(), max_keys, frames).unwrap();
            let mut model = BTreeMap::new();
            for step in 0..4000 {
                let key = rng.below(300) as i32;
                match rng.below(10) {
                    0..=4 => {
                        let value = rng.next() as i32;
                        assert_eq!(tree.insert(key, value).unwrap(), model.insert(key, value));
                    }
                    5..=7 => assert_eq!(tree.remove(&key).unwrap(), model.remove(&key)),
                    8 => assert_eq!(tree.get(&key).unwrap(), model.get(&key).copied()),
                    _ => {
                        let hi = key + rng.below(40) as i32;
                        let want: Vec<_> = model.range(key..hi).map(|(k, v)| (*k, *v)).collect();
                        assert_eq!(tree.range(&key, &hi).unwrap(), want);
                    }
                }
                assert_eq!(tree.len(), model.len());
                if step % 50 == 0 {
                    check(&mut tree);
                }
            }
            check(&mut tree);
            let want: Vec<_> = model.into_iter().collect();
            assert_eq!(tree.entries().unwrap(), want);
        }
    }

    /// Reopens what would be on disk if the process died right now.
    fn crash(tree: &BTree<i32, i32>) -> BTree<i32, i32> {
        let (data, log) = (tree.wal().data().clone(), tree.wal().log().clone());
        BTree::open(data, log, 3, 4).unwrap()
    }

    #[test]
    fn every_committed_operation_survives_a_crash() {
        let mut t = tree(3);
        for k in 0..50 {
            t.insert(k, k).unwrap();
            let mut back = crash(&t);
            check(&mut back);
            assert_eq!(back.entries().unwrap(), t.entries().unwrap());
        }
        t.remove(&10).unwrap();
        t.checkpoint().unwrap();
        assert_eq!(t.wal().log_len(), 0);
        let mut back = crash(&t);
        assert_eq!(back.entries().unwrap(), t.entries().unwrap());
        assert_eq!(back.wal().recovery().log_bytes, 0);
    }

    #[test]
    fn reads_and_misses_log_nothing() {
        let mut t = tree(3);
        t.insert(1, 1).unwrap();
        let len = t.wal().log_len();
        t.get(&1).unwrap();
        t.remove(&2).unwrap();
        t.range(&0, &9).unwrap();
        assert_eq!(t.wal().log_len(), len);
    }

    /// Cuts the log after every possible number of bytes, as a power failure
    /// during a write could, and checks that recovery lands exactly on the
    /// last operation whose commit record is complete.
    #[test]
    fn recovers_from_a_log_torn_at_any_byte() {
        let mut t: BTree<i32, i32> =
            BTree::open(MemoryStorage::new(), MemoryLog::new(), 3, 2).unwrap();
        let mut rng = XorShift(7);
        let mut model = BTreeMap::new();
        for k in 0..20 {
            t.insert(k, 0).unwrap();
            model.insert(k, 0);
        }
        t.checkpoint().unwrap();

        // (log length, contents) after each commit
        let mut states = vec![(0, model.clone())];
        for i in 0..40 {
            let key = rng.below(30) as i32;
            if rng.below(2) == 0 {
                t.insert(key, i).unwrap();
                model.insert(key, i);
            } else {
                t.remove(&key).unwrap();
                model.remove(&key);
            }
            states.push((t.wal().log_len() as usize, model.clone()));
        }

        let bytes = t.wal().log().bytes();
        for cut in 0..=bytes.len() {
            let log = MemoryLog::from(bytes[..cut].to_vec());
            let mut back: BTree<i32, i32> = BTree::open(t.wal().data().clone(), log, 3, 4).unwrap();
            let (_, want) = states.iter().rfind(|(len, _)| *len <= cut).unwrap();
            let want: Vec<_> = want.iter().map(|(k, v)| (*k, *v)).collect();
            assert_eq!(back.entries().unwrap(), want, "log cut at byte {cut}");
            check(&mut back);
        }
    }

    /// Makes the n-th I/O operation fail, and optionally all later ones.
    struct Fuse {
        left: Cell<Option<u32>>,
        sticky: bool,
    }

    impl Fuse {
        fn spend(&self) -> io::Result<()> {
            match self.left.get() {
                Some(0) => {
                    if !self.sticky {
                        self.left.set(None);
                    }
                    Err(io::Error::other("simulated disk failure"))
                }
                Some(n) => {
                    self.left.set(Some(n - 1));
                    Ok(())
                }
                None => Ok(()),
            }
        }
    }

    struct Flaky<T> {
        inner: T,
        fuse: Rc<Fuse>,
    }

    impl Storage for Flaky<MemoryStorage> {
        fn page_count(&self) -> u32 {
            self.inner.page_count()
        }
        fn read_page(&mut self, id: PageId, buf: &mut Page) -> io::Result<()> {
            self.fuse.spend()?;
            self.inner.read_page(id, buf)
        }
        fn write_page(&mut self, id: PageId, buf: &Page) -> io::Result<()> {
            if let Err(e) = self.fuse.spend() {
                // A torn page: only the first half reaches the disk.
                let mut torn = [0; PAGE_SIZE];
                self.inner.read_page(id, &mut torn)?;
                torn[..20].copy_from_slice(&buf[..20]);
                self.inner.write_page(id, &torn)?;
                return Err(e);
            }
            self.inner.write_page(id, buf)
        }
        fn allocate(&mut self) -> io::Result<PageId> {
            self.fuse.spend()?;
            self.inner.allocate()
        }
        fn sync(&mut self) -> io::Result<()> {
            self.fuse.spend()
        }
    }

    impl Log for Flaky<MemoryLog> {
        fn len(&self) -> u64 {
            self.inner.len()
        }
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.fuse.spend()?;
            self.inner.read_at(offset, buf)
        }
        fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
            if let Err(e) = self.fuse.spend() {
                self.inner.write_at(offset, &bytes[..bytes.len() / 2])?;
                return Err(e);
            }
            self.inner.write_at(offset, bytes)
        }
        fn truncate(&mut self, len: u64) -> io::Result<()> {
            self.fuse.spend()?;
            self.inner.truncate(len)
        }
        fn sync(&mut self) -> io::Result<()> {
            self.fuse.spend()
        }
    }

    /// Fails every single I/O operation in turn, checkpoints included, and
    /// checks that the failed operation had no effect, both in the running
    /// tree and after a crash.
    #[test]
    fn survives_a_failure_of_any_io_operation() {
        for sticky in [false, true] {
            for n in 0..=u32::MAX {
                let fuse = Rc::new(Fuse {
                    left: Cell::new(None),
                    sticky,
                });
                let storage = Flaky {
                    inner: MemoryStorage::new(),
                    fuse: fuse.clone(),
                };
                let log = Flaky {
                    inner: MemoryLog::new(),
                    fuse: fuse.clone(),
                };
                let mut t: BTree<i32, i32, _, _> = BTree::open(storage, log, 3, 2).unwrap();
                t.set_auto_checkpoint(Some(1500));
                fuse.left.set(Some(n));

                let mut rng = XorShift(99);
                let mut model = BTreeMap::new();
                // With a dead disk the last operation is in doubt: its commit
                // record may have been written although the sync failed.
                let mut in_doubt = None;
                for i in 0..70 {
                    let key = rng.below(25) as i32;
                    let mut next = model.clone();
                    let result = if rng.below(3) > 0 {
                        let old = next.insert(key, i);
                        t.insert(key, i).map(|got| assert_eq!(got, old))
                    } else {
                        let old = next.remove(&key);
                        t.remove(&key).map(|got| assert_eq!(got, old))
                    };
                    match result {
                        Ok(()) => model = next,
                        Err(_) if sticky => {
                            in_doubt = Some(next);
                            break;
                        }
                        Err(_) => check(&mut t),
                    }
                }
                let untouched = fuse.left.get().is_some_and(|left| left > 0);
                fuse.left.set(None);

                let list = |m: &BTreeMap<i32, i32>| -> Vec<_> {
                    m.iter().map(|(k, v)| (*k, *v)).collect()
                };
                let want = list(&model);
                assert_eq!(t.entries().unwrap(), want, "running tree, failure {n}");
                check(&mut t);

                let (data, log) = (t.wal().data().inner.clone(), t.wal().log().inner.clone());
                let mut back: BTree<i32, i32> = BTree::open(data, log, 3, 4).unwrap();
                check(&mut back);
                let got = back.entries().unwrap();
                assert!(
                    got == want || in_doubt.is_some_and(|m| got == list(&m)),
                    "after a crash, failure {n}"
                );
                if untouched {
                    assert!(n > 300, "only {n} failures exercised");
                    break;
                }
            }
        }
    }

    #[test]
    fn transactions_are_all_or_nothing() {
        let mut t = tree(3);
        for k in 0..20 {
            t.insert(k, 0).unwrap();
        }
        let before = t.entries().unwrap();
        let commits = |t: &BTree<i32, i32>| {
            let records = t.wal().records().iter();
            records
                .filter(|r| matches!(r.kind, RecordKind::Commit { .. }))
                .count()
        };
        let n = commits(&t);

        let failed: Result<()> = t.transaction(|t| {
            for k in 0..20 {
                t.remove(&k)?;
                t.insert(k + 100, 1)?;
            }
            assert_eq!(t.get(&100)?, Some(1), "sees its own writes");
            assert!(matches!(t.checkpoint(), Err(Error::InTransaction)));
            Err(Error::NotADatabase)
        });
        assert!(matches!(failed, Err(Error::NotADatabase)));
        assert_eq!(t.entries().unwrap(), before);
        check(&mut t);

        let panicked = catch_unwind(AssertUnwindSafe(|| {
            t.transaction(|t| -> Result<()> {
                t.clear()?;
                panic!("expected by this test")
            })
        }));
        assert!(panicked.is_err());
        assert_eq!(t.entries().unwrap(), before);

        t.transaction(|t| {
            for k in 20..40 {
                t.insert(k, 0)?;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(commits(&t), n + 1, "one commit for twenty inserts");
        assert_eq!(crash(&t).len(), 40);
        check(&mut t);
    }

    #[test]
    fn the_log_is_checkpointed_when_it_grows() {
        let mut t = tree(4);
        t.set_auto_checkpoint(Some(4096));
        for k in 0..500 {
            t.insert(k, k).unwrap();
            assert!(t.wal().log_len() < 4096);
        }
        assert_eq!(crash(&t).len(), 500);
    }
}
