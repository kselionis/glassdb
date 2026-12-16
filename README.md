<div align="center">

# GlassDB

**A relational database written from scratch in Rust, built so you can see through it.**

Every operation records what it did: which pages it read, which hit or missed the cache,
which nodes split, borrowed or merged. The playground replays those steps in your browser via WebAssembly,
down to the raw bytes of every page.

[**▶ Try the live playground**](https://kselionis.github.io/glassdb/) ·
[How it works](#how-it-works) · [Roadmap](#roadmap)

[![CI](https://github.com/kselionis/glassdb/actions/workflows/ci.yml/badge.svg)](https://github.com/kselionis/glassdb/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/rust-stable-orange)
![License: MIT](https://img.shields.io/badge/license-MIT-blue)

<!-- Record a short GIF of the playground and save it as docs/demo.gif -->
<!-- ![GlassDB playground](docs/demo.gif) -->

</div>

---

## Why

Databases are among the most important software we use, and among the least
understood. Textbooks show static diagrams; real engines are hundreds of
thousands of lines. GlassDB sits in between: a real, tested engine that is
small enough to read, and that **explains itself while it runs**.

## What's inside

```text
crates/
  glassdb-core/   the engine (no dependencies)
    storage.rs      an array of 4 KiB pages, in memory or in a file
    log.rs          append-only bytes, in memory or in a file
    wal.rs          write-ahead log: commit, rollback, checkpoint, recovery
    buffer.rs       LRU buffer pool: hits, misses, dirty pages, write-back
    codec.rs        keys and values to bytes and back
    node.rs         the byte layout of tree nodes and the file header
    btree.rs        a B+tree whose nodes are pages, with a step-by-step trace
  glassdb-wasm/   wasm-bindgen bindings that expose the engine to JavaScript
web/              React + TypeScript playground that animates every trace
```

### The write-ahead log (milestone 3)

- **Every insert and remove is atomic and durable.** Changed pages are
  appended to a log, followed by a commit record and a sync. The data file is
  only written by a *checkpoint*, after which the log is emptied.
- **Recovery** runs when a database is opened: it verifies each record's
  checksum, keeps everything up to the last commit and drops the rest.
  Checksums are chained, so leftovers of an abandoned transaction are never
  mistaken for part of a newer one.
- **Transactions** group many changes into one commit, and roll back on an
  error or a panic.
- **Crash it yourself.** The playground has a button that cuts the power in
  the middle of an insert and then explains, step by step, how the tree was
  recovered.
- **Tested by breaking it.** The log is cut at every possible byte, every
  single I/O operation is made to fail in turn (checkpoints included), and a
  real process is killed while it writes. After each one, the tree must hold
  exactly the committed data.

### Pages and the buffer pool (milestone 2)

- **Every node is a 4 KiB page.** Page 0 is a header (magic number, root page,
  free list, entry count); every other page is a leaf, an internal node or a
  free page. The exact byte layout is documented in
  [`node.rs`](crates/glassdb-core/src/node.rs), and the playground shows it
  live: click any node to see its bytes, hover a byte to see what it means.
- **A buffer pool** caches pages in a fixed number of frames, evicts the least
  recently used one when full, and writes dirty pages back on eviction or
  commit. The playground shows every hit, miss and eviction; try 1 frame vs 64.
- **A free list** recycles pages released by merges, so deleting and
  re-inserting never grows the file.
- **Persistence.** The same tree runs on a file and survives a restart.
- **Entry size limits** guarantee that a full node always fits in its page.

### The B+tree (milestone 1)

- **Insert** with node splits that propagate up to a new root.
- **Delete** with borrow-from-sibling and merge, including root collapse.
- **Range scans** along a linked list of leaves.
- **Configurable fan-out** (3–8 keys per node in the playground) so you can
  watch the tree reshape itself.
- **An invariant checker** that verifies sortedness, fill factor, separator
  bounds, uniform leaf depth and the leaf chain.
- **Randomized tests** that run thousands of mixed operations against
  `std::collections::BTreeMap` and check every invariant along the way.

## How it works

A B+tree keeps keys sorted in a shallow, wide tree:

| Rule | Why it matters |
| --- | --- |
| Every node holds between `max/2` and `max` keys (the root may hold fewer). | Nodes stay at least half full, so the tree stays shallow. |
| Internal nodes hold only *separators*: keys `< s` go left, keys `≥ s` go right. | Routing data is tiny, so a node can fan out to hundreds of children on disk. |
| All rows live in the leaves, and the leaves are chained left to right. | A range scan finds its first key once, then just walks sideways. |
| All leaves sit at the same depth. | Every lookup costs the same: `O(log n)` node reads. |

On **insert**, a node that overflows *splits* in two and pushes a separator
into its parent. If the root splits, a new root appears and the tree grows one
level, at the top, never at the bottom.

On **delete**, a node that underflows first tries to *borrow* a key from a
sibling. If neither sibling can spare one, the two *merge*. If the root is left
with a single child, that child becomes the root.

Open the playground, set **max keys = 3**, insert `22`, `23`, `24` and watch.

## Using the engine as a library

```rust,no_run
use glassdb_core::FileBTree;

fn main() -> glassdb_core::Result<()> {
    // Opens (or creates) a database file with up to 64 keys per node, cached
    // by a 256-frame buffer pool. The log goes next to it, in `my.db-wal`.
    let mut db: FileBTree<i64, String> = FileBTree::open_file("my.db", 64, 256)?;

    db.insert(42, "hello".to_string())?; // durable once this returns
    assert_eq!(db.get(&42)?.as_deref(), Some("hello"));

    // Many changes, one commit: all of them happen, or none.
    db.transaction(|tx| {
        for key in 0..1000 {
            tx.insert(key, format!("row {key}"))?;
        }
        Ok(())
    })
}
```

A database must be opened by one process at a time: there is no file locking
yet.

## Running locally

You need [Rust](https://rustup.rs), [wasm-pack](https://github.com/drager/wasm-pack)
and [Node.js](https://nodejs.org) 20+.

```sh
# engine tests
cargo test --workspace

# playground
cd web
npm install
npm run wasm   # compile the Rust engine to WebAssembly
npm run dev    # open http://localhost:5173
```

## Roadmap

Each milestone ships with tests, a visualisation in the playground and a short write-up.

- [x] **1. B+tree**: insert, delete, range scans, invariant checker, live visualiser
- [x] **2. Pages & buffer pool**: 4 KiB pages in a file, LRU cache with write-back, free list, live hex inspector
- [x] **3. Write-ahead log**: atomic commits, checkpoints and crash recovery: a database you can `kill -9`
- [ ] **4. SQL front end**: tokenizer and recursive-descent parser for `CREATE`, `INSERT`, `SELECT`
- [ ] **5. Query engine**: logical plan, optimiser, volcano-style executor, `EXPLAIN` visualised as a tree
- [ ] **6. Joins & indexes**: nested-loop and hash joins, secondary indexes
- [ ] **7. Transactions**: MVCC snapshot isolation, visualised as row versions

## License

[MIT](LICENSE)
