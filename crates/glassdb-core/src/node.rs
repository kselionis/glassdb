//! On-page layout of B+tree nodes and of the file header.
//!
//! ```text
//! page 0: header
//!   magic "GLASSDB\x01"   8 bytes
//!   page size             u32
//!   max keys per node     u32
//!   root page             u32
//!   free list head        u32   (0 = empty)
//!   free page count       u32
//!   number of entries     u64
//!
//! leaf node
//!   kind = 1              u8
//!   key count n           u16
//!   next leaf             u32   (0 = none)
//!   n × (key, value)
//!
//! internal node
//!   kind = 2              u8
//!   key count n           u16
//!   unused                u32
//!   n × key
//!   (n + 1) × child page  u32
//!
//! free page
//!   kind = 3              u8
//!   next free page        u32   (0 = none)
//! ```
//!
//! Page 0 is always the header, so 0 can mean "no page" everywhere else.

use crate::codec::{Codec, Corrupt, Reader};
use crate::storage::{PageId, PAGE_SIZE};

pub const KIND_LEAF: u8 = 1;
pub const KIND_INTERNAL: u8 = 2;
pub const KIND_FREE: u8 = 3;

/// Bytes before the first key of a node: kind, key count, next pointer.
pub const NODE_HEADER_LEN: usize = 1 + 2 + 4;

const MAGIC: &[u8; 8] = b"GLASSDB\x01";

#[derive(Debug, Clone, PartialEq)]
pub enum Node<K, V> {
    Internal {
        keys: Vec<K>,
        children: Vec<PageId>,
    },
    Leaf {
        keys: Vec<K>,
        values: Vec<V>,
        next: Option<PageId>,
    },
}

impl<K: Codec, V: Codec> Node<K, V> {
    pub fn empty_leaf() -> Self {
        Node::Leaf {
            keys: Vec::new(),
            values: Vec::new(),
            next: None,
        }
    }

    pub fn keys(&self) -> &[K] {
        match self {
            Node::Internal { keys, .. } | Node::Leaf { keys, .. } => keys,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256);
        match self {
            Node::Leaf { keys, values, next } => {
                out.push(KIND_LEAF);
                out.extend_from_slice(&(keys.len() as u16).to_le_bytes());
                out.extend_from_slice(&next.unwrap_or(0).to_le_bytes());
                for (k, v) in keys.iter().zip(values) {
                    k.encode(&mut out);
                    v.encode(&mut out);
                }
            }
            Node::Internal { keys, children } => {
                out.push(KIND_INTERNAL);
                out.extend_from_slice(&(keys.len() as u16).to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
                for k in keys {
                    k.encode(&mut out);
                }
                for c in children {
                    out.extend_from_slice(&c.to_le_bytes());
                }
            }
        }
        assert!(out.len() <= PAGE_SIZE, "node does not fit in a page");
        out
    }

    pub fn decode(page: &[u8]) -> Result<Self, Corrupt> {
        let mut r = Reader::new(page);
        let kind = r.u8()?;
        let n = r.u16()? as usize;
        let next = r.u32()?;
        match kind {
            KIND_LEAF => {
                let mut keys = Vec::with_capacity(n);
                let mut values = Vec::with_capacity(n);
                for _ in 0..n {
                    keys.push(K::decode(&mut r)?);
                    values.push(V::decode(&mut r)?);
                }
                Ok(Node::Leaf {
                    keys,
                    values,
                    next: (next != 0).then_some(next),
                })
            }
            KIND_INTERNAL => {
                let keys = (0..n)
                    .map(|_| K::decode(&mut r))
                    .collect::<Result<_, _>>()?;
                let children = (0..=n).map(|_| r.u32()).collect::<Result<_, _>>()?;
                Ok(Node::Internal { keys, children })
            }
            KIND_FREE => Err(Corrupt("expected a node, found a free page".into())),
            other => Err(Corrupt(format!("unknown page kind {other}"))),
        }
    }
}

pub fn encode_free(next: PageId) -> Vec<u8> {
    let mut out = vec![KIND_FREE];
    out.extend_from_slice(&next.to_le_bytes());
    out
}

pub fn decode_free(page: &[u8]) -> Result<PageId, Corrupt> {
    let mut r = Reader::new(page);
    match r.u8()? {
        KIND_FREE => r.u32(),
        other => Err(Corrupt(format!("expected a free page, found kind {other}"))),
    }
}

/// The contents of page 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub max_keys: u32,
    pub root: PageId,
    pub free_head: PageId,
    pub free_count: u32,
    pub len: u64,
}

impl Header {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        for n in [
            PAGE_SIZE as u32,
            self.max_keys,
            self.root,
            self.free_head,
            self.free_count,
        ] {
            out.extend_from_slice(&n.to_le_bytes());
        }
        out.extend_from_slice(&self.len.to_le_bytes());
        out
    }

    /// Decodes a header, or returns `None` if the page is not a GlassDB header.
    pub fn decode(page: &[u8]) -> Result<Option<Self>, Corrupt> {
        let mut r = Reader::new(page);
        if r.take(MAGIC.len())? != MAGIC {
            return Ok(None);
        }
        let page_size = r.u32()?;
        if page_size as usize != PAGE_SIZE {
            return Err(Corrupt(format!(
                "file uses {page_size}-byte pages, this build uses {PAGE_SIZE}"
            )));
        }
        Ok(Some(Header {
            max_keys: r.u32()?,
            root: r.u32()?,
            free_head: r.u32()?,
            free_count: r.u32()?,
            len: r.u64()?,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaf_round_trip_and_layout() {
        let leaf: Node<i32, String> = Node::Leaf {
            keys: vec![1, 2],
            values: vec!["a".into(), "bc".into()],
            next: Some(7),
        };
        let bytes = leaf.encode();
        assert_eq!(
            bytes,
            [
                1, 2, 0, 7, 0, 0, 0, // kind, count, next
                1, 0, 0, 0, 1, 0, b'a', // key 1, "a"
                2, 0, 0, 0, 2, 0, b'b', b'c', // key 2, "bc"
            ]
        );
        assert_eq!(Node::decode(&bytes).unwrap(), leaf);
    }

    #[test]
    fn internal_round_trip() {
        let node: Node<i32, ()> = Node::Internal {
            keys: vec![10, 20],
            children: vec![3, 4, 5],
        };
        let mut page = node.encode();
        page.resize(PAGE_SIZE, 0);
        assert_eq!(Node::decode(&page).unwrap(), node);
    }

    #[test]
    fn rejects_garbage() {
        assert!(Node::<i32, ()>::decode(&[0; 16]).is_err());
        assert!(Node::<i32, ()>::decode(&encode_free(3)).is_err());
        assert_eq!(decode_free(&encode_free(3)).unwrap(), 3);
        assert!(decode_free(&[KIND_LEAF, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn header_round_trip() {
        let h = Header {
            max_keys: 4,
            root: 9,
            free_head: 2,
            free_count: 1,
            len: 1234,
        };
        assert_eq!(Header::decode(&h.encode()).unwrap(), Some(h));
        assert_eq!(Header::decode(&[0; 64]).unwrap(), None);
    }
}
