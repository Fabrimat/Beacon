// The Entity Systems tabs (server and client): the game's ECS profiler. Requests start, stop,
// clear and filter it; its timings arrive as stats under `<prefix>_entities`, `_systems` and
// `_categories`, one parent stat per entity or system with `time_in_ns` and `percent_of_total`
// children. Flat or grouped tables with trends, per-entity details, CSV exports.
import { type ReactNode, useEffect, useRef, useState } from "react";
import { api, errorText } from "../api";
import { type RequestTarget, type TabCtx, requests, useRequests } from "./ctx";
import { type Series, numeric } from "./model";
import { SparklineCell } from "./charts";
import { type GroupedRow, GroupedTable, type Trend } from "./tables";
import { RequestBanner } from "./banner";

const START = "Start Entity System Profiler";
const STOP = "Stop Entity System Profiler";
const CLEAR = "Clear Entity System Profiler";
const FILTER_MULTI = "Filter Multi Entity System Profiler";
const FILTER_SINGLE = "Filter Single Entity System Profiler";
const FILTER_SYSTEM = "Filter By System Entity System Profiler";

/** ECS versions the game reports as the `args` of the start response. */
const V = { baseline: 1, systemFiltering: 2, entityDetails: 3, matrixCsv: 4, serverProfiler: 5 } as const;

type Unit = "ns" | "us" | "ms";
type Mode = "no-filter" | "filter-by-entity" | "filter-by-single-entity" | "filter-by-system";

const TREND_DURATIONS: [string, number][] = [
  ["15 seconds", 25],
  ["30 seconds", 50],
  ["1 minute", 100],
  ["2 minutes", 200],
  ["5 minutes", 500],
  ["10 minutes", 1000],
];
const SPARK_SECONDS = 12 / 20;
const UNCATEGORIZED = "INVALID CATEGORY";

const ceilTo = (v: number, d: number) => (Math.ceil(v * 10 ** d) / 10 ** d).toFixed(d);
export const formatTiming = (v: number, u: Unit) =>
  !Number.isFinite(v) ? `0 ${u}` : u === "ms" ? `${ceilTo(v / 1e6, 3)} ms` : u === "us" ? `${ceilTo(v / 1e3, 1)} µs` : `${v} ns`;
const formatPercent = (v: number) => (Number.isFinite(v) ? `${ceilTo(v, 0)} %` : "0 %");
const unitLabel = (u: Unit) => (u === "ms" ? "Time (ms)" : u === "us" ? "Time (µs)" : "Time (ns)");

/** `minecraft:cow<> (2:12345)` and `minecraft:cow (2:12345)` both group as `minecraft:cow`. */
export const entityType = (full: string) => (full ? full.split("<")[0].split("(")[0] : "NULL");
export const entityId = (category: string) => category.match(/[#:](\d+)\)\s*$/)?.[1];
const systemIndex = (full: string) => full.split("(")[1]?.split(")")[0].trim();
const stripIndex = (key: string) => key.split("(")[0].trim();

/** "1m 12s": how long `points` samples of the trend cover. */
export function durationLabel(points: number): string {
  const s = points * SPARK_SECONDS;
  if (s >= 60) {
    const m = Math.floor(s / 60);
    const r = Math.round(s % 60);
    return r > 0 ? `${m}m ${r}s` : `${m}m`;
  }
  return s < 10 ? `${s.toFixed(1)}s` : `${Math.round(s)}s`;
}

/** The command of the Teleport button: the client to the entity's dimension and position. */
export function teleportCommand(client: string, dim: string, pos: [number, number, number]) {
  if (!client.trim() || !dim.trim() || pos.some((c) => !Number.isFinite(c))) return null;
  return `/execute in ${dim.trim()} run tp ${JSON.stringify(client)} ${pos.join(" ")}`;
}

const lastNumber = (s: Series): number | undefined => {
  const p = s.points[s.points.length - 1];
  if (p) return p.v;
  for (const r of s.rows) for (let i = r.length - 1; i >= 0; i--) if (Number.isFinite(numeric(r[i]))) return numeric(r[i]);
  return undefined;
};
const lastText = (s: Series): string | undefined => {
  for (const r of s.rows) for (let i = r.length - 1; i >= 0; i--) if (r[i].trim() && Number.isNaN(Number.parseFloat(r[i]))) return r[i].trim();
  return s.text[0] ?? (s.points.length ? String(s.points[s.points.length - 1].v) : undefined);
};

function collect(ctx: TabCtx, prefix: string, canCollect: boolean) {
  const out = {
    entities: new Map<string, GroupedRow>(),
    systems: new Map<string, GroupedRow>(),
    legend: new Map<string, string>(),
    details: new Map<string, { x?: number; y?: number; z?: number; dim?: string }>(),
  };
  if (!canCollect) return out;
  for (const s of ctx.stats.all()) {
    const g = s.groupFullId;
    if (g.includes(`${prefix}_categories`)) {
      const name = s.groupName.split("(")[0].trim();
      const idx = s.groupName.split("(")[1]?.split(")")[0].trim();
      if (idx && name) out.legend.set(idx, name);
      continue;
    }
    const isEntity = g.includes(`${prefix}_entities`);
    const isSystem = g.includes(`${prefix}_systems`);
    if (!isEntity && !isSystem) continue;
    if (s.id === "time_in_ns" || s.id === "percent_of_total") {
      const m = isEntity ? out.entities : out.systems;
      const r = m.get(g) ?? { key: g, label: s.groupName, cells: [0, 0], spark: [] };
      const v = s.points[s.points.length - 1]?.v ?? 0;
      if (s.id === "time_in_ns") {
        r.cells[0] = v;
        r.spark = s.spark;
      } else r.cells[1] = v;
      m.set(g, r);
    } else if (isEntity && ["position_x", "position_y", "position_z", "dimension"].includes(s.id)) {
      const eid = entityId(s.groupName);
      if (!eid) continue;
      const d = out.details.get(eid) ?? {};
      if (s.id === "dimension") d.dim = lastText(s);
      else d[s.id.slice(-1) as "x" | "y" | "z"] = lastNumber(s);
      out.details.set(eid, d);
    }
  }
  return out;
}

function Select({ label, value, onChange, children }: { label: string; value: string; onChange: (v: string) => void; children: ReactNode }) {
  return (
    <label>
      {label}
      <select value={value} onChange={(e) => onChange(e.target.value)}>
        {children}
      </select>
    </label>
  );
}

export function EntitySystems({
  ctx,
  target,
  prefix,
  minVersion,
  needsClient,
}: {
  ctx: TabCtx;
  target: RequestTarget;
  prefix: string;
  minVersion?: number;
  needsClient?: boolean;
}) {
  useRequests();
  const [entityUnit, setEntityUnit] = useState<Unit>("ms");
  const [systemUnit, setSystemUnit] = useState<Unit>("us");
  const [entityGrouped, setEntityGrouped] = useState(true);
  const [systemGrouped, setSystemGrouped] = useState(true);
  const [mode, setMode] = useState<Mode>("no-filter");
  const [single, setSingle] = useState("");
  const [version, setVersion] = useState<number>(V.baseline);
  const [hasVersion, setHasVersion] = useState(false);
  const [started, setStarted] = useState(false);
  const [last, setLast] = useState("");
  const [trend, setTrend] = useState(100);
  const [dialog, setDialog] = useState(false);
  const [groupE, setGroupE] = useState(false);
  const [groupS, setGroupS] = useState(false);
  const [counts, setCounts] = useState<{ e?: number; s?: number }>({});
  const [matrixBusy, setMatrixBusy] = useState(false);
  const [exported, setExported] = useState<{ ok: boolean; text: string } | null>(null);
  const first = useRef(true);

  const canCollect = !needsClient || ctx.client.length > 0;
  const data = collect(ctx, prefix, canCollect);
  const entityRows = [...data.entities.values()];
  const systemRows = [...data.systems.values()];

  const send = async (request: string, args?: Record<string, unknown>) => {
    setLast(request);
    return requests.send(request, { target, ...args });
  };
  const start = async () => {
    const r = await send(START);
    if (r && "status" in r) {
      if (r.status === "ok" && typeof r.response?.args === "number") {
        setVersion(r.response.args);
        setHasVersion(true);
      }
      setStarted(r.status === "ok");
    }
  };
  useEffect(() => {
    // a filter mode change restarts the profiler with no filter in place
    if (first.current) {
      first.current = false;
      return;
    }
    setSingle("");
    setCounts({});
    start();
  }, [mode]);

  const supported = !hasVersion || minVersion === undefined || version >= minVersion;
  const result = requests.result(last, target);

  const entityList = entityRows
    .map((r) => ({ id: entityId(r.label), name: r.label }))
    .filter((e): e is { id: string; name: string } => e.id !== undefined);

  const exportTrends = async (entities: boolean) => {
    if (!ctx.root) return;
    const rows = (entities ? entityRows : systemRows).map((r) => ({
      groupKey: entities ? entityType(r.label) : (data.legend.get(systemIndex(r.label) ?? "") ?? UNCATEGORIZED),
      category: r.label,
      trendValues: r.spark.slice(-trend),
    }));
    try {
      const p = await api.debugExportTrends(ctx.root, entities, entities ? entityUnit : systemUnit, rows);
      setExported({ ok: true, text: `Exported diagnostics data to ${p}` });
    } catch (e) {
      setExported({ ok: false, text: errorText(e) });
    }
  };
  const exportMatrix = async () => {
    setDialog(false);
    if (!ctx.root || matrixBusy) return;
    setMatrixBusy(true);
    try {
      // the app asks the game and writes the file: the CSV is not sent through here
      const r = await api.debugExportMatrix(ctx.root, target, groupE, groupS);
      setExported(
        r.path
          ? { ok: true, text: `Exported diagnostics data to ${r.path}` }
          : { ok: false, text: `Failed: ${r.result.error ?? "the game sent no CSV data"}` },
      );
    } catch (e) {
      setExported({ ok: false, text: errorText(e) });
    } finally {
      setMatrixBusy(false);
    }
  };

  const entityDetails = (r: GroupedRow, t: Trend) => {
    const id = entityId(r.label);
    const d = (id && data.details.get(id)) || {};
    const fmt = (n?: number) => (n === undefined || !Number.isFinite(n) ? "N/A" : n.toFixed(2));
    const cmd =
      d.x !== undefined && d.y !== undefined && d.z !== undefined && d.dim
        ? teleportCommand(ctx.client, d.dim, [d.x, d.y, d.z])
        : null;
    return (
      <div className="entity-details">
        <dl>
          <dt>Position X</dt>
          <dd>{fmt(d.x)}</dd>
          <dt>Position Y</dt>
          <dd>{fmt(d.y)}</dd>
          <dt>Position Z</dt>
          <dd>{fmt(d.z)}</dd>
          <dt>Dimension</dt>
          <dd>{d.dim?.trim() || "N/A"}</dd>
        </dl>
        <button
          className="secondary"
          disabled={!cmd}
          title={cmd ? undefined : "Player name, entity dimension, or position is unavailable"}
          onClick={() => cmd && ctx.runCommand(cmd)}
        >
          Teleport to Entity
        </button>
        <div className="entity-trend">
          <div className="muted">Trend ({durationLabel(t.points)})</div>
          <SparklineCell
            values={t.history}
            width={400}
            height={92}
            formatValue={(v) => formatTiming(v, entityUnit)}
            displayedMin={t.min}
            displayedMax={t.max}
            showYAxisTicks
            yAxisTickCount={5}
            yAxisLabelFormatter={(v) => formatTiming(v, entityUnit)}
            lineStrokeWidth={2}
            label={`Trend of ${r.label}`}
          />
        </div>
      </div>
    );
  };

  const mkFormat = (unit: Unit) => (v: number, col: number) => (col === 0 ? formatTiming(v, unit) : formatPercent(v));
  const entityLabel =
    mode === "filter-by-single-entity"
      ? single
        ? "Showing System Timings For 1 Entity"
        : "Showing All System Timings"
      : mode === "filter-by-entity" && counts.e
        ? `Showing System Timings For ${counts.e} ${counts.e === 1 ? "Entity" : "Entities"}`
        : "Showing All System Timings";
  const systemLabel =
    mode === "filter-by-system" && counts.s
      ? `Showing Entity Timings For ${counts.s} ${counts.s === 1 ? "System" : "Systems"}`
      : "Showing All Entity Timings";

  return (
    <div className="entity-systems">
      {!ctx.live && <p className="muted">A replay has no game to profile: the tables show the recorded timings.</p>}
      {needsClient && !canCollect && <p className="muted">Select a client above (enable Client Diagnostics in the game).</p>}
      {!supported ? (
        <div className="request-result error" role="alert">
          <strong>Warning</strong>
          <div>
            This game reports Entity Systems version {version}; this tab needs version {minVersion} or newer.
          </div>
        </div>
      ) : (
        <RequestBanner result={result} who={target === "server" ? "Server" : "Client"} idle="Press Start to begin profiling" />
      )}
      <h3>Entity System Profiler Controls</h3>
      <div className="row wrap">
        {[
          [START, "Start"],
          [STOP, "Stop"],
          [CLEAR, "Clear"],
        ].map(([req, label]) => (
          <button
            key={req}
            className="secondary"
            disabled={!ctx.live || requests.isInFlight(req)}
            onClick={() => {
              if (req === START) start();
              else {
                if (req === CLEAR) {
                  setSingle("");
                  setCounts({});
                }
                send(req);
              }
            }}
          >
            {label}
          </button>
        ))}
      </div>
      {started && supported && (
        <div className="entity-controls">
          <Select label="Filter Mode" value={mode} onChange={(v) => setMode(v as Mode)}>
            <option value="no-filter">No Filter</option>
            <option value="filter-by-entity">Filter By Entity</option>
            <option value="filter-by-single-entity">Filter By Single Entity</option>
            {version >= V.systemFiltering && <option value="filter-by-system">Filter By System</option>}
          </Select>
          {mode === "filter-by-single-entity" && (
            <Select
              label="Entity"
              value={single}
              onChange={(v) => {
                setSingle(v);
                send(FILTER_SINGLE, { entityIds: v ? [v] : [] });
              }}
            >
              <option value="">-- select an entity --</option>
              {entityList.map((e) => (
                <option key={e.id} value={e.id}>
                  {e.name}
                </option>
              ))}
            </Select>
          )}
          <Select label="Trend Duration" value={String(trend)} onChange={(v) => setTrend(Number(v))}>
            {TREND_DURATIONS.map(([l, n]) => (
              <option key={n} value={n}>
                {l}
              </option>
            ))}
          </Select>
          <p className="muted">
            Showing latest {TREND_DURATIONS.find(([, n]) => n === trend)?.[0] ?? "custom"} in chart and export data ({Math.round(trend * SPARK_SECONDS)} s).
          </p>
          <div className="row wrap">
            <button className="secondary" onClick={() => exportTrends(true)} disabled={!ctx.root}>
              Export Entity CSV
            </button>
            <button className="secondary" onClick={() => exportTrends(false)} disabled={!ctx.root}>
              Export System CSV
            </button>
            {version >= V.matrixCsv && (
              <button className="secondary" onClick={() => setDialog(true)} disabled={!ctx.live || !ctx.root || matrixBusy}>
                Export Entity System Matrix CSV
              </button>
            )}
          </div>
          {exported && (
            <p role={exported.ok ? "status" : "alert"} className={exported.ok ? "muted" : undefined}>
              {exported.text}
            </p>
          )}
        </div>
      )}
      {(started || !ctx.live) && supported && (
        <div className="entity-tables">
          <div>
            <h3>
              Entity Timings <span className="badge">{systemLabel}</span>
            </h3>
            <div className="row wrap">
              <Select label="Entity Timing Unit" value={entityUnit} onChange={(v) => setEntityUnit(v as Unit)}>
                <option value="ns">Nanoseconds</option>
                <option value="us">Microseconds</option>
                <option value="ms">Milliseconds</option>
              </Select>
              <Select label="Entity View" value={entityGrouped ? "grouped" : "flat"} onChange={(v) => setEntityGrouped(v === "grouped")}>
                <option value="grouped">Grouped</option>
                <option value="flat">Flat</option>
              </Select>
            </div>
            <GroupedTable
              key={`entities-${mode === "filter-by-entity"}`}
              ctx={ctx}
              title="Entity Timings"
              keyLabel="Entity"
              valueLabels={[unitLabel(entityUnit), "% Of Total"]}
              rows={entityRows.map((r) => (version >= V.entityDetails ? { ...r, details: (t: Trend) => entityDetails(r, t) } : r))}
              groupOf={entityType}
              grouped={entityGrouped}
              groupCountLabel="entities"
              formatCell={mkFormat(entityUnit)}
              formatSpark={(v) => formatTiming(v, entityUnit)}
              selectable={mode === "filter-by-entity"}
              onSelection={(sel) => {
                const ids = [...new Set(sel.map((r) => entityId(r.label)).filter((x): x is string => x !== undefined))];
                setCounts((c) => ({ ...c, e: ids.length }));
                send(FILTER_MULTI, { entityIds: ids });
              }}
              sparkPoints={trend}
            />
          </div>
          <div>
            <h3>
              System Timings <span className="badge">{entityLabel}</span>
            </h3>
            <div className="row wrap">
              <Select label="System Timing Unit" value={systemUnit} onChange={(v) => setSystemUnit(v as Unit)}>
                <option value="ns">Nanoseconds</option>
                <option value="us">Microseconds</option>
                <option value="ms">Milliseconds</option>
              </Select>
              <Select label="System View" value={systemGrouped ? "grouped" : "flat"} onChange={(v) => setSystemGrouped(v === "grouped")}>
                <option value="grouped">Grouped</option>
                <option value="flat">Flat</option>
              </Select>
            </div>
            <GroupedTable
              key={`systems-${mode === "filter-by-system"}`}
              ctx={ctx}
              title="System Timings"
              keyLabel="System"
              valueLabels={[unitLabel(systemUnit), "% Of Total"]}
              rows={systemRows}
              groupOf={(l) => data.legend.get(systemIndex(l) ?? "") ?? UNCATEGORIZED}
              grouped={systemGrouped}
              groupCountLabel="systems"
              keyFormatter={stripIndex}
              formatCell={mkFormat(systemUnit)}
              formatSpark={(v) => formatTiming(v, systemUnit)}
              selectable={mode === "filter-by-system"}
              onSelection={(sel) => {
                const ids = [...new Set(sel.map((r) => systemIndex(r.label)).filter((x): x is string => x !== undefined))];
                setCounts((c) => ({ ...c, s: ids.length }));
                send(FILTER_SYSTEM, { systemIds: ids });
              }}
              sparkPoints={trend}
            />
            {data.legend.size > 0 && (
              <ul className="legend" aria-label="System categories">
                {[...data.legend].map(([i, n]) => (
                  <li key={i}>{n}</li>
                ))}
                <li>{UNCATEGORIZED}</li>
              </ul>
            )}
          </div>
        </div>
      )}
      {dialog && (
        <div className="modal-backdrop">
          <div className="modal card" role="dialog" aria-modal="true" aria-labelledby="matrix-title">
            <h3 id="matrix-title">Export Entity System Matrix CSV</h3>
            <p>Select which data should be grouped in the CSV.</p>
            <label className="check">
              <input type="checkbox" checked={groupE} onChange={() => setGroupE(!groupE)} />
              Group Entities
            </label>
            <label className="check">
              <input type="checkbox" checked={groupS} onChange={() => setGroupS(!groupS)} />
              Group Systems
            </label>
            <div className="row">
              <button className="secondary" onClick={() => setDialog(false)}>
                Cancel
              </button>
              <button onClick={exportMatrix} disabled={matrixBusy}>
                Export CSV
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
