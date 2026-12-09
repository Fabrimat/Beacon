// Client - CPU Profiler: the in-game client profiler (not the script profiler). Start and Stop
// are debugger requests; the profile streams in as stats of the groups `low`, `mid` and `high`
// (one value per scope, as rows or as stats named by the scope) and `indents` (the scope list and
// each scope's depth). Drawn as one lane per scope: a band from low to high and the midline.
import { useRef, useState } from "react";
import { type TabCtx, requests, useRequests } from "./ctx";
import { type Series, TICKS_PER_SECOND, WHISKER_GROUPS, numeric, whiskerMatches } from "./model";
import { RequestBanner } from "./banner";

const START = "Start CPU Profiler";
const STOP = "Stop CPU Profiler";

const WINDOWS: [string, number][] = [
  ["5 seconds", 5],
  ["10 seconds", 10],
  ["30 seconds", 30],
  ["1 minute", 60],
  ["5 minutes", 300],
  ["10 minutes", 600],
];
type Unit = "ms" | "us" | "ns";
type Lanes = "range-and-midline" | "midline-only";

export interface Scope {
  key: string;
  label: string;
  /** "parent > child": the scope's path, the lane label's tooltip. */
  displayPath: string;
  depth: number;
  /** One sample per tick that carried values. */
  samples: { t: number; low: number; mid: number; high: number }[];
}

/** A depth from an indent string: a number, or the number of spaces (tabs count 4). */
export function indentDepth(raw: string): number {
  const norm = raw.replace(/\t/g, "    ");
  const t = norm.trim();
  if (/^-?\d+$/.test(t)) return Math.max(0, Number.parseInt(t, 10));
  return Math.max(0, norm.length);
}

const splitIndent = (label: string) => {
  const m = label.match(/^(\s+)(.*)$/);
  return m ? { label: m[2], depth: indentDepth(m[1]) } : { label, depth: undefined as number | undefined };
};

const num = (v: string | undefined) => {
  const n = numeric(v);
  return Number.isNaN(n) ? undefined : n;
};

/** The scope list and each scope's samples, from what the store holds of the whisker groups. */
export function buildScopes(list: Series[]): { scopes: Scope[]; newest: number } {
  const of = (g: string) => list.filter((s) => s.group === g);
  // the scope list: the latest `indents` rows `[label, indent]` (the depth is the indent's
  // length), or one stat per scope whose value is the indent
  const scopes: Scope[] = [];
  const indentRows: { label: string; depth: number }[] = [];
  let i0 = 0;
  for (const s of of("indents")) {
    const h = s.rowHist[s.rowHist.length - 1];
    if (h) for (const r of h.rows) indentRows.push({ label: r[0] || `Scope ${++i0}`, depth: (r[1] ?? "").length });
    else if (s.text.length || s.points.length) {
      const raw = s.text[0] ?? String(s.points[s.points.length - 1].v);
      indentRows.push({ label: s.name, depth: indentDepth(raw) });
    }
  }
  const seen = new Map<string, number>();
  const stack: string[] = [];
  indentRows.forEach((r) => {
    const n = (seen.get(r.label) ?? 0) + 1;
    seen.set(r.label, n);
    stack.length = Math.min(stack.length, r.depth);
    const displayPath = [...stack, r.label].join(" > ");
    stack[r.depth] = r.label;
    scopes.push({ key: `${r.label}#${n}`, label: r.label, displayPath, depth: r.depth, samples: [] });
  });
  const byLabel = (label: string, index: number) =>
    scopes[index]?.label === label ? scopes[index] : scopes.find((s) => s.label === label);
  const extra = (label: string, key: string, depth: number) => {
    const n: Scope = { key, label, displayPath: label, depth, samples: [] };
    scopes.push(n);
    return n;
  };
  // one sample per scope and tick: found by tick, so a redraw is linear in the history
  const byTick = new Map<Scope, Map<number, Scope["samples"][number]>>();
  const sample = (scope: Scope, t: number, lane: "low" | "mid" | "high", v: number) => {
    let ticks = byTick.get(scope);
    if (!ticks) byTick.set(scope, (ticks = new Map()));
    let e = ticks.get(t);
    if (!e) {
      const prev = scope.samples[scope.samples.length - 1];
      e = { t, low: prev?.low ?? 0, mid: prev?.mid ?? 0, high: prev?.high ?? 0 };
      scope.samples.push(e);
      ticks.set(t, e);
    }
    e[lane] = v;
  };
  let newest = 0;
  for (const lane of ["low", "mid", "high"] as const) {
    for (const s of of(lane)) {
      for (const h of s.rowHist) {
        newest = Math.max(newest, h.t);
        h.rows.forEach((r, i) => {
          const { label, depth } = splitIndent(r[0] || `Scope ${i + 1}`);
          const v = num(r[1]);
          if (v === undefined) return;
          const scope = byLabel(label, i) ?? extra(label, `${label}#fallback_${i}`, depth ?? 0);
          sample(scope, h.t, lane, v);
        });
      }
      // a scope per stat: its points are the samples
      if (s.rowHist.length === 0 && s.points.length > 0) {
        const scope = byLabel(s.name, scopes.length) ?? extra(s.name, `${s.name}#fallback`, 0);
        for (const p of s.points) {
          newest = Math.max(newest, p.t);
          sample(scope, p.t, lane, p.v);
        }
      }
    }
  }
  for (const sc of scopes) sc.samples.sort((a, b) => a.t - b.t);
  return { scopes, newest };
}

const fmt = (v: number, u: Unit) => {
  // the game reports nanoseconds
  const c = (x: number, d: number) => (Math.ceil(x * 10 ** d) / 10 ** d).toFixed(d);
  if (u === "ms") return `${c(v / 1e6, 3)} ms`;
  if (u === "us") return `${c(v / 1e3, 1)} us`;
  return `${v} ns`;
};

const FILL = ["#6cb6ff", "#f2b441", "#7ee787", "#ff8f7a", "#d2a8ff"];
const MID = FILL.map((c) => `color-mix(in srgb, ${c} 50%, white)`);
const depthColor = (d: number, p: string[]) => p[Math.abs(d) % p.length];

const ROW_H = 72;
const ROW_PAD = 10;
const TICK_GAP = 12;
const PLOT_W = 700;
const MIN_LABEL = 220;
const MAX_DEPTH_ALL = Number.MAX_SAFE_INTEGER;
const clamp01 = (x: number) => Math.max(0, Math.min(1, x));

/** The window's drawn rows: per-lane normalisation, sorted low/mid/high, parent/child metrics. */
function laneModel(visible: Scope[], windowTicks: number, midOnly: boolean) {
  let min = Infinity;
  let max = -Infinity;
  for (const sc of visible) for (const s of sc.samples) {
    min = Math.min(min, s.t);
    max = Math.max(max, s.t);
  }
  if (!Number.isFinite(min)) return null;
  const start = Math.max(min, max - windowTicks);
  const clamped = (s: Scope["samples"][number]) => {
    const lo = Math.min(s.low, s.mid, s.high);
    const hi = Math.max(s.low, s.mid, s.high);
    return { t: s.t, lo, hi, mid: Math.min(hi, Math.max(lo, s.mid)) };
  };
  const lanes = visible.map((scope) => {
    const samples = scope.samples.filter((s) => s.t >= start && s.t <= max).map(clamped);
    let lo = Infinity;
    let hi = -Infinity;
    for (const s of samples) {
      lo = Math.min(lo, midOnly ? s.mid : s.lo);
      hi = Math.max(hi, midOnly ? s.mid : s.hi);
    }
    if (!Number.isFinite(lo)) lo = 0;
    if (!Number.isFinite(hi)) hi = 0;
    return { scope, samples, lo, hi: hi > 0 ? hi : 1, span: Math.max(hi - lo, 1), latest: samples[samples.length - 1] };
  });
  const globalMax = Math.max(1, ...lanes.map((l) => l.hi));
  return { start, end: max, lanes: lanes.map((l) => ({ ...l, ratio: clamp01(l.hi / globalMax) })) };
}

export function ClientCpuProfiler({ ctx }: { ctx: TabCtx }) {
  useRequests();
  const [last, setLast] = useState("");
  const [windowTicks, setWindowTicks] = useState(30 * TICKS_PER_SECOND);
  const [maxDepthSel, setMaxDepthSel] = useState(MAX_DEPTH_ALL);
  const [unit, setUnit] = useState<Unit>("ms");
  const [lanes, setLanes] = useState<Lanes>("range-and-midline");
  const [labelW, setLabelW] = useState(360);
  const host = useRef<HTMLDivElement>(null);
  const list = [...ctx.stats.all()].filter((s) => WHISKER_GROUPS.has(s.group) && whiskerMatches(s.groupFullId, ctx.client));
  const { scopes, newest } = buildScopes(list);
  const maxDepth = scopes.reduce((m, s) => Math.max(m, s.depth), 0);
  const limit = Math.min(maxDepthSel, maxDepth);
  const visible = scopes.filter((s) => s.depth <= limit);
  const model = laneModel(visible, windowTicks, lanes === "midline-only");
  const windowLabel = WINDOWS.find(([, s]) => s * TICKS_PER_SECOND === windowTicks)?.[0] ?? "";
  const rowsH = visible.length * ROW_H;
  const yAxisW = 150;
  const px = model ? (t: number) => ((t - model.start) / Math.max(1, model.end - model.start)) * PLOT_W : () => 0;
  const rel = (t: number) => (newest - t < TICKS_PER_SECOND ? "now" : `${Math.floor((newest - t) / TICKS_PER_SECOND)}s`);

  const dragResize = (e: React.PointerEvent<HTMLDivElement>) => {
    const el = host.current;
    if (!el) return;
    e.preventDefault();
    const x0 = e.clientX;
    const w0 = labelW;
    const maxW = Math.max(MIN_LABEL, el.getBoundingClientRect().width - 460);
    const move = (m: PointerEvent) => setLabelW(Math.max(MIN_LABEL, Math.min(w0 + m.clientX - x0, Math.floor(maxW))));
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", () => window.removeEventListener("pointermove", move), { once: true });
  };

  return (
    <div className="cpu-profiler">
      <h3>CPU Profiler Controls</h3>
      <div className="row wrap">
        {[
          [START, "Start"],
          [STOP, "Stop"],
        ].map(([req, label]) => (
          <button
            key={req}
            className="secondary"
            disabled={!ctx.live || requests.isInFlight(req)}
            onClick={() => {
              setLast(req);
              requests.send(req);
            }}
          >
            {label}
          </button>
        ))}
      </div>
      <RequestBanner result={requests.result(last)} who="Client" idle="Press Start to Begin Profiling" />
      <div className="table-controls">
        <div className="toolbar-group">
          <label>
            Capture Window
            <select value={windowTicks} onChange={(e) => setWindowTicks(Number(e.target.value))}>
              {WINDOWS.map(([l, s]) => (
                <option key={s} value={s * TICKS_PER_SECOND}>
                  {l}
                </option>
              ))}
            </select>
          </label>
          <span className="muted">{model ? `Showing latest ${windowLabel}` : "Waiting for profiler scope data"}</span>
        </div>
        <div className="toolbar-group">
          <label>
            Tree Depth
            <input
              type="range"
              min={0}
              max={Math.max(maxDepth, 0)}
              value={limit}
              onChange={(e) => setMaxDepthSel(Number.parseInt(e.target.value, 10))}
            />
          </label>
          <span className="row">
            <button className="secondary" onClick={() => setMaxDepthSel(MAX_DEPTH_ALL)}>
              All
            </button>
            <button className="secondary" onClick={() => setMaxDepthSel(0)}>
              Root
            </button>
          </span>
          <span className="muted">{`Depth 0 - ${limit} of ${maxDepth}`}</span>
        </div>
        <label>
          Time Unit
          <select value={unit} onChange={(e) => setUnit(e.target.value as Unit)}>
            <option value="ms">Milliseconds</option>
            <option value="us">Microseconds</option>
            <option value="ns">Nanoseconds</option>
          </select>
        </label>
        <label>
          Lane Display
          <select value={lanes} onChange={(e) => setLanes(e.target.value as Lanes)}>
            <option value="range-and-midline">Midline and High/Low Range</option>
            <option value="midline-only">Midline Only</option>
          </select>
        </label>
      </div>
      {ctx.client.length === 0 && ctx.live && <p className="muted">Select a client above (enable Client Diagnostics in the game).</p>}
      {visible.length === 0 || !model ? (
        <p className="muted" role="status">
          Profiler Scopes: waiting for data
        </p>
      ) : (
        <div className="flame-surface" ref={host} style={{ gridTemplateColumns: `${labelW}px 8px minmax(0, 1fr)` }}>
          <div className="flame-labels">
            {visible.map((sc) => (
              <div key={sc.key} className="flame-label-row" style={{ height: ROW_H }} title={sc.displayPath}>
                <span className="flame-label-text">
                  {"  \u2022  ".repeat(sc.depth)}
                  {sc.label}
                </span>
                <span className="flame-depth-badge" style={{ background: depthColor(sc.depth, FILL) }}>
                  {sc.depth}
                </span>
              </div>
            ))}
          </div>
          <div
            className="flame-resizer"
            role="separator"
            aria-label="Resize scope names panel"
            aria-orientation="vertical"
            title="Drag to resize scope names"
            onPointerDown={dragResize}
          />
          <div className="flame-chart-pane">
            <svg
              role="img"
              aria-label="Profiler Scopes"
              viewBox={`0 0 ${PLOT_W + yAxisW} ${rowsH + 40}`}
              className="chart-svg flame"
            >
              <title>Profiler Scopes</title>
              {model.lanes.map((l, row) => {
                const base = row * ROW_H + ROW_PAD; // lane bottom is row bottom minus padding: y grows downward
                const usable = ROW_H - ROW_PAD * 2;
                const bottom = (row + 1) * ROW_H - ROW_PAD;
                const y = (v: number) => bottom - ((v - l.lo) / l.span) * usable;
                const fill = depthColor(l.scope.depth, FILL);
                const mid = depthColor(l.scope.depth, MID);
                const ptsMid = l.samples.map((s) => `${px(s.t).toFixed(1)},${y(s.mid).toFixed(1)}`);
                const top = l.samples.map((s) => `${px(s.t).toFixed(1)},${y(s.hi).toFixed(1)}`);
                const bot = l.samples.map((s) => `${px(s.t).toFixed(1)},${y(s.lo).toFixed(1)}`).reverse();
                const lat = l.latest;
                // L/M/H labels stay at fixed spots in the lane so they do not jump with the values
                const lowY = bottom - TICK_GAP;
                const midY = base + usable / 2;
                const highY = base + TICK_GAP;
                return (
                  <g key={l.scope.key} data-scope={l.scope.label} data-depth={l.scope.depth}>
                    <line x1={0} x2={PLOT_W} y1={row * ROW_H} y2={row * ROW_H} className="grid" opacity={0.35} />
                    {lanes === "range-and-midline" && l.samples.length > 1 && (
                      <path
                        d={`M${[...top, ...bot].join("L")}Z`}
                        fill={fill}
                        fillOpacity={0.3 + Math.sqrt(l.ratio) * 0.5}
                        data-fill="range"
                      />
                    )}
                    {l.samples.length > 1 && (
                      <>
                        <polyline fill="none" stroke="var(--bg)" strokeWidth={3} points={ptsMid.join(" ")} />
                        <polyline
                          fill="none"
                          stroke={mid}
                          strokeOpacity={0.5 + l.ratio * 0.5}
                          strokeWidth={3}
                          points={ptsMid.join(" ")}
                          data-line="mid"
                        />
                      </>
                    )}
                    {lat && (
                      <>
                        <text x={PLOT_W + 6} y={highY + 3} className="tick">{`H ${fmt(lat.hi, unit)}`}</text>
                        <text x={PLOT_W + 6} y={midY + 3} className="tick">{`M ${fmt(lat.mid, unit)}`}</text>
                        <text x={PLOT_W + 6} y={lowY + 3} className="tick">{`L ${fmt(lat.lo, unit)}`}</text>
                      </>
                    )}
                  </g>
                );
              })}
              <line x1={0} x2={PLOT_W} y1={rowsH} y2={rowsH} className="grid" opacity={0.35} />
              {[0, 1, 2, 3, 4].map((i) => {
                const t = model.start + ((model.end - model.start) * i) / 4;
                return (
                  <text key={i} x={(PLOT_W * i) / 4} y={rowsH + 18} textAnchor="middle" className="tick">
                    {rel(Math.round(t))}
                  </text>
                );
              })}
            </svg>
          </div>
        </div>
      )}
    </div>
  );
}
