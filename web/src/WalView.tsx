import { useEffect, useRef } from "react";
import type { WalState } from "./types";

type Props = {
  wal: WalState;
  /** Records with this number or higher were written by the last operation. */
  newFrom: number;
  onSelect: (page: number) => void;
  onCheckpoint: () => void;
  onCrash: () => void;
  onCrashMidInsert: () => void;
};

const size = (bytes: number) => (bytes < 1024 ? `${bytes} B` : `${(bytes / 1024).toFixed(1)} KB`);

export function WalView({ wal, newFrom, onSelect, onCheckpoint, onCrash, onCrashMidInsert }: Props) {
  const strip = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (strip.current) strip.current.scrollLeft = strip.current.scrollWidth;
  }, [wal]);

  return (
    <div className="pool wal">
      <div className="pool-head">
        <h2>Write-ahead log · {size(wal.bytes)}</h2>
        <span className="wal-actions">
          <button onClick={onCheckpoint} disabled={wal.records.length === 0} title="Copy logged pages into the data file and empty the log">
            Checkpoint
          </button>
          <button className="danger" onClick={onCrash} title="Lose everything in memory, then recover from disk">
            ⚡ Crash
          </button>
          <button className="danger" onClick={onCrashMidInsert} title="Insert the key on the left, but lose power while the log is being written">
            ⚡ Crash mid-insert
          </button>
        </span>
      </div>
      <div className="frames records" ref={strip}>
        {wal.records.length === 0 && <span className="muted">Empty: the data file is up to date.</span>}
        {wal.records.map((r) => {
          const fresh = r.lsn >= newFrom ? " fresh" : "";
          const title = `record ${r.lsn}, ${r.size} bytes at offset ${r.offset}`;
          const { kind } = r;
          return kind.type === "page" ? (
            <button key={r.lsn} className={`record${fresh}`} title={title} onClick={() => onSelect(kind.page)}>
              {kind.page === 0 ? "header" : `page ${kind.page}`}
            </button>
          ) : (
            <span key={r.lsn} className={`record commit${fresh}`} title={title}>
              ✓ commit
            </span>
          );
        })}
      </div>
    </div>
  );
}
