// Tables of the diagnostics views: one sortable, searchable table for the single-value,
// multi-column and dynamic-properties views, and the grouped table with sparklines the Entity
// Systems tabs use. Cells are game text, rendered as React text.
import { Fragment, type ReactNode, useMemo, useRef, useState } from "react";
import { errorText } from "../api";
import { SparklineCell } from "./charts";
import { BoundsTracker, aggregateHistory, matchesSearch, numeric } from "./model";
import type { TabCtx } from "./ctx";

export interface Row {
  key: string;
  label: string;
  cells: (string | number)[];
}

export type Order = "asc" | "desc";
export type SortType = "alpha" | "num";

/** Sorts rows by the key (`-1`) or by value column `col`. */
export function sortRows(rows: Row[], col: number, order: Order, type: SortType): Row[] {
  const dir = order === "asc" ? 1 : -1;
  return [...rows].sort((a, b) => {
    let c: number;
    if (col < 0) c = a.label.localeCompare(b.label);
    else {
      const [x, y] = [a.cells[col] ?? "", b.cells[col] ?? ""];
      if (type === "alpha") c = String(x).localeCompare(String(y));
      else {
        const [p, q] = [numeric(x), numeric(y)];
        c = Number.isNaN(p) && Number.isNaN(q) ? String(x).localeCompare(String(y)) : Number.isNaN(p) ? 1 : Number.isNaN(q) ? -1 : p - q;
      }
    }
    return dir * c;
  });
}

const show = (v: string | number | undefined) =>
  typeof v === "number" ? String(Number.isInteger(v) ? v : Number(v.toFixed(3))) : (v ?? "");

/** Writes the table to the project's exports folder and says where. */
export function ExportButton({
  ctx,
  name,
  headers,
  rows,
  label = "Export CSV",
}: {
  ctx: TabCtx;
  name: string;
  headers: string[];
  rows: string[][];
  label?: string;
}) {
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  return (
    <span className="export">
      <button
        className="secondary"
        disabled={!ctx.root}
        title={ctx.root ? undefined : "Open a project: exports go to its .beacon/exports folder"}
        onClick={async () => {
          try {
            setMsg({ ok: true, text: `Exported diagnostics data to ${await ctx.exportCsv(name, headers, rows)}` });
          } catch (e) {
            setMsg({ ok: false, text: errorText(e) });
          }
        }}
      >
        {label}
      </button>
      {msg && (
        <span role={msg.ok ? "status" : "alert"} className={msg.ok ? "muted" : undefined}>
          {" "}
          {msg.text}
        </span>
      )}
    </span>
  );
}

export function SortTable({
  ctx,
  title,
  keyLabel,
  valueLabels,
  rows,
  search,
  defaultCol = -1,
  defaultOrder = "desc",
  defaultType = "num",
  actions,
  format,
  widthKey,
}: {
  ctx: TabCtx;
  title: string;
  keyLabel: string;
  valueLabels: string[];
  rows: Row[];
  search?: boolean;
  defaultCol?: number;
  defaultOrder?: Order;
  defaultType?: SortType;
  actions?: { label: string; run: () => void }[];
  format?: (v: string | number, col: number) => string;
  widthKey?: string;
}) {
  const [col, setCol] = useState(defaultCol);
  const [order, setOrder] = useState<Order>(defaultOrder);
  const [type, setType] = useState<SortType>(defaultType);
  const [query, setQuery] = useState("");
  const visible = useMemo(() => {
    const list = search ? rows.filter((r) => matchesSearch(query, [r.label, ...r.cells.map(show)])) : rows;
    return sortRows(list, col, order, type);
  }, [rows, search, query, col, order, type]);
  const f = (v: string | number, c: number) => (format ? format(v, c) : show(v));
  return (
    <section className="stat-table" aria-label={title} data-key={widthKey}>
      <h4>{title}</h4>
      <div className="table-controls">
        {search && (
          <label>
            Search
            <input
              type="search"
              placeholder="Search table"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </label>
        )}
        <label>
          Sort Column
          <select value={col} onChange={(e) => setCol(Number(e.target.value))}>
            <option value={-1}>{keyLabel}</option>
            {valueLabels.map((l, i) => (
              <option key={i} value={i}>
                {l}
              </option>
            ))}
          </select>
        </label>
        <label>
          Sort Order
          <select value={order} onChange={(e) => setOrder(e.target.value as Order)}>
            <option value="asc">Ascending</option>
            <option value="desc">Descending</option>
          </select>
        </label>
        <label>
          Sort Type
          <select value={type} onChange={(e) => setType(e.target.value as SortType)}>
            <option value="alpha">Alphabetical</option>
            <option value="num">Numerical</option>
          </select>
        </label>
        {actions?.map((a) => (
          <button key={a.label} className="secondary" onClick={a.run}>
            {a.label}
          </button>
        ))}
        <ExportButton
          ctx={ctx}
          name={title}
          headers={[keyLabel, ...valueLabels]}
          rows={visible.map((r) => [r.label, ...r.cells.map((c, i) => f(c, i))])}
        />
      </div>
      <table>
        <thead>
          <tr>
            <th scope="col">{keyLabel}</th>
            {valueLabels.map((l, i) => (
              <th key={i} scope="col">
                {l}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {visible.map((r) => (
            <tr key={r.key}>
              <th scope="row">{r.label}</th>
              {valueLabels.map((_, i) => (
                <td key={i}>{r.cells[i] === undefined ? "" : f(r.cells[i], i)}</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
      {visible.length === 0 && <p className="muted">No rows yet.</p>}
    </section>
  );
}

// ---- grouped table with sparklines ----

export interface GroupedRow {
  key: string;
  /** The full name shown (and grouped by `groupOf`). */
  label: string;
  cells: number[];
  spark: number[];
  /** Row details (entity position, the trend chart), shown when the row is expanded. */
  details?: (t: Trend) => ReactNode;
}

/** The row's trend as the details see it: its history and the smoothed bounds it is drawn in. */
export interface Trend {
  history: number[];
  min: number;
  max: number;
  /** How many samples the table shows. */
  points: number;
}

type Aggregation = "avg" | "sum";

export function GroupedTable({
  ctx,
  title,
  keyLabel,
  valueLabels,
  rows,
  groupOf,
  grouped,
  aggregations = ["avg", "sum"],
  groupCountLabel,
  formatCell,
  formatSpark,
  selectable,
  selectionHeader = "Filter To",
  onSelection,
  keyFormatter,
  sparkPoints,
}: {
  ctx: TabCtx;
  title: string;
  keyLabel: string;
  valueLabels: string[];
  rows: GroupedRow[];
  groupOf: (label: string) => string;
  grouped: boolean;
  aggregations?: Aggregation[];
  groupCountLabel: string;
  formatCell: (v: number, col: number) => string;
  formatSpark: (v: number) => string;
  selectable?: boolean;
  selectionHeader?: string;
  onSelection?: (selected: GroupedRow[]) => void;
  keyFormatter?: (label: string) => string;
  sparkPoints: number;
}) {
  const [col, setCol] = useState(1);
  const [order, setOrder] = useState<Order>("desc");
  const [type, setType] = useState<SortType>("num");
  const [open, setOpen] = useState<Set<string>>(new Set());
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [query, setQuery] = useState("");
  // drawn bounds per row and group: they follow the data, quickly outward and slowly inward
  const bounds = useRef(new BoundsTracker());
  const toggle = (s: Set<string>, k: string, set: (s: Set<string>) => void) => {
    const n = new Set(s);
    if (!n.delete(k)) n.add(k);
    set(n);
  };
  const shown = keyFormatter ?? ((l: string) => l);
  const model = useMemo(() => {
    const list = rows.filter((r) => matchesSearch(query, [r.label]));
    const sorted = sortRows(
      list.map((r) => ({ key: r.key, label: shown(r.label), cells: r.cells })),
      col,
      order,
      type,
    );
    const byKey = new Map(rows.map((r) => [r.key, r]));
    const ordered = sorted.map((s) => byKey.get(s.key)!);
    if (!grouped) return { flat: ordered, groups: [] as { name: string; rows: GroupedRow[] }[] };
    const m = new Map<string, GroupedRow[]>();
    for (const r of ordered) {
      const g = groupOf(r.label);
      m.set(g, [...(m.get(g) ?? []), r]);
    }
    return { flat: [] as GroupedRow[], groups: [...m].map(([name, rs]) => ({ name, rows: rs })) };
  }, [rows, query, col, order, type, grouped]);
  const agg = (rs: GroupedRow[], c: number, kind: Aggregation) => {
    const sum = rs.reduce((a, r) => a + (r.cells[c] ?? 0), 0);
    return kind === "sum" ? sum : sum / Math.max(1, rs.length);
  };
  const pick = (k: string) => {
    const n = new Set(selected);
    if (!n.delete(k)) n.add(k);
    setSelected(n);
    onSelection?.(rows.filter((r) => n.has(r.key)));
  };
  const allKeys = rows.map((r) => r.key);
  const setAll = (on: boolean) => {
    const n = new Set(on ? allKeys : []);
    setSelected(n);
    onSelection?.(rows.filter((r) => n.has(r.key)));
  };
  const spanCols = valueLabels.length + 3 + (selectable ? 1 : 0);
  const line = (r: GroupedRow, indent = false) => {
    const history = r.spark.slice(-sparkPoints);
    const rowKey = `row:${r.key}`;
    const b = bounds.current.get(rowKey, history);
    return (
    <Fragment key={r.key}>
      <tr className={indent ? "indent" : undefined}>
        {selectable && (
          <td>
            <input
              type="checkbox"
              aria-label={`Select ${shown(r.label)}`}
              checked={selected.has(r.key)}
              onChange={() => pick(r.key)}
            />
          </td>
        )}
        <th scope="row">
          {r.details ? (
            <button
              className="link"
              aria-expanded={expanded.has(r.key)}
              onClick={() => toggle(expanded, r.key, setExpanded)}
            >
              {shown(r.label)}
            </button>
          ) : (
            shown(r.label)
          )}
        </th>
        {r.cells.map((c, i) => (
          <td key={i}>{formatCell(c, i)}</td>
        ))}
        <td title={r.spark.length ? formatSpark(r.spark[r.spark.length - 1]) : undefined}>
          <SparklineCell
            values={history}
            formatValue={formatSpark}
            displayedMin={b.min}
            displayedMax={b.max}
            label={`trend of ${shown(r.label)}`}
          />
        </td>
      </tr>
      {r.details && expanded.has(r.key) && (
        <tr>
          <td colSpan={spanCols}>{r.details({ history, min: b.min, max: b.max, points: sparkPoints })}</td>
        </tr>
      )}
    </Fragment>
    );
  };
  const exportRows = rows.map((r) => [
    r.label,
    ...r.cells.map((c, i) => formatCell(c, i)),
  ]);
  return (
    <section className="stat-table grouped" aria-label={title}>
      <div className="table-controls">
        <label>
          Search
          <input type="search" placeholder="Search table" value={query} onChange={(e) => setQuery(e.target.value)} />
        </label>
        <label>
          Sort Column
          <select value={col} onChange={(e) => setCol(Number(e.target.value))}>
            <option value={-1}>{keyLabel}</option>
            {valueLabels.map((l, i) => (
              <option key={i} value={i}>
                {l}
              </option>
            ))}
          </select>
        </label>
        <label>
          Sort Order
          <select value={order} onChange={(e) => setOrder(e.target.value as Order)}>
            <option value="asc">Ascending</option>
            <option value="desc">Descending</option>
          </select>
        </label>
        <label>
          Sort Type
          <select value={type} onChange={(e) => setType(e.target.value as SortType)}>
            <option value="alpha">Alphabetical</option>
            <option value="num">Numerical</option>
          </select>
        </label>
        <ExportButton ctx={ctx} name={title} headers={[keyLabel, ...valueLabels]} rows={exportRows} />
      </div>
      <table>
        <thead>
          <tr>
            {selectable && (
              <th scope="col">
                <label className="check">
                  <input
                    type="checkbox"
                    aria-label={`Select all ${groupCountLabel}`}
                    checked={rows.length > 0 && selected.size === rows.length}
                    onChange={(e) => setAll(e.target.checked)}
                  />
                  {selectionHeader}
                </label>
              </th>
            )}
            <th scope="col">{keyLabel}</th>
            {valueLabels.map((l, i) => (
              <th key={i} scope="col">
                {l}
              </th>
            ))}
            <th scope="col">Trend</th>
          </tr>
        </thead>
        <tbody>
          {grouped
            ? model.groups.map((g) => (
                <GroupBlock
                  key={g.name}
                  trend={(() => {
                    const k = `group:${g.name}`;
                    const h = aggregateHistory(g.rows.map((r) => r.spark.slice(-sparkPoints)), sparkPoints);
                    const gb = bounds.current.get(k, h);
                    return (
                      <SparklineCell
                        values={h}
                        formatValue={formatSpark}
                        displayedMin={gb.min}
                        displayedMax={gb.max}
                        label={`trend of ${g.name}`}
                      />
                    );
                  })()}
                  name={g.name}
                  count={g.rows.length}
                  countLabel={groupCountLabel}
                  open={open.has(g.name)}
                  onToggle={() => toggle(open, g.name, setOpen)}
                  cols={valueLabels.map((_, c) => aggregations.map((a) => `${a === "avg" ? "avg" : "sum"} ${formatCell(agg(g.rows, c, a), c)}`).join(" / "))}
                  selectable={selectable}
                >
                  {g.rows.map((r) => line(r, true))}
                </GroupBlock>
              ))
            : model.flat.map((r) => line(r))}
        </tbody>
      </table>
      {rows.length === 0 && <p className="muted">No rows yet.</p>}
    </section>
  );
}

function GroupBlock({
  name,
  count,
  countLabel,
  open,
  onToggle,
  cols,
  trend,
  selectable,
  children,
}: {
  name: string;
  count: number;
  countLabel: string;
  open: boolean;
  onToggle: () => void;
  cols: string[];
  trend: ReactNode;
  selectable?: boolean;
  children: ReactNode;
}) {
  return (
    <>
      <tr className="group-row">
        {selectable && <td />}
        <th scope="row">
          <button className="link" aria-expanded={open} onClick={onToggle}>
            {open ? "v" : ">"} {name} ({count} {countLabel})
          </button>
        </th>
        {cols.map((c, i) => (
          <td key={i}>{c}</td>
        ))}
        <td>{trend}</td>
      </tr>
      {open ? children : null}
    </>
  );
}
