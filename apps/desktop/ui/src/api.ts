// Typed wrappers over the Tauri commands (beacon_serve::app::COMMANDS). All text from a
// project arrives sanitized (AppCore) and is rendered as React text, never as HTML.
import { invoke } from "@tauri-apps/api/core";

export type TrustState = "trusted" | "untrusted" | "noCode";

export interface ProjectSummary {
  root: string;
  name: string;
  trust: TrustState;
  targets: string[];
  playTarget: string | null;
}

export interface TrustPrompt {
  root: string;
  runs: string[];
  plugins: unknown[];
  /** Opaque: handed back to trust_grant unchanged, never rendered. */
  key: unknown[];
}

export interface AppInfo {
  version: string;
  engine: string;
  protocol: number;
  platform: string;
}

export interface AppError {
  code: string;
  message: string;
}

export const errorText = (e: unknown): string =>
  typeof e === "object" && e !== null && "message" in e
    ? `${(e as AppError).code ?? "error"}: ${(e as AppError).message}`
    : String(e);

export type Tool = "esbuild" | "apiIndex" | "bds";
export type StepStatus = "installed" | "missing" | "declined" | "failed" | "unsupported";

export interface SetupStep {
  tool: Tool;
  version: string;
  bytes: number;
  status: StepStatus;
  defaultSelected: boolean;
  needsEula: boolean;
  diagnostic?: { code: string; message: string };
}

export interface SetupReport {
  schema: number;
  installs: { product: string; layout: string; comMojang: string }[];
  steps: SetupStep[];
}

// ---- Debug screen (beacon_serve::app::debugger) ----

export type DebugState = "connected" | "listening" | "none";

export interface DebugStatus {
  /** Orders statuses: the app stamps each when it reads the state. */
  seq: number;
  state: DebugState;
  active: boolean;
  version: number;
  capabilities: {
    supportsCommands: boolean;
    supportsProfiler: boolean;
    supportsBreakpointsAsRequest: boolean;
    supportsDebuggerRequests: boolean;
  };
  target: string | null;
  listenAddr: string | null;
  port: number | null;
}

export interface AttachRequest {
  root?: string | null;
  mode?: "connect" | "listen";
  host?: string;
  port?: number;
  listenAddress?: string;
  passcode?: string;
  targetModuleUuid?: string;
  beaconTarget?: string;
  beaconOutput?: string;
  reloadOnChange?: boolean;
  reloadDelayMs?: number;
  reloadGlob?: string;
}

export interface DebugRequestResult {
  request: string;
  status: "ok" | "failure";
  response: { success?: boolean; response_message?: string; args?: unknown } | null;
  error: string | null;
}

export interface CaptureList {
  dir: string;
  /** Newest name first; `path` is the file's path as the system writes it. */
  files: { name: string; path: string }[];
}

export interface OpenedReplay {
  id: string;
  name: string;
  speed: number;
  paused: boolean;
  reused: boolean;
}

/** One view of a tab, as the game describes it (snake_case, from the app's `merge_tabs`). */
export type TabDescriptor = {
  name: string;
  stat_group_id: string;
  data_source: string;
  display_type: string;
  title?: string;
  y_label?: string;
  tick_range?: number;
  value_scalar?: number;
  target_value?: number;
  key_label?: string;
  value_labels?: string[];
  show_search_box?: boolean;
  statistic_id?: string;
  statistic_ids?: string[];
  is_empty_tab?: boolean;
};
/** A tab of the merged list: a built-in one, or one the game's schema made or replaced. */
export type MergedTab =
  | { kind: "prefab"; name: string; collector_names: string[] }
  | { kind: "dynamic"; name: string; descriptors: TabDescriptor[]; collector_names: string[] };

export const api = {
  debugStatus: () => invoke<DebugStatus>("debug_status"),
  debugAttach: (request: AttachRequest) => invoke<DebugStatus>("debug_attach", { request }),
  debugDisconnect: () => invoke<DebugStatus>("debug_disconnect"),
  debugCommand: (command: string) => invoke<void>("debug_command", { command }),
  debugReload: () => invoke<void>("debug_reload"),
  debugPromptAnswer: (id: number, answer: string | null) =>
    invoke<void>("debug_prompt_answer", { id, answer }),
  debugRequest: (request: string, args?: unknown) =>
    invoke<DebugRequestResult>("debug_request", { request, args: args ?? null }),
  debugTabs: (view: string) => invoke<MergedTab[]>("debug_tabs", { view }),
  debugTabsSync: (states: Record<string, boolean>) => invoke<void>("debug_tabs_sync", { states }),
  debugTabActive: (tab: string, active: boolean) =>
    invoke<void>("debug_tab_active", { tab, active }),
  debugProfilerStart: () => invoke<void>("debug_profiler_start"),
  debugProfilerStop: (root: string | null, dir: string | null) =>
    invoke<string>("debug_profiler_stop", { root, dir }),
  debugCaptures: (root: string | null, dir: string | null) =>
    invoke<CaptureList>("debug_captures", { root, dir }),
  debugCaptureDelete: (root: string | null, dir: string | null, name: string) =>
    invoke<void>("debug_capture_delete", { root, dir, name }),
  debugExportCsv: (root: string, name: string, headers: string[], rows: string[][]) =>
    invoke<string>("debug_export_csv", { root, name, headers, rows }),
  debugExportTrends: (
    root: string,
    entities: boolean,
    unit: string,
    rows: { groupKey: string; category: string; trendValues: number[] }[],
  ) => invoke<string>("debug_export_trends", { root, entities, unit, rows }),
  /** Asks the game for the matrix CSV and writes it in the app: the CSV never reaches the webview. */
  debugExportMatrix: (root: string, target: string, groupEntities: boolean, groupSystems: boolean) =>
    invoke<{ path: string | null; result: DebugRequestResult }>("debug_export_matrix", {
      root,
      target,
      groupEntities,
      groupSystems,
    }),
  debugReplayOpen: (path: string) => invoke<OpenedReplay>("debug_replay_open", { path }),
  debugReplayControl: (id: string, action: string, value?: string) =>
    invoke<void>("debug_replay_control", { id, action, value: value ?? null }),
  debugReplayClose: (id: string) => invoke<void>("debug_replay_close", { id }),
  setupStatus: () => invoke<SetupReport>("setup_status"),
  setupRun: (accepted: Tool[], acceptEula: boolean) =>
    invoke<SetupReport>("setup_run", { accepted, acceptEula }),
  appInfo: () => invoke<AppInfo>("app_info"),
  projectOpen: (root: string) => invoke<ProjectSummary>("project_open", { root }),
  trustPrompt: (root: string) => invoke<TrustPrompt>("trust_prompt", { root }),
  trustGrant: (root: string, shown: unknown[]) =>
    invoke<TrustState>("trust_grant", { root, shown }),
  initCreate: (answers: Record<string, unknown>) =>
    invoke<ProjectSummary>("init_create", { answers }),
};
