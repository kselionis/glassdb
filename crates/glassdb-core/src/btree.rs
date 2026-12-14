//! An in-memory B+tree that explains itself.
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
//! Nodes live in an arena (`Vec`) and are addressed by [`NodeId`], the same
//! way an on-disk engine addresses pages by page number. That will make the
//! next milestone — moving nodes into fixed-size pages on disk — a small step.

use std::fmt;
use std::mem;

/// Index of a node in the tree's arena. Stable for the node's lifetime;
/// freed ids are reused.
pub type NodeId = usize;

/// The smallest supported `max_keys`. With fewer than 3 keys per node a split
/// could leave a node below the minimum fill.
pub const MIN_MAX_KEYS: usize = 3;

#[derive(Debug, Clone)]
enum Node<K, V> {
    Internal {
        keys: Vec<K>,
        children: Vec<NodeId>,
    },
    Leaf {
        keys: Vec<K>,
        values: Vec<V>,
        next: Option<NodeId>,
    },
}

impl<K, V> Node<K, V> {
    fn empty_leaf() -> Self {
        Node::Leaf {
            keys: Vec::new(),
            values: Vec::new(),
            next: None,
        }
    }

    fn keys(&self) -> &[K] {
        match self {
            Node::Internal { keys, .. } | Node::Leaf { keys, .. } => keys,
        }
    }
}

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
    /// `into` and freed.
    Merge { into: NodeId, removed: NodeId },
    /// The root was left with a single child, which became the new root: the
    /// tree shrank one level.
    RootCollapsed { old: NodeId, new: NodeId },
    /// A range scan read this leaf.
    ScanLeaf { node: NodeId },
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

/// Errors returned when building a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// `max_keys` was below [`MIN_MAX_KEYS`].
    MaxKeysTooSmall(usize),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::MaxKeysTooSmall(n) => {
                write!(f, "max_keys must be at least {MIN_MAX_KEYS}, got {n}")
            }
        }
    }
}

impl std::error::Error for Error {}

/// A B+tree map from `K` to `V` that records a trace of every operation.
#[derive(Debug, Clone)]
pub struct BTree<K, V> {
    nodes: Vec<Option<Node<K, V>>>,
    free: Vec<NodeId>,
    root: NodeId,
    max_keys: usize,
    len: usize,
    trace: Vec<Event<K>>,
}

/// Index of the child to follow for `key` in an internal node.
fn child_index<K: Ord>(keys: &[K], key: &K) -> usize {
    keys.partition_point(|k| k <= key)
}

impl<K: Ord + Clone, V> BTree<K, V> {
    /// Creates an empty tree whose nodes hold at most `max_keys` keys.
    pub fn new(max_keys: usize) -> Result<Self, Error> {
        if max_keys < MIN_MAX_KEYS {
            return Err(Error::MaxKeysTooSmall(max_keys));
        }
        Ok(Self {
            nodes: vec![Some(Node::empty_leaf())],
            free: Vec::new(),
            root: 0,
            max_keys,
            len: 0,
            trace: Vec::new(),
        })
    }

    /// The most keys a node may hold.
    pub fn max_keys(&self) -> usize {
        self.max_keys
    }

    /// The fewest keys a non-root node may hold.
    pub fn min_keys(&self) -> usize {
        self.max_keys / 2
    }

    /// Number of key/value pairs.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Id of the root node.
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Number of levels, counting the leaves. An empty tree has height 1.
    pub fn height(&self) -> usize {
        let mut height = 1;
        let mut id = self.root;
        while let Node::Internal { children, .. } = self.node(id) {
            id = children[0];
            height += 1;
        }
        height
    }

    /// Number of live nodes.
    pub fn node_count(&self) -> usize {
        self.nodes.len() - self.free.len()
    }

    /// The steps taken by the most recent operation.
    pub fn trace(&self) -> &[Event<K>] {
        &self.trace
    }

    /// Removes every entry, keeping `max_keys`.
    pub fn clear(&mut self) {
        self.nodes = vec![Some(Node::empty_leaf())];
        self.free.clear();
        self.root = 0;
        self.len = 0;
        self.trace.clear();
    }

    // ----- lookups -------------------------------------------------------

    /// Returns the value for `key`, recording the path taken.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        self.trace.clear();
        let leaf = self.find_leaf(key);
        let pos = self.node(leaf).keys().binary_search(key).ok();
        self.trace.push(match pos {
            Some(_) => Event::Found { node: leaf },
            None => Event::NotFound { node: leaf },
        });
        let Node::Leaf { values, .. } = self.node(leaf) else {
            unreachable!("find_leaf returned an internal node")
        };
        pos.map(|i| &values[i])
    }

    pub fn contains_key(&mut self, key: &K) -> bool {
        self.get(key).is_some()
    }

    /// Returns every entry with `lo <= key < hi`, in order, by walking down
    /// to the first leaf and then along the leaf chain.
    pub fn range(&mut self, lo: &K, hi: &K) -> Vec<(&K, &V)> {
        self.trace.clear();
        let mut hits = Vec::new();
        if lo < hi {
            let mut leaf = Some(self.find_leaf(lo));
            'scan: while let Some(id) = leaf {
                self.trace.push(Event::ScanLeaf { node: id });
                let Node::Leaf { keys, next, .. } = self.node(id) else {
                    unreachable!("leaf chain points at an internal node")
                };
                let start = keys.partition_point(|k| k < lo);
                for (i, k) in keys.iter().enumerate().skip(start) {
                    if k >= hi {
                        break 'scan;
                    }
                    hits.push((id, i));
                }
                leaf = *next;
            }
        }
        hits.into_iter().map(|(id, i)| self.entry(id, i)).collect()
    }

    /// Iterates over all entries in key order.
    pub fn iter(&self) -> Iter<'_, K, V> {
        let mut id = self.root;
        while let Node::Internal { children, .. } = self.node(id) {
            id = children[0];
        }
        Iter {
            tree: self,
            leaf: Some(id),
            pos: 0,
        }
    }

    // ----- insert --------------------------------------------------------

    /// Inserts `key -> value`. Returns the previous value if the key existed.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.trace.clear();
        let root = self.root;
        let (old, split) = self.insert_into(root, key, value);
        if let Some((separator, right)) = split {
            let new_root = self.alloc(Node::Internal {
                keys: vec![separator],
                children: vec![root, right],
            });
            self.root = new_root;
            self.trace.push(Event::NewRoot { root: new_root });
        }
        if old.is_none() {
            self.len += 1;
        }
        old
    }

    /// Inserts below `id`. Returns the replaced value, and — if `id` had to
    /// split — the separator and the new right sibling for the parent.
    fn insert_into(&mut self, id: NodeId, key: K, value: V) -> (Option<V>, Option<(K, NodeId)>) {
        self.trace.push(Event::Visit { node: id });
        let descend = match self.node(id) {
            Node::Internal { keys, children } => {
                let i = child_index(keys, &key);
                Some((i, children[i]))
            }
            Node::Leaf { .. } => None,
        };

        match descend {
            None => {
                let Node::Leaf { keys, values, .. } = self.node_mut(id) else {
                    unreachable!()
                };
                match keys.binary_search(&key) {
                    Ok(i) => {
                        let old = mem::replace(&mut values[i], value);
                        self.trace.push(Event::Updated { node: id });
                        return (Some(old), None);
                    }
                    Err(i) => {
                        keys.insert(i, key);
                        values.insert(i, value);
                        self.trace.push(Event::Inserted { node: id });
                    }
                }
            }
            Some((i, child)) => {
                let (old, split) = self.insert_into(child, key, value);
                let Some((separator, right)) = split else {
                    return (old, None);
                };
                let Node::Internal { keys, children } = self.node_mut(id) else {
                    unreachable!()
                };
                keys.insert(i, separator);
                children.insert(i + 1, right);
            }
        }

        let split = (self.node(id).keys().len() > self.max_keys).then(|| self.split(id));
        (None, split)
    }

    /// Splits an overflowing node in two and returns the separator to push up
    /// together with the new right node.
    fn split(&mut self, id: NodeId) -> (K, NodeId) {
        let (separator, right_node) = match self.node_mut(id) {
            Node::Leaf { keys, values, next } => {
                let mid = keys.len() / 2;
                let right_keys = keys.split_off(mid);
                let right_values = values.split_off(mid);
                // In a B+tree the leaf keeps every key; the parent gets a copy.
                let separator = right_keys[0].clone();
                (
                    separator,
                    Node::Leaf {
                        keys: right_keys,
                        values: right_values,
                        next: *next,
                    },
                )
            }
            Node::Internal { keys, children } => {
                let mid = keys.len() / 2;
                let mut right_keys = keys.split_off(mid);
                // In an internal node the middle key moves up and is not kept.
                let separator = right_keys.remove(0);
                let right_children = children.split_off(mid + 1);
                (
                    separator,
                    Node::Internal {
                        keys: right_keys,
                        children: right_children,
                    },
                )
            }
        };
        let right = self.alloc(right_node);
        if let Node::Leaf { next, .. } = self.node_mut(id) {
            *next = Some(right);
        }
        self.trace.push(Event::Split {
            left: id,
            right,
            separator: separator.clone(),
        });
        (separator, right)
    }

    // ----- remove --------------------------------------------------------

    /// Removes `key`, returning its value if it was present.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.trace.clear();
        let root = self.root;
        let removed = self.remove_from(root, key);
        if removed.is_some() {
            self.len -= 1;
        }
        if let Node::Internal { keys, children } = self.node(self.root) {
            if keys.is_empty() {
                let (old, new) = (self.root, children[0]);
                self.release(old);
                self.root = new;
                self.trace.push(Event::RootCollapsed { old, new });
            }
        }
        removed
    }

    fn remove_from(&mut self, id: NodeId, key: &K) -> Option<V> {
        self.trace.push(Event::Visit { node: id });
        let descend = match self.node(id) {
            Node::Internal { keys, children } => {
                let i = child_index(keys, key);
                Some((i, children[i]))
            }
            Node::Leaf { .. } => None,
        };

        match descend {
            None => {
                let Node::Leaf { keys, values, .. } = self.node_mut(id) else {
                    unreachable!()
                };
                let removed = keys.binary_search(key).ok().map(|i| {
                    keys.remove(i);
                    values.remove(i)
                });
                self.trace.push(match removed {
                    Some(_) => Event::Removed { node: id },
                    None => Event::NotFound { node: id },
                });
                removed
            }
            Some((i, child)) => {
                let removed = self.remove_from(child, key)?;
                if self.node(child).keys().len() < self.min_keys() {
                    self.rebalance(id, i);
                }
                Some(removed)
            }
        }
    }

    /// Fixes the underflowing child at position `i` of `parent`: borrow from a
    /// sibling that can spare a key, otherwise merge with one.
    fn rebalance(&mut self, parent: NodeId, i: usize) {
        let Node::Internal { children, .. } = self.node(parent) else {
            unreachable!("rebalance on a leaf")
        };
        let left = i.checked_sub(1).map(|j| children[j]);
        let child = children[i];
        let right = children.get(i + 1).copied();
        let min = self.min_keys();

        if let Some(left) = left.filter(|&l| self.node(l).keys().len() > min) {
            self.borrow_from_left(parent, i, left, child);
        } else if let Some(right) = right.filter(|&r| self.node(r).keys().len() > min) {
            self.borrow_from_right(parent, i, child, right);
        } else if left.is_some() {
            self.merge(parent, i - 1);
        } else {
            self.merge(parent, i);
        }
    }

    fn borrow_from_left(&mut self, parent: NodeId, i: usize, left: NodeId, child: NodeId) {
        let mut left_node = self.take(left);
        let mut child_node = self.take(child);
        let Node::Internal {
            keys: parent_keys, ..
        } = self.node_mut(parent)
        else {
            unreachable!()
        };
        match (&mut left_node, &mut child_node) {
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
                parent_keys[i - 1] = ck[0].clone();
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
                ck.insert(0, mem::replace(&mut parent_keys[i - 1], lent));
                cc.insert(0, lc.pop().expect("lender has spare children"));
            }
            _ => unreachable!("siblings on different levels"),
        }
        self.put(left, left_node);
        self.put(child, child_node);
        self.trace.push(Event::BorrowFromLeft {
            from: left,
            to: child,
        });
    }

    fn borrow_from_right(&mut self, parent: NodeId, i: usize, child: NodeId, right: NodeId) {
        let mut child_node = self.take(child);
        let mut right_node = self.take(right);
        let Node::Internal {
            keys: parent_keys, ..
        } = self.node_mut(parent)
        else {
            unreachable!()
        };
        match (&mut child_node, &mut right_node) {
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
                parent_keys[i] = rk[0].clone();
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
                ck.push(mem::replace(&mut parent_keys[i], lent));
                cc.push(rc.remove(0));
            }
            _ => unreachable!("siblings on different levels"),
        }
        self.put(child, child_node);
        self.put(right, right_node);
        self.trace.push(Event::BorrowFromRight {
            from: right,
            to: child,
        });
    }

    /// Merges child `i + 1` of `parent` into child `i`.
    fn merge(&mut self, parent: NodeId, i: usize) {
        let Node::Internal { keys, children } = self.node_mut(parent) else {
            unreachable!()
        };
        let separator = keys.remove(i);
        let right = children.remove(i + 1);
        let left = children[i];
        let right_node = self.release(right);
        match (self.node_mut(left), right_node) {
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
                // The separator comes back down between the two halves.
                lk.push(separator);
                lk.extend(rk);
                lc.extend(rc);
            }
            _ => unreachable!("siblings on different levels"),
        }
        self.trace.push(Event::Merge {
            into: left,
            removed: right,
        });
    }

    // ----- inspection ----------------------------------------------------

    /// Every live node, breadth-first from the root.
    pub fn snapshot(&self) -> Vec<NodeView<K>> {
        let mut out = Vec::with_capacity(self.node_count());
        let mut queue = std::collections::VecDeque::from([self.root]);
        while let Some(id) = queue.pop_front() {
            let view = match self.node(id) {
                Node::Internal { keys, children } => {
                    queue.extend(children.iter().copied());
                    NodeView {
                        id,
                        kind: NodeKind::Internal,
                        keys: keys.clone(),
                        children: children.clone(),
                        next: None,
                    }
                }
                Node::Leaf { keys, next, .. } => NodeView {
                    id,
                    kind: NodeKind::Leaf,
                    keys: keys.clone(),
                    children: Vec::new(),
                    next: *next,
                },
            };
            out.push(view);
        }
        out
    }

    /// Checks every structural invariant of the tree. Meant for tests and
    /// debugging; returns a description of the first violation found.
    pub fn check_invariants(&self) -> Result<(), String> {
        let mut leaves = Vec::new();
        let mut leaf_depth = None;
        let mut reachable = 0;
        self.check_node(
            self.root,
            None,
            None,
            0,
            &mut leaf_depth,
            &mut leaves,
            &mut reachable,
        )?;

        if reachable != self.node_count() {
            return Err(format!(
                "{reachable} nodes reachable but {} allocated",
                self.node_count()
            ));
        }

        let mut chain = Vec::new();
        let mut cur = leaves.first().copied();
        while let Some(id) = cur {
            if chain.len() > leaves.len() {
                return Err("leaf chain has a cycle".into());
            }
            chain.push(id);
            let Node::Leaf { next, .. } = self.node(id) else {
                return Err(format!("leaf chain points at internal node {id}"));
            };
            cur = *next;
        }
        if chain != leaves {
            return Err(format!(
                "leaf chain {chain:?} != leaves in order {leaves:?}"
            ));
        }

        let count: usize = leaves.iter().map(|&id| self.node(id).keys().len()).sum();
        if count != self.len {
            return Err(format!("len is {} but leaves hold {count} keys", self.len));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn check_node(
        &self,
        id: NodeId,
        lo: Option<&K>,
        hi: Option<&K>,
        depth: usize,
        leaf_depth: &mut Option<usize>,
        leaves: &mut Vec<NodeId>,
        reachable: &mut usize,
    ) -> Result<(), String> {
        let node = self
            .nodes
            .get(id)
            .and_then(Option::as_ref)
            .ok_or_else(|| format!("node {id} is referenced but free"))?;
        *reachable += 1;
        let keys = node.keys();

        if !keys.windows(2).all(|w| w[0] < w[1]) {
            return Err(format!("keys of node {id} are not strictly increasing"));
        }
        if keys.len() > self.max_keys {
            return Err(format!(
                "node {id} has {} keys, max is {}",
                keys.len(),
                self.max_keys
            ));
        }
        if id != self.root && keys.len() < self.min_keys() {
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

        match node {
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
            Node::Leaf { values, .. } => {
                if values.len() != keys.len() {
                    return Err(format!("leaf {id} has mismatched keys and values"));
                }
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

    // ----- arena ---------------------------------------------------------

    fn node(&self, id: NodeId) -> &Node<K, V> {
        self.nodes[id].as_ref().expect("dangling node id")
    }

    fn node_mut(&mut self, id: NodeId) -> &mut Node<K, V> {
        self.nodes[id].as_mut().expect("dangling node id")
    }

    fn alloc(&mut self, node: Node<K, V>) -> NodeId {
        match self.free.pop() {
            Some(id) => {
                self.nodes[id] = Some(node);
                id
            }
            None => {
                self.nodes.push(Some(node));
                self.nodes.len() - 1
            }
        }
    }

    /// Frees a node and returns its contents.
    fn release(&mut self, id: NodeId) -> Node<K, V> {
        let node = self.take(id);
        self.free.push(id);
        node
    }

    /// Temporarily moves a node out of the arena; pair with [`Self::put`].
    fn take(&mut self, id: NodeId) -> Node<K, V> {
        self.nodes[id].take().expect("dangling node id")
    }

    fn put(&mut self, id: NodeId, node: Node<K, V>) {
        self.nodes[id] = Some(node);
    }

    fn find_leaf(&mut self, key: &K) -> NodeId {
        let mut id = self.root;
        loop {
            self.trace.push(Event::Visit { node: id });
            match self.node(id) {
                Node::Internal { keys, children } => id = children[child_index(keys, key)],
                Node::Leaf { .. } => return id,
            }
        }
    }

    fn entry(&self, id: NodeId, i: usize) -> (&K, &V) {
        let Node::Leaf { keys, values, .. } = self.node(id) else {
            unreachable!("entry in an internal node")
        };
        (&keys[i], &values[i])
    }
}

/// Iterator over a tree's entries in key order. See [`BTree::iter`].
pub struct Iter<'a, K, V> {
    tree: &'a BTree<K, V>,
    leaf: Option<NodeId>,
    pos: usize,
}

impl<'a, K: Ord + Clone, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let id = self.leaf?;
            let Node::Leaf { keys, values, next } = self.tree.node(id) else {
                unreachable!("leaf chain points at an internal node")
            };
            if self.pos < keys.len() {
                self.pos += 1;
                return Some((&keys[self.pos - 1], &values[self.pos - 1]));
            }
            self.leaf = *next;
            self.pos = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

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

    fn check(tree: &BTree<i32, i32>) {
        if let Err(e) = tree.check_invariants() {
            panic!("invariant violated: {e}\n{:#?}", tree.snapshot());
        }
    }

    #[test]
    fn rejects_tiny_nodes() {
        assert_eq!(
            BTree::<i32, i32>::new(2).unwrap_err(),
            Error::MaxKeysTooSmall(2)
        );
    }

    #[test]
    fn empty_tree() {
        let mut t = BTree::<i32, i32>::new(4).unwrap();
        assert!(t.is_empty());
        assert_eq!(t.height(), 1);
        assert_eq!(t.get(&1), None);
        assert_eq!(t.remove(&1), None);
        assert!(t.range(&0, &10).is_empty());
        check(&t);
    }

    #[test]
    fn insert_get_update() {
        let mut t = BTree::new(3).unwrap();
        for k in 0..100 {
            assert_eq!(t.insert(k, k * 10), None);
            check(&t);
        }
        assert_eq!(t.len(), 100);
        assert!(t.height() > 3);
        for k in 0..100 {
            assert_eq!(t.get(&k), Some(&(k * 10)));
        }
        assert_eq!(t.insert(42, 0), Some(420));
        assert_eq!(t.get(&42), Some(&0));
        assert_eq!(t.len(), 100);
        assert_eq!(t.get(&100), None);
    }

    #[test]
    fn first_split_creates_root() {
        let mut t = BTree::new(3).unwrap();
        for k in [10, 20, 30] {
            t.insert(k, ());
        }
        assert_eq!(t.height(), 1);
        t.insert(40, ());
        assert_eq!(t.height(), 2);
        assert!(matches!(t.trace().last(), Some(Event::NewRoot { .. })));
        assert!(t
            .trace()
            .iter()
            .any(|e| matches!(e, Event::Split { separator: 30, .. })));
    }

    #[test]
    fn lookups_visit_one_node_per_level() {
        let mut t = BTree::new(4).unwrap();
        for k in 0..500 {
            t.insert(k, ());
        }
        let h = t.height();
        t.get(&250);
        let visits = t
            .trace()
            .iter()
            .filter(|e| matches!(e, Event::Visit { .. }))
            .count();
        assert_eq!(visits, h);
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
                let mut t = BTree::new(max_keys).unwrap();
                for k in 0..n {
                    t.insert(k, k);
                }
                for &k in &order {
                    assert_eq!(t.remove(&k), Some(k), "max_keys={max_keys}");
                    check(&t);
                }
                assert!(t.is_empty());
                assert_eq!(t.height(), 1);
                assert_eq!(t.node_count(), 1);
            }
        }
    }

    #[test]
    fn deletes_shrink_the_tree() {
        let mut t = BTree::new(3).unwrap();
        for k in 0..50 {
            t.insert(k, ());
        }
        let mut saw = (false, false);
        for k in 0..50 {
            t.remove(&k);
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
    fn range_scan() {
        let mut t = BTree::new(3).unwrap();
        for k in (0..100).step_by(2) {
            t.insert(k, k);
        }
        let got: Vec<i32> = t.range(&11, &21).into_iter().map(|(k, _)| *k).collect();
        assert_eq!(got, vec![12, 14, 16, 18, 20]);
        assert!(t.range(&50, &50).is_empty());
        assert!(t.range(&60, &50).is_empty());
        assert_eq!(t.range(&-5, &1000).len(), 50);
    }

    #[test]
    fn matches_std_btreemap_under_random_operations() {
        for max_keys in 3..=8 {
            let mut rng = XorShift(0x9E37_79B9_7F4A_7C15 ^ max_keys as u64);
            let mut tree = BTree::new(max_keys).unwrap();
            let mut model = BTreeMap::new();
            for step in 0..4000 {
                let key = rng.below(300) as i32;
                match rng.below(10) {
                    0..=4 => {
                        let value = rng.next() as i32;
                        assert_eq!(tree.insert(key, value), model.insert(key, value));
                    }
                    5..=7 => assert_eq!(tree.remove(&key), model.remove(&key)),
                    8 => assert_eq!(tree.get(&key), model.get(&key)),
                    _ => {
                        let hi = key + rng.below(40) as i32;
                        let got: Vec<_> = tree
                            .range(&key, &hi)
                            .into_iter()
                            .map(|(k, v)| (*k, *v))
                            .collect();
                        let want: Vec<_> = model.range(key..hi).map(|(k, v)| (*k, *v)).collect();
                        assert_eq!(got, want);
                    }
                }
                assert_eq!(tree.len(), model.len());
                if step % 50 == 0 {
                    check(&tree);
                }
            }
            check(&tree);
            let all: Vec<_> = tree.iter().map(|(k, v)| (*k, *v)).collect();
            let want: Vec<_> = model.into_iter().collect();
            assert_eq!(all, want);
        }
    }
}
