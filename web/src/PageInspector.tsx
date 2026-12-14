import { useMemo, useState } from "react";

type Field = "kind" | "count" | "ptr" | "key" | "len" | "val";
type Span = { start: number; end: number; field: Field; label: string };

const KINDS: Record<number, string> = { 1: "leaf", 2: "internal", 3: "free" };

/**
 * Splits a page into labelled fields, mirroring the layout documented in
 * crates/glassdb-core/src/node.rs.
 */
function annotate(bytes: Uint8Array): { spans: Span[]; used: number } {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const spans: Span[] = [];
  const kind = bytes[0];
  spans.push({ start: 0, end: 1, field: "kind", label: `page kind = ${kind} (${KINDS[kind] ?? "unknown"})` });

  if (kind === 3) {
    const next = view.getUint32(1, true);
    spans.push({ start: 1, end: 5, field: "ptr", label: `next free page = ${next || "none"}` });
    return { spans, used: 5 };
  }
  if (kind !== 1 && kind !== 2) return { spans, used: 1 };

  const count = view.getUint16(1, true);
  spans.push({ start: 1, end: 3, field: "count", label: `key count = ${count}` });
  const next = view.getUint32(3, true);
  spans.push({
    start: 3,
    end: 7,
    field: "ptr",
    label: kind === 1 ? `next leaf = ${next ? `page ${next}` : "none"}` : "unused (only leaves have a next pointer)",
  });

  let at = 7;
  const decoder = new TextDecoder();
  if (kind === 1) {
    for (let i = 0; i < count; i++) {
      spans.push({ start: at, end: at + 4, field: "key", label: `key ${i} = ${view.getInt32(at, true)} (i32, little-endian)` });
      at += 4;
      const len = view.getUint16(at, true);
      spans.push({ start: at, end: at + 2, field: "len", label: `value ${i} length = ${len} bytes` });
      at += 2;
      spans.push({ start: at, end: at + len, field: "val", label: `value ${i} = "${decoder.decode(bytes.subarray(at, at + len))}"` });
      at += len;
    }
  } else {
    for (let i = 0; i < count; i++) {
      spans.push({ start: at, end: at + 4, field: "key", label: `separator ${i} = ${view.getInt32(at, true)}` });
      at += 4;
    }
    for (let i = 0; i <= count; i++) {
      spans.push({ start: at, end: at + 4, field: "ptr", label: `child ${i} → page ${view.getUint32(at, true)}` });
      at += 4;
    }
  }
  return { spans, used: at };
}

const ROW = 8;
const hex = (b: number) => b.toString(16).padStart(2, "0");
const ascii = (b: number) => (b >= 0x20 && b < 0x7f ? String.fromCharCode(b) : "·");

type Props = { page: number; bytes: Uint8Array; onClose: () => void };

export function PageInspector({ page, bytes, onClose }: Props) {
  const { spans, used } = useMemo(() => annotate(bytes), [bytes]);
  const [hover, setHover] = useState<Span | null>(null);

  const spanAt = useMemo(() => {
    const map: (Span | undefined)[] = new Array(used);
    for (const s of spans) for (let i = s.start; i < s.end; i++) map[i] = s;
    return map;
  }, [spans, used]);

  const rows = Math.max(1, Math.ceil(used / ROW));

  return (
    <section className="inspector">
      <div className="inspector-head">
        <h2>Page {page} · raw bytes</h2>
        <button aria-label="Close page inspector" onClick={onClose}>×</button>
      </div>
      <div className="hexdump" onMouseLeave={() => setHover(null)}>
        {Array.from({ length: rows }, (_, r) => (
          <div className="hexrow" key={r}>
            <span className="offset">{hex((r * ROW) >> 8)}{hex((r * ROW) & 0xff)}</span>
            <span className="bytes">
              {Array.from({ length: ROW }, (_, c) => {
                const i = r * ROW + c;
                if (i >= used) return <span key={c} className="b pad">{hex(bytes[i] ?? 0)}</span>;
                const s = spanAt[i];
                return (
                  <span
                    key={c}
                    className={`b f-${s?.field ?? "none"}${hover && s === hover ? " on" : ""}`}
                    onMouseEnter={() => setHover(s ?? null)}
                  >
                    {hex(bytes[i])}
                  </span>
                );
              })}
            </span>
            <span className="ascii">
              {Array.from({ length: ROW }, (_, c) => (r * ROW + c < used ? ascii(bytes[r * ROW + c]) : " ")).join("")}
            </span>
          </div>
        ))}
      </div>
      <p className="hexnote">{hover ? hover.label : "Hover a byte to see what it means."}</p>
      <p className="muted small">
        {used} of {bytes.length.toLocaleString()} bytes used · the other {(bytes.length - used).toLocaleString()} are zeros.
      </p>
    </section>
  );
}
