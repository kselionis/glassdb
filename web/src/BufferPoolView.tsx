import type { Pool } from "./types";

type FrameStatus = { kind: "hit" | "miss"; evicted?: { page: number; dirty: boolean } };

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;

type Props = { pool: Pool; logged: Set<number>; onSelect: (page: number) => void };

export function BufferPoolView({ pool, logged, onSelect }: Props) {
  // What happened to each frame during the last operation.
  const status = new Map<number, FrameStatus>();
  for (const e of pool.events) {
    const prev = status.get(e.frame);
    if (e.type === "evict") status.set(e.frame, { kind: "miss", evicted: { page: e.page, dirty: e.dirty } });
    else status.set(e.frame, { kind: e.type, evicted: e.type === "miss" ? prev?.evicted : undefined });
  }

  const count = (t: string) => pool.events.filter((e) => e.type === t).length;
  const hits = count("hit");
  const misses = count("miss");
  const evictions = pool.events.filter((e) => e.type === "evict");
  const writeBacks = evictions.filter((e) => e.type === "evict" && e.dirty).length;
  const { stats } = pool;
  const total = stats.hits + stats.misses;

  return (
    <div className="pool">
      <div className="pool-head">
        <h2>Buffer pool · {plural(pool.frames.length, "frame")}</h2>
        <span className="pool-last">
          {pool.events.length === 0 ? (
            "no page reads in the last operation"
          ) : (
            <>
              last op: <b className="c-hit">{plural(hits, "hit")}</b> · <b className="c-miss">{misses} {misses === 1 ? "miss" : "misses"}</b>
              {evictions.length > 0 && (
                <>
                  {" "}· <b className="c-evict">{plural(evictions.length, "eviction")}</b>
                  {writeBacks > 0 && ` (${writeBacks} written to the log)`}
                </>
              )}
            </>
          )}
        </span>
        <span className="pool-total">
          hit rate {total ? Math.round((stats.hits / total) * 100) : 0}% · {stats.diskReads} disk reads · {stats.diskWrites} disk writes
        </span>
      </div>
      <div className="frames">
        {pool.frames.map((f) => {
          const s = status.get(f.frame);
          return (
            <button
              key={f.frame}
              className={`frame${f.page === null ? " empty" : ""}${s ? ` s-${s.kind}` : ""}`}
              onClick={() => f.page !== null && onSelect(f.page)}
              disabled={f.page === null}
              title={f.page === null ? "empty frame" : `frame ${f.frame} holds page ${f.page}${logged.has(f.page) ? " (newest version is only in the log)" : ""}`}
            >
              <span className="frame-no">frame {f.frame}</span>
              <span className="frame-page">{f.page === null ? "—" : `page ${f.page}`}</span>
              {f.page !== null && logged.has(f.page) && <span className="dirty" aria-label="only in the log" />}
              {s?.evicted && (
                <span className="evicted">
                  evicted {s.evicted.page}
                  {s.evicted.dirty ? " ✎" : ""}
                </span>
              )}
            </button>
          );
        })}
      </div>
    </div>
  );
}
