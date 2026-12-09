// The Debug screen's state, outside React so it survives leaving the screen: the app streams
// events from the moment the first Debug screen mounts (nothing is sent before an attach), and
// charts keep their history while another screen is open. One store for the live session plus
// one view per opened replay.
import { listen } from "@tauri-apps/api/event";
import { useSyncExternalStore } from "react";
import { type DebugStatus, type MergedTab, api } from "../api";
import { StatStore, type StatUpdate } from "./model";

export const LIVE = "live";
const MAX_LOG = 500;
/** How often subscribers hear about new stats: charts redraw at about this rate. */
const REDRAW_MS = 100;

export interface OutputLine {
  kind: "output" | "notification";
  level: string;
  text: string;
}

export type Prompt =
  | { id: number; kind: "passcode" }
  | { id: number; kind: "target"; plugins: { name: string; moduleUuid: string }[] };

export interface ViewState {
  id: string;
  kind: "live" | "replay";
  name: string;
  tabs: MergedTab[];
  stats: StatStore;
  /** Replay only. */
  speed: number | null;
  paused: boolean;
  notices: string[];
}

export const NO_SESSION: DebugStatus = {
  seq: 0,
  state: "none",
  active: false,
  version: 0,
  capabilities: {
    supportsCommands: false,
    supportsProfiler: false,
    supportsBreakpointsAsRequest: false,
    supportsDebuggerRequests: false,
  },
  target: null,
  listenAddr: null,
  port: null,
};

const newView = (id: string, kind: "live" | "replay", name: string): ViewState => ({
  id,
  kind,
  name,
  tabs: [],
  stats: new StatStore(),
  speed: null,
  paused: true,
  notices: [],
});

type Payload<T> = { payload: T };

export class DebugStore {
  status: DebugStatus = NO_SESSION;
  /** An event and an invoke answer can cross: a status older than the one shown is dropped. */
  private statusSeq = 0;
  output: OutputLine[] = [];
  prompts: Prompt[] = [];
  /** Paths of the captures written this session (the newest last). */
  capturesWritten: string[] = [];
  views = new Map<string, ViewState>();
  private version = 0;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private subs = new Set<() => void>();
  private unlisten: Promise<() => void>[] = [];
  private started = false;

  constructor() {
    this.views.set(LIVE, newView(LIVE, "live", "Live"));
  }

  subscribe = (fn: () => void) => {
    this.subs.add(fn);
    return () => this.subs.delete(fn);
  };
  getSnapshot = () => this.version;

  private touch() {
    this.version++;
    for (const f of this.subs) f();
  }

  /** Coalesces a burst of stat batches into one redraw. */
  private touchSoon() {
    if (this.timer) return;
    this.timer = setTimeout(() => {
      this.timer = null;
      this.touch();
    }, REDRAW_MS);
  }

  view(id: string): ViewState | undefined {
    return this.views.get(id);
  }

  /** Subscribes to the app's events once and loads what is already there. */
  start() {
    if (this.started) return;
    this.started = true;
    const on = <T>(name: string, f: (p: T) => void) =>
      this.unlisten.push(listen<T>(name, (e: Payload<T>) => f(e.payload)));
    on<DebugStatus>("beacon://debug-status", (s) => {
      this.setStatus(s);
      // a session that ended on its own is held by the app until it is asked about: ask
      if (s.state === "none") api.debugStatus().then((x) => this.setStatus(x), () => {});
    });
    on<OutputLine>("beacon://debug-output", (o) => {
      this.output = [...this.output, o].slice(-MAX_LOG);
      this.touch();
    });
    on<{ view: string; events: StatUpdate[] }>("beacon://debug-stats", (b) => {
      this.views.get(b.view)?.stats.ingest(b.events);
      this.touchSoon();
    });
    on<{ view: string; tabs: MergedTab[] }>("beacon://debug-schema", (m) => {
      const v = this.views.get(m.view);
      if (v) v.tabs = m.tabs;
      this.touch();
    });
    on<{ jsPath: string | null; tsPath: string | null }>("beacon://debug-profiler", (c) => {
      const p = c.tsPath ?? c.jsPath;
      if (p) this.capturesWritten = [...this.capturesWritten, p];
      this.touch();
    });
    on<{ view: string; kind: string; value: unknown }>("beacon://debug-replay", (m) => {
      const v = this.views.get(m.view);
      if (!v) return;
      if (m.kind === "speed") v.speed = Number(m.value);
      else if (m.kind === "paused") v.paused = m.value === true;
      else if (m.kind === "stopped") {
        // restart: the view starts over
        v.stats.clear();
        v.paused = true;
      } else if (m.kind === "notice") v.notices = [...v.notices, String(m.value)].slice(-20);
      this.touch();
    });
    on<{ id: number; kind: string; plugins?: { name: string; moduleUuid: string }[] }>(
      "beacon://debug-prompt",
      (p) => {
        this.prompts = this.prompts.filter((q) => q.id !== p.id);
        if (p.kind === "passcode") this.prompts.push({ id: p.id, kind: "passcode" });
        else if (p.kind === "target")
          this.prompts.push({ id: p.id, kind: "target", plugins: p.plugins ?? [] });
        this.prompts = [...this.prompts];
        this.touch();
      },
    );
    // the app may already hold a session (the screen was closed and reopened)
    api.debugStatus().then((s) => this.setStatus(s), () => {});
    this.loadTabs(LIVE);
  }

  loadTabs(view: string) {
    api.debugTabs(view).then(
      (tabs) => {
        const v = this.views.get(view);
        if (v) {
          v.tabs = tabs;
          this.touch();
        }
      },
      () => {},
    );
  }

  /** A new attach starts a new live history. */
  resetLive() {
    const v = this.views.get(LIVE)!;
    v.stats.clear();
    this.output = [];
    this.capturesWritten = [];
    this.touch();
  }

  addReplay(id: string, name: string, speed: number, paused: boolean) {
    if (!this.views.has(id)) {
      const v = newView(id, "replay", name);
      v.speed = speed;
      v.paused = paused;
      this.views.set(id, v);
      this.loadTabs(id);
    }
    this.touch();
  }

  removeReplay(id: string) {
    this.views.delete(id);
    this.touch();
  }

  /** Applies a status unless a newer one was applied already. */
  setStatus(s: DebugStatus) {
    const n = s.seq ?? 0;
    if (n < this.statusSeq) return;
    this.statusSeq = n;
    this.status = s;
    this.touch();
  }

  dismissPrompt(id: number) {
    this.prompts = this.prompts.filter((p) => p.id !== id);
    this.touch();
  }

  /** For tests: back to the empty state, listeners removed. */
  reset() {
    this.unlisten.forEach((u) => u.then((off) => off()));
    this.unlisten = [];
    this.started = false;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    this.status = NO_SESSION;
    this.statusSeq = 0;
    this.output = [];
    this.prompts = [];
    this.capturesWritten = [];
    this.views = new Map([[LIVE, newView(LIVE, "live", "Live")]]);
    this.touch();
  }
}

export const debugStore = new DebugStore();

/** Re-renders when anything in the store changed; returns the store. */
export function useDebugStore(): DebugStore {
  useSyncExternalStore(debugStore.subscribe, debugStore.getSnapshot);
  return debugStore;
}
