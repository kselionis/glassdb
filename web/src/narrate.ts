import type { Op, Role, Snapshot, TraceEvent } from "./types";

const n = (id: number) => `page ${id}`;
const cap = (s: string) => s[0].toUpperCase() + s.slice(1);
const keys = (count: number) => `${count} key${count === 1 ? "" : "s"}`;

/** One plain-English sentence per trace event. */
export function narrate(e: TraceEvent, op: Op | null, snap: Snapshot): string {
  const key = op && "key" in op ? op.key : op?.kind === "range" ? op.lo : undefined;
  switch (e.type) {
    case "visit": {
      const node = snap.nodes.find((x) => x.id === e.node);
      if (node?.kind === "internal" && key !== undefined)
        return `Read internal ${n(e.node)} and follow the pointer that covers ${key}.`;
      return `Read leaf ${n(e.node)}.`;
    }
    case "found":
      return `Found ${key} in leaf ${n(e.node)}.`;
    case "notFound":
      return `${key} is not in leaf ${n(e.node)}, so it is not in the tree.`;
    case "inserted":
      return `Insert ${key} into leaf ${n(e.node)}, keeping its keys sorted.`;
    case "updated":
      return `${key} already exists: replace its value in leaf ${n(e.node)}.`;
    case "removed":
      return `Remove ${key} from leaf ${n(e.node)}.`;
    case "split":
      return `${cap(n(e.left))} holds more than ${keys(snap.maxKeys)}, so split it: the upper half moves to new ${n(e.right)} and ${e.separator} goes up to the parent.`;
    case "newRoot":
      return `The root itself split, so create a new root on ${n(e.root)}. The tree is one level taller.`;
    case "borrowFromLeft":
      return `${cap(n(e.to))} has fewer than ${keys(snap.minKeys)}. Its left sibling, ${n(e.from)}, has one to spare, so borrow it and update the separator.`;
    case "borrowFromRight":
      return `${cap(n(e.to))} has fewer than ${keys(snap.minKeys)}. Its right sibling, ${n(e.from)}, has one to spare, so borrow it and update the separator.`;
    case "merge":
      return `Neither sibling can spare a key, so merge ${n(e.removed)} into ${n(e.into)}, drop their separator from the parent, and put ${n(e.removed)} on the free list.`;
    case "rootCollapsed":
      return `The root has a single child left, so ${n(e.new)} becomes the root and ${n(e.old)} goes on the free list. The tree is one level shorter.`;
    case "scanLeaf":
      return `Scan leaf ${n(e.node)}, then follow its next pointer to the right.`;
  }
}

/** Nodes an event is about, and how to draw them. */
export function rolesOf(e: TraceEvent): [number, Role][] {
  switch (e.type) {
    case "visit":
    case "scanLeaf":
      return [[e.node, "active"]];
    case "found":
    case "inserted":
    case "updated":
      return [[e.node, "hit"]];
    case "notFound":
    case "removed":
      return [[e.node, "miss"]];
    case "split":
      return [[e.left, "change"], [e.right, "change"]];
    case "newRoot":
      return [[e.root, "change"]];
    case "borrowFromLeft":
    case "borrowFromRight":
      return [[e.from, "borrow"], [e.to, "borrow"]];
    case "merge":
      return [[e.into, "change"]];
    case "rootCollapsed":
      return [[e.new, "change"]];
  }
}

/** A short label for the console line summarising an operation. */
export function summarise(trace: TraceEvent[], snap: Snapshot): string {
  const count = (t: TraceEvent["type"]) => trace.filter((e) => e.type === t).length;
  const parts: string[] = [];
  const visits = count("visit");
  if (visits) parts.push(`${visits} node${visits > 1 ? "s" : ""} read`);
  const scans = count("scanLeaf");
  if (scans) parts.push(`${scans} leaf scan${scans > 1 ? "s" : ""}`);
  const splits = count("split");
  if (splits) parts.push(`${splits} split${splits > 1 ? "s" : ""}`);
  const borrows = count("borrowFromLeft") + count("borrowFromRight");
  if (borrows) parts.push(`${borrows} borrow${borrows > 1 ? "s" : ""}`);
  const merges = count("merge");
  if (merges) parts.push(`${merges} merge${merges > 1 ? "s" : ""}`);
  if (count("newRoot")) parts.push(`height → ${snap.height}`);
  if (count("rootCollapsed")) parts.push(`height → ${snap.height}`);
  return parts.join(" · ");
}
