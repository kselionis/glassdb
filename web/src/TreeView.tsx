import { useMemo, type CSSProperties } from "react";
import { CELL, NODE_H, edgePath, layoutTree } from "./layout";
import type { Role, Snapshot } from "./types";

type Props = {
  snap: Snapshot;
  roles: Map<number, Role>;
  /** Nodes reached by descending: their connecting edges light up. */
  path: Set<number>;
  /** Every node read so far. */
  touched: Set<number>;
  isKeyLit: (node: number, key: number) => boolean;
  /** Pages currently in the buffer pool. */
  cached: Set<number>;
  /** Pages whose newest version is only in the log. */
  logged: Set<number>;
  selected: number | null;
  onSelect: (id: number) => void;
};

const PAD = 28;

export function TreeView({ snap, roles, path, touched, isKeyLit, cached, logged, selected, onSelect }: Props) {
  const { placed, width, height } = useMemo(() => layoutTree(snap), [snap]);
  const all = [...placed.values()];

  return (
    <svg
      className="tree"
      viewBox={`${-PAD} ${-PAD} ${width + PAD * 2} ${height + PAD * 2}`}
      preserveAspectRatio="xMidYMid meet"
      role="img"
      aria-label={`B+tree with ${snap.len} keys and height ${snap.height}`}
    >
      <defs>
        <marker id="arrow" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="7" markerHeight="7" orient="auto">
          <path d="M0 0 L8 4 L0 8 z" className="arrowhead" />
        </marker>
      </defs>

      {/* parent → child pointers */}
      {all.flatMap((p) =>
        p.node.children.map((c, slot) => {
          const child = placed.get(c)!;
          const lit = path.has(p.node.id) && path.has(c);
          return (
            <path
              key={`e${p.node.id}-${c}`}
              className={`edge${lit ? " lit" : ""}`}
              style={{ d: `path("${edgePath(p, slot, child)}")` } as CSSProperties}
            />
          );
        }),
      )}

      {/* leaf → next leaf pointers */}
      {all
        .filter((p) => p.node.next !== null && placed.has(p.node.next))
        .map((p) => {
          const next = placed.get(p.node.next!)!;
          const y = p.y + NODE_H / 2;
          return (
            <path
              key={`n${p.node.id}`}
              className="next"
              markerEnd="url(#arrow)"
              style={{ d: `path("M ${p.x + p.w + 2} ${y} L ${next.x - 3} ${y}")` } as CSSProperties}
            />
          );
        })}

      {all.map((p) => {
        const role = roles.get(p.node.id) ?? (touched.has(p.node.id) ? "path" : undefined);
        return (
          <g
            key={p.node.id}
            className={`node ${p.node.kind}${role ? ` role-${role}` : ""}${selected === p.node.id ? " selected" : ""}`}
            style={{ transform: `translate(${p.x}px, ${p.y}px)` }}
            onClick={() => onSelect(p.node.id)}
            role="button"
            aria-label={`Inspect page ${p.node.id}`}
          >
            <g className="pop">
              <rect className="box" width={p.w} height={NODE_H} rx={7} />
              <rect className="bar" width={p.w} height={3} rx={1.5} />
              {p.node.keys.map((k, i) => (
                <g key={i}>
                  {i > 0 && <line className="divider" x1={i * CELL} x2={i * CELL} y1={6} y2={NODE_H - 6} />}
                  {isKeyLit(p.node.id, k) && (
                    <rect className="key-lit" x={i * CELL + 3} y={6} width={CELL - 6} height={NODE_H - 10} rx={4} />
                  )}
                  <text className="key" x={i * CELL + CELL / 2} y={NODE_H / 2 + 1}>
                    {k}
                  </text>
                </g>
              ))}
              {p.node.keys.length === 0 && (
                <text className="key empty" x={CELL / 2} y={NODE_H / 2 + 1}>
                  ∅
                </text>
              )}
              <text className="node-id" x={0} y={-6}>
                page {p.node.id}
              </text>
              {cached.has(p.node.id) && (
                <circle className="badge" cx={p.w} cy={7} r={3.5}>
                  <title>in the buffer pool</title>
                </circle>
              )}
              {logged.has(p.node.id) && (
                <circle className="badge logged" cx={p.w} cy={NODE_H - 6} r={3.5}>
                  <title>newest version is only in the log</title>
                </circle>
              )}
            </g>
          </g>
        );
      })}
    </svg>
  );
}
