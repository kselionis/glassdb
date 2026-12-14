import type { NodeView, Snapshot } from "./types";

export const CELL = 36;
export const NODE_H = 32;
const LEVEL_GAP = 72;
const LEAF_GAP = 22;

export type Placed = { node: NodeView; x: number; y: number; w: number; depth: number };

export type Layout = { placed: Map<number, Placed>; width: number; height: number };

export const nodeWidth = (n: NodeView) => Math.max(n.keys.length, 1) * CELL;

/**
 * Tidy-tree layout: leaves are laid out left to right in key order, and every
 * internal node is centred over its first and last child.
 */
export function layoutTree(snap: Snapshot): Layout {
  const byId = new Map(snap.nodes.map((n) => [n.id, n]));
  const placed = new Map<number, Placed>();
  let cursor = 0;

  const place = (id: number, depth: number): Placed => {
    const node = byId.get(id)!;
    const w = nodeWidth(node);
    const y = depth * (NODE_H + LEVEL_GAP);
    let x: number;
    if (node.kind === "leaf") {
      x = cursor;
      cursor += w + LEAF_GAP;
    } else {
      const kids = node.children.map((c) => place(c, depth + 1));
      const first = kids[0];
      const last = kids[kids.length - 1];
      x = (first.x + first.w / 2 + last.x + last.w / 2) / 2 - w / 2;
    }
    const p = { node, x, y, w, depth };
    placed.set(id, p);
    return p;
  };

  place(snap.root, 0);
  return {
    placed,
    width: Math.max(cursor - LEAF_GAP, CELL),
    height: snap.height * NODE_H + (snap.height - 1) * LEVEL_GAP,
  };
}

/** SVG path from child pointer `slot` of `parent` to the top of `child`. */
export function edgePath(parent: Placed, slot: number, child: Placed): string {
  const x1 = parent.x + slot * CELL;
  const y1 = parent.y + NODE_H;
  const x2 = child.x + child.w / 2;
  const y2 = child.y;
  const bend = (y2 - y1) / 2;
  return `M ${x1} ${y1} C ${x1} ${y1 + bend}, ${x2} ${y2 - bend}, ${x2} ${y2}`;
}
