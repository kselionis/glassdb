import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { GlassTree } from "./pkg/glassdb";
import { TreeView } from "./TreeView";
import { BufferPoolView } from "./BufferPoolView";
import { PageInspector } from "./PageInspector";
import { WalView } from "./WalView";
import { narrate, narrateRecovery, rolesOf, summarise } from "./narrate";
import { READ_ONLY_EVENTS, type Op, type Pool, type RecoveryReport, type Role, type Snapshot, type TraceEvent, type WalState } from "./types";

const I32_MIN = -2147483648;
const I32_MAX = 2147483647;
const SEED = [10, 20, 30, 5, 15, 25, 35, 12, 18, 40, 3, 27];

type Line = { id: number; cmd: string; result: string; detail: string; ok: boolean };

const parseKey = (s: string): number | null => {
  const n = Number(s.trim());
  return s.trim() !== "" && Number.isInteger(n) && n >= I32_MIN && n <= I32_MAX ? n : null;
};

const POOL_SIZES = [1, 2, 4, 8, 16, 64];

const readSnap = (t: GlassTree): Snapshot => JSON.parse(t.snapshot());
const readPool = (t: GlassTree): Pool => JSON.parse(t.pool());
const readWal = (t: GlassTree): WalState => JSON.parse(t.wal());
const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Builds a tree holding `entries`, then empties its log and cache so the next operation starts cold. */
function buildTree(maxKeys: number, frames: number, entries: [number, string][]) {
  const t = new GlassTree(maxKeys, frames);
  for (const [k, v] of entries) t.insert(k, v);
  t.checkpoint();
  t.setPoolFrames(frames);
  t.resetPoolStats();
  return t;
}

export default function App() {
  const tree = useRef<GlassTree>(null as unknown as GlassTree);
  if (!tree.current) tree.current = buildTree(3, 4, SEED.map((k) => [k, `row-${k}`]));

  const [snap, setSnap] = useState<Snapshot>(() => readSnap(tree.current));
  const [pool, setPool] = useState<Pool>(() => readPool(tree.current));
  const [wal, setWal] = useState<WalState>(() => readWal(tree.current));
  const [newFrom, setNewFrom] = useState(Infinity);
  const [recovery, setRecovery] = useState<string[] | null>(null);
  const [frames, setFrames] = useState(4);
  const [selected, setSelected] = useState<number | null>(null);
  const [before, setBefore] = useState<Snapshot>(snap);
  const [trace, setTrace] = useState<TraceEvent[]>([]);
  const [op, setOp] = useState<Op | null>(null);
  const [step, setStep] = useState(0);
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState(700);
  const [animate, setAnimate] = useState(true);
  const [lines, setLines] = useState<Line[]>([]);
  const lineId = useRef(0);

  const [keyText, setKeyText] = useState("22");
  const [valueText, setValueText] = useState("");
  const [loText, setLoText] = useState("10");
  const [hiText, setHiText] = useState("26");
  const [error, setError] = useState<string | null>(null);

  // ----- replay -----------------------------------------------------------

  useEffect(() => {
    if (!playing) return;
    if (step >= trace.length - 1) {
      setPlaying(false);
      return;
    }
    const timer = setTimeout(() => setStep((s) => s + 1), speed);
    return () => clearTimeout(timer);
  }, [playing, step, trace.length, speed]);

  const firstChange = trace.findIndex((e) => !READ_ONLY_EVENTS.has(e.type));
  // Show the tree as it was until the replay reaches the first structural change.
  const shown = firstChange !== -1 && step < firstChange ? before : snap;

  const { roles, path, touched } = useMemo(() => {
    const roles = new Map<number, Role>();
    const path = new Set<number>(); // nodes reached by descending
    const touched = new Set<number>(); // nodes read at all, including by scanning sideways
    trace.slice(0, step + 1).forEach((e) => {
      if (e.type === "visit") path.add(e.node);
      if (e.type === "visit" || e.type === "scanLeaf") touched.add(e.node);
    });
    const current = trace[step];
    if (current) for (const [id, role] of rolesOf(current)) roles.set(id, role);
    return { roles, path, touched };
  }, [trace, step]);

  const isKeyLit = useCallback(
    (node: number, key: number) => {
      if (!op || !trace.length) return false;
      if (op.kind === "range") return touched.has(node) && shown.nodes.find((n) => n.id === node)?.kind === "leaf" && key >= op.lo && key < op.hi;
      const committed = op.kind === "insert" && trace[step]?.type === "commit";
      const isLeaf = shown.nodes.find((n) => n.id === node)?.kind === "leaf";
      return key === op.key && (roles.get(node) === "hit" || (committed && isLeaf === true));
    },
    [op, trace, step, touched, roles, shown],
  );

  // ----- operations -------------------------------------------------------

  const log = (cmd: string, result: string, detail: string, ok = true) =>
    setLines((ls) => [{ id: ++lineId.current, cmd, result, detail, ok }, ...ls].slice(0, 40));

  const run = (next: Op) => {
    try {
      execute(next);
    } catch (e) {
      setError(message(e));
    }
  };

  /** Shows the log, marking the records of the transaction in `tr`, if any. */
  const showWal = (t: GlassTree, tr: TraceEvent[]) => {
    const state = readWal(t);
    const commits = state.records.filter((r) => r.kind.type === "commit");
    const previous = commits.at(-2)?.lsn ?? 0;
    setWal(state);
    setNewFrom(tr.some((e) => e.type === "commit") ? previous + 1 : Infinity);
  };

  const execute = (next: Op) => {
    const t = tree.current;
    const prev = snap;
    let cmd = "";
    let result = "";
    let ok = true;
    switch (next.kind) {
      case "insert": {
        const old = t.insert(next.key, next.value);
        cmd = `insert ${next.key} "${next.value}"`;
        result = old === undefined ? "inserted" : `updated (was "${old}")`;
        break;
      }
      case "get": {
        const v = t.get(next.key);
        cmd = `get ${next.key}`;
        ok = v !== undefined;
        result = ok ? `"${v}"` : "not found";
        break;
      }
      case "remove": {
        const v = t.remove(next.key);
        cmd = `delete ${next.key}`;
        ok = v !== undefined;
        result = ok ? `removed "${v}"` : "not found";
        break;
      }
      case "range": {
        const rows: [number, string][] = JSON.parse(t.range(next.lo, next.hi));
        cmd = `scan ${next.lo} ≤ key < ${next.hi}`;
        result = rows.length ? `${rows.length} row${rows.length > 1 ? "s" : ""}: ${rows.map(([k]) => k).join(", ")}` : "0 rows";
        break;
      }
    }
    const tr: TraceEvent[] = JSON.parse(t.trace());
    const after = readSnap(t);
    setBefore(prev);
    setSnap(after);
    setPool(readPool(t));
    showWal(t, tr);
    setRecovery(null);
    setTrace(tr);
    setOp(next);
    setStep(animate ? 0 : tr.length - 1);
    setPlaying(animate && tr.length > 1);
    setError(null);
    log(cmd, result, summarise(tr, after), ok);
  };

  const withKey = (f: (key: number) => void) => {
    const key = parseKey(keyText);
    if (key === null) return setError("Enter a whole number (32-bit).");
    f(key);
  };

  const replaceTree = (t: GlassTree, cmd: string, detail: string) => {
    tree.current.free();
    tree.current = t;
    resync();
    log(cmd, "ok", detail);
  };

  /** Shows the current tree from scratch, with no operation to replay. */
  const resync = () => {
    const t = tree.current;
    const s = readSnap(t);
    setSnap(s);
    setBefore(s);
    setPool(readPool(t));
    setSelected(null);
    setTrace([]);
    setOp(null);
    setStep(0);
    setPlaying(false);
    setError(null);
    showWal(t, []);
    setRecovery(null);
  };

  const checkpoint = () => {
    const pages = wal.loggedPages.length;
    tree.current.checkpoint();
    showWal(tree.current, []);
    log("checkpoint", "ok", `${pages} page${pages === 1 ? "" : "s"} copied to the data file, log emptied`);
  };

  const crash = (insertedKey: number | null) => {
    const t = tree.current;
    const value = valueText.trim() || `row-${insertedKey}`;
    try {
      const json = insertedKey === null ? t.crash() : t.crashMidInsert(insertedKey, value);
      const report: RecoveryReport = JSON.parse(json);
      resync();
      setRecovery(narrateRecovery(report, insertedKey));
      log(
        insertedKey === null ? "⚡ crash" : `⚡ crash during insert ${insertedKey}`,
        `recovered ${t.len} keys`,
        `${report.transactions} transaction${report.transactions === 1 ? "" : "s"} from the log`,
      );
    } catch (e) {
      setError(message(e));
    }
  };

  const allEntries = (): [number, string][] => JSON.parse(tree.current.entries());

  const changeMaxKeys = (m: number) => {
    const rows = allEntries();
    replaceTree(buildTree(m, frames, rows), `set max_keys = ${m}`, `rebuilt ${rows.length} keys`);
  };

  const changeFrames = (n: number) => {
    tree.current.setPoolFrames(n);
    tree.current.resetPoolStats();
    setFrames(n);
    setPool(readPool(tree.current));
    log(`set pool frames = ${n}`, "ok", "cache emptied");
  };

  const insertRandom = (count: number) => {
    const rows = allEntries();
    const t = new GlassTree(snap.maxKeys, frames);
    for (const [k, v] of rows) t.insert(k, v);
    const added: number[] = [];
    while (added.length < count) {
      const k = Math.floor(Math.random() * 100);
      if (t.insert(k, `row-${k}`) === undefined) added.push(k);
      if (t.len >= 100) break;
    }
    t.checkpoint();
    t.setPoolFrames(frames);
    t.resetPoolStats();
    replaceTree(t, `insert ${added.length} random`, added.join(", "));
  };

  const reset = () => replaceTree(buildTree(snap.maxKeys, frames, []), "reset", "empty tree");

  const cached = useMemo(() => new Set(pool.frames.flatMap((f) => (f.page === null ? [] : [f.page]))), [pool]);
  const logged = useMemo(() => new Set(wal.loggedPages), [wal]);
  // Peeking at a page never touches the cache, so this is safe during render.
  const pageBytes = selected !== null && selected < snap.pageCount ? tree.current.pageBytes(selected) : null;

  // ----- keyboard ---------------------------------------------------------

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.target instanceof HTMLInputElement) return;
      if (e.key !== "ArrowRight" && e.key !== "ArrowLeft") return;
      const delta = e.key === "ArrowRight" ? 1 : -1;
      setPlaying(false);
      setStep((s) => Math.min(Math.max(s + delta, 0), Math.max(trace.length - 1, 0)));
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [trace.length]);

  const onEnter = (f: () => void) => (e: ReactKeyboardEvent) => {
    if (e.key === "Enter") f();
  };

  const doInsert = () => withKey((key) => run({ kind: "insert", key, value: valueText.trim() || `row-${key}` }));
  const doRange = () => {
    const lo = parseKey(loText);
    const hi = parseKey(hiText);
    if (lo === null || hi === null) return setError("Range bounds must be whole numbers.");
    run({ kind: "range", lo, hi });
  };

  const done = trace.length > 0 && step >= trace.length - 1 && !playing;

  return (
    <div className="app">
      <header>
        <div className="brand">
          <svg viewBox="0 0 32 32" className="logo" aria-hidden>
            <rect x="3" y="3" width="26" height="26" rx="7" />
            <path d="M10 21l6-10 6 10" />
          </svg>
          <div>
            <h1>GlassDB</h1>
            <p>A database you can see through. This is its storage engine: a B+tree of 4 KiB pages with an LRU buffer pool and a write-ahead log, written in Rust and running in your browser via WebAssembly.</p>
          </div>
        </div>
        <dl className="stats">
          <div><dt>keys</dt><dd>{snap.len}</dd></div>
          <div><dt>height</dt><dd>{snap.height}</dd></div>
          <div><dt>nodes</dt><dd>{snap.nodes.length}</dd></div>
          <div><dt>keys / node</dt><dd>{snap.minKeys}–{snap.maxKeys}</dd></div>
          <div title={`${snap.pageCount} pages × 4 KiB, including the header page and ${snap.freePages} free pages`}><dt>pages</dt><dd>{snap.pageCount}</dd></div>
        </dl>
      </header>

      <main>
        <aside className="panel controls">
          <section>
            <h2>Key</h2>
            <div className="row">
              <input aria-label="Key" value={keyText} onChange={(e) => setKeyText(e.target.value)} onKeyDown={onEnter(doInsert)} inputMode="numeric" />
              <input aria-label="Value (optional)" placeholder="value (optional)" value={valueText} onChange={(e) => setValueText(e.target.value)} onKeyDown={onEnter(doInsert)} />
            </div>
            <div className="row buttons">
              <button className="primary" onClick={doInsert}>Insert</button>
              <button onClick={() => withKey((key) => run({ kind: "get", key }))}>Search</button>
              <button className="danger" onClick={() => withKey((key) => run({ kind: "remove", key }))}>Delete</button>
            </div>
          </section>

          <section>
            <h2>Range scan</h2>
            <div className="row range">
              <input aria-label="From (inclusive)" value={loText} onChange={(e) => setLoText(e.target.value)} onKeyDown={onEnter(doRange)} />
              <span>≤ key &lt;</span>
              <input aria-label="To (exclusive)" value={hiText} onChange={(e) => setHiText(e.target.value)} onKeyDown={onEnter(doRange)} />
            </div>
            <button onClick={doRange}>Scan</button>
          </section>

          {error && <p className="error">{error}</p>}

          <section>
            <h2>Tree</h2>
            <label className="field">
              <span>Max keys per node</span>
              <select value={snap.maxKeys} onChange={(e) => changeMaxKeys(Number(e.target.value))}>
                {[3, 4, 5, 6, 7, 8].map((m) => (
                  <option key={m} value={m}>{m}</option>
                ))}
              </select>
            </label>
            <label className="field">
              <span>Buffer pool frames</span>
              <select value={frames} onChange={(e) => changeFrames(Number(e.target.value))}>
                {POOL_SIZES.map((n) => (
                  <option key={n} value={n}>{n}</option>
                ))}
              </select>
            </label>
            <div className="row buttons">
              <button onClick={() => insertRandom(10)}>+10 random</button>
              <button onClick={reset}>Reset</button>
            </div>
          </section>

          <section>
            <h2>Playback</h2>
            <label className="field">
              <span>Animate steps</span>
              <input type="checkbox" checked={animate} onChange={(e) => setAnimate(e.target.checked)} />
            </label>
            <label className="field">
              <span>Speed</span>
              <input type="range" min={150} max={1500} step={50} value={1650 - speed} onChange={(e) => setSpeed(1650 - Number(e.target.value))} />
            </label>
          </section>

          <section className="legend">
            <h2>Legend</h2>
            <ul>
              <li><i className="sw internal" /> internal node: separators &amp; pointers</li>
              <li><i className="sw leaf" /> leaf: the actual rows</li>
              <li><i className="sw active" /> being read</li>
              <li><i className="sw hit" /> found / written</li>
              <li><i className="sw change" /> split · merge · new root</li>
              <li><i className="sw borrow" /> borrow from sibling</li>
              <li><i className="dot" /> page is in the buffer pool</li>
              <li><i className="dot dirty" /> newest version is only in the log</li>
            </ul>
          </section>
        </aside>

        <section className="canvas panel">
          <TreeView
            snap={shown}
            roles={roles}
            path={path}
            touched={touched}
            isKeyLit={isKeyLit}
            cached={cached}
            logged={logged}
            selected={selected}
            onSelect={(id) => setSelected((s) => (s === id ? null : id))}
          />
          <BufferPoolView pool={pool} logged={logged} onSelect={setSelected} />
          <WalView
            wal={wal}
            newFrom={newFrom}
            onSelect={setSelected}
            onCheckpoint={checkpoint}
            onCrash={() => crash(null)}
            onCrashMidInsert={() => withKey(crash)}
          />
          <div className="console" aria-live="polite">
            {lines.length === 0 && <div className="hint">Insert a key and watch the leaves split. Try 22, then 23 and 24.</div>}
            {lines.map((l) => (
              <div key={l.id} className={`line${l.ok ? "" : " bad"}`}>
                <span className="prompt">glassdb&gt;</span> <span className="cmd">{l.cmd}</span>
                <span className="arrow"> → </span>
                <span className="result">{l.result}</span>
                {l.detail && <span className="detail">  {l.detail}</span>}
              </div>
            ))}
          </div>
        </section>

        <aside className="panel steps">
          <div className="steps-head">
            <h2>What happened</h2>
            {trace.length > 0 && (
              <div className="transport">
                <button aria-label="Previous step" onClick={() => { setPlaying(false); setStep((s) => Math.max(s - 1, 0)); }}>‹</button>
                <button aria-label={playing ? "Pause" : "Replay"} onClick={() => { if (playing) setPlaying(false); else { if (done) setStep(0); setPlaying(true); } }}>
                  {playing ? "❚❚" : done ? "↺" : "▶"}
                </button>
                <button aria-label="Next step" onClick={() => { setPlaying(false); setStep((s) => Math.min(s + 1, trace.length - 1)); }}>›</button>
              </div>
            )}
          </div>
          {selected !== null && pageBytes && (
            <PageInspector page={selected} bytes={pageBytes} onClose={() => setSelected(null)} />
          )}
          {recovery ? (
            <ol className="recovery">
              {recovery.map((text, i) => (
                <li key={i}>{text}</li>
              ))}
            </ol>
          ) : trace.length === 0 ? (
            <p className="muted">Run an operation to see every step the engine takes. Use ← → to step through. Click a node to see the bytes of its page.</p>
          ) : (
            <ol>
              {trace.map((e, i) => (
                <li key={i} className={`${i === step ? "current" : ""}${i > step ? " future" : ""} t-${e.type}`} onClick={() => { setPlaying(false); setStep(i); }}>
                  {narrate(e, op, i < firstChange || firstChange === -1 ? before : snap)}
                </li>
              ))}
            </ol>
          )}
          <details className="explainer">
            <summary>How a B+tree works</summary>
            <p>Every node holds between {snap.minKeys} and {snap.maxKeys} keys (the root may hold fewer). Internal nodes only route: a separator <code>s</code> sends smaller keys left and keys ≥ <code>s</code> right. Rows live in the leaves, which are chained so range scans just walk sideways.</p>
            <p>Insert past {snap.maxKeys} keys and a node <b>splits</b>, pushing a separator up. When the root splits the tree grows a level, so every leaf always stays at the same depth. Delete below {snap.minKeys} and a node <b>borrows</b> from a sibling or <b>merges</b> with one.</p>
            <p>That is why a lookup in a billion rows reads only a handful of nodes: the height grows logarithmically.</p>
          </details>
          <details className="explainer">
            <summary>Pages and the buffer pool</summary>
            <p>Each node is stored in its own 4 KiB <b>page</b>, the unit a disk reads and writes. Page 0 holds the header (root page, free list, entry count). Click any node to see its bytes.</p>
            <p>Disks are slow, so pages are cached in a fixed number of memory <b>frames</b>. A <b>hit</b> finds the page already cached; a <b>miss</b> reads it from disk. When every frame is taken the least recently used page is <b>evicted</b>, and if the current operation changed it (<b>dirty</b>) it is written to the log first.</p>
            <p>Try 1 frame, then 16: same tree, very different I/O. Pages freed by merges go on a <b>free list</b> and are reused before the file grows.</p>
          </details>
          <details className="explainer">
            <summary>The write-ahead log</summary>
            <p>One insert can change several pages. If power failed after writing only some of them, the tree would be broken. So changes never go straight to the data file: they are appended to a <b>log</b>, followed by a <b>commit</b> record.</p>
            <p>After a crash the log is read back. Transactions with a commit record are kept; anything after the last one is ignored. Every record has a <b>checksum</b>, so a half-written one is recognised.</p>
            <p>A <b>checkpoint</b> copies logged pages into the data file and empties the log. Try <b>Crash mid-insert</b>: the insert is lost, the tree is not.</p>
          </details>
        </aside>
      </main>

      <footer>
        Open source · Rust + WebAssembly + React · <a href="https://github.com/kselionis/glassdb">source on GitHub</a>
      </footer>
    </div>
  );
}
