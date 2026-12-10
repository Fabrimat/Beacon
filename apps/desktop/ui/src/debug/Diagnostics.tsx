// One diagnostics view (the live session or a replay): the tab list, the per-tab switches that
// turn the game's collectors on, the Client and Script Plugin boxes, and for a replay its
// controls. The statistics are read from the view's store (`model.ts`), which keeps filling
// while another tab or screen is open.
import { useEffect, useMemo, useState } from "react";
import { type MergedTab, api, errorText } from "../api";
import { type TabCtx } from "./ctx";
import { MAX_SERIES, groupChoices } from "./model";
import type { ViewState } from "./store";
import { DynamicTab, PREFABS, PREFAB_SOURCE, type Source } from "./tabs";

const TAB_STATES = "beacon.debug.tabStates";
const CLIENT_HELP =
  'If you are not seeing your player here, you may need to enable diagnostic collection. Please enable "Creator > Script Diagnostics Settings > Enable Client Diagnostics" in the game settings.';

const loadStates = (): Record<string, boolean> => {
  try {
    const v = JSON.parse(localStorage.getItem(TAB_STATES) ?? "{}");
    return typeof v === "object" && v !== null ? v : {};
  } catch {
    return {};
  }
};

function sourcesOf(tab: MergedTab): Set<Source> {
  if (tab.kind === "prefab") {
    const s = PREFAB_SOURCE[tab.name];
    return new Set(s ? [s] : []);
  }
  return new Set(
    tab.descriptors
      .filter((d) => !d.is_empty_tab && (d.data_source === "client" || d.data_source === "server_script"))
      .map((d) => d.data_source as Source),
  );
}

function GroupBox({
  label,
  choices,
  value,
  onChange,
  help,
}: {
  label: string;
  choices: { id: string; name: string }[];
  value: string;
  onChange: (id: string) => void;
  help?: string;
}) {
  // the first group is selected as soon as there is one, and again if the chosen one disappears
  useEffect(() => {
    if (choices.length > 0 && !choices.some((c) => c.id === value)) onChange(choices[0].id);
    if (choices.length === 0 && value !== "") onChange("");
  }, [choices.map((c) => c.id).join("\n"), value]);
  return (
    <label className="group-box">
      {label}
      {help && (
        <span className="help" title={help} aria-label={`${label} help`}>
          {" ?"}
        </span>
      )}
      <select value={value} disabled={choices.length === 0} onChange={(e) => onChange(e.target.value)}>
        {choices.map((c) => (
          <option key={c.id} value={c.id}>
            {c.name}
          </option>
        ))}
      </select>
    </label>
  );
}

export function ReplayControls({ view }: { view: ViewState }) {
  const [speed, setSpeed] = useState("");
  const [error, setError] = useState<string | null>(null);
  const act = (action: string, value?: string) =>
    api.debugReplayControl(view.id, action, value).then(
      () => setError(null),
      (e) => setError(errorText(e)),
    );
  return (
    <div className="replay-controls" role="group" aria-label="Replay controls">
      <button className="secondary" onClick={() => act("restart")}>
        Restart
      </button>
      {view.paused ? (
        <button onClick={() => act("resume")}>Play</button>
      ) : (
        <button onClick={() => act("pause")}>Pause</button>
      )}
      <button className="secondary" onClick={() => act("slower")} aria-label="Slower">
        Slower
      </button>
      <output aria-label="Replay speed">{view.speed === null ? "" : `${view.speed}hz`}</output>
      <button className="secondary" onClick={() => act("faster")} aria-label="Faster">
        Faster
      </button>
      <label className="inline">
        Speed (Hz)
        <input
          type="number"
          min={5}
          max={160}
          value={speed}
          placeholder="20"
          onChange={(e) => setSpeed(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && speed) act("speed", speed);
          }}
        />
      </label>
      <button className="secondary" disabled={!speed} onClick={() => act("speed", speed)}>
        Set speed
      </button>
      {error && <span role="alert">{error}</span>}
      {view.notices.map((n, i) => (
        <p key={i} role="status" className="muted">
          {n}
        </p>
      ))}
    </div>
  );
}

export function DiagnosticsView({
  view,
  root,
  connected,
}: {
  view: ViewState;
  root: string | null;
  /** The live session is connected (the collectors can be switched). */
  connected: boolean;
}) {
  const live = view.kind === "live";
  const tabs = view.tabs;
  const [current, setCurrent] = useState<string>("");
  const [enabled, setEnabled] = useState<Record<string, boolean>>(loadStates);
  const [pending, setPending] = useState<Set<string>>(new Set());
  const [client, setClient] = useState("");
  const [plugin, setPlugin] = useState("");
  const [error, setError] = useState<string | null>(null);

  const tab = tabs.find((t) => t.name === current) ?? tabs[0];
  useEffect(() => {
    if (tab && tab.name !== current) setCurrent(tab.name);
  }, [tab?.name]);

  // after the tabs change (a schema) or a game connects: tell the game which collectors to run
  const tabKey = tabs.map((t) => `${t.name}:${t.collector_names.join(",")}`).join("|");
  useEffect(() => {
    if (live && connected && tabs.length > 0) {
      const states: Record<string, boolean> = {};
      for (const t of tabs) states[t.name] = enabled[t.name] === true;
      api.debugTabsSync(states).catch((e) => setError(errorText(e)));
    }
  }, [live, connected, tabKey]);

  const toggle = async (name: string, on: boolean) => {
    if (pending.has(name)) return;
    setPending((p) => new Set(p).add(name));
    try {
      await api.debugTabActive(name, on);
      const next = { ...enabled, [name]: on };
      setEnabled(next);
      localStorage.setItem(TAB_STATES, JSON.stringify(next));
      setError(null);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setPending((p) => {
        const n = new Set(p);
        n.delete(name);
        return n;
      });
    }
  };

  const ctx: TabCtx = useMemo(
    () => ({
      stats: view.stats,
      root,
      live,
      client,
      plugin,
      runCommand: (c) => {
        if (live) api.debugCommand(c).then(() => setError(null), (e) => setError(errorText(e)));
      },
      exportCsv: (name, headers, rows) => {
        if (!root) return Promise.reject(new Error("Open a project to export."));
        return api.debugExportCsv(root, name, headers, rows);
      },
    }),
    // the stats object is stable; the version changes the chart inputs, which render reads directly
    [view.stats, root, live, client, plugin],
  );

  const sources = tab ? sourcesOf(tab) : new Set<Source>();
  const on = !live || enabled[tab?.name ?? ""] === true;

  return (
    <div className="diagnostics">
      {!live && <ReplayControls view={view} />}
      {error && <p role="alert">{error}</p>}
      {(view.stats.dropped > 0 || view.stats.evictions > 0) && (
        <p className="muted" role="status">
          {view.stats.dropped > 0 && `${view.stats.dropped} updates of new statistics were not tracked (the view keeps at most ${MAX_SERIES}). `}
          {view.stats.evictions > 0 && "The oldest data was dropped to stay inside the memory budget."}
        </p>
      )}
      {tabs.length === 0 ? (
        <p className="muted">Loading the diagnostics tabs...</p>
      ) : (
        <div className="vtabs">
          <div className="vtab-list" role="tablist" aria-label="Diagnostics tabs">
            {tabs.map((t) => (
              <div className="vtab-row" key={t.name}>
                <button
                  role="tab"
                  aria-selected={t.name === tab?.name}
                  className={`vtab${t.name === tab?.name ? " active" : ""}${live && enabled[t.name] !== true ? " off" : ""}`}
                  onClick={() => setCurrent(t.name)}
                >
                  {t.name}
                </button>
                {live && (
                  <button
                    className="vtab-toggle secondary"
                    aria-label={`${enabled[t.name] === true ? "Disable" : "Enable"} ${t.name}`}
                    aria-pressed={enabled[t.name] === true}
                    disabled={pending.has(t.name) || !connected}
                    title={connected ? undefined : "Connect to the game to switch tabs"}
                    onClick={() => toggle(t.name, enabled[t.name] !== true)}
                  >
                    {pending.has(t.name) ? "..." : enabled[t.name] === true ? "on" : "off"}
                  </button>
                )}
              </div>
            ))}
          </div>
          <div className="vtab-content" role="tabpanel" aria-label={tab?.name}>
            {tab && on ? (
              <>
                <div className="row wrap">
                  {sources.has("client") && (
                    <GroupBox label="Client" choices={groupChoices(view.stats, "client_stats")} value={client} onChange={setClient} help={CLIENT_HELP} />
                  )}
                  {sources.has("server_script") && (
                    <GroupBox label="Script Plugin" choices={groupChoices(view.stats, "handle_counts")} value={plugin} onChange={setPlugin} />
                  )}
                </div>
                {tab.kind === "prefab" ? (
                  (PREFABS[tab.name]?.(ctx) ?? <p className="muted">No view for this tab.</p>)
                ) : (
                  tab.descriptors.map(
                    (d, i) => !d.is_empty_tab && <DynamicTab key={`${d.stat_group_id}-${i}`} d={d} ctx={ctx} />,
                  )
                )}
              </>
            ) : (
              <p className="muted" role="status">
                Enable this tab to start receiving its diagnostics data.
              </p>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
