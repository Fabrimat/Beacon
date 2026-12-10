// Hand-made SVG charts: line, stacked line, stacked bar and the table sparkline. No chart
// library: each is a pure function of the resolved series. Labels are game text, rendered as
// React text. Line, stacked line and stacked bar charts show a tooltip under the pointer, as
// upstream's do (time behind the newest tick, and the value of each series there).
import { type MouseEvent, type ReactNode, useId, useState } from "react";
import {
  type ChartSeries,
  Y_STYLES,
  Y_TYPES,
  type YStyle,
  type YType,
  formatTick,
  median,
  niceTicks,
  relativeTime,
  stddev,
  yDomain,
  yTransform,
} from "./model";

const W = 640;
const H = 240;
const M = { l: 58, r: 16, t: 10, b: 32 };
const IW = W - M.l - M.r;
const IH = H - M.t - M.b;

export const PALETTE = [
  "#f2b441",
  "#6cb6ff",
  "#7ee787",
  "#ff8f7a",
  "#d2a8ff",
  "#56d4dd",
  "#ffa657",
  "#f778ba",
  "#a5d6a7",
  "#9aa7ff",
];
export const colorOf = (i: number) => PALETTE[i % PALETTE.length];

/** The two drop-downs of a chart: how the Y range is chosen, and its scale. */
function YControls({
  type,
  onType,
  style,
  onStyle,
}: {
  type?: YType;
  onType?: (t: YType) => void;
  style: YStyle;
  onStyle: (s: YStyle) => void;
}) {
  return (
    <div className="chart-controls">
      {type && onType && (
        <label>
          Y axis
          <select value={type} onChange={(e) => onType(e.target.value as YType)}>
            {Y_TYPES.map(([v, l]) => (
              <option key={v} value={v}>
                {l}
              </option>
            ))}
          </select>
        </label>
      )}
      <label>
        Y Axis Scale
        <select value={style} onChange={(e) => onStyle(e.target.value as YStyle)}>
          {Y_STYLES.map(([v, l]) => (
            <option key={v} value={v}>
              {l}
            </option>
          ))}
        </select>
      </label>
    </div>
  );
}

interface Scales {
  x: (t: number) => number;
  /** The tick under a viewBox x. */
  tickAt: (x: number) => number;
  y: (v: number) => number;
  yTicks: number[];
  xTicks: number[];
}

function scales(domain: [number, number], style: YStyle, newest: number, range: number): Scales {
  const f = yTransform(style);
  const [lo, hi] = [f(domain[0]), f(domain[1])];
  const span = hi - lo || 1;
  const from = newest - range;
  const xs = Array.from({ length: 5 }, (_, i) => Math.round(from + (range * i) / 4));
  return {
    x: (t) => M.l + ((t - from) / (range || 1)) * IW,
    tickAt: (x) => from + ((x - M.l) / IW) * range,
    y: (v) => M.t + IH - ((f(v) - lo) / span) * IH,
    yTicks: niceTicks(domain[0], domain[1], 5),
    xTicks: xs,
  };
}

/** What the pointer is over: the tooltip's lines at a tick. */
type TipLines = (tick: number) => { tick: number; lines: string[] } | null;

function Frame({
  title,
  yLabel,
  sc,
  newest,
  tip,
  children,
}: {
  title: string;
  yLabel: string;
  sc: Scales;
  newest: number;
  tip?: TipLines;
  children: ReactNode;
}) {
  const [hover, setHover] = useState<{ x: number; lines: string[] } | null>(null);
  const move = (e: MouseEvent<SVGSVGElement>) => {
    if (!tip) return;
    const r = e.currentTarget.getBoundingClientRect();
    const x = ((e.clientX - r.left) / (r.width || W)) * W;
    const hit = x >= M.l && x <= W - M.r ? tip(sc.tickAt(x)) : null;
    setHover(hit ? { x: sc.x(hit.tick), lines: hit.lines } : null);
  };
  const boxW = hover ? Math.max(...hover.lines.map((l) => l.length)) * 5.6 + 12 : 0;
  const boxX = hover ? (hover.x + boxW + 8 > W - M.r ? hover.x - boxW - 8 : hover.x + 8) : 0;
  return (
    <svg
      role="img"
      aria-label={title}
      viewBox={`0 0 ${W} ${H}`}
      className="chart-svg"
      preserveAspectRatio="xMidYMid meet"
      onMouseMove={move}
      onMouseLeave={() => setHover(null)}
    >
      <title>{title}</title>
      {sc.yTicks.map((v) => (
        <g key={v}>
          <line x1={M.l} x2={W - M.r} y1={sc.y(v)} y2={sc.y(v)} className="grid" />
          <text x={M.l - 6} y={sc.y(v) + 4} textAnchor="end" className="tick">
            {formatTick(v)}
          </text>
        </g>
      ))}
      {sc.xTicks.map((t, i) => (
        <text key={i} x={sc.x(t)} y={H - 12} textAnchor="middle" className="tick">
          {relativeTime(newest, t)}
        </text>
      ))}
      <text transform={`translate(12 ${M.t + IH / 2}) rotate(-90)`} textAnchor="middle" className="axis-label">
        {yLabel}
      </text>
      {children}
      {hover && (
        <g className="tooltip" data-testid="chart-tooltip" pointerEvents="none">
          <line x1={hover.x} x2={hover.x} y1={M.t} y2={M.t + IH} className="tip-rule" />
          <rect x={boxX} y={M.t + 4} width={boxW} height={hover.lines.length * 13 + 8} rx={4} className="tip-box" />
          {hover.lines.map((l, i) => (
            <text key={i} x={boxX + 6} y={M.t + 18 + i * 13} className="tip-text">
              {l}
            </text>
          ))}
        </g>
      )}
    </svg>
  );
}

export function Legend({ series, values }: { series: ChartSeries[]; values?: boolean }) {
  return (
    <ul className="legend">
      {series.map((s, i) => (
        <li key={s.key}>
          <span className="swatch" style={{ background: colorOf(i) }} />
          {s.label}
          {values && s.points.length > 0 && (
            <span className="muted"> {formatTick(s.points[s.points.length - 1].v)}</span>
          )}
        </li>
      ))}
    </ul>
  );
}

const newestOf = (series: ChartSeries[]) =>
  series.reduce((m, s) => Math.max(m, s.points[s.points.length - 1]?.t ?? -Infinity), -Infinity);

function Empty({ title }: { title: string }) {
  return (
    <p className="muted chart-empty" role="status">
      {title}: waiting for data
    </p>
  );
}

/** The point of `s` nearest to `tick`. */
function nearest(s: ChartSeries, tick: number) {
  let best = s.points[0];
  for (const p of s.points) if (Math.abs(p.t - tick) < Math.abs(best.t - tick)) best = p;
  return best;
}

/**
 * One line per series; the Y range follows the chosen type: absolute fills under the line,
 * centered is the bare line, mirrored shades the area between the line and zero (one colour
 * above, one below).
 */
export function LineChart({
  title,
  yLabel,
  series,
  tickRange,
  yType = "absolute",
  yStyle = "linear",
  xLabel = "Time",
}: {
  title: string;
  yLabel: string;
  series: ChartSeries[];
  tickRange: number;
  yType?: YType;
  yStyle?: YStyle;
  xLabel?: string;
}) {
  const [type, setType] = useState<YType>(yType);
  const [style, setStyle] = useState<YStyle>(yStyle);
  const id = useId();
  return (
    <figure className="chart" aria-label={`${title} chart`}>
      <figcaption>{title}</figcaption>
      {series.length === 0 ? (
        <Empty title={title} />
      ) : (
        (() => {
          const newest = newestOf(series);
          const domain = yDomain(
            series.flatMap((s) => s.points.map((p) => p.v)),
            type,
          );
          const sc = scales(domain, style, newest, tickRange);
          const tip: TipLines = (tick) => {
            const hits = series.map((s) => ({ s, p: nearest(s, tick) }));
            const t = hits[0].p.t;
            return {
              tick: t,
              lines: [
                `${xLabel}: ${relativeTime(newest, t)}`,
                ...hits.map(({ s, p }) => `${series.length > 1 ? s.label : yLabel}: ${formatTick(p.v)}`),
              ],
            };
          };
          const pts = (s: ChartSeries) => s.points.map((p) => `${sc.x(p.t).toFixed(1)},${sc.y(p.v).toFixed(1)}`);
          const area = (s: ChartSeries, base: number) => {
            const first = s.points[0];
            const last = s.points[s.points.length - 1];
            return `M${sc.x(first.t)},${sc.y(base)}L${pts(s).join("L")}L${sc.x(last.t)},${sc.y(base)}Z`;
          };
          const zero = sc.y(0);
          return (
            <>
              <Frame title={title} yLabel={yLabel} sc={sc} newest={newest} tip={tip}>
                {type === "mirrored" && (
                  <>
                    <clipPath id={`${id}-up`}>
                      <rect x={M.l} y={M.t} width={IW} height={Math.max(0, zero - M.t)} />
                    </clipPath>
                    <clipPath id={`${id}-down`}>
                      <rect x={M.l} y={zero} width={IW} height={Math.max(0, M.t + IH - zero)} />
                    </clipPath>
                  </>
                )}
                {series.map((s, i) => (
                  <g key={s.key} data-series={s.label}>
                    {type === "absolute" && s.points.length > 1 && (
                      <path d={area(s, domain[0])} fill={colorOf(i)} fillOpacity={0.3} data-fill="area" />
                    )}
                    {type === "mirrored" && s.points.length > 1 && (
                      <>
                        <path d={area(s, 0)} fill={colorOf(i)} fillOpacity={0.4} clipPath={`url(#${id}-up)`} data-fill="above" />
                        <path d={area(s, 0)} fill="#ff8f7a" fillOpacity={0.4} clipPath={`url(#${id}-down)`} data-fill="below" />
                      </>
                    )}
                    <polyline fill="none" stroke={colorOf(i)} strokeWidth={1.6} points={pts(s).join(" ")} />
                  </g>
                ))}
                {type !== "centered" && <line x1={M.l} x2={W - M.r} y1={zero} y2={zero} className="zero" />}
              </Frame>
              {series.length > 1 && <Legend series={series} values />}
            </>
          );
        })()
      )}
      <YControls type={type} onType={setType} style={style} onStyle={setStyle} />
    </figure>
  );
}

/** The value of `s` at `tick`: its latest point at or before it (0 before the first). */
function stackValue(s: ChartSeries, tick: number, cursor: { i: number }): number {
  while (cursor.i + 1 < s.points.length && s.points[cursor.i + 1].t <= tick) cursor.i++;
  const p = s.points[cursor.i];
  return p && p.t <= tick ? p.v : 0;
}

/** Series stacked on each other; `target` draws a horizontal reference, `sectionLabels` names each layer at the newest tick. */
export function StackedLineChart({
  title,
  yLabel,
  series,
  tickRange,
  target,
  sectionLabels,
  yStyle = "linear",
  xLabel = "Time",
}: {
  title: string;
  yLabel: string;
  series: ChartSeries[];
  tickRange: number;
  target?: number;
  sectionLabels?: boolean;
  yStyle?: YStyle;
  xLabel?: string;
}) {
  const [style, setStyle] = useState<YStyle>(yStyle);
  const id = useId();
  if (series.length === 0)
    return (
      <figure className="chart" aria-label={`${title} chart`}>
        <figcaption>{title}</figcaption>
        <Empty title={title} />
      </figure>
    );
  const newest = newestOf(series);
  const ticks = [...new Set(series.flatMap((s) => s.points.map((p) => p.t)))].sort((a, b) => a - b);
  const stride = Math.max(1, Math.ceil(ticks.length / 300));
  const at = ticks.filter((_, i) => i % stride === 0 || i === ticks.length - 1);
  const cursors = series.map(() => ({ i: 0 }));
  const layers: number[][] = [at.map(() => 0)];
  series.forEach((s, k) => {
    layers.push(at.map((t, j) => layers[k][j] + stackValue(s, t, cursors[k])));
  });
  const top = layers[layers.length - 1];
  const domain = yDomain([...top, ...(target !== undefined ? [target] : [])], "absolute");
  const sc = scales(domain, style, newest, tickRange);
  const path = (k: number) => {
    const up = at.map((t, j) => `${sc.x(t).toFixed(1)},${sc.y(layers[k + 1][j]).toFixed(1)}`);
    const down = at
      .map((t, j) => `${sc.x(t).toFixed(1)},${sc.y(layers[k][j]).toFixed(1)}`)
      .reverse();
    return `M${[...up, ...down].join("L")}Z`;
  };
  const tip: TipLines = (tick) => {
    let j = 0;
    for (let i = 0; i < at.length; i++) if (Math.abs(at[i] - tick) < Math.abs(at[j] - tick)) j = i;
    return {
      tick: at[j],
      lines: [
        `${xLabel}: ${relativeTime(newest, at[j])}`,
        ...series.map((s, k) => `${s.label}: ${formatTick(layers[k + 1][j] - layers[k][j])}`),
      ],
    };
  };
  const last = at.length - 1;
  return (
    <figure className="chart" aria-label={`${title} chart`}>
      <figcaption>{title}</figcaption>
      <Frame title={title} yLabel={yLabel} sc={sc} newest={newest} tip={tip}>
        {series.map((s, k) => (
          <path
            key={`${id}-${s.key}`}
            data-series={s.label}
            d={path(k)}
            fill={colorOf(k)}
            fillOpacity={0.55}
            stroke={colorOf(k)}
            strokeWidth={1}
          />
        ))}
        {target !== undefined && (
          <g data-target={target}>
            <line x1={M.l} x2={W - M.r} y1={sc.y(target)} y2={sc.y(target)} className="target" />
            <text x={W - M.r - 2} y={sc.y(target) - 4} textAnchor="end" className="tick">
              target {formatTick(target)}
            </text>
          </g>
        )}
        {sectionLabels &&
          series.map((s, k) => {
            const mid = (layers[k][last] + layers[k + 1][last]) / 2;
            return layers[k + 1][last] > layers[k][last] ? (
              <text
                key={s.key}
                x={W - M.r - 4}
                y={sc.y(mid) + 3}
                textAnchor="end"
                className="section-label"
              >
                {s.label}
              </text>
            ) : null;
          })}
      </Frame>
      <Legend series={series} values />
      <YControls style={style} onStyle={setStyle} />
    </figure>
  );
}

/** One bar per tick (or per bucket of ticks), the series stacked in it. */
export function StackedBarChart({
  title,
  yLabel,
  series,
  tickRange,
  xLabel = "Time",
}: {
  title: string;
  yLabel: string;
  series: ChartSeries[];
  tickRange: number;
  xLabel?: string;
}) {
  if (series.length === 0)
    return (
      <figure className="chart" aria-label={`${title} chart`}>
        <figcaption>{title}</figcaption>
        <Empty title={title} />
      </figure>
    );
  const newest = newestOf(series);
  const from = newest - tickRange;
  const buckets = Math.min(150, Math.max(1, tickRange));
  const per = Math.max(1, Math.ceil(tickRange / buckets));
  const n = Math.ceil((tickRange + 1) / per);
  const grid: number[][] = series.map(() => new Array<number>(n).fill(0));
  series.forEach((s, k) =>
    s.points.forEach((p) => {
      const b = Math.min(n - 1, Math.max(0, Math.floor((p.t - from) / per)));
      grid[k][b] = Math.max(grid[k][b], p.v);
    }),
  );
  const totals = Array.from({ length: n }, (_, b) => grid.reduce((a, g) => a + g[b], 0));
  const domain = yDomain(totals, "absolute");
  const sc = scales(domain, "linear", newest, tickRange);
  const bw = (IW / n) * 0.85;
  const tip: TipLines = (tick) => {
    const b = Math.min(n - 1, Math.max(0, Math.floor((tick - from) / per)));
    const tickOfBar = from + b * per;
    const rows = series.map((s, k) => ({ s, v: grid[k][b] })).filter((r) => r.v > 0);
    return {
      tick: tickOfBar,
      lines: [`${xLabel}: ${relativeTime(newest, tickOfBar)}`, ...rows.map((r) => `${r.s.label}: ${formatTick(r.v)}`)],
    };
  };
  return (
    <figure className="chart" aria-label={`${title} chart`}>
      <figcaption>{title}</figcaption>
      <Frame title={title} yLabel={yLabel} sc={sc} newest={newest} tip={tip}>
        {series.map((s, k) => (
          <g key={s.key} data-series={s.label} fill={colorOf(k)}>
            {grid[k].map((v, b) => {
              if (v <= 0) return null;
              const below = grid.slice(0, k).reduce((a, g) => a + g[b], 0);
              const x = M.l + (b / n) * IW;
              return (
                <rect
                  key={b}
                  x={x}
                  width={bw}
                  y={sc.y(below + v)}
                  height={Math.max(0.5, sc.y(below) - sc.y(below + v))}
                />
              );
            })}
          </g>
        ))}
      </Frame>
      <Legend series={series} />
    </figure>
  );
}

/**
 * A trend: the values left to right, oldest first, drawn between `displayedMin` and
 * `displayedMax` (the table smooths those). With `showYAxisTicks` it has a labelled Y axis;
 * beside it, Max, Min, Median and Std Dev of the values.
 */
export function SparklineCell({
  values,
  width = 120,
  height = 32,
  formatValue,
  displayedMin,
  displayedMax,
  showYAxisTicks = false,
  yAxisTickCount = 4,
  yAxisLabelFormatter,
  lineStrokeWidth = 1.5,
  label = "trend",
}: {
  values: number[];
  width?: number;
  height?: number;
  formatValue?: (v: number) => string;
  displayedMin?: number;
  displayedMax?: number;
  showYAxisTicks?: boolean;
  yAxisTickCount?: number;
  yAxisLabelFormatter?: (v: number) => string;
  lineStrokeWidth?: number;
  label?: string;
}) {
  if (values.length === 0) return <svg width={width} height={height} style={{ display: "block" }} role="img" aria-label={label} />;
  const fmt = (v: number, f?: (v: number) => string) => (f ?? formatValue)?.(v) ?? v.toFixed(1);
  const rawMax = Math.max(...values);
  const rawMin = Math.min(...values);
  const max = displayedMax ?? rawMax;
  const min = displayedMin ?? rawMin;
  const range = max - min || 1;
  const left = showYAxisTicks ? 50 : 0;
  const pad = showYAxisTicks ? 6 : 2;
  const top = pad;
  const bottom = height - pad;
  const cw = Math.max(1, width - left);
  const ch = Math.max(1, bottom - top);
  const div = Math.max(1, values.length - 1);
  const ticks = Math.max(2, yAxisTickCount);
  const points = values
    .map((v, i) => `${left + (i / div) * cw},${bottom - ((v - min) / range) * ch}`)
    .join(" ");
  return (
    <div className="spark-cell">
      <svg width={width} height={height} style={{ display: "block" }} role="img" aria-label={label}>
        {showYAxisTicks &&
          Array.from({ length: ticks }).map((_, i) => {
            const r = i / (ticks - 1);
            const y = top + r * ch;
            return (
              <g key={i}>
                <line x1={left} x2={width} y1={y} y2={y} className="grid" opacity={0.35} />
                <text x={left - 4} y={y + 3} textAnchor="end" className="tick" fontSize={9}>
                  {fmt(max - r * range, yAxisLabelFormatter)}
                </text>
              </g>
            );
          })}
        {values.length >= 2 && (
          <polyline
            points={points}
            fill="none"
            stroke="var(--accent)"
            strokeWidth={lineStrokeWidth}
            strokeLinejoin="round"
            strokeLinecap="round"
          />
        )}
      </svg>
      <div className="spark-stats">
        <span>Max {fmt(rawMax)}</span>
        <span className="muted">Min {fmt(rawMin)}</span>
      </div>
      <div className="spark-stats muted">
        <span>Median {fmt(median(values))}</span>
        <span>Std Dev {fmt(stddev(values))}</span>
      </div>
    </div>
  );
}
