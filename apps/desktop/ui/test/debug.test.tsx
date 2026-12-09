import { act, cleanup, configure, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
const handlers = new Map<string, (e: { payload: unknown }) => void>();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => invoke(...a) }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string, h: (e: { payload: unknown }) => void) => {
    handlers.set(name, h);
    return () => handlers.delete(name);
  },
}));

import type { DebugStatus, MergedTab, ProjectSummary } from "../src/api";
import { requests } from "../src/debug/ctx";
import { debugStore } from "../src/debug/store";
import { Debug } from "../src/screens/Debug";

// this screen does a lot per click: give slow CI runners (macOS) room before an async check fails
configure({ asyncUtilTimeout: 5000 });

const project: ProjectSummary = { root: "/p", name: "p", trust: "trusted", targets: ["dev"], playTarget: "dev" };
const other: ProjectSummary = { ...project, root: "/q", name: "q" };

const status = (o: Partial<DebugStatus> = {}): DebugStatus => ({
  seq: 0,
  state: "none",
  active: false,
  version: 0,
  capabilities: { supportsCommands: false, supportsProfiler: false, supportsBreakpointsAsRequest: false, supportsDebuggerRequests: false },
  target: null,
  listenAddr: null,
  port: null,
  ...o,
});
const connected = (o: Partial<DebugStatus> = {}) =>
  status({
    state: "connected",
    active: true,
    version: 11,
    target: "uuid-1",
    capabilities: { supportsCommands: true, supportsProfiler: true, supportsBreakpointsAsRequest: true, supportsDebuggerRequests: true },
    ...o,
  });

const emit = (name: string, payload: unknown) => act(() => handlers.get(name)!({ payload }));

let answers: Record<string, unknown> = {};
const calls = (cmd: string) => invoke.mock.calls.filter((c) => c[0] === cmd).map((c) => c[1]);

beforeEach(() => {
  answers = {};
  invoke.mockImplementation(async (cmd: string, args: unknown) => {
    if (cmd in answers) {
      const a = answers[cmd];
      return typeof a === "function" ? (a as (x: unknown) => unknown)(args) : a;
    }
    switch (cmd) {
      case "debug_status":
        return status();
      case "debug_tabs":
        return [];
      case "debug_captures":
        return { dir: "/p/.beacon/profiles", files: [] };
      default:
        return undefined;
    }
  });
});

afterEach(() => {
  cleanup();
  invoke.mockReset();
  handlers.clear();
  debugStore.reset();
  requests.reset();
  localStorage.clear();
});

const mount = async (p: ProjectSummary | null = project) => {
  const r = render(<Debug project={p} />);
  await waitFor(() => expect(handlers.has("beacon://debug-status")).toBe(true));
  return r;
};

describe("session status", () => {
  it("shows the three states, protocol and capabilities", async () => {
    await mount();
    expect(await screen.findByText("Disconnected (no active session)")).toBeTruthy();
    emit("beacon://debug-status", status({ state: "listening", active: true, listenAddr: "127.0.0.1:19144", port: 19144 }));
    expect(await screen.findByText("Disconnected (session active)")).toBeTruthy();
    expect(screen.getByText(/Listening on 127\.0\.0\.1:19144/)).toBeTruthy();
    emit("beacon://debug-status", connected());
    expect(await screen.findByText("Connected")).toBeTruthy();
    expect(screen.getByText(/Protocol 11, target uuid-1 \(commands, profiler, debugger requests\)/)).toBeTruthy();
  });

  it("asks the app for the state it already holds", async () => {
    answers.debug_status = connected();
    await mount();
    expect(await screen.findByText("Connected")).toBeTruthy();
  });

  it("attaches with the project's settings and the typed fields, then shows what the app returns", async () => {
    answers.debug_attach = connected({ version: 8 });
    await mount();
    await userEvent.clear(screen.getByLabelText("Port"));
    await userEvent.type(screen.getByLabelText("Port"), "19145");
    await userEvent.type(screen.getByLabelText("Passcode"), "s3cret");
    await userEvent.type(screen.getByLabelText("Project output"), "main");
    await userEvent.click(screen.getByRole("button", { name: "Attach" }));
    await screen.findByText(/Protocol 8/);
    expect(calls("debug_attach")[0]).toEqual({
      request: { root: "/p", mode: "connect", reloadOnChange: false, host: "localhost", port: 19145, passcode: "s3cret", beaconOutput: "main" },
    });
    // an active session cannot be attached again; Disconnect ends it
    expect((screen.getByRole("button", { name: "Attach" }) as HTMLButtonElement).disabled).toBe(true);
    answers.debug_disconnect = status();
    await userEvent.click(screen.getByRole("button", { name: "Disconnect" }));
    expect(await screen.findByText("Disconnected (no active session)")).toBeTruthy();
  });

  it("listens when asked to, without the open project when unchecked, with reload options", async () => {
    answers.debug_attach = status({ state: "listening", active: true, listenAddr: "127.0.0.1:19144" });
    await mount();
    await userEvent.selectOptions(screen.getByLabelText("Mode"), "listen");
    expect(screen.getByLabelText("Listen address")).toBeTruthy();
    await userEvent.click(screen.getByLabelText(/Use the open project/));
    await userEvent.click(screen.getByText("Reload on source change"));
    await userEvent.click(screen.getByLabelText(/Reload the game when a script changes/));
    await userEvent.clear(screen.getByLabelText("Delay (ms)"));
    await userEvent.type(screen.getByLabelText("Delay (ms)"), "250");
    await userEvent.click(screen.getByRole("button", { name: "Listen" }));
    await screen.findByText("Disconnected (session active)");
    expect(calls("debug_attach")[0]).toEqual({
      request: { root: null, mode: "listen", reloadOnChange: true, listenAddress: "127.0.0.1", port: 19144, reloadDelayMs: 250 },
    });
  });

  it("shows an attach failure as text", async () => {
    answers.debug_attach = () => Promise.reject({ code: "BCN0080", message: "Failed to attach <b>x</b>" });
    const { container } = await mount();
    await userEvent.click(screen.getByRole("button", { name: "Attach" }));
    expect(await screen.findByText("BCN0080: Failed to attach <b>x</b>")).toBeTruthy();
    expect(container.querySelector("b")).toBeNull();
  });

  it("reload is enabled only when connected with commands", async () => {
    await mount();
    const reload = () => screen.getByRole("button", { name: "Reload" }) as HTMLButtonElement;
    expect(reload().disabled).toBe(true);
    emit("beacon://debug-status", connected());
    await waitFor(() => expect(reload().disabled).toBe(false));
    await userEvent.click(reload());
    await waitFor(() => expect(calls("debug_reload")).toHaveLength(1));
  });
});

describe("prompts", () => {
  it("answers the passcode prompt", async () => {
    await mount();
    emit("beacon://debug-prompt", { id: 7, kind: "passcode", plugins: [] });
    const dlg = await screen.findByRole("dialog", { name: "Enter the game's passcode" });
    await userEvent.type(within(dlg).getByLabelText("Passcode"), "abc");
    await userEvent.click(within(dlg).getByRole("button", { name: "Submit" }));
    await waitFor(() => expect(calls("debug_prompt_answer")).toEqual([{ id: 7, answer: "abc" }]));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("offers the game's add-ons as text and can be cancelled", async () => {
    const { container } = await mount();
    emit("beacon://debug-prompt", {
      id: 3,
      kind: "target",
      plugins: [
        { name: "<img src=x onerror=alert(1)>", moduleUuid: "aaaa" },
        { name: "Two", moduleUuid: "bbbb" },
      ],
    });
    const dlg = await screen.findByRole("dialog", { name: "Choose the add-on to debug" });
    expect(within(dlg).getByText("<img src=x onerror=alert(1)> (aaaa)")).toBeTruthy();
    expect(container.querySelector("img")).toBeNull();
    await userEvent.selectOptions(within(dlg).getByLabelText("Add-on"), "bbbb");
    await userEvent.click(within(dlg).getByRole("button", { name: "Debug this add-on" }));
    await waitFor(() => expect(calls("debug_prompt_answer")).toEqual([{ id: 3, answer: "bbbb" }]));

    emit("beacon://debug-prompt", { id: 4, kind: "passcode", plugins: [] });
    await userEvent.click(await screen.findByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(calls("debug_prompt_answer")[1]).toEqual({ id: 4, answer: null }));
  });

  it("keeps the dialog open and says why when the answer is refused, and closes on the app's word", async () => {
    answers.debug_prompt_answer = () => Promise.reject({ code: "BCN0002", message: "that add-on is not one the game listed" });
    await mount();
    emit("beacon://debug-prompt", { id: 9, kind: "target", plugins: [{ name: "One", moduleUuid: "aaaa" }] });
    await userEvent.click(await screen.findByRole("button", { name: "Debug this add-on" }));
    expect(await screen.findByText(/not one the game listed/)).toBeTruthy();
    expect(screen.getByRole("dialog")).toBeTruthy();
    // the app closes it (a timeout)
    emit("beacon://debug-prompt", { id: 9, kind: "closed", plugins: [] });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });
});

describe("commands and shortcuts", () => {
  it("runs a typed command only when connected, and rejects an empty one", async () => {
    await mount();
    const run = () => screen.getByRole("button", { name: "Run command" }) as HTMLButtonElement;
    expect(run().disabled).toBe(true);
    emit("beacon://debug-status", connected());
    await waitFor(() => expect(run().disabled).toBe(false));
    await userEvent.type(screen.getByLabelText("Command"), "/say hi");
    await userEvent.click(run());
    await waitFor(() => expect(calls("debug_command")).toEqual([{ command: "/say hi" }]));
    await userEvent.clear(screen.getByLabelText("Command"));
    await userEvent.click(run());
    expect(await screen.findByText("Command cannot be empty.")).toBeTruthy();
    await waitFor(() => expect(calls("debug_command")).toHaveLength(1));
  });

  it("keeps shortcuts per project, across mounts", async () => {
    const first = await mount();
    await userEvent.click(screen.getByRole("button", { name: "Add Command Shortcut" }));
    await userEvent.type(screen.getByLabelText("Shortcut 1"), "time set day");
    expect(JSON.parse(localStorage.getItem("beacon.debug.shortcuts:/p")!)).toMatchObject([{ command: "time set day" }]);
    first.unmount();
    // another project has its own list; this one is back after a restart
    const second = await mount(other);
    expect(screen.queryByLabelText("Shortcut 1")).toBeNull();
    second.unmount();
    await mount(project);
    expect((screen.getByLabelText("Shortcut 1") as HTMLInputElement).value).toBe("time set day");
  });

  it("runs a shortcut, refuses an empty one with upstream's wording, and deletes", async () => {
    await mount();
    emit("beacon://debug-status", connected());
    await userEvent.click(screen.getByRole("button", { name: "Add Command Shortcut" }));
    await waitFor(() => expect((screen.getByRole("button", { name: "Run shortcut 1" }) as HTMLButtonElement).disabled).toBe(false));
    await userEvent.click(screen.getByRole("button", { name: "Run shortcut 1" }));
    expect(await screen.findByText("Minecraft Command Shortcut cannot be empty.")).toBeTruthy();
    expect(calls("debug_command")).toHaveLength(0);
    await userEvent.type(screen.getByLabelText("Shortcut 1"), "weather clear");
    await userEvent.click(screen.getByRole("button", { name: "Run shortcut 1" }));
    await waitFor(() => expect(calls("debug_command")).toEqual([{ command: "weather clear" }]));
    await userEvent.click(screen.getByRole("button", { name: "Delete shortcut 1" }));
    expect(screen.queryByLabelText("Shortcut 1")).toBeNull();
    expect(JSON.parse(localStorage.getItem("beacon.debug.shortcuts:/p")!)).toEqual([]);
  });

  it("disables shortcuts when the game has no commands", async () => {
    await mount();
    emit("beacon://debug-status", connected({ version: 3, capabilities: { supportsCommands: false, supportsProfiler: false, supportsBreakpointsAsRequest: false, supportsDebuggerRequests: false } }));
    await userEvent.click(screen.getByRole("button", { name: "Add Command Shortcut" }));
    expect((screen.getByRole("button", { name: "Run shortcut 1" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("renders game output as text, never as HTML, in a bounded log", async () => {
    const { container } = await mount();
    emit("beacon://debug-output", { kind: "output", level: "error", text: "<img src=x onerror=alert(1)>\n" });
    expect(await screen.findByText("<img src=x onerror=alert(1)>")).toBeTruthy();
    expect(container.querySelector("img")).toBeNull();
    act(() => {
      for (let i = 0; i < 700; i++) handlers.get("beacon://debug-output")!({ payload: { kind: "output", level: "log", text: `line ${i}\n` } });
    });
    const log = screen.getByLabelText("Debug output");
    await waitFor(() => expect(log.querySelectorAll("div").length).toBe(500));
    expect(within(log).getByText("line 699")).toBeTruthy();
    expect(within(log).queryByText("line 100")).toBeNull();
  });
});

describe("script profiler", () => {
  it("starts, stops, lists the new capture and selects it", async () => {
    answers.debug_status = connected();
    answers.debug_profiler_stop = "/p/.beacon/profiles";
    const cap = (name: string) => ({ name, path: `/p/.beacon/profiles/${name}` });
    let files: { name: string; path: string }[] = [];
    answers.debug_captures = () => ({ dir: "/p/.beacon/profiles", files });
    await mount();
    const toggle = async () => screen.findByRole("button", { name: /(Start|Stop) Profiler/ });
    await userEvent.click(await toggle());
    await waitFor(() => expect(calls("debug_profiler_start")).toHaveLength(1));
    expect(await screen.findByRole("button", { name: "Stop Profiler" })).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Stop Profiler" }));
    await waitFor(() => expect(calls("debug_profiler_stop")).toEqual([{ root: "/p", dir: null }]));
    // the button is back at once, whether or not a capture arrives
    expect(screen.getByRole("button", { name: "Start Profiler" })).toBeTruthy();
    files = [cap("Capture_2.cpuprofile"), cap("Capture_1.cpuprofile")];
    emit("beacon://debug-profiler", { jsPath: "/p/.beacon/profiles/Capture_2.cpuprofile", tsPath: null });
    const list = await screen.findByLabelText("Captures");
    expect(within(list).getAllByRole("listitem")).toHaveLength(2);
    // the new one is selected, and its path can be shown and copied
    expect(await screen.findByText("/p/.beacon/profiles/Capture_2.cpuprofile")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Start Profiler" })).toBeTruthy();
    await userEvent.click(within(list).getByRole("button", { name: "Capture_1.cpuprofile" }));
    expect(screen.getByText("/p/.beacon/profiles/Capture_1.cpuprofile")).toBeTruthy();
    // delete
    files = [cap("Capture_2.cpuprofile")];
    await userEvent.click(within(list).getByRole("button", { name: "Delete Capture_1.cpuprofile" }));
    await waitFor(() =>
      expect(calls("debug_capture_delete")).toEqual([{ root: "/p", dir: null, name: "Capture_1.cpuprofile" }]),
    );
    await waitFor(() => expect(within(list).getAllByRole("listitem")).toHaveLength(1));
  });

  it("needs the capability and a project, sends an edited folder, and remembers it per project", async () => {
    const first = await mount(project);
    const btn = () => screen.getByRole("button", { name: "Start Profiler" }) as HTMLButtonElement;
    expect(btn().disabled).toBe(true);
    emit("beacon://debug-status", connected({ capabilities: { supportsCommands: true, supportsProfiler: false, supportsBreakpointsAsRequest: true, supportsDebuggerRequests: true } }));
    await waitFor(() => expect(screen.getByText("Connected")).toBeTruthy());
    expect(btn().disabled).toBe(true);
    emit("beacon://debug-status", connected({ seq: 5 }));
    await waitFor(() => expect(btn().disabled).toBe(false));
    await userEvent.type(screen.getByLabelText("Captures folder"), "caps/one");
    await waitFor(() => expect(calls("debug_captures").pop()).toEqual({ root: "/p", dir: "caps/one" }));
    await userEvent.click(btn());
    await userEvent.click(await screen.findByRole("button", { name: "Stop Profiler" }));
    await waitFor(() => expect(calls("debug_profiler_stop")).toEqual([{ root: "/p", dir: "caps/one" }]));
    // the folder is kept for this project, not for another
    first.unmount();
    const second = await mount(project);
    expect((screen.getByLabelText("Captures folder") as HTMLInputElement).value).toBe("caps/one");
    second.unmount();
    await mount(other);
    expect((screen.getByLabelText("Captures folder") as HTMLInputElement).value).toBe("");
  });

  it("has no profiler without a project", async () => {
    await mount(null);
    emit("beacon://debug-status", connected({ seq: 2 }));
    await waitFor(() => expect(screen.getByText("Connected")).toBeTruthy());
    expect((screen.getByRole("button", { name: "Start Profiler" }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByLabelText("Captures folder") as HTMLInputElement).disabled).toBe(true);
  });
});

describe("status ordering and errors", () => {
  it("keeps 'connected' when the event reaches the screen before the attach answer does", async () => {
    let answer: (s: DebugStatus) => void = () => {};
    answers.debug_attach = () => new Promise((r) => (answer = r));
    await mount();
    await userEvent.click(screen.getByRole("button", { name: "Attach" }));
    // the handshake finished: the event (number 7) arrives first ...
    emit("beacon://debug-status", connected({ seq: 7 }));
    await screen.findByText("Connected");
    // ... then the answer the attach read earlier (number 5, state not connected yet)
    await act(async () => answer(status({ seq: 5, state: "listening", active: true })));
    expect(screen.getByText("Connected")).toBeTruthy();
    expect(screen.queryByText("Disconnected (session active)")).toBeNull();
    // a newer status still wins
    emit("beacon://debug-status", status({ seq: 8 }));
    expect(await screen.findByText("Disconnected (no active session)")).toBeTruthy();
    // and an older one does not bring a session back
    emit("beacon://debug-status", connected({ seq: 6 }));
    expect(screen.getByText("Disconnected (no active session)")).toBeTruthy();
  });

  it("shows a failed disconnect and the note about the game resuming", async () => {
    answers.debug_status = connected({ seq: 1 });
    answers.debug_disconnect = () => Promise.reject({ code: "BCN0080", message: "cannot close" });
    await mount();
    expect(screen.getByText(/The game resumes when the debugger attaches/)).toBeTruthy();
    await userEvent.click(await screen.findByRole("button", { name: "Disconnect" }));
    expect(await screen.findByText("BCN0080: cannot close")).toBeTruthy();
  });
});

// ---- diagnostics ----

const dyn: MergedTab = {
  kind: "dynamic",
  name: "Mine",
  collector_names: ["grp", "tbl"],
  descriptors: [
    { name: "Mine", stat_group_id: "grp", data_source: "server", display_type: "line_chart", title: "My line", y_label: "things", tick_range: 100 },
    { name: "Mine", stat_group_id: "tbl", data_source: "server", display_type: "multi_column_table", title: "My table", key_label: "Item", value_labels: ["Count", "Size"], show_search_box: true },
    { name: "Mine", stat_group_id: "nothing", data_source: "server", display_type: "table", title: "Hidden", is_empty_tab: true },
  ],
};
const prefab = (name: string, collector_names: string[] = []): MergedTab => ({ kind: "prefab", name, collector_names });

const stat = (o: Record<string, unknown>): Record<string, unknown> => ({
  should_aggregate: false,
  values: [],
  children_string_values: [],
  name: o.id,
  group_name: o.group,
  group_full_id: o.group,
  ...o,
});

const openDiagnostics = async (tabs: MergedTab[]) => {
  answers.debug_status = connected();
  await mount();
  await screen.findByText("Connected");
  emit("beacon://debug-schema", { view: "live", tabs });
  await userEvent.click(screen.getByRole("button", { name: "Show Live Diagnostics" }));
};

describe("diagnostics view", () => {
  it("lists the merged tabs, each off until switched on, and tells the game", async () => {
    await openDiagnostics([prefab("World", ["entities", "chunks"]), dyn]);
    const tabs = await screen.findByRole("tablist", { name: "Diagnostics tabs" });
    expect(within(tabs).getAllByRole("tab").map((t) => t.textContent)).toEqual(["World", "Mine"]);
    expect(screen.getByText("Enable this tab to start receiving its diagnostics data.")).toBeTruthy();
    // the tabs are synced to the game with everything off
    await waitFor(() => expect(calls("debug_tabs_sync")).toEqual([{ states: { World: false, Mine: false } }]));
    await userEvent.click(screen.getByRole("button", { name: "Enable World" }));
    await waitFor(() => expect(calls("debug_tab_active")).toEqual([{ tab: "World", active: true }]));
    await waitFor(() => expect(screen.queryByText("Enable this tab to start receiving its diagnostics data.")).toBeNull());
    expect(JSON.parse(localStorage.getItem("beacon.debug.tabStates")!)).toEqual({ World: true });
    expect(screen.getByRole("button", { name: "Disable World" })).toBeTruthy();
  });

  it("draws a dynamic tab's views from its descriptors: several in one tab, an empty one skipped", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ Mine: true }));
    await openDiagnostics([dyn]);
    expect(await screen.findByRole("figure", { name: "My line chart" })).toBeTruthy();
    expect(screen.getByRole("region", { name: "My table" })).toBeTruthy();
    expect(screen.queryByText("Hidden")).toBeNull();
    // data arrives batched
    emit("beacon://debug-stats", {
      view: "live",
      events: [
        stat({ full_id: "grp", id: "grp", group: "", time: 50, values: [1, 2, 3, 4, 5] }),
        stat({ full_id: "tbl_c", id: "consolidated_data", group: "tbl", time: 50, children_string_values: [["Zebra", "5", "100"], ["Apple", "9", "20"]] }),
      ],
    });
    const chart = await screen.findByRole("img", { name: "My line" });
    expect(chart.querySelectorAll("polyline").length).toBe(1);
    const table = screen.getByRole("region", { name: "My table" });
    await waitFor(() => expect(within(table).getAllByRole("row")).toHaveLength(3));
    // default: by the key, descending
    const names = () => within(table).getAllByRole("row").slice(1).map((r) => r.querySelector("th")!.textContent);
    expect(names()).toEqual(["Zebra", "Apple"]);
    await userEvent.selectOptions(within(table).getByLabelText("Sort Order"), "asc");
    expect(names()).toEqual(["Apple", "Zebra"]);
    await userEvent.selectOptions(within(table).getByLabelText("Sort Column"), "1");
    await userEvent.selectOptions(within(table).getByLabelText("Sort Order"), "desc");
    expect(names()).toEqual(["Zebra", "Apple"]); // 100 before 20
    // the search box filters every cell, case-insensitively
    await userEvent.type(within(table).getByPlaceholderText("Search table"), "  zEB ");
    expect(names()).toEqual(["Zebra"]);
    await userEvent.clear(within(table).getByPlaceholderText("Search table"));
    await userEvent.type(within(table).getByPlaceholderText("Search table"), "100");
    expect(names()).toEqual(["Zebra"]);
  });

  it("offers the Y axis choices on a line chart and redraws with the scale", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ Mine: true }));
    await openDiagnostics([dyn]);
    emit("beacon://debug-stats", { view: "live", events: [stat({ full_id: "grp", id: "grp", group: "", time: 50, values: [1, 4, 16, 64, 100] })] });
    const fig = await screen.findByRole("figure", { name: "My line chart" });
    await waitFor(() => expect(fig.querySelector("polyline")).not.toBeNull());
    const before = fig.querySelector("polyline")!.getAttribute("points");
    const scale = within(fig).getByLabelText("Y Axis Scale");
    expect(within(scale).getAllByRole("option").map((o) => o.textContent)).toEqual(["Linear", "Square Root", "Power", "Logarithmic", "Symmetric Logarithmic"]);
    expect(within(fig).getAllByLabelText("Y axis")).toHaveLength(1);
    await userEvent.selectOptions(scale, "sqrt");
    expect(fig.querySelector("polyline")!.getAttribute("points")).not.toBe(before);
    await userEvent.selectOptions(within(fig).getByLabelText("Y axis"), "mirrored");
    expect(within(fig).getByLabelText("Y axis")).toHaveProperty("value", "mirrored");
  });

  it("draws the built-in tabs from the stream, with the client and plugin boxes filled from it", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ "Server - Timings": true, "Client - Timings": true, "Server - Scripting Handle Counts": true }));
    await openDiagnostics([prefab("Client - Timings"), prefab("Server - Scripting Handle Counts"), prefab("Server - Timings", ["server_tick_timings", "commands"])]);
    await userEvent.click(await screen.findByRole("tab", { name: "Server - Timings" }));
    emit("beacon://debug-stats", {
      view: "live",
      events: [
        stat({ full_id: "server_tick_timings_level_tick", id: "level_tick", group: "server_tick_timings", time: 10, values: [1000, 2000] }),
        stat({ full_id: "server_tick_timings_script_tick", id: "script_tick", group: "server_tick_timings", time: 10, values: [500, 500] }),
        stat({ full_id: "client_stats_steve", id: "steve", name: "Steve", group: "client_stats", time: 10, values: [1] }),
        stat({ full_id: "handle_counts_pluginA", id: "pluginA", name: "Plugin A", group: "handle_counts", time: 10, values: [1] }),
        stat({ full_id: "steve_client_frame_timings_avg_fps", id: "avg_fps", group: "steve_client_frame_timings", time: 10, values: [58, 60] }),
        stat({ full_id: "handle_counts_pluginA_entity", id: "entity", group: "handle_counts_pluginA", group_full_id: "handle_counts_pluginA", time: 10, values: [3, 5, 4] }),
      ],
    });
    const ticks = await screen.findByRole("figure", { name: "Server Tick chart" });
    await waitFor(() => expect(within(ticks).getByText("Level Tick")).toBeTruthy());
    expect(within(ticks).getByText("Scripting Tick")).toBeTruthy();
    expect(ticks.querySelector("[data-target='50']")).not.toBeNull();
    // the Client box lists the clients the game reported and selects the first
    await userEvent.click(screen.getByRole("tab", { name: "Client - Timings" }));
    const box = await screen.findByLabelText("Client", { exact: false, selector: "select" });
    await waitFor(() => expect((box as HTMLSelectElement).value).toBe("steve"));
    expect(within(box).getByRole("option", { name: "Steve" })).toBeTruthy();
    expect(await screen.findByRole("figure", { name: "FPS chart" })).toBeTruthy();
    await waitFor(() => expect(screen.getByRole("img", { name: "FPS" })).toBeTruthy());
    // the Script Plugin box does the same for the scripting tabs
    await userEvent.click(screen.getByRole("tab", { name: "Server - Scripting Handle Counts" }));
    const plugin = await screen.findByLabelText("Script Plugin");
    await waitFor(() => expect((plugin as HTMLSelectElement).value).toBe("pluginA"));
    await waitFor(() => expect(screen.getByRole("img", { name: "Entity Handles" })).toBeTruthy());
    expect(screen.getByRole("figure", { name: "Entity Changes chart" })).toBeTruthy();
  });

  it("draws stacked lines with section labels, stacked bars without zeros, tables and the flame chart", async () => {
    localStorage.setItem(
      "beacon.debug.tabStates",
      JSON.stringify({ World: true, "Server - Packets": true, "Client - Memory": true, "Client - CPU Profiler": true }),
    );
    await openDiagnostics([prefab("World"), prefab("Server - Packets"), prefab("Client - Memory"), prefab("Client - CPU Profiler")]);
    const scope = (g: string, rows: string[][]) =>
      stat({ full_id: `steve_whisker_${g}`, id: "x", group: g, group_full_id: `steve_whisker_${g}`, time: 4, children_string_values: rows });
    emit("beacon://debug-stats", {
      view: "live",
      events: [
        stat({ full_id: "chunks_overworld", id: "overworld", name: "overworld", group: "chunks", time: 9 }),
        stat({ full_id: "chunks_overworld_ticking", id: "ticking", name: "ticking", group: "overworld", group_name: "overworld", group_full_id: "chunks_overworld", time: 9, values: [4, 6, 9] }),
        stat({ full_id: "chunks_overworld_loaded", id: "loaded", name: "loaded", group: "overworld", group_name: "overworld", group_full_id: "chunks_overworld", time: 9, values: [10, 12, 14] }),
        stat({ full_id: "d_login", id: "received", group: "networking_packets_details_login", group_name: "Login", group_full_id: "networking_packets_details_login", time: 9, values: [3, 0, 5] }),
        stat({ full_id: "d_move", id: "received", group: "networking_packets_details_move", group_name: "Move", group_full_id: "networking_packets_details_move", time: 9, values: [0, 0, 0] }),
        stat({ full_id: "client_stats_steve", id: "steve", name: "Steve", group: "client_stats", time: 9, values: [1] }),
        stat({ full_id: "steve_client_memory_textures", id: "textures", name: "Textures", group: "steve_client_memory", group_full_id: "steve_client_memory", time: 9, values: [3_000_000, 4_000_000] }),
        scope("indents", [["frame", ""], ["render", " "]]),
        scope("low", [["frame", "1000000"], ["  render", "100"]]),
        scope("mid", [["frame", "2000000"], ["  render", "200"]]),
        scope("high", [["frame", "3000000"], ["  render", "300"]]),
      ],
    });
    // World: one stacked layer per nested stat, labelled at the newest tick, square-root axis
    const chunks = await screen.findByRole("figure", { name: "Chunks Loaded chart" });
    await waitFor(() => expect(chunks.querySelectorAll("path[data-series]").length).toBe(2));
    expect(chunks.querySelector("[data-series='overworld - ticking']")).not.toBeNull();
    expect(chunks.querySelectorAll("text.section-label").length).toBe(2);
    expect(within(chunks).getByLabelText("Y Axis Scale")).toHaveProperty("value", "sqrt");
    // Packets: bars per packet type, nothing for a type that only sent zeros
    await userEvent.click(screen.getByRole("tab", { name: "Server - Packets" }));
    // (the line chart and the bars share a title, as upstream's do)
    const barsOf = () => screen.getAllByRole("figure", { name: "Packets Received chart" }).find((f) => f.querySelector("g[data-series] rect"));
    await waitFor(() => expect(barsOf()).toBeTruthy());
    const bars = barsOf()!;
    expect(bars.querySelector("g[data-series='Move']")).toBeNull();
    expect(bars.querySelectorAll("g[data-series='Login'] rect").length).toBeGreaterThan(0);
    // Client memory: a table in MB and a stacked chart of the same stat
    await userEvent.click(screen.getByRole("tab", { name: "Client - Memory" }));
    const mem = await screen.findByRole("region", { name: "Memory Usage" });
    await waitFor(() => expect(within(mem).getByText("Textures")).toBeTruthy());
    expect(within(mem).getByText("4")).toBeTruthy();
    // CPU profiler: one lane per scope, deeper ones hidden by the depth control
    await userEvent.click(screen.getByRole("tab", { name: "Client - CPU Profiler" }));
    const flame = await screen.findByRole("img", { name: "Profiler Scopes" });
    await waitFor(() => expect(flame.querySelector("g[data-scope='render']")).not.toBeNull());
    expect(flame.querySelector("g[data-scope='frame']")).not.toBeNull();
    expect(screen.getByText("Depth 0 - 1 of 1")).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Root" }));
    expect(screen.getByRole("img", { name: "Profiler Scopes" }).querySelector("g[data-scope='render']")).toBeNull();
    expect(screen.getByText("Depth 0 - 0 of 1")).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "All" }));
    expect(screen.getByRole("img", { name: "Profiler Scopes" }).querySelector("g[data-scope='render']")).not.toBeNull();
    expect(screen.getByLabelText("Capture Window")).toBeTruthy();
    expect(screen.getByLabelText("Time Unit")).toBeTruthy();
    expect(screen.getByLabelText("Lane Display")).toBeTruthy();
    // the lanes: depth badge and path on each label, the depth colour, L/M/H values on the right
    const labelRow = screen.getByTitle("frame > render");
    expect(within(labelRow).getByText("1")).toBeTruthy();
    expect(flame.querySelector("g[data-scope='render']")!.getAttribute("data-depth")).toBe("1");
    expect(screen.getByRole("separator", { name: "Resize scope names panel" })).toBeTruthy();
    const render = () => screen.getByRole("img", { name: "Profiler Scopes" }).querySelector("g[data-scope='render']")!;
    await waitFor(() => expect(render().textContent).toContain("H 0.001 ms"));
    expect(render().textContent).toContain("M 0.001 ms");
    expect(render().querySelector("[data-line='mid']")).toBeNull(); // one sample: nothing to draw yet
    // a longer capture window is offered, up to ten minutes
    const win = screen.getByLabelText("Capture Window") as HTMLSelectElement;
    expect([...win.options].map((o) => o.textContent)).toEqual(["5 seconds", "10 seconds", "30 seconds", "1 minute", "5 minutes", "10 minutes"]);
    await userEvent.selectOptions(win, "12000");
    expect(screen.getByText(/Showing latest 10 minutes/)).toBeTruthy();
  });

  it("shows a tooltip under the pointer on line, stacked line and stacked bar charts, and fills by Y axis type", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ "Server - Timings": true, "Server - Packets": true, "Server - Scripting Handle Counts": true }));
    await openDiagnostics([prefab("Server - Timings"), prefab("Server - Packets"), prefab("Server - Scripting Handle Counts")]);
    emit("beacon://debug-stats", {
      view: "live",
      events: [
        stat({ full_id: "server_tick_timings_level_tick", id: "level_tick", group: "server_tick_timings", time: 100, values: [1000, 2000, 3000] }),
        stat({ full_id: "packets_received", id: "received", group: "packets", time: 100, values: [5, 7, 9] }),
        stat({ full_id: "d_login", id: "received", group: "networking_packets_details_login", group_name: "Login", group_full_id: "networking_packets_details_login", time: 100, values: [3, 4, 5] }),
        stat({ full_id: "handle_counts_p", id: "p", name: "p", group: "handle_counts", time: 100, values: [1] }),
        stat({ full_id: "handle_counts_p_entity", id: "entity", group: "handle_counts_p", group_full_id: "handle_counts_p", time: 100, values: [3, 5, 4] }),
      ],
    });
    // stacked line: the tick, and each layer's own value there
    const stacked = await screen.findByRole("img", { name: "Server Tick" });
    await waitFor(() => expect(stacked.querySelector("path[data-series]")).not.toBeNull());
    expect(within(stacked.parentElement!).queryByTestId("chart-tooltip")).toBeNull();
    fireEvent.mouseMove(stacked, { clientX: 623, clientY: 50 });
    const tip = await within(stacked.parentElement!).findByTestId("chart-tooltip");
    expect(tip.textContent).toContain("Time: now");
    expect(tip.textContent).toContain("Level Tick: 3");
    fireEvent.mouseLeave(stacked);
    expect(within(stacked.parentElement!).queryByTestId("chart-tooltip")).toBeNull();
    // line chart (absolute): area under the line, and the value with its axis label
    await userEvent.click(screen.getByRole("tab", { name: "Server - Packets" }));
    const figs = await screen.findAllByRole("figure", { name: "Packets Received chart" });
    const lineFig = figs.find((f) => f.querySelector("polyline"))!;
    expect(lineFig.querySelector("[data-fill='area']")).not.toBeNull();
    const svg = within(lineFig).getByRole("img");
    fireEvent.mouseMove(svg, { clientX: 623 });
    expect(within(lineFig).getByTestId("chart-tooltip").textContent).toMatch(/Number Of Packets Received On The Server: (7|9)/);
    // centered: the bare line; mirrored: shaded between the line and zero
    await userEvent.selectOptions(within(lineFig).getByLabelText("Y axis"), "centered");
    expect(lineFig.querySelector("[data-fill]")).toBeNull();
    await userEvent.selectOptions(within(lineFig).getByLabelText("Y axis"), "mirrored");
    expect(lineFig.querySelector("[data-fill='above']")).not.toBeNull();
    expect(lineFig.querySelector("[data-fill='below']")).not.toBeNull();
    // stacked bar: a bar's series and value
    const barFig = figs.find((f) => f.querySelector("g[data-series] rect"))!;
    fireEvent.mouseMove(within(barFig).getByRole("img"), { clientX: 623 });
    expect(within(barFig).getByTestId("chart-tooltip").textContent).toMatch(/Login: (4|5)/);
    // the power scale draws like linear, as upstream's does
    await userEvent.click(screen.getByRole("tab", { name: "Server - Scripting Handle Counts" }));
    const handles = await screen.findByRole("figure", { name: "Entity Handles chart" });
    await waitFor(() => expect(handles.querySelector("polyline")).not.toBeNull());
    const before = handles.querySelector("polyline")!.getAttribute("points");
    await userEvent.selectOptions(within(handles).getByLabelText("Y Axis Scale"), "pow");
    expect(handles.querySelector("polyline")!.getAttribute("points")).toBe(before);
  });

  it("says when the view could not keep everything", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ Mine: true }));
    await openDiagnostics([dyn]);
    const stats = debugStore.view("live")!.stats;
    stats.dropped = 3;
    stats.evictions = 1;
    emit("beacon://debug-stats", { view: "live", events: [stat({ full_id: "grp", id: "grp", group: "", time: 1, values: [1] })] });
    expect(await screen.findByText(/3 updates of new statistics were not tracked \(the view keeps at most 2000\)/)).toBeTruthy();
    expect(screen.getByText(/oldest data was dropped/)).toBeTruthy();
  });

  it("exports a table to the project's exports folder and says where", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ Mine: true }));
    answers.debug_export_csv = "/p/.beacon/exports/my-table-20260101-000000.csv";
    await openDiagnostics([dyn]);
    emit("beacon://debug-stats", {
      view: "live",
      events: [stat({ full_id: "tbl_c", id: "consolidated_data", group: "tbl", time: 5, children_string_values: [["Apple", "9", "20"]] })],
    });
    const table = await screen.findByRole("region", { name: "My table" });
    await waitFor(() => expect(within(table).getByText("Apple")).toBeTruthy());
    await userEvent.click(within(table).getByRole("button", { name: "Export CSV" }));
    await waitFor(() => expect(calls("debug_export_csv")).toEqual([{ root: "/p", name: "My table", headers: ["Item", "Count", "Size"], rows: [["Apple", "9", "20"]] }]));
    expect(await within(table).findByText(/Exported diagnostics data to \/p\/\.beacon\/exports\/my-table/)).toBeTruthy();
  });

  it("has no export without a project", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ Mine: true }));
    answers.debug_status = connected();
    await mount(null);
    await screen.findByText("Connected");
    emit("beacon://debug-schema", { view: "live", tabs: [dyn] });
    await userEvent.click(screen.getByRole("button", { name: "Show Live Diagnostics" }));
    const table = await screen.findByRole("region", { name: "My table" });
    expect((within(table).getByRole("button", { name: "Export CSV" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("the Editor Network Stats actions run the game's payload metrics commands", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ "Editor Network Stats": true }));
    await openDiagnostics([prefab("Editor Network Stats")]);
    await userEvent.click(await screen.findByRole("button", { name: "Pause" }));
    await userEvent.click(screen.getByRole("button", { name: "Reset" }));
    await userEvent.click(screen.getByRole("button", { name: "Resume" }));
    expect(calls("debug_command").map((c) => (c as { command: string }).command)).toEqual([
      "/editorservertest payloadmetrics pause",
      "/editorservertest payloadmetrics clear",
      "/editorservertest payloadmetrics resume",
    ]);
  });

  it("opens the live diagnostics when a game connects, if the setting is on", async () => {
    await mount();
    expect(screen.queryByRole("tablist", { name: "Diagnostics views" })).toBeNull();
    await userEvent.click(screen.getByLabelText("Show diagnostics when a game connects"));
    expect(localStorage.getItem("beacon.debug.showOnConnect")).toBe("true");
    emit("beacon://debug-status", connected());
    expect(await screen.findByRole("tablist", { name: "Diagnostics views" })).toBeTruthy();
  });
});

describe("entity systems", () => {
  const ent = (id: string, t: number, time: number, pct: number, spark = false) => [
    stat({ full_id: `server_ecs_entities_${id}_time_in_ns`, id: "time_in_ns", group: id, group_name: `minecraft:${id}<> (2:${t})`, group_full_id: `server_ecs_entities_${id}`, time: spark ? 12 : 1, values: [time] }),
    stat({ full_id: `server_ecs_entities_${id}_percent_of_total`, id: "percent_of_total", group: id, group_name: `minecraft:${id}<> (2:${t})`, group_full_id: `server_ecs_entities_${id}`, time: 1, values: [pct] }),
  ];

  it("starts the profiler with the right target, gates on the version, and shows grouped rows", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ "Server - Entity Systems": true }));
    answers.debug_request = (a: { request: string }) => ({ request: a.request, status: "ok", response: { success: true, response_message: "started", args: 5 }, error: null });
    await openDiagnostics([prefab("Server - Entity Systems")]);
    await userEvent.click(await screen.findByRole("button", { name: "Start" }));
    expect(calls("debug_request")[0]).toEqual({ request: "Start Entity System Profiler", args: { target: "server" } });
    expect(await screen.findByText("Server success")).toBeTruthy();
    emit("beacon://debug-stats", {
      view: "live",
      events: [...ent("cow", 11, 2_000_000, 40), ...ent("cow", 12, 1_000_000, 10).map((e) => ({ ...e, full_id: (e.full_id as string).replace("cow", "cow2"), group_full_id: "server_ecs_entities_cow2" })), ...ent("pig", 13, 500_000, 5)],
    });
    const table = await screen.findByRole("region", { name: "Entity Timings" });
    // grouped by entity type, collapsed, with a count
    expect(await within(table).findByText(/minecraft:cow \(2 entities\)/)).toBeTruthy();
    expect(within(table).getByText(/minecraft:pig \(1 entities\)/)).toBeTruthy();
    await userEvent.click(within(table).getByText(/minecraft:pig \(1 entities\)/));
    expect(within(table).getByText("0.500 ms")).toBeTruthy();
    // the unit selector changes the display
    await userEvent.selectOptions(screen.getByLabelText("Entity Timing Unit"), "us");
    expect(within(table).getByText("500.0 µs")).toBeTruthy();
    // flat view
    await userEvent.selectOptions(screen.getByLabelText("Entity View"), "flat");
    expect(within(table).getAllByRole("row").length).toBeGreaterThan(3);
    // a new filter mode restarts the profiler
    await userEvent.selectOptions(screen.getByLabelText("Filter Mode"), "filter-by-single-entity");
    await waitFor(() => expect(calls("debug_request").filter((c) => (c as { request: string }).request === "Start Entity System Profiler").length).toBe(2));
    await userEvent.selectOptions(await screen.findByLabelText("Entity"), "12");
    await waitFor(() => expect(calls("debug_request").pop()).toEqual({ request: "Filter Single Entity System Profiler", args: { target: "server", entityIds: ["12"] } }));
  });

  it("exports the entity-system matrix through the app, which keeps the CSV to itself", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ "Server - Entity Systems": true }));
    answers.debug_request = (a: { request: string }) => ({ request: a.request, status: "ok", response: { success: true, args: 5 }, error: null });
    answers.debug_export_matrix = {
      path: "/p/.beacon/exports/entity-system-profiler-20260101-000000.csv",
      result: { request: "Request CSV Entity System Profiler", status: "ok", response: { success: true }, error: null },
    };
    await openDiagnostics([prefab("Server - Entity Systems")]);
    await userEvent.click(await screen.findByRole("button", { name: "Start" }));
    await userEvent.click(await screen.findByRole("button", { name: "Export Entity System Matrix CSV" }));
    const dlg = await screen.findByRole("dialog", { name: /Export Entity System Matrix CSV/ });
    await userEvent.click(within(dlg).getByLabelText("Group Entities"));
    await userEvent.click(within(dlg).getByRole("button", { name: "Export CSV" }));
    await waitFor(() => expect(calls("debug_export_matrix")).toEqual([{ root: "/p", target: "server", groupEntities: true, groupSystems: false }]));
    expect(await screen.findByText(/Exported diagnostics data to \/p\/\.beacon\/exports\/entity-system-profiler-/)).toBeTruthy();
    // no CSV came through a generic request
    await waitFor(() => expect(calls("debug_request").map((c) => (c as { request: string }).request)).toEqual(["Start Entity System Profiler"]));
  });

  it("draws a trend per row, grouped trends, and an expandable trend chart with the details", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ "Server - Entity Systems": true }));
    answers.debug_request = (a: { request: string }) => ({ request: a.request, status: "ok", response: { success: true, args: 5 }, error: null });
    await openDiagnostics([prefab("Server - Entity Systems")]);
    await userEvent.click(await screen.findByRole("button", { name: "Start" }));
    const t = (id: string, n: number, ticks: number[], vals: number[]) =>
      ticks.map((time, i) =>
        stat({ full_id: `server_ecs_entities_${id}_time_in_ns`, id: "time_in_ns", group: id, group_name: `minecraft:cow<> (2:${n})`, group_full_id: `server_ecs_entities_${id}`, time, values: [vals[i]] }),
      );
    const pos = (id: string, n: number, k: string, v: unknown) =>
      stat({ full_id: `server_ecs_entities_${id}_${k}`, id: k, group: id, group_name: `minecraft:cow<> (2:${n})`, group_full_id: `server_ecs_entities_${id}`, time: 1, values: [v] });
    emit("beacon://debug-stats", {
      view: "live",
      events: [
        ...t("cow", 11, [0, 12, 24, 36, 48], [1_000_000, 2_000_000, 3_000_000, 2_000_000, 4_000_000]),
        ...t("cow2", 12, [0, 12, 24], [500_000, 500_000, 500_000]),
        pos("cow", 11, "position_x", 1.5),
        pos("cow", 11, "position_y", 64),
        pos("cow", 11, "position_z", -3),
        pos("cow", 11, "dimension", "overworld"),
      ],
    });
    const table = await screen.findByRole("region", { name: "Entity Timings" });
    const group = await within(table).findByText(/minecraft:cow \(2 entities\)/);
    // the group row has the summed trend, over both rows
    const groupRow = group.closest("tr")!;
    await waitFor(() => expect(within(groupRow).getByRole("img", { name: "trend of minecraft:cow" })).toBeTruthy());
    expect(within(groupRow).getByText(/Max /)).toBeTruthy();
    await userEvent.click(group);
    const rowTrend = await within(table).findAllByRole("img", { name: /trend of minecraft:cow<> \(2:11\)/ });
    expect(rowTrend.length).toBe(1);
    const row = rowTrend[0].closest("tr")!;
    // the row's sparkline carries Max, Min, Median and Std Dev
    for (const l of ["Max", "Min", "Median", "Std Dev"]) expect(within(row).getByText(new RegExp(`^${l} `))).toBeTruthy();
    expect(within(row).getByText("Max 4.000 ms")).toBeTruthy();
    expect(within(row).getByText("Min 1.000 ms")).toBeTruthy();
    expect(within(row).getByText("Median 2.000 ms")).toBeTruthy();
    // expanding the row: position, dimension, teleport, and the bigger trend chart with a Y axis
    await userEvent.click(within(row).getByRole("button", { name: /minecraft:cow<> \(2:11\)/ }));
    const details = await within(table).findByText("Position X");
    const box = details.closest(".entity-details") as HTMLElement;
    expect(within(box).getByText("1.50")).toBeTruthy();
    expect(within(box).getByText("overworld")).toBeTruthy();
    expect(within(box).getByText(/^Trend \(/)).toBeTruthy();
    const big = within(box).getByRole("img", { name: "Trend of minecraft:cow<> (2:11)" });
    expect(big.getAttribute("width")).toBe("400");
    expect(big.getAttribute("height")).toBe("92");
    expect(big.querySelectorAll("line").length).toBe(5); // five Y ticks
    expect(within(big as unknown as HTMLElement).getAllByText(/ms$/).length).toBe(5);
    expect(big.querySelector("polyline")).not.toBeNull();
  });

  it("warns when the game's ECS version is too old for the server tab", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ "Server - Entity Systems": true }));
    answers.debug_request = (a: { request: string }) => ({ request: a.request, status: "ok", response: { success: true, args: 3 }, error: null });
    await openDiagnostics([prefab("Server - Entity Systems")]);
    await userEvent.click(await screen.findByRole("button", { name: "Start" }));
    expect(await screen.findByText(/needs version 5 or newer/)).toBeTruthy();
  });

  it("shows a failed request in the banner and ignores a duplicate in flight", async () => {
    localStorage.setItem("beacon.debug.tabStates", JSON.stringify({ "Client - CPU Profiler": true }));
    let release: (v: unknown) => void = () => {};
    answers.debug_request = () => new Promise((r) => (release = r));
    await openDiagnostics([prefab("Client - CPU Profiler")]);
    expect(await screen.findByText("Waiting for client response")).toBeTruthy();
    const start = screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
    await userEvent.click(start);
    await waitFor(() => expect(start.disabled).toBe(true));
    await userEvent.click(start);
    await waitFor(() => expect(calls("debug_request")).toHaveLength(1));
    release({ request: "Start CPU Profiler", status: "failure", response: null, error: "no player" });
    expect(await screen.findByText("Client failure")).toBeTruthy();
    expect(screen.getByText("Failed: no player")).toBeTruthy();
  });
});

describe("replay", () => {
  it("opens a file by path, shows the controls, and keeps one view per file", async () => {
    answers.debug_replay_open = { id: "/r/a.mcstats", name: "a.mcstats", speed: 20, paused: true, reused: false };
    answers.debug_tabs = [prefab("World", ["entities"])];
    await mount();
    await userEvent.type(screen.getByLabelText("Replay file"), "/r/a.mcstats");
    await userEvent.click(screen.getByRole("button", { name: "Open Diagnostic Replay" }));
    await waitFor(() => expect(calls("debug_replay_open")).toEqual([{ path: "/r/a.mcstats" }]));
    const views = await screen.findByRole("tablist", { name: "Diagnostics views" });
    expect(within(views).getAllByRole("tab").map((t) => t.textContent)).toEqual(["Live", "a.mcstats"]);
    const controls = await screen.findByRole("group", { name: "Replay controls" });
    expect(within(controls).getByLabelText("Replay speed").textContent).toBe("20hz");
    // a replay needs no switches: every tab is on
    expect(screen.queryByRole("button", { name: /Enable World/ })).toBeNull();
    expect(await screen.findByRole("figure", { name: "Entities chart" })).toBeTruthy();

    await userEvent.click(within(controls).getByRole("button", { name: "Play" }));
    await userEvent.click(within(controls).getByRole("button", { name: "Faster" }));
    await userEvent.click(within(controls).getByRole("button", { name: "Slower" }));
    await userEvent.type(within(controls).getByLabelText("Speed (Hz)"), "100");
    await userEvent.click(within(controls).getByRole("button", { name: "Set speed" }));
    await userEvent.click(within(controls).getByRole("button", { name: "Restart" }));
    expect(calls("debug_replay_control")).toEqual([
      { id: "/r/a.mcstats", action: "resume", value: null },
      { id: "/r/a.mcstats", action: "faster", value: null },
      { id: "/r/a.mcstats", action: "slower", value: null },
      { id: "/r/a.mcstats", action: "speed", value: "100" },
      { id: "/r/a.mcstats", action: "restart", value: null },
    ]);

    // the app's state events drive the display
    emit("beacon://debug-replay", { view: "/r/a.mcstats", kind: "speed", value: 40 });
    await waitFor(() => expect(within(controls).getByLabelText("Replay speed").textContent).toBe("40hz"));
    emit("beacon://debug-replay", { view: "/r/a.mcstats", kind: "paused", value: false });
    expect(await within(controls).findByRole("button", { name: "Pause" })).toBeTruthy();
    emit("beacon://debug-replay", { view: "/r/a.mcstats", kind: "notice", value: "Failed to decode replay data." });
    expect(await screen.findByText("Failed to decode replay data.")).toBeTruthy();

    // stats of the replay reach its view, not the live one
    emit("beacon://debug-stats", { view: "/r/a.mcstats", events: [stat({ full_id: "entities", id: "entities", group: "", time: 3, values: [4, 5] })] });
    await waitFor(() => expect(screen.getByRole("img", { name: "Entities" })).toBeTruthy());
    expect(debugStore.view("live")!.stats.series.size).toBe(0);
    // "stopped" (a restart) clears the view
    emit("beacon://debug-replay", { view: "/r/a.mcstats", kind: "stopped", value: true });
    await waitFor(() => expect(debugStore.view("/r/a.mcstats")!.stats.series.size).toBe(0));

    // closing it
    await userEvent.click(screen.getByRole("button", { name: "Close a.mcstats" }));
    await waitFor(() => expect(calls("debug_replay_close")).toEqual([{ id: "/r/a.mcstats" }]));
    await waitFor(() => expect(screen.queryByRole("group", { name: "Replay controls" })).toBeNull());
  });

  it("shows why a file could not be opened", async () => {
    answers.debug_replay_open = () => Promise.reject({ code: "BCN0002", message: "the replay path is not a file" });
    await mount();
    await userEvent.type(screen.getByLabelText("Replay file"), "/r");
    await userEvent.click(screen.getByRole("button", { name: "Open Diagnostic Replay" }));
    expect(await screen.findByText("BCN0002: the replay path is not a file")).toBeTruthy();
    expect(screen.queryByRole("group", { name: "Replay controls" })).toBeNull();
  });

  it("two replays and the live view each have their own view", async () => {
    let n = 0;
    answers.debug_replay_open = (a: { path: string }) => ({ id: a.path, name: `r${++n}.mcstats`, speed: 20, paused: true, reused: false });
    await mount();
    for (const p of ["/r/1.mcstats", "/r/2.mcstats"]) {
      await userEvent.type(screen.getByLabelText("Replay file"), p);
      await userEvent.click(screen.getByRole("button", { name: "Open Diagnostic Replay" }));
      await screen.findByRole("tab", { name: p === "/r/1.mcstats" ? "r1.mcstats" : "r2.mcstats" });
    }
    const views = screen.getByRole("tablist", { name: "Diagnostics views" });
    expect(within(views).getAllByRole("tab").map((t) => t.textContent)).toEqual(["Live", "r1.mcstats", "r2.mcstats"]);
    await userEvent.click(within(views).getByRole("tab", { name: "r1.mcstats" }));
    expect(within(views).getByRole("tab", { name: "r1.mcstats" }).getAttribute("aria-selected")).toBe("true");
  });
});
