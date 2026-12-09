// The data layer of the diagnostics views: what the app streams (`beacon://debug-stats`) goes
// into a StatStore per view, and the charts and tables read it through the selectors below.
// Nothing here touches React or the DOM. All text is game text: it is only ever rendered as
// React text, and names are matched as plain strings (never put into a RegExp).

export type StatValue = number | string;

/** One statistic update, as the app posts it (the field names are the game's, snake_case). */
export interface StatUpdate {
  should_aggregate: boolean;
  values: StatValue[];
  children_string_values: string[][];
  id: string;
  name: string;
  group_name: string;
  group: string;
  full_id: string;
  group_full_id: string;
  time: number;
}

export interface Point {
  t: number;
  v: number;
}

export const TICKS_PER_SECOND = 20;
/** Raw points are kept for this many ticks behind the newest (the longest chart window is 60 s). */
export const KEEP_TICKS = TICKS_PER_SECOND * 120;
export const MAX_POINTS = KEEP_TICKS + 200;
export const WHISKER_KEEP_TICKS = TICKS_PER_SECOND * 60 * 10;
/** Hard bound on tracked statistics: the game can name many (one per entity, say). */
export const MAX_SERIES = 2000;
/** Bound on everything one view keeps (points, rows, samples): past it the largest series lose their oldest data. */
export const MAX_TOTAL_POINTS = 2_000_000;
/** Most rows kept of one statistic's table. */
export const MAX_ROWS = 10_000;
/** One sparkline sample per this many ticks (12 ticks, 0.6 s). */
export const SPARK_STRIDE = 12;
export const SPARK_KEEP = 1000;

export interface Series {
  fullId: string;
  id: string;
  name: string;
  group: string;
  groupName: string;
  groupFullId: string;
  points: Point[];
  /** The latest children rows (`consolidated_data` tables, per-scope flame values). */
  rows: string[][];
  /** Text values of the latest update (a stat that is a string, not a number). */
  text: string[];
  lastTime: number;
  /** False until an update that is not a single 0 arrives (the subscriber-count filter). */
  seen: boolean;
  /** Timing samples every SPARK_STRIDE ticks (`time_in_ns` stats only). */
  spark: number[];
  sparkTime: number;
  /** Row history of the client CPU profiler's lanes (`low`, `mid`, `high`, `indents`). */
  rowHist: { t: number; rows: string[][] }[];
  /** Rows held in `rowHist`. */
  histRows: number;
}

/** What a series holds, in the units of the store's budget. */
const weightOf = (s: Series) => s.points.length + s.spark.length + s.rows.length + s.histRows;

/** The stat groups the flame chart reads. */
export const WHISKER_GROUPS = new Set(["low", "mid", "high", "indents"]);

type Listener = () => void;

/** Everything one view has received, indexed for the selectors. */
export class StatStore {
  readonly series = new Map<string, Series>();
  private readonly byGroup = new Map<string, Series[]>();
  /** Bumped by every ingest: selectors that cache can compare it. */
  version = 0;
  latestTick = 0;
  /** Updates of new statistics refused because the store was full of series. */
  dropped = 0;
  /** Times old data was thrown away to stay inside the budget. */
  evictions = 0;
  private total = 0;
  private listeners = new Set<Listener>();

  constructor(private limits: { maxSeries?: number; maxPoints?: number } = {}) {}

  subscribe = (l: Listener) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  clear() {
    this.series.clear();
    this.byGroup.clear();
    this.latestTick = 0;
    this.total = 0;
    this.dropped = 0;
    this.evictions = 0;
    this.version++;
  }

  /** Drops the oldest quarter of the heaviest series until the store is inside its budget. */
  private evict() {
    const max = this.limits.maxPoints ?? MAX_TOTAL_POINTS;
    for (let guard = 0; this.total > max && guard < 10_000; guard++) {
      let big: Series | undefined;
      for (const s of this.series.values()) if (!big || weightOf(s) > weightOf(big)) big = s;
      if (!big || weightOf(big) === 0) return;
      const before = weightOf(big);
      big.points.splice(0, Math.max(1, Math.ceil(big.points.length / 4)));
      big.spark.splice(0, Math.ceil(big.spark.length / 4));
      const cut = Math.ceil(big.rowHist.length / 4);
      for (const h of big.rowHist.splice(0, cut)) big.histRows -= h.rows.length;
      if (big.points.length + big.spark.length + big.rowHist.length === 0) big.rows = [];
      this.total -= before - weightOf(big);
      this.evictions++;
    }
  }

  ingest(updates: StatUpdate[]) {
    for (const u of updates) this.add(u);
    this.version++;
  }

  private add(u: StatUpdate) {
    let s = this.series.get(u.full_id);
    if (!s) {
      if (this.series.size >= (this.limits.maxSeries ?? MAX_SERIES)) {
        this.dropped++;
        return;
      }
      s = {
        fullId: u.full_id,
        id: u.id,
        name: u.name,
        group: u.group,
        groupName: u.group_name,
        groupFullId: u.group_full_id,
        points: [],
        rows: [],
        text: [],
        lastTime: 0,
        seen: false,
        spark: [],
        sparkTime: -Infinity,
        rowHist: [],
        histRows: 0,
      };
      this.series.set(u.full_id, s);
      const g = this.byGroup.get(u.group);
      if (g) g.push(s);
      else this.byGroup.set(u.group, [s]);
    }
    const weight0 = weightOf(s);
    s.name = u.name;
    s.groupName = u.group_name;
    const n = u.values.length;
    if (n > 0 && !(n === 1 && u.values[0] === 0)) s.seen = true;
    const texts: string[] = [];
    let ordered = true;
    u.values.forEach((v, i) => {
      if (typeof v === "number") {
        const t = u.time - (n - 1 - i);
        const last = s!.points[s!.points.length - 1];
        if (last && t < last.t) ordered = false;
        s!.points.push({ t, v });
      } else texts.push(v);
    });
    if (texts.length) s.text = texts;
    if (!ordered) s.points.sort((a, b) => a.t - b.t);
    const rows = u.children_string_values.length > MAX_ROWS ? u.children_string_values.slice(0, MAX_ROWS) : u.children_string_values;
    if (rows.length > 0 || u.should_aggregate) s.rows = rows;
    if (WHISKER_GROUPS.has(u.group) && rows.length > 0) {
      s.rowHist.push({ t: u.time, rows });
      s.histRows += rows.length;
      let k = 0;
      while (k < s.rowHist.length - 1 && s.rowHist[k].t < u.time - WHISKER_KEEP_TICKS) k++;
      if (k > 0) for (const h of s.rowHist.splice(0, k)) s.histRows -= h.rows.length;
    }
    s.lastTime = Math.max(s.lastTime, u.time);
    this.latestTick = Math.max(this.latestTick, u.time);
    const newest = s.points[s.points.length - 1]?.t ?? 0;
    // the client profiler's lanes keep the longest window its chart offers (10 minutes)
    const keep = WHISKER_GROUPS.has(u.group) ? WHISKER_KEEP_TICKS : KEEP_TICKS;
    const cap = keep + 200;
    if (s.points.length > cap || (s.points[0] && s.points[0].t < newest - keep)) {
      let i = 0;
      while (i < s.points.length - 1 && s.points[i].t < newest - keep) i++;
      if (s.points.length - i > cap) i = s.points.length - cap;
      if (i > 0) s.points.splice(0, i);
    }
    if (u.id === "time_in_ns" && n > 0 && typeof u.values[n - 1] === "number") {
      if (u.time - s.sparkTime >= SPARK_STRIDE) {
        s.spark.push(u.values[n - 1] as number);
        if (s.spark.length > SPARK_KEEP) s.spark.shift();
        s.sparkTime = u.time;
      }
    }
    this.total += weightOf(s) - weight0;
    if (this.total > (this.limits.maxPoints ?? MAX_TOTAL_POINTS)) this.evict();
  }

  /** The series whose `group` (the parent's id) is exactly `group`. */
  children(group: string): Series[] {
    return this.byGroup.get(group) ?? [];
  }

  all(): Iterable<Series> {
    return this.series.values();
  }
}

// ---- selectors: which series a chart or table shows ----

/** A parent is matched by its id, or by a test on its full id (substring matches, never a regex). */
export type Parent = string | ((groupFullId: string) => boolean);

const contains = (needle: string) => (g: string) => g.includes(needle);
export const includesParent = contains;

function inGroup(s: Series, parent: Parent): boolean {
  return typeof parent === "string" ? s.group === parent : parent(s.groupFullId);
}

const hasData = (s: Series) => s.points.length > 0 || s.rows.length > 0 || s.text.length > 0;

/** One stat of a parent by id (upstream's single-stat provider); a root stat named like the parent counts. */
export function pickOne(store: StatStore, id: string, parent: Parent): Series | undefined {
  for (const s of store.all()) {
    if (s.id !== id || !hasData(s)) continue;
    if (inGroup(s, parent) || (typeof parent === "string" && s.group === "" && s.id === parent)) return s;
  }
  return undefined;
}

export interface PickMany {
  parent: Parent;
  ids?: string[];
  /** Hide a stat that has only ever been a single 0 (the subscriber-count tab). */
  needsNonZero?: boolean;
}

/** Every stat of a parent (upstream's multiple-stat provider), optionally limited to some ids. */
export function pickMany(store: StatStore, o: PickMany): Series[] {
  const out: Series[] = [];
  for (const s of store.all()) {
    if (o.ids && !o.ids.includes(s.id)) continue;
    if (!inGroup(s, o.parent) || !hasData(s)) continue;
    if (o.needsNonZero && !s.seen) continue;
    out.push(s);
  }
  return out.sort((a, b) => a.fullId.localeCompare(b.fullId));
}

/** The children of the children of `parent` (upstream's nested provider): one series each, labelled "<group> - <name>". */
export function pickNested(store: StatStore, parent: string): { s: Series; label: string }[] {
  const out: { s: Series; label: string }[] = [];
  for (const child of store.children(parent)) {
    for (const g of store.children(child.id)) {
      if (g.groupFullId === child.fullId && g.points.length > 0) {
        out.push({ s: g, label: `${g.groupName} - ${g.name}` });
      }
    }
  }
  return out.sort((a, b) => a.label.localeCompare(b.label));
}

// ---- resolvers: raw points to what a chart draws ----

export interface ChartSeries {
  key: string;
  label: string;
  points: Point[];
}

export interface ResolveOptions {
  /** Window of ticks behind the newest point. */
  tickRange: number;
  scalar?: number;
  /** `difference`: each point minus the one before it (the first is 0). */
  type?: "absolute" | "difference";
  /** Drop points of exactly 0 (the per-packet stacked bars). */
  dropZero?: boolean;
}

export function resolveSeries(
  items: { s: Series; label?: string }[],
  o: ResolveOptions,
): ChartSeries[] {
  const scalar = o.scalar ?? 1;
  return items
    .map(({ s, label }) => {
      // each series keeps the ticks behind its own newest point, as upstream's resolvers do
      const newest = s.points[s.points.length - 1]?.t;
      if (newest === undefined) return { key: s.fullId, label: label ?? s.name, points: [] };
      const from = newest - o.tickRange;
      let prev: number | undefined;
      const points: Point[] = [];
      for (const p of s.points) {
        const diff = o.type === "difference" ? (prev === undefined ? 0 : p.v - prev) : p.v;
        prev = p.v;
        if (p.t < from) continue;
        if (o.dropZero && p.v === 0) continue;
        points.push({ t: p.t, v: diff * scalar });
      }
      return { key: s.fullId, label: label ?? s.name, points };
    })
    .filter((c) => c.points.length > 0);
}

// ---- plain-string versions of upstream's group tests ----

/** `.*<client>.*whisker.*`: the client's name, then `whisker` somewhere after it. */
export function whiskerMatches(groupFullId: string, client: string): boolean {
  const i = groupFullId.indexOf(client);
  return i >= 0 && groupFullId.slice(i + client.length).includes("whisker");
}

/** The id of a stat parent's children that are groups: the entries of the Client / Script Plugin boxes. */
export function groupChoices(store: StatStore, parent: string): { id: string; name: string }[] {
  return store.children(parent).map((s) => ({ id: s.id, name: s.name }));
}

// ---- y scales ----

export type YType = "absolute" | "centered" | "mirrored";
export type YStyle = "linear" | "sqrt" | "pow" | "log" | "symlog";

export const Y_STYLES: [YStyle, string][] = [
  ["linear", "Linear"],
  ["sqrt", "Square Root"],
  ["pow", "Power"],
  ["log", "Logarithmic"],
  ["symlog", "Symmetric Logarithmic"],
];

export const Y_TYPES: [YType, string][] = [
  ["absolute", "Absolute"],
  ["centered", "Centered"],
  ["mirrored", "Mirrored"],
];

/** Monotonic transforms. `pow` has exponent 1 like upstream's d3 power scale: it draws as linear. */
export function yTransform(style: YStyle): (v: number) => number {
  switch (style) {
    case "sqrt":
      return (v) => Math.sign(v) * Math.sqrt(Math.abs(v));
    case "pow":
      return (v) => v;
    case "log":
      return (v) => Math.log10(Math.max(v, 1));
    case "symlog":
      return (v) => Math.sign(v) * Math.log10(1 + Math.abs(v));
    default:
      return (v) => v;
  }
}

const PADDING = 1.1;

/** The visible value range: absolute (0 to max), mirrored (-max to max) or centered on the data. */
export function yDomain(values: number[], type: YType): [number, number] {
  if (values.length === 0) return [0, 1];
  let lo = Infinity;
  let hi = -Infinity;
  for (const v of values) {
    lo = Math.min(lo, v);
    hi = Math.max(hi, v);
  }
  const big = Math.max(Math.abs(lo), Math.abs(hi));
  let d: [number, number];
  if (type === "mirrored") d = [-big * PADDING, big * PADDING];
  else if (type === "centered") {
    const pad = ((hi - lo) * PADDING - (hi - lo)) / 2;
    d = [lo - pad, hi + pad];
  } else d = [Math.min(0, lo), big * PADDING];
  if (d[0] === d[1]) d = [d[0] - 1, d[1] + 1];
  return d;
}

/** About `n` round tick values inside [lo, hi]. */
export function niceTicks(lo: number, hi: number, n = 5): number[] {
  const span = hi - lo;
  if (!(span > 0)) return [lo];
  const raw = span / n;
  const mag = 10 ** Math.floor(Math.log10(raw));
  const step = ([1, 2, 5, 10].find((m) => m * mag >= raw) ?? 10) * mag;
  const out: number[] = [];
  for (let v = Math.ceil(lo / step) * step; v <= hi + step * 1e-9; v += step) {
    out.push(Math.abs(v) < step * 1e-9 ? 0 : v);
  }
  return out;
}

export function formatTick(n: number): string {
  if (n === 0) return "0";
  const a = Math.abs(n);
  if (a >= 1000) return `${Math.round(n)}`;
  if (a >= 1) return `${parseFloat(n.toPrecision(4))}`;
  return `${parseFloat(n.toPrecision(3))}`;
}

/** "now" within a second, else "<n>s" behind the newest tick. */
export function relativeTime(newest: number, tick: number): string {
  const d = newest - tick;
  return d < TICKS_PER_SECOND ? "now" : `${Math.floor(d / TICKS_PER_SECOND)}s`;
}

// ---- table helpers ----

/** Case-insensitive substring over every cell, the query trimmed (the app crate's `matches_table_search`). */
export function matchesSearch(query: string, cells: string[]): boolean {
  const q = query.trim().toLowerCase();
  return cells.some((c) => c.toLowerCase().includes(q));
}

/** `statistic-updated` values as numbers where they are numbers. */
export const numeric = (v: string | number | undefined): number => {
  const n = typeof v === "number" ? v : Number.parseFloat(String(v ?? ""));
  return Number.isFinite(n) ? n : NaN;
};

/** `Camel Case` for a packet name (`LoginPacket` becomes `Login Packet`), after the last `::`. */
export function prettifyName(name: string): string {
  const last = name.split("::").pop() || name;
  const spaced = last.replace(/([a-z])([A-Z])/g, "$1 $2");
  return spaced.charAt(0).toUpperCase() + spaced.slice(1);
}

/** Resolver for the single-value tables: the latest value of each series, scaled. */
export function latestValues(
  items: { s: Series; label?: string }[],
  scalar = 1,
): { key: string; label: string; value: number }[] {
  const out: { key: string; label: string; value: number }[] = [];
  for (const { s, label } of items) {
    const last = s.points[s.points.length - 1];
    if (last) out.push({ key: s.fullId, label: label ?? s.name, value: last.v * scalar });
  }
  return out;
}

// ---- sparklines ----

export interface Bounds {
  min: number;
  max: number;
}

const EXPAND_LERP = 0.35;
const CONTRACT_LERP = 0.12;

export function sparklineBounds(values: number[]): Bounds {
  const min = values.length > 0 ? Math.min(...values) : 0;
  let max = values.length > 0 ? Math.max(...values) : 0;
  if (max <= min) max = min + 0.01;
  return { min, max };
}

/** Moves the drawn bounds toward the data's: fast when the data grows past them, slowly when it shrinks. */
export function smoothBounds(prev: Bounds, target: Bounds): Bounds {
  const lerp = (a: number, b: number, k: number) => a + (b - a) * k;
  const min = lerp(prev.min, target.min, target.min < prev.min ? EXPAND_LERP : CONTRACT_LERP);
  let max = lerp(prev.max, target.max, target.max > prev.max ? EXPAND_LERP : CONTRACT_LERP);
  if (max <= min) max = min + 0.01;
  return { min, max };
}

/** Bounds per series key, smoothed each time they are asked for. */
export class BoundsTracker {
  private m = new Map<string, Bounds>();
  get(key: string, history: number[]): Bounds {
    const target = sparklineBounds(history);
    const prev = this.m.get(key);
    const next = prev ? smoothBounds(prev, target) : target;
    this.m.set(key, next);
    return next;
  }
  /** Forgets the keys not in `keep`. */
  prune(keep: Set<string>) {
    for (const k of this.m.keys()) if (!keep.has(k)) this.m.delete(k);
  }
  clear() {
    this.m.clear();
  }
}

/** A group's trend: its rows' histories summed, older missing samples taken as each row's oldest. */
export function aggregateHistory(histories: number[][], range: number): number[] {
  const hs = histories.filter((h) => h.length > 0);
  if (hs.length === 0) return [];
  const len = Math.min(range, Math.max(...hs.map((h) => h.length)));
  if (len === 0) return [];
  const out = new Array<number>(len).fill(0);
  for (const h of hs) {
    const start = len - h.length;
    for (let i = 0; i < len; i++) out[i] += i < start ? h[0] : h[i - start];
  }
  return out;
}

export function median(values: number[]): number {
  if (values.length === 0) return 0;
  const s = [...values].sort((a, b) => a - b);
  const m = Math.floor(s.length / 2);
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
}

export function stddev(values: number[]): number {
  if (values.length === 0) return 0;
  const mean = values.reduce((a, v) => a + v, 0) / values.length;
  return Math.sqrt(values.reduce((a, v) => a + (v - mean) ** 2, 0) / values.length);
}
