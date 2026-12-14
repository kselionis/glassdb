//! WebAssembly bindings for the GlassDB playground.
//!
//! Structured data crosses the boundary as JSON strings: simple, debuggable
//! in the browser console, and free of extra runtime dependencies.

use glassdb_core::{BTree, Event, FrameView, NodeView, PoolEvent, PoolStats, PAGE_SIZE};
use serde::Serialize;
use wasm_bindgen::prelude::*;

/// A B+tree with `i32` keys and string values, exposed to JavaScript. Its
/// pages live in memory behind a real buffer pool.
#[wasm_bindgen]
pub struct GlassTree {
    inner: BTree<i32, String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    root: u32,
    len: usize,
    height: usize,
    max_keys: usize,
    min_keys: usize,
    page_count: u32,
    free_pages: u32,
    nodes: Vec<NodeView<i32>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Pool<'a> {
    frames: Vec<FrameView>,
    stats: PoolStats,
    /// What the pool did during the last operation.
    events: &'a [PoolEvent],
}

fn to_json<T: Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).expect("serialising plain data cannot fail")
}

fn js(e: glassdb_core::Error) -> JsError {
    JsError::new(&e.to_string())
}

#[wasm_bindgen]
impl GlassTree {
    /// Creates an empty tree whose nodes hold at most `max_keys` keys, cached
    /// by a buffer pool of `pool_frames` frames.
    #[wasm_bindgen(constructor)]
    pub fn new(max_keys: usize, pool_frames: usize) -> Result<GlassTree, JsError> {
        if pool_frames == 0 {
            return Err(JsError::new("the buffer pool needs at least one frame"));
        }
        let inner =
            BTree::open(glassdb_core::MemoryStorage::new(), max_keys, pool_frames).map_err(js)?;
        Ok(GlassTree { inner })
    }

    /// Inserts a pair; returns the previous value, if any.
    pub fn insert(&mut self, key: i32, value: String) -> Result<Option<String>, JsError> {
        self.inner.insert(key, value).map_err(js)
    }

    /// Removes a key; returns its value, if it was present.
    pub fn remove(&mut self, key: i32) -> Result<Option<String>, JsError> {
        self.inner.remove(&key).map_err(js)
    }

    /// Looks up a key.
    pub fn get(&mut self, key: i32) -> Result<Option<String>, JsError> {
        self.inner.get(&key).map_err(js)
    }

    /// Entries with `lo <= key < hi` as a JSON array of `[key, value]`.
    pub fn range(&mut self, lo: i32, hi: i32) -> Result<String, JsError> {
        Ok(to_json(&self.inner.range(&lo, &hi).map_err(js)?))
    }

    /// Every entry as a JSON array of `[key, value]`.
    pub fn entries(&mut self) -> Result<String, JsError> {
        Ok(to_json(&self.inner.entries().map_err(js)?))
    }

    pub fn clear(&mut self) -> Result<(), JsError> {
        self.inner.clear().map_err(js)
    }

    #[wasm_bindgen(getter)]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[wasm_bindgen(js_name = isEmpty)]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// The largest key + value size in bytes that fits.
    #[wasm_bindgen(js_name = maxEntrySize)]
    pub fn max_entry_size(&self) -> usize {
        self.inner.max_entry_size()
    }

    /// The whole tree as JSON (see `Snapshot`). Does not touch the cache.
    pub fn snapshot(&mut self) -> Result<String, JsError> {
        let snap = Snapshot {
            root: self.inner.root(),
            len: self.inner.len(),
            height: self.inner.height().map_err(js)?,
            max_keys: self.inner.max_keys(),
            min_keys: self.inner.min_keys(),
            page_count: self.inner.page_count(),
            free_pages: self.inner.free_pages(),
            nodes: self.inner.snapshot().map_err(js)?,
        };
        Ok(to_json(&snap))
    }

    /// The steps of the last operation as a JSON array of events.
    pub fn trace(&self) -> String {
        let trace: &[Event<i32>] = self.inner.trace();
        to_json(trace)
    }

    /// The buffer pool's frames, counters and last-operation events as JSON.
    pub fn pool(&self) -> String {
        let pool = self.inner.pool();
        to_json(&Pool {
            frames: pool.frames(),
            stats: pool.stats(),
            events: pool.events(),
        })
    }

    /// Replaces the buffer pool with one of `frames` frames.
    #[wasm_bindgen(js_name = setPoolFrames)]
    pub fn set_pool_frames(&mut self, frames: usize) -> Result<(), JsError> {
        if frames == 0 {
            return Err(JsError::new("the buffer pool needs at least one frame"));
        }
        self.inner.set_pool_frames(frames).map_err(js)
    }

    /// Zeroes the buffer pool's counters.
    #[wasm_bindgen(js_name = resetPoolStats)]
    pub fn reset_pool_stats(&mut self) {
        self.inner.reset_pool_stats();
    }

    /// The raw bytes of a page. Does not touch the cache.
    #[wasm_bindgen(js_name = pageBytes)]
    pub fn page_bytes(&mut self, page: u32) -> Result<Vec<u8>, JsError> {
        self.inner.page_bytes(page).map_err(js)
    }

    #[wasm_bindgen(js_name = pageSize)]
    pub fn page_size() -> usize {
        PAGE_SIZE
    }

    /// `undefined` if the tree is consistent, otherwise a description of the
    /// broken invariant. Handy from the browser console.
    #[wasm_bindgen(js_name = checkInvariants)]
    pub fn check_invariants(&mut self) -> Option<String> {
        self.inner.check_invariants().err()
    }
}
