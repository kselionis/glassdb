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
  nodes: NodeView[];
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
  | { type: "scanLeaf"; node: number };

/** Events that only read the tree; everything else changes its shape. */
export const READ_ONLY_EVENTS = new Set<TraceEvent["type"]>(["visit", "found", "notFound", "scanLeaf"]);

export type Op =
  | { kind: "insert"; key: number; value: string }
  | { kind: "get"; key: number }
  | { kind: "remove"; key: number }
  | { kind: "range"; lo: number; hi: number };

/** How a node is drawn at the current step of a replay. */
export type Role = "path" | "active" | "hit" | "miss" | "change" | "borrow";
