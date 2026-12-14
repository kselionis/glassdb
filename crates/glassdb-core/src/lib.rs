//! # glassdb-core
//!
//! The storage engine of GlassDB — a small relational database written from
//! scratch to be *seen through*. Every operation records a trace of what it
//! did (which nodes it visited, which nodes split or merged) so that a UI can
//! replay it step by step.
//!
//! Milestone 1 is an in-memory [`BTree`] (a B+tree: values live in the
//! leaves, leaves are linked for range scans).

pub mod btree;

pub use btree::{BTree, Error, Event, NodeId, NodeKind, NodeView, MIN_MAX_KEYS};
