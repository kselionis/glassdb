<div align="center">

# GlassDB

**A relational database written from scratch in Rust, built so you can see through it.**

Every operation records what it did: which nodes it read, which ones split, borrowed or merged.
The playground replays those steps in your browser via WebAssembly.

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

```
crates/
  glassdb-core/   the engine: a B+tree with a step-by-step trace (no dependencies)
  glassdb-wasm/   wasm-bindgen bindings that expose the engine to JavaScript
web/              React + TypeScript playground that animates every trace
```

### The B+tree (milestone 1)

- **Arena of nodes addressed by id**, the same way a disk engine addresses
  pages. Moving to on-disk pages is the next milestone.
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
- [ ] **2. Pages & buffer pool**: fixed-size 4 KiB pages on disk, slotted pages, LRU cache
- [ ] **3. Write-ahead log**: crash recovery, so a database you can kill -9 safely
- [ ] **4. SQL front end**: tokenizer and recursive-descent parser for `CREATE`, `INSERT`, `SELECT`
- [ ] **5. Query engine**: logical plan, optimiser, volcano-style executor, `EXPLAIN` visualised as a tree
- [ ] **6. Joins & indexes**: nested-loop and hash joins, secondary indexes
- [ ] **7. Transactions**: MVCC snapshot isolation, visualised as row versions

## License

[MIT](LICENSE)
