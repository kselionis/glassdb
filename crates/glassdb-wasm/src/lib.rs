//! WebAssembly bindings for the GlassDB playground.
//!
//! Structured data crosses the boundary as JSON strings: simple, debuggable
//! in the browser console, and free of extra runtime dependencies.

use glassdb_core::{BTree, Event, NodeView};
use serde::Serialize;
use wasm_bindgen::prelude::*;

/// A B+tree with `i32` keys and string values, exposed to JavaScript.
#[wasm_bindgen]
pub struct GlassTree {
    inner: BTree<i32, String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot<'a> {
    root: usize,
    len: usize,
    height: usize,
    max_keys: usize,
    min_keys: usize,
    nodes: &'a [NodeView<i32>],
}

fn to_json<T: Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).expect("serialising plain data cannot fail")
}

#[wasm_bindgen]
impl GlassTree {
    /// Creates an empty tree whose nodes hold at most `max_keys` keys.
    #[wasm_bindgen(constructor)]
    pub fn new(max_keys: usize) -> Result<GlassTree, JsError> {
        Ok(GlassTree {
            inner: BTree::new(max_keys)?,
        })
    }

    /// Inserts a pair; returns the previous value, if any.
    pub fn insert(&mut self, key: i32, value: String) -> Option<String> {
        self.inner.insert(key, value)
    }

    /// Removes a key; returns its value, if it was present.
    pub fn remove(&mut self, key: i32) -> Option<String> {
        self.inner.remove(&key)
    }

    /// Looks up a key.
    pub fn get(&mut self, key: i32) -> Option<String> {
        self.inner.get(&key).cloned()
    }

    /// Entries with `lo <= key < hi` as a JSON array of `[key, value]`.
    pub fn range(&mut self, lo: i32, hi: i32) -> String {
        to_json(&self.inner.range(&lo, &hi))
    }

    pub fn clear(&mut self) {
        self.inner.clear();
    }

    #[wasm_bindgen(getter)]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[wasm_bindgen(js_name = isEmpty)]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// The whole tree as JSON: `{ root, len, height, maxKeys, minKeys, nodes }`.
    pub fn snapshot(&self) -> String {
        to_json(&Snapshot {
            root: self.inner.root(),
            len: self.inner.len(),
            height: self.inner.height(),
            max_keys: self.inner.max_keys(),
            min_keys: self.inner.min_keys(),
            nodes: &self.inner.snapshot(),
        })
    }

    /// The steps of the last operation as a JSON array of events.
    pub fn trace(&self) -> String {
        let trace: &[Event<i32>] = self.inner.trace();
        to_json(trace)
    }

    /// `null` if the tree is consistent, otherwise a description of the
    /// broken invariant. Handy from the browser console.
    #[wasm_bindgen(js_name = checkInvariants)]
    pub fn check_invariants(&self) -> Option<String> {
        self.inner.check_invariants().err()
    }
}
