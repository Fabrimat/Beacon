import { describe, expect, it } from "vitest";
import { buildScopes, indentDepth } from "../src/debug/flame";
import {
  BoundsTracker,
  StatStore,
  type StatUpdate,
  includesParent,
  aggregateHistory,
  matchesSearch,
  median,
  niceTicks,
  pickMany,
  pickNested,
  pickOne,
  prettifyName,
  resolveSeries,
  smoothBounds,
  sparklineBounds,
  stddev,
  whiskerMatches,
  yDomain,
  yTransform,
} from "../src/debug/model";
import { sortRows } from "../src/debug/tables";
import { teleportCommand } from "../src/debug/entity";
import { consolidatedRows } from "../src/debug/tabs";

const up = (o: Partial<StatUpdate> & { full_id: string; id: string; group: string; time: number }): StatUpdate => ({
  should_aggregate: false,
  values: [],
  children_string_values: [],
  name: o.id,
  group_name: o.group,
  group_full_id: o.group,
  ...o,
});

describe("StatStore", () => {
  it("spreads the values of one update over the ticks before it", () => {
    const s = new StatStore();
    s.ingest([up({ full_id: "p_x", id: "x", group: "p", time: 10, values: [1, 2, 3] })]);
    expect(s.series.get("p_x")!.points).toEqual([
      { t: 8, v: 1 },
      { t: 9, v: 2 },
      { t: 10, v: 3 },
    ]);
  });

  it("keeps text values and the latest rows apart from the points", () => {
    const s = new StatStore();
    s.ingest([
      up({ full_id: "g_dim", id: "dim", group: "g", time: 1, values: ["overworld"] }),
      up({ full_id: "g_c", id: "consolidated_data", group: "g", time: 1, children_string_values: [["a", "1"]] }),
      up({ full_id: "g_c", id: "consolidated_data", group: "g", time: 2, children_string_values: [["a", "2"]] }),
    ]);
    expect(s.series.get("g_dim")!.text).toEqual(["overworld"]);
    expect(s.series.get("g_dim")!.points).toEqual([]);
    expect(s.series.get("g_c")!.rows).toEqual([["a", "2"]]);
  });

  it("bounds what it keeps", () => {
    const s = new StatStore();
    for (let t = 0; t < 5000; t++) s.ingest([up({ full_id: "a_b", id: "b", group: "a", time: t, values: [t] })]);
    const pts = s.series.get("a_b")!.points;
    expect(pts.length).toBeLessThanOrEqual(2600);
    expect(pts[pts.length - 1].t).toBe(4999);
    expect(pts[0].t).toBeGreaterThanOrEqual(4999 - 2400);
  });

  it("refuses new series past its limit and counts what it refused", () => {
    const s = new StatStore({ maxSeries: 3 });
    for (let i = 0; i < 10; i++) s.ingest([up({ full_id: `g_${i}`, id: `${i}`, group: "g", time: 1, values: [i] })]);
    expect(s.series.size).toBe(3);
    expect(s.dropped).toBe(7);
    // known series still update
    s.ingest([up({ full_id: "g_0", id: "0", group: "g", time: 2, values: [9] })]);
    expect(s.series.get("g_0")!.points.length).toBe(2);
    s.clear();
    expect([s.series.size, s.dropped]).toEqual([0, 0]);
  });

  it("keeps the total inside its budget by dropping the oldest data of the largest series", () => {
    const s = new StatStore({ maxPoints: 100 });
    for (let t = 0; t < 200; t++) {
      s.ingest([
        up({ full_id: "big_a", id: "a", group: "big", time: t, values: [t, t] }),
        up({ full_id: "small_b", id: "b", group: "small", time: t, values: [t] }),
      ]);
    }
    const total = [...s.all()].reduce((n, x) => n + x.points.length, 0);
    expect(total).toBeLessThanOrEqual(100);
    expect(s.evictions).toBeGreaterThan(0);
    // the newest data is what stays
    expect(s.series.get("big_a")!.points.at(-1)!.t).toBe(199);
    // rows count too, and a huge table is cut
    const r = new StatStore({ maxPoints: 50 });
    r.ingest([up({ full_id: "t_c", id: "consolidated_data", group: "t", time: 1, children_string_values: Array.from({ length: 20_000 }, (_, i) => [`r${i}`, "1"]) })]);
    expect(r.series.get("t_c")!.rows.length).toBeLessThanOrEqual(50);
    const big = new StatStore();
    big.ingest([up({ full_id: "t_c", id: "consolidated_data", group: "t", time: 1, children_string_values: Array.from({ length: 20_000 }, (_, i) => [`r${i}`, "1"]) })]);
    expect(big.series.get("t_c")!.rows.length).toBe(10_000);
  });

  it("samples timing stats for sparklines every 12 ticks", () => {
    const s = new StatStore();
    for (let t = 0; t < 60; t++) s.ingest([up({ full_id: "e_t", id: "time_in_ns", group: "e", time: t, values: [t] })]);
    expect(s.series.get("e_t")!.spark).toEqual([0, 12, 24, 36, 48]);
  });
});

describe("selectors and resolvers", () => {
  const store = () => {
    const s = new StatStore();
    s.ingest([
      up({ full_id: "packets", id: "packets", group: "", time: 5, values: [1] }),
      up({ full_id: "packets_received", id: "received", group: "packets", time: 5, values: [10, 12] }),
      up({ full_id: "packets_sent", id: "sent", group: "packets", time: 5, values: [3] }),
      up({ full_id: "client1_client_memory_a", id: "a", group: "client1_client_memory", group_full_id: "client1_client_memory", time: 5, values: [2e6] }),
      up({ full_id: "fine_p_sig", id: "sig", group: "fine_p", group_full_id: "fine_grained_subscribers_p", time: 5, values: [0] }),
      up({ full_id: "fine_p_sig2", id: "sig2", group: "fine_p", group_full_id: "fine_grained_subscribers_p", time: 5, values: [4] }),
    ]);
    return s;
  };

  it("picks one stat by id under a parent, or a root stat named like the parent", () => {
    expect(pickOne(store(), "received", "packets")?.fullId).toBe("packets_received");
    expect(pickOne(store(), "packets", "packets")?.fullId).toBe("packets");
    expect(pickOne(store(), "nope", "packets")).toBeUndefined();
  });

  it("matches parents by plain substring, never as a pattern", () => {
    const s = store();
    expect(pickMany(s, { parent: includesParent("client1_client_memory") }).map((x) => x.id)).toEqual(["a"]);
    // regex metacharacters in a client name are text
    expect(pickMany(s, { parent: includesParent("(.*)_client_memory") })).toEqual([]);
    expect(whiskerMatches("c1_whisker_low", "c1")).toBe(true);
    expect(whiskerMatches("c1_x", "c1")).toBe(false);
    expect(whiskerMatches("whisker_c1", "c1")).toBe(false);
    expect(whiskerMatches("a.b_whisker", "a.b")).toBe(true);
    expect(whiskerMatches("axb_whisker", "a.b")).toBe(false);
  });

  it("hides a stat that was only ever a single 0 until it is non-zero", () => {
    const s = store();
    const ids = () => pickMany(s, { parent: "fine_p", needsNonZero: true }).map((x) => x.id);
    expect(ids()).toEqual(["sig2"]);
    s.ingest([up({ full_id: "fine_p_sig", id: "sig", group: "fine_p", time: 6, values: [1] })]);
    expect(ids()).toEqual(["sig", "sig2"]);
  });

  it("windows each series behind its own newest point", () => {
    const s = new StatStore();
    s.ingest([
      up({ full_id: "a_old", id: "old", group: "a", time: 50, values: [1, 1, 1, 1, 1, 1] }),
      up({ full_id: "a_new", id: "new", group: "a", time: 100, values: [2, 2, 2, 2, 2, 2] }),
    ]);
    const r = resolveSeries([{ s: s.series.get("a_old")! }, { s: s.series.get("a_new")! }], { tickRange: 2 });
    // the older series is not emptied by the newer one's clock
    expect(r.map((c) => c.points.map((p) => p.t))).toEqual([[48, 49, 50], [98, 99, 100]]);
  });

  it("windows, scales and differences", () => {
    const s = new StatStore();
    s.ingest([up({ full_id: "a_b", id: "b", group: "a", time: 100, values: [1, 2, 4, 8] })]);
    const item = [{ s: s.series.get("a_b")! }];
    expect(resolveSeries(item, { tickRange: 1, scalar: 10 })[0].points.map((p) => p.v)).toEqual([40, 80]);
    expect(resolveSeries(item, { tickRange: 10, type: "difference" })[0].points.map((p) => p.v)).toEqual([0, 1, 2, 4]);
    expect(resolveSeries(item, { tickRange: 10, dropZero: true }).length).toBe(1);
    expect(resolveSeries([], { tickRange: 10 })).toEqual([]);
  });

  it("nests one level: the children of the children of a parent", () => {
    const s = new StatStore();
    s.ingest([
      up({ full_id: "chunks_overworld", id: "overworld", group: "chunks", time: 1 }),
      up({
        full_id: "chunks_overworld_ticking",
        id: "ticking",
        group: "overworld",
        group_name: "overworld",
        group_full_id: "chunks_overworld",
        time: 1,
        values: [4],
      }),
    ]);
    const n = pickNested(s, "chunks");
    expect(n.map((x) => x.label)).toEqual(["overworld - ticking"]);
  });
});

describe("sparklines", () => {
  it("moves the drawn bounds quickly outward and slowly inward", () => {
    const grown = smoothBounds({ min: 0, max: 10 }, { min: 0, max: 20 });
    expect(grown.max).toBeCloseTo(10 + 10 * 0.35);
    const shrunk = smoothBounds({ min: 0, max: 10 }, { min: 0, max: 0 + 5 });
    expect(shrunk.max).toBeCloseTo(10 - 5 * 0.12);
    const lower = smoothBounds({ min: 5, max: 10 }, { min: 1, max: 10 });
    expect(lower.min).toBeCloseTo(5 - 4 * 0.35);
    const raised = smoothBounds({ min: 5, max: 10 }, { min: 8, max: 10 });
    expect(raised.min).toBeCloseTo(5 + 3 * 0.12);
    // a flat series keeps a range
    expect(sparklineBounds([4, 4]).max).toBeGreaterThan(4);
  });

  it("keeps bounds per key, the first time exactly the data's", () => {
    const t = new BoundsTracker();
    expect(t.get("a", [1, 3])).toEqual({ min: 1, max: 3 });
    const next = t.get("a", [1, 30]);
    expect(next.max).toBeCloseTo(3 + 27 * 0.35);
    expect(t.get("b", [0, 1])).toEqual({ min: 0, max: 1 });
  });

  it("sums a group's histories, extending short ones backwards with their oldest value", () => {
    expect(aggregateHistory([[1, 2, 3], [10, 20]], 10)).toEqual([11, 12, 23]);
    // the newest samples win when the range is shorter than the history
    expect(aggregateHistory([[1, 2, 3, 4]], 2)).toEqual([3, 4]);
    expect(aggregateHistory([[], []], 5)).toEqual([]);
  });

  it("has median and standard deviation", () => {
    expect(median([3, 1, 2])).toBe(2);
    expect(median([1, 2, 3, 4])).toBe(2.5);
    expect(stddev([2, 4, 4, 4, 5, 5, 7, 9])).toBe(2);
    expect(median([])).toBe(0);
  });
});

describe("y axis", () => {
  it("chooses the range by type", () => {
    const v = [2, 10, -4];
    expect(yDomain(v, "absolute")).toEqual([-4, 10 * 1.1]);
    const m = yDomain(v, "mirrored");
    expect(m[0]).toBeCloseTo(-11);
    expect(m[1]).toBeCloseTo(11);
    const c = yDomain([10, 20], "centered");
    expect(c[0]).toBeCloseTo(9.5);
    expect(c[1]).toBeCloseTo(20.5);
    expect(yDomain([], "absolute")).toEqual([0, 1]);
    expect(yDomain([5, 5], "centered")).toEqual([4, 6]);
  });

  it("draws the power scale as upstream's d3 power scale does: exponent 1, the same as linear", () => {
    for (const v of [-3, 0, 2, 50]) expect(yTransform("pow")(v)).toBe(yTransform("linear")(v));
  });

  it("has five monotonic scales", () => {
    for (const st of ["linear", "sqrt", "pow", "log", "symlog"] as const) {
      const f = yTransform(st);
      expect(f(1)).toBeLessThanOrEqual(f(2));
      expect(f(2)).toBeLessThanOrEqual(f(100));
    }
    expect(yTransform("sqrt")(16)).toBe(4);
    expect(yTransform("log")(0)).toBe(0);
    expect(yTransform("symlog")(-9)).toBeCloseTo(-1);
  });

  it("makes round ticks", () => {
    expect(niceTicks(0, 100, 5)).toEqual([0, 20, 40, 60, 80, 100]);
    expect(niceTicks(0, 0)).toEqual([0]);
  });
});

describe("tables", () => {
  const rows = [
    { key: "a", label: "Alpha", cells: [3, "x"] },
    { key: "b", label: "Beta", cells: [10, "a"] },
    { key: "c", label: "Gamma", cells: ["n/a", "m"] },
  ];

  it("sorts by key, by number and by text", () => {
    expect(sortRows(rows, -1, "desc", "alpha").map((r) => r.key)).toEqual(["c", "b", "a"]);
    // a cell that is not a number counts as the largest, as upstream's table does
    expect(sortRows(rows, 0, "desc", "num").map((r) => r.key)).toEqual(["c", "b", "a"]);
    expect(sortRows(rows, 0, "asc", "num").map((r) => r.key)).toEqual(["a", "b", "c"]);
    expect(sortRows(rows, 1, "asc", "alpha").map((r) => r.key)).toEqual(["b", "c", "a"]);
  });

  it("searches case-insensitively over every cell, the query trimmed", () => {
    expect(matchesSearch("  ALP ", ["Alpha", "1"])).toBe(true);
    expect(matchesSearch("zzz", ["Alpha", "1"])).toBe(false);
    expect(matchesSearch("1", ["Alpha", "10"])).toBe(true);
  });

  it("reads consolidated rows with or without prettified names", () => {
    const s = new StatStore();
    s.ingest([
      up({
        full_id: "e_c",
        id: "consolidated_data",
        group: "e",
        time: 1,
        children_string_values: [["Ns::LoginPacket", "3", "x"], ["short"]],
      }),
    ]);
    const list = [...s.all()];
    expect(consolidatedRows(list, true)).toEqual([{ key: "Login Packet", label: "Login Packet", cells: [3, "x"] }]);
    expect(consolidatedRows(list, false)[0].label).toBe("LoginPacket");
    expect(prettifyName("loginPacket")).toBe("Login Packet");
  });
});

describe("entity and profiler helpers", () => {
  it("builds the teleport command, or none without a client, dimension or position", () => {
    expect(teleportCommand("Steve", "overworld", [1, 2.5, -3])).toBe('/execute in overworld run tp "Steve" 1 2.5 -3');
    expect(teleportCommand("", "overworld", [1, 2, 3])).toBeNull();
    expect(teleportCommand("a", " ", [1, 2, 3])).toBeNull();
    expect(teleportCommand("a", "nether", [1, NaN, 3])).toBeNull();
    // a quote in a client name cannot end the argument
    expect(teleportCommand('a"b', "overworld", [0, 0, 0])).toContain('"a\\"b"');
  });

  it("reads indent depth as a number or as spaces", () => {
    expect(indentDepth("2")).toBe(2);
    expect(indentDepth("    ")).toBe(4);
    expect(indentDepth("\t")).toBe(4);
    expect(indentDepth("")).toBe(0);
  });

  it("builds scopes from the indent rows and their lane values", () => {
    const s = new StatStore();
    const g = (id: string) => ({ group: id, group_full_id: "c1_whisker_" + id, full_id: `c1_whisker_${id}_x` });
    s.ingest([
      // the indent's length is the depth
      up({ ...g("indents"), id: "x", time: 1, children_string_values: [["frame", ""], ["render", " "], ["child", "  "]] }),
      up({ ...g("low"), id: "x", time: 1, children_string_values: [["frame", "1"], ["  render", "2"]] }),
      up({ ...g("mid"), id: "x", time: 1, children_string_values: [["frame", "3"], ["  render", "4"]] }),
      up({ ...g("high"), id: "x", time: 1, children_string_values: [["frame", "5"], ["  render", "6"]] }),
    ]);
    const { scopes, newest } = buildScopes([...s.all()]);
    expect(newest).toBe(1);
    expect(scopes.map((c) => [c.label, c.depth, c.displayPath])).toEqual([
      ["frame", 0, "frame"],
      ["render", 1, "frame > render"],
      ["child", 2, "frame > render > child"],
    ]);
    expect(scopes[1].samples).toEqual([{ t: 1, low: 2, mid: 4, high: 6 }]);
  });
});
