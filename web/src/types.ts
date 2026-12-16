// Shapes of the JSON produced by crates/glassdb-wasm.

export type NodeView = {
  id: number;
  kind: "internal" | "leaf";
  keys: number[];
  children: number[];
  next: number | null;
};

export type Snapshot = {
  root: number;
  len: number;
  height: number;
  maxKeys: number;
  minKeys: number;
  pageCount: number;
  freePages: number;
  nodes: NodeView[];
};

export type FrameView = { frame: number; page: number | null; dirty: boolean };

export type PoolStats = {
  hits: number;
  misses: number;
  evictions: number;
  diskReads: number;
  diskWrites: number;
};

export type PoolEvent =
  | { type: "hit"; page: number; frame: number }
  | { type: "miss"; page: number; frame: number }
  | { type: "evict"; page: number; frame: number; dirty: boolean };

export type Pool = { frames: FrameView[]; stats: PoolStats; events: PoolEvent[] };

export type LogRecord = {
  lsn: number;
  offset: number;
  size: number;
  kind: { type: "page"; page: number } | { type: "commit"; pages: number };
};

export type WalState = { records: LogRecord[]; bytes: number; loggedPages: number[] };

export type RecoveryReport = {
  logBytes: number;
  transactions: number;
  pages: number;
  uncommittedRecords: number;
  tornBytes: number;
};

export type TraceEvent =
  | { type: "visit"; node: number }
  | { type: "found"; node: number }
  | { type: "notFound"; node: number }
  | { type: "inserted"; node: number }
  | { type: "updated"; node: number }
  | { type: "removed"; node: number }
  | { type: "split"; left: number; right: number; separator: number }
  | { type: "newRoot"; root: number }
  | { type: "borrowFromLeft"; from: number; to: number }
  | { type: "borrowFromRight"; from: number; to: number }
  | { type: "merge"; into: number; removed: number }
  | { type: "rootCollapsed"; old: number; new: number }
  | { type: "scanLeaf"; node: number }
  | { type: "commit"; lsn: number; pages: number };

/** Events that only read the tree; everything else changes its shape. */
export const READ_ONLY_EVENTS = new Set<TraceEvent["type"]>(["visit", "found", "notFound", "scanLeaf", "commit"]);

export type Op =
  | { kind: "insert"; key: number; value: string }
  | { kind: "get"; key: number }
  | { kind: "remove"; key: number }
  | { kind: "range"; lo: number; hi: number };

/** How a node is drawn at the current step of a replay. */
export type Role = "path" | "active" | "hit" | "miss" | "change" | "borrow";
