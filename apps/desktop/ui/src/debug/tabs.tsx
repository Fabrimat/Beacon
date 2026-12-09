// The tabs of the diagnostics view. The built-in ones are the app crate's prefab list (names and
// collectors live there); this file knows how each is drawn. A tab the game's schema describes
// is drawn from its descriptor (`DynamicTab`).
import type { ReactNode } from "react";
import type { TabDescriptor } from "../api";
import { LineChart, StackedBarChart, StackedLineChart } from "./charts";
import type { TabCtx } from "./ctx";
import { ClientCpuProfiler } from "./flame";
import { EntitySystems } from "./entity";
import {
  type Parent,
  type Series,
  type StatStore,
  type YStyle,
  includesParent,
  latestValues,
  pickMany,
  pickNested,
  pickOne,
  prettifyName,
  resolveSeries,
} from "./model";
import { type Row, SortTable } from "./tables";

/** Which selection box a tab needs. */
export type Source = "server" | "client" | "server_script";

export const PREFAB_SOURCE: Record<string, Source> = {
  "Server - Scripting Handle Counts": "server_script",
  "Server - Scripting Subscriber Counts": "server_script",
  "Client - Timings": "client",
  "Client - Memory": "client",
  "Client - Entity Systems": "client",
  "Client - CPU Profiler": "client",
};

export const SCRIPT_GROUP = "scripting_stats_root";

const T = 20; // ticks per second
const row = (...children: ReactNode[]) => (
  <div className="chart-row">
    {children.map((c, i) => (
      <div key={i} className="chart-cell">
        {c}
      </div>
    ))}
  </div>
);

const line = (
  stats: StatStore,
  title: string,
  yLabel: string,
  id: string,
  parent: Parent,
  o: { range: number; scalar?: number; type?: "centered" | "mirrored" | "absolute"; diff?: boolean; style?: YStyle },
) => {
  const s = pickOne(stats, id, parent);
  return (
    <LineChart
      key={title}
      title={title}
      yLabel={yLabel}
      tickRange={o.range}
      yType={o.type ?? "absolute"}
      yStyle={o.style}
      series={resolveSeries(s ? [{ s }] : [], {
        tickRange: o.range,
        scalar: o.scalar,
        type: o.diff ? "difference" : "absolute",
      })}
    />
  );
};

/** Rows of `consolidated_data` stats (`[name, value...]`), the latest row of a name winning. */
export function consolidatedRows(list: Series[], prettify: boolean): Row[] {
  const m = new Map<string, Row>();
  for (const s of list) {
    for (const r of s.rows) {
      if (r.length < 2) continue;
      const name = prettify ? prettifyName(r[0]) : r[0].split("::").pop() || r[0];
      m.set(name, {
        key: name,
        label: name,
        cells: r.slice(1).map((c) => {
          const n = Number.parseFloat(c);
          return Number.isNaN(n) ? c : n;
        }),
      });
    }
  }
  return [...m.values()];
}

// ---- the built-in tabs ----

type Prefab = (ctx: TabCtx) => ReactNode;

const MB = 1 / 1_000_000;

export const PREFABS: Record<string, Prefab> = {
  World: ({ stats }) => (
    <>
      {row(line(stats, "Entities", "Number of Entities", "entities", "entities", { range: 30 * T }))}
      {row(
        <StackedLineChart
          title="Chunks Loaded"
          yLabel="Number of Chunks"
          tickRange={60 * T}
          yStyle="sqrt"
          sectionLabels
          series={resolveSeries(
            pickNested(stats, "chunks").map(({ s, label }) => ({ s, label })),
            { tickRange: 60 * T },
          )}
        />,
      )}
    </>
  ),

  "Server - Memory": ({ stats }) => {
    const mem = (title: string, label: string, id: string, parent: string) =>
      line(stats, title, label, id, parent, { range: 60 * T, scalar: MB, type: "centered" });
    return (
      <>
        {row(
          mem("App Memory Used", "Memory (MB)", "used", "app_memory"),
          mem("App Memory Free", "Memory (MB)", "free", "app_memory"),
        )}
        {row(
          mem("JavaScript Memory Allocated", "Memory Used (MB)", "allocated", "runtime_memory"),
          mem("JavaScript Memory Used", "Memory Used (MB)", "used", "runtime_memory"),
        )}
      </>
    );
  },

  "Server - Timings": ({ stats }) => {
    const labels: Record<string, string> = {
      level_tick: "Level Tick",
      script_tick: "Scripting Tick",
      script_job_tick: "Scripting Job System",
    };
    const ticks = pickMany(stats, {
      parent: "server_tick_timings",
      ids: Object.keys(labels),
    }).map((s) => ({ s, label: labels[s.id] ?? s.name }));
    return (
      <>
        {row(
          <StackedLineChart
            title="Server Tick"
            yLabel="Server Tick Time (ms)"
            tickRange={10 * T}
            target={50}
            series={resolveSeries(ticks, { tickRange: 10 * T, scalar: 1 / 1000 })}
          />,
        )}
        {row(
          <StackedLineChart
            title="Commands Run"
            yLabel="Number of Commands"
            tickRange={10 * T}
            series={resolveSeries(
              pickMany(stats, { parent: "commands" }).map((s) => ({ s })),
              { tickRange: 10 * T },
            )}
          />,
        )}
      </>
    );
  },

  "Server - Packets": ({ stats }) => {
    const stacked = (id: "received" | "sent", title: string) => (
      <StackedBarChart
        key={id}
        title={title}
        yLabel="Number Of Packets"
        tickRange={15 * T}
        series={resolveSeries(
          pickMany(stats, { parent: includesParent("networking_packets_details_"), ids: [id] }).map((s) => ({
            s,
            label: s.groupName,
          })),
          { tickRange: 15 * T, dropZero: true },
        )}
      />
    );
    return (
      <>
        {row(
          line(stats, "Packets Received", "Number Of Packets Received On The Server", "received", "packets", { range: 15 * T }),
          line(stats, "Packets Sent", "Number Of Packets Sent From The Server", "sent", "packets", { range: 15 * T }),
        )}
        {row(stacked("received", "Packets Received"), stacked("sent", "Packets Sent"))}
      </>
    );
  },

  "Server - Bandwidth": ({ stats }) =>
    row(
      line(stats, "Data Received", "Data (KB)", "received_bytes", "packets", { range: 15 * T, scalar: 1 / 1000 }),
      line(stats, "Data Sent", "Data (KB)", "sent_bytes", "packets", { range: 15 * T, scalar: 1 / 1000 }),
    ),

  "Server - Scripting Handle Counts": ({ stats, plugin }) => {
    const parent = includesParent(`handle_counts_${plugin}`);
    return (
      <>
        {row(line(stats, "Entity Handles", "Number of Entities", "entity", parent, { range: 30 * T }))}
        {row(
          line(stats, "Entity Changes", "Difference in Number of Entities", "entity", parent, {
            range: 30 * T,
            type: "mirrored",
            diff: true,
          }),
        )}
      </>
    );
  },

  "Server - Scripting Subscriber Counts": ({ stats, plugin }) =>
    row(
      <StackedBarChart
        title="Signal Subscribers"
        yLabel="Number of World and System Before and After Event Subscribers Broken Down By Signal"
        tickRange={15 * T}
        series={resolveSeries(
          pickMany(stats, { parent: includesParent(`fine_grained_subscribers_${plugin}`), needsNonZero: true }).map((s) => ({ s })),
          { tickRange: 15 * T },
        )}
      />,
    ),

  "Client - Timings": ({ stats, client }) => {
    const parent = includesParent(`${client}_client_frame_timings`);
    const labels: Record<string, string> = {
      avg_server_simtick_time: "Server Simtick Time",
      avg_client_simtick_time: "Client Simtick Time",
      avg_begin_frame_time: "Begin Frame Time",
      avg_input_time: "Input Time",
      avg_render_time: "Render Time",
      avg_end_frame_time: "End Frame Time",
    };
    const frames = pickMany(stats, { parent, ids: Object.keys(labels) }).map((s) => ({ s, label: labels[s.id] ?? s.name }));
    return (
      <>
        {row(line(stats, "FPS", "FPS", "avg_fps", parent, { range: 10 * T }))}
        {row(
          <StackedLineChart
            title="Frame Timings"
            yLabel="Frame Times (ms)"
            tickRange={10 * T}
            series={resolveSeries(frames, { tickRange: 10 * T, scalar: 1 / 1000 })}
          />,
        )}
      </>
    );
  },

  "Client - Memory": (ctx) => {
    const items = pickMany(ctx.stats, { parent: includesParent(`${ctx.client}_client_memory`) }).map((s) => ({ s }));
    const rows: Row[] = latestValues(items, MB).map((v) => ({ key: v.key, label: v.label, cells: [v.value] }));
    return row(
      <SortTable
        ctx={ctx}
        title="Memory Usage"
        keyLabel="Area"
        valueLabels={["Memory Usage (MB)"]}
        rows={rows}
        defaultCol={0}
      />,
      <StackedLineChart
        title="Memory Usage"
        yLabel="Memory Usage (MB)"
        tickRange={10 * T}
        series={resolveSeries(items, { tickRange: 10 * T, scalar: MB })}
      />,
    );
  },

  "Global Dynamic Properties": (ctx) => {
    const list = pickMany(ctx.stats, { parent: includesParent("dynamic_property_value"), ids: ["consolidated_data"] });
    const rows = consolidatedRows(list, false).map((r) => ({ ...r, cells: r.cells.slice(0, 1) }));
    return (
      <SortTable
        ctx={ctx}
        title="Dynamic Properties"
        keyLabel="Name"
        valueLabels={["Value"]}
        rows={rows}
        search
        defaultOrder="asc"
        defaultType="alpha"
      />
    );
  },

  "Editor Network Stats": (ctx) => {
    const rows = consolidatedRows(pickMany(ctx.stats, { parent: "editor_network_stats", ids: ["consolidated_data"] }), false);
    const cmd = (c: "clear" | "pause" | "resume") => () => ctx.runCommand(`/editorservertest payloadmetrics ${c}`);
    return (
      <SortTable
        ctx={ctx}
        title="Editor Network Packet Statistics"
        keyLabel="Packet Type"
        valueLabels={["Sent Count", "Received Count", "Sent Total Size", "Received Total Size", "Min Size", "Max Size"]}
        rows={rows}
        defaultCol={0}
        actions={[
          { label: "Reset", run: cmd("clear") },
          { label: "Pause", run: cmd("pause") },
          { label: "Resume", run: cmd("resume") },
        ]}
      />
    );
  },

  "Server - Entity Systems": (ctx) => <EntitySystems ctx={ctx} target="server" prefix="server_ecs" minVersion={5} />,
  "Client - Entity Systems": (ctx) => (
    <EntitySystems ctx={ctx} target="client" prefix={`${ctx.client}_client_ecs`} needsClient />
  ),
  "Client - CPU Profiler": (ctx) => <ClientCpuProfiler ctx={ctx} />,
};

// ---- a tab the game's schema describes ----

/** A script view of the shared script group: what its descriptor shows of the stream (see `resolve_script_diagnostics_update`). */
function scriptItems(stats: StatStore, d: TabDescriptor): Series[] {
  const stat = d.statistic_id;
  if (!stat) return [];
  const table = d.display_type === "table" || d.display_type === "multi_column_table";
  const allowed = (id: string) => !d.statistic_ids || d.statistic_ids.includes(id);
  const out: Series[] = [];
  for (const s of stats.all()) {
    if (s.groupFullId === `${SCRIPT_GROUP}_${stat}`) {
      if (table ? s.id === "consolidated_data" && s.rows.length > 0 : s.points.length > 0 && allowed(s.id)) out.push(s);
    } else if (s.groupFullId === SCRIPT_GROUP && s.points.length > 0) {
      if (d.display_type === "line_chart" ? s.id === stat : allowed(s.id)) out.push(s);
    }
  }
  return out;
}

/** Older flat packets of a script table: one `[name, values...]` row per stat. */
function flatScriptRows(stats: StatStore, d: TabDescriptor): Row[] {
  const rows: Row[] = [];
  for (const s of stats.all()) {
    if (s.groupFullId !== SCRIPT_GROUP || s.points.length === 0) continue;
    if (d.statistic_ids && !d.statistic_ids.includes(s.id)) continue;
    const vals = s.points.slice(-1).map((p) => p.v);
    rows.push({ key: s.fullId, label: s.name, cells: vals });
  }
  return rows;
}

export function DynamicTab({ d, ctx }: { d: TabDescriptor; ctx: TabCtx }) {
  const title = d.title ?? d.name;
  const yLabel = d.y_label ?? "";
  const range = d.tick_range ?? 20 * 10;
  const scalar = d.value_scalar;
  const script = d.stat_group_id === SCRIPT_GROUP && d.statistic_id !== undefined;
  const parent: Parent = d.data_source === "client" ? includesParent(`${ctx.client}_${d.stat_group_id}`) : d.stat_group_id;
  const stats = ctx.stats;
  switch (d.display_type) {
    case "line_chart": {
      const s = script ? scriptItems(stats, d)[0] : pickOne(stats, d.statistic_id ?? d.stat_group_id, parent);
      return (
        <LineChart
          title={title}
          yLabel={yLabel}
          tickRange={range}
          series={resolveSeries(s ? [{ s }] : [], { tickRange: range, scalar })}
        />
      );
    }
    case "stacked_line_chart":
    case "stacked_bar_chart": {
      const list = script ? scriptItems(stats, d) : pickMany(stats, { parent, ids: d.statistic_ids });
      const series = resolveSeries(list.map((s) => ({ s })), { tickRange: range, scalar });
      return d.display_type === "stacked_line_chart" ? (
        <StackedLineChart title={title} yLabel={yLabel} tickRange={range} target={d.target_value} series={series} />
      ) : (
        <StackedBarChart title={title} yLabel={yLabel} tickRange={range} series={series} />
      );
    }
    case "table": {
      if (script) {
        let rows = consolidatedRows(scriptItems(stats, d), false);
        if (rows.length === 0) rows = flatScriptRows(stats, d);
        return (
          <SortTable
            ctx={ctx}
            title={title}
            keyLabel={d.key_label ?? "Name"}
            valueLabels={d.value_labels?.slice(0, 1) ?? ["Value"]}
            rows={rows.map((r) => ({ ...r, cells: r.cells.slice(0, 1) }))}
            search={d.show_search_box}
          />
        );
      }
      const items = pickMany(stats, { parent, ids: d.statistic_ids }).map((s) => ({ s }));
      const rows: Row[] = latestValues(items, scalar ?? 1).map((v) => ({ key: v.key, label: v.label, cells: [v.value] }));
      return (
        <SortTable
          ctx={ctx}
          title={title}
          keyLabel={d.key_label ?? "Name"}
          valueLabels={[d.y_label ?? "Value"]}
          rows={rows}
          search={d.show_search_box}
          defaultCol={0}
        />
      );
    }
    case "multi_column_table": {
      const list = script ? scriptItems(stats, d) : pickMany(stats, { parent, ids: d.statistic_ids });
      let rows = consolidatedRows(list, !script);
      if (script && rows.length === 0) rows = flatScriptRows(stats, d);
      return (
        <SortTable
          ctx={ctx}
          title={title}
          keyLabel={d.key_label ?? "Name"}
          valueLabels={d.value_labels ?? ["Value"]}
          rows={rows}
          search={d.show_search_box}
        />
      );
    }
    case "dynamic_properties_table": {
      const list = pickMany(stats, { parent: includesParent(d.stat_group_id), ids: ["consolidated_data"] });
      const rows = consolidatedRows(list, false).map((r) => ({ ...r, cells: r.cells.slice(0, 1) }));
      return (
        <SortTable
          ctx={ctx}
          title={title}
          keyLabel="Name"
          valueLabels={["Value"]}
          rows={rows}
          search={d.show_search_box}
          defaultOrder="asc"
          defaultType="alpha"
        />
      );
    }
    default:
      return <p className="muted">Unsupported display type: {d.display_type}</p>;
  }
}
