import { useEffect, useRef, useState } from "react";
import { type AttachRequest, type CaptureList, type ProjectSummary, api, errorText } from "../api";
import { DiagnosticsView } from "../debug/Diagnostics";
import { LIVE, type Prompt, useDebugStore } from "../debug/store";

/** Remembered settings: shortcuts per project, and whether a connection opens the diagnostics. */
const SHORTCUTS = "beacon.debug.shortcuts";
const SHOW_ON_CONNECT = "beacon.debug.showOnConnect";
/** The captures folder, per project (upstream keeps its captures path). */
const CAPTURES_DIR = "beacon.debug.capturesDir";
const EMPTY_SHORTCUT = "Minecraft Command Shortcut cannot be empty.";

interface Shortcut {
  id: string;
  command: string;
}

const shortcutsKey = (root: string | undefined) => `${SHORTCUTS}:${root ?? ""}`;
const loadShortcuts = (root: string | undefined): Shortcut[] => {
  try {
    const v = JSON.parse(localStorage.getItem(shortcutsKey(root)) ?? "[]");
    return Array.isArray(v) ? v.filter((s) => s && typeof s.id === "string" && typeof s.command === "string") : [];
  } catch {
    return [];
  }
};

const STATE_TEXT = {
  connected: "Connected",
  listening: "Disconnected (session active)",
  none: "Disconnected (no active session)",
} as const;

/** The session's questions, as dialogs: the passcode and the add-on to debug. */
function PromptDialog({ prompt, onDone }: { prompt: Prompt; onDone: (answer: string | null) => Promise<string | null> }) {
  const [value, setValue] = useState(prompt.kind === "target" ? (prompt.plugins[0]?.moduleUuid ?? "") : "");
  const [error, setError] = useState<string | null>(null);
  const title = prompt.kind === "passcode" ? "Enter the game's passcode" : "Choose the add-on to debug";
  const submit = async (answer: string | null) => setError(await onDone(answer));
  return (
    <div className="modal-backdrop">
      <form
        className="modal card"
        role="dialog"
        aria-modal="true"
        aria-label={title}
        onSubmit={(e) => {
          e.preventDefault();
          submit(value || null);
        }}
      >
        <h3>{title}</h3>
        {prompt.kind === "passcode" ? (
          <label>
            Passcode
            <input type="password" autoFocus autoComplete="off" value={value} onChange={(e) => setValue(e.target.value)} />
          </label>
        ) : (
          <label>
            Add-on
            <select value={value} onChange={(e) => setValue(e.target.value)}>
              {prompt.plugins.map((p) => (
                <option key={p.moduleUuid} value={p.moduleUuid}>
                  {p.name} ({p.moduleUuid})
                </option>
              ))}
            </select>
          </label>
        )}
        {error && <p role="alert">{error}</p>}
        <div className="row">
          <button type="submit" disabled={!value}>
            {prompt.kind === "passcode" ? "Submit" : "Debug this add-on"}
          </button>
          <button type="button" className="secondary" onClick={() => submit(null)}>
            Cancel
          </button>
        </div>
      </form>
    </div>
  );
}

/** Debug: attach to the game, send commands, profile scripts, watch live diagnostics and replay
 *  recorded ones. Everything the game sends arrives sanitized and is rendered as text. */
export function Debug({ project }: { project: ProjectSummary | null }) {
  const store = useDebugStore();
  const root = project?.root ?? null;
  const status = store.status;
  const connected = status.state === "connected";
  const caps = status.capabilities;

  // attach form
  const [mode, setMode] = useState<"connect" | "listen">("connect");
  const [host, setHost] = useState("localhost");
  const [port, setPort] = useState("19144");
  const [listenAddress, setListenAddress] = useState("127.0.0.1");
  const [passcode, setPasscode] = useState("");
  const [useProject, setUseProject] = useState(true);
  const [beaconTarget, setBeaconTarget] = useState("");
  const [beaconOutput, setBeaconOutput] = useState("");
  const [targetUuid, setTargetUuid] = useState("");
  const [reload, setReload] = useState(false);
  const [reloadDelay, setReloadDelay] = useState("100");
  const [reloadGlob, setReloadGlob] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // commands
  const [command, setCommand] = useState("");
  const [shortcuts, setShortcuts] = useState<Shortcut[]>(() => loadShortcuts(project?.root));
  const [cmdError, setCmdError] = useState<string | null>(null);
  // diagnostics
  const [showOnConnect, setShowOnConnect] = useState(() => localStorage.getItem(SHOW_ON_CONNECT) === "true");
  const [diagOpen, setDiagOpen] = useState(false);
  const [viewId, setViewId] = useState(LIVE);
  const [replayPath, setReplayPath] = useState("");
  const [replayError, setReplayError] = useState<string | null>(null);
  const diagRef = useRef<HTMLElement>(null);

  useEffect(() => {
    store.start();
  }, []);

  // the shortcuts of the project that is open now
  useEffect(() => setShortcuts(loadShortcuts(root ?? undefined)), [root]);
  const saveShortcuts = (next: Shortcut[]) => {
    setShortcuts(next);
    localStorage.setItem(shortcutsKey(root ?? undefined), JSON.stringify(next));
  };

  // "show diagnostics on connect": open the live view when a game connects
  const prev = useRef(status.state);
  useEffect(() => {
    if (prev.current !== "connected" && status.state === "connected" && showOnConnect) {
      setDiagOpen(true);
      setViewId(LIVE);
      diagRef.current?.scrollIntoView?.();
    }
    prev.current = status.state;
  }, [status.state]);

  const attach = async () => {
    setBusy(true);
    setError(null);
    const n = Number.parseInt(port, 10);
    const req: AttachRequest = {
      root: useProject && project ? project.root : null,
      mode,
      reloadOnChange: reload,
    };
    if (mode === "connect" && host.trim()) req.host = host.trim();
    if (mode === "listen" && listenAddress.trim()) req.listenAddress = listenAddress.trim();
    if (Number.isFinite(n) && port.trim() !== "") req.port = n;
    if (passcode) req.passcode = passcode;
    if (beaconTarget) req.beaconTarget = beaconTarget;
    if (beaconOutput.trim()) req.beaconOutput = beaconOutput.trim();
    if (targetUuid.trim()) req.targetModuleUuid = targetUuid.trim();
    if (reload) {
      const d = Number.parseInt(reloadDelay, 10);
      if (Number.isFinite(d)) req.reloadDelayMs = d;
      if (reloadGlob.trim()) req.reloadGlob = reloadGlob.trim();
    }
    try {
      store.resetLive();
      store.setStatus(await api.debugAttach(req));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const run = async (text: string, what: "command" | "shortcut") => {
    if (!text.trim()) {
      setCmdError(what === "shortcut" ? EMPTY_SHORTCUT : "Command cannot be empty.");
      return;
    }
    setCmdError(null);
    try {
      await api.debugCommand(text);
    } catch (e) {
      setCmdError(errorText(e));
    }
  };

  // profiler
  const [dir, setDirState] = useState(() => localStorage.getItem(`${CAPTURES_DIR}:${project?.root ?? ""}`) ?? "");
  const setDir = (v: string) => {
    setDirState(v);
    localStorage.setItem(`${CAPTURES_DIR}:${root ?? ""}`, v);
  };
  // another project has its own folder
  useEffect(() => setDirState(localStorage.getItem(`${CAPTURES_DIR}:${root ?? ""}`) ?? ""), [root]);
  const [captures, setCaptures] = useState<CaptureList | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [capturing, setCapturing] = useState(false);
  const [profError, setProfError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const dirArg = dir.trim() || null;
  const chosen = captures?.files.find((f) => f.name === selected);
  const refresh = (select?: boolean) =>
    api.debugCaptures(root, dirArg).then(
      (l) => {
        setCaptures(l);
        setProfError(null);
        if (select) setSelected(l.files[0]?.name ?? null);
        else setSelected((s) => (s && l.files.some((f) => f.name === s) ? s : null));
      },
      (e) => setProfError(errorText(e)),
    );
  // the list follows the folder as it is edited (and the project)
  useEffect(() => {
    if (!root) {
      setCaptures(null);
      return;
    }
    const t = setTimeout(() => refresh(), 250);
    return () => clearTimeout(t);
  }, [root, dirArg]);
  // a capture was written: it is listed and selected
  const written = store.capturesWritten.length;
  useEffect(() => {
    if (written > 0) {
      setCapturing(false);
      refresh(true);
    }
  }, [written]);
  useEffect(() => {
    if (!connected) setCapturing(false);
  }, [connected]);

  const toggleProfiler = async () => {
    setProfError(null);
    try {
      if (capturing) {
        // as upstream: the button turns back at once; the capture is listed when it arrives
        setCapturing(false);
        await api.debugProfilerStop(root, dirArg);
      } else {
        await api.debugProfilerStart();
        setCapturing(true);
      }
    } catch (e) {
      setProfError(errorText(e));
      setCapturing(false);
    }
  };

  const answer = async (p: Prompt, a: string | null): Promise<string | null> => {
    try {
      await api.debugPromptAnswer(p.id, a);
      store.dismissPrompt(p.id);
      return null;
    } catch (e) {
      return errorText(e);
    }
  };

  const openReplay = async () => {
    setReplayError(null);
    try {
      const r = await api.debugReplayOpen(replayPath.trim());
      store.addReplay(r.id, r.name, r.speed, r.paused);
      setViewId(r.id);
      setDiagOpen(true);
      setReplayPath("");
    } catch (e) {
      setReplayError(errorText(e));
    }
  };
  const closeReplay = async (id: string) => {
    await api.debugReplayClose(id).catch(() => {});
    store.removeReplay(id);
    if (viewId === id) setViewId(LIVE);
  };

  const view = store.view(viewId) ?? store.view(LIVE)!;
  const prompt = store.prompts[0];

  return (
    <section className="debug">
      <h2>Debug</h2>
      <div className="status-line" role="status" aria-label="Session status">
        <span className={`dot ${status.state}`} aria-hidden="true" />
        <strong>{STATE_TEXT[status.state]}</strong>
        {connected && (
          <span className="muted">
            {" "}
            Protocol {status.version}
            {status.target && <>, target {status.target}</>}
            {" ("}
            {[
              caps.supportsCommands && "commands",
              caps.supportsProfiler && "profiler",
              caps.supportsDebuggerRequests && "debugger requests",
            ]
              .filter(Boolean)
              .join(", ") || "no extras"}
            {")"}
          </span>
        )}
        {status.state === "listening" && status.listenAddr && (
          <span className="muted"> Listening on {status.listenAddr}. In the game, run /script debugger connect.</span>
        )}
      </div>

      <div className="card">
        <h3>Session</h3>
        <div className="grid2">
          <label>
            Mode
            <select value={mode} onChange={(e) => setMode(e.target.value as "connect" | "listen")}>
              <option value="connect">Connect to a listening game</option>
              <option value="listen">Listen for the game</option>
            </select>
          </label>
          {mode === "connect" ? (
            <label>
              Host
              <input value={host} onChange={(e) => setHost(e.target.value)} />
            </label>
          ) : (
            <label>
              Listen address
              <input value={listenAddress} onChange={(e) => setListenAddress(e.target.value)} />
            </label>
          )}
          <label>
            Port
            <input inputMode="numeric" value={port} onChange={(e) => setPort(e.target.value)} />
          </label>
          <label>
            Passcode
            <input type="password" autoComplete="off" value={passcode} onChange={(e) => setPasscode(e.target.value)} />
          </label>
          <label>
            Target module UUID
            <input placeholder="optional: the project's, or asked" value={targetUuid} onChange={(e) => setTargetUuid(e.target.value)} />
          </label>
          {project && (
            <label className="check">
              <input type="checkbox" checked={useProject} onChange={(e) => setUseProject(e.target.checked)} />
              Use the open project ({project.name}) for the target and source maps
            </label>
          )}
          {project && useProject && (
            <label>
              Project output
              <input placeholder="(the first output)" value={beaconOutput} onChange={(e) => setBeaconOutput(e.target.value)} />
            </label>
          )}
          {project && useProject && project.targets.length > 1 && (
            <label>
              Project target
              <select value={beaconTarget} onChange={(e) => setBeaconTarget(e.target.value)}>
                <option value="">(first dev target)</option>
                {project.targets.map((t) => (
                  <option key={t}>{t}</option>
                ))}
              </select>
            </label>
          )}
        </div>
        <details>
          <summary>Reload on source change</summary>
          <label className="check">
            <input type="checkbox" checked={reload} onChange={(e) => setReload(e.target.checked)} />
            Reload the game when a script changes
          </label>
          {reload && (
            <div className="grid2">
              <label>
                Delay (ms)
                <input inputMode="numeric" value={reloadDelay} onChange={(e) => setReloadDelay(e.target.value)} />
              </label>
              <label>
                Watch glob (relative to the project)
                <input placeholder="default: the project's scripts" value={reloadGlob} onChange={(e) => setReloadGlob(e.target.value)} />
              </label>
            </div>
          )}
        </details>
        <p className="muted">The game resumes when the debugger attaches: Beacon sets no breakpoints here.</p>
        <div className="row wrap">
          <button onClick={attach} disabled={busy || status.active}>
            {busy ? "Attaching..." : mode === "connect" ? "Attach" : "Listen"}
          </button>
          <button
            className="secondary"
            disabled={!status.active}
            onClick={async () => {
              try {
                store.setStatus(await api.debugDisconnect());
              } catch (e) {
                setError(errorText(e));
              }
            }}
          >
            Disconnect
          </button>
          <button
            className="secondary"
            disabled={!connected || !caps.supportsCommands}
            onClick={() => api.debugReload().catch((e) => setCmdError(errorText(e)))}
          >
            Reload
          </button>
        </div>
        {error && <p role="alert">{error}</p>}
      </div>

      <div className="card">
        <h3>Commands</h3>
        <form
          className="row"
          onSubmit={(e) => {
            e.preventDefault();
            run(command, "command");
          }}
        >
          <input aria-label="Command" placeholder="/say hello" value={command} onChange={(e) => setCommand(e.target.value)} />
          <button type="submit" disabled={!connected || !caps.supportsCommands}>
            Run command
          </button>
        </form>
        <h4>Command shortcuts</h4>
        <button className="secondary" onClick={() => saveShortcuts([...shortcuts, { id: `${Date.now()}-${Math.random()}`, command: "" }])}>
          Add Command Shortcut
        </button>
        {shortcuts.map((s, i) => (
          <div key={s.id} className="row shortcut">
            <input
              aria-label={`Shortcut ${i + 1}`}
              value={s.command}
              onChange={(e) => saveShortcuts(shortcuts.map((x) => (x.id === s.id ? { ...x, command: e.target.value } : x)))}
            />
            <button disabled={!connected || !caps.supportsCommands} onClick={() => run(s.command, "shortcut")} aria-label={`Run shortcut ${i + 1}`}>
              Run
            </button>
            <button className="secondary" onClick={() => saveShortcuts(shortcuts.filter((x) => x.id !== s.id))} aria-label={`Delete shortcut ${i + 1}`}>
              Delete
            </button>
          </div>
        ))}
        {cmdError && <p role="alert">{cmdError}</p>}
        <h4>Output</h4>
        <pre aria-label="Debug output" className="log">
          {store.output.length === 0
            ? "Nothing yet. Game prints and notices appear here."
            : store.output.map((l, i) => (
                <div key={i} data-level={l.level} data-kind={l.kind}>
                  {l.text.replace(/\n$/, "")}
                </div>
              ))}
        </pre>
      </div>

      <div className="card">
        <h3>Script profiler</h3>
        <label>
          Captures folder
          <input
            value={dir}
            disabled={!root}
            placeholder={root ? `${root}/.beacon/profiles` : "open a project to use captures"}
            onChange={(e) => setDir(e.target.value)}
          />
        </label>
        <p className="muted">Relative folders are inside the open project (no ..); an absolute folder is used as typed. Captures are .cpuprofile files: open one in your browser's developer tools or speedscope.</p>
        <div className="row wrap">
          <button onClick={toggleProfiler} disabled={!connected || !caps.supportsProfiler || !root}>
            {capturing ? "Stop Profiler" : "Start Profiler"}
          </button>
          {capturing && <span role="status" className="spinner">Profiling...</span>}
          <button className="secondary" onClick={() => refresh()} disabled={!root}>
            Refresh
          </button>
        </div>
        {profError && <p role="alert">{profError}</p>}
        {captures && captures.files.length > 0 && (
          <>
            <h4>Captures</h4>
            <ul className="captures" aria-label="Captures">
              {captures.files.map(({ name: f }) => (
                <li key={f} className={f === selected ? "selected" : undefined}>
                  <button className="link" aria-pressed={f === selected} onClick={() => setSelected(f)}>
                    {f}
                  </button>
                  <button
                    className="secondary"
                    aria-label={`Delete ${f}`}
                    onClick={async () => {
                      try {
                        await api.debugCaptureDelete(root, dirArg, f);
                        refresh();
                      } catch (e) {
                        setProfError(errorText(e));
                      }
                    }}
                  >
                    Delete
                  </button>
                </li>
              ))}
            </ul>
          </>
        )}
        {chosen && (
          <p className="path">
            <code>{chosen.path}</code>{" "}
            <button
              className="secondary"
              onClick={() => {
                navigator.clipboard?.writeText(chosen.path);
                setCopied(true);
              }}
            >
              {copied ? "Copied" : "Copy path"}
            </button>
          </p>
        )}
      </div>

      <section className="card" aria-label="Diagnostics" ref={diagRef}>
        <h3>Diagnostics</h3>
        <div className="row wrap">
          <button className="secondary" onClick={() => { setDiagOpen(true); setViewId(LIVE); }}>
            Show Live Diagnostics
          </button>
          <a href="#settings">Show Settings</a>
          <label className="check">
            <input
              type="checkbox"
              checked={showOnConnect}
              onChange={(e) => {
                setShowOnConnect(e.target.checked);
                localStorage.setItem(SHOW_ON_CONNECT, String(e.target.checked));
              }}
            />
            Show diagnostics when a game connects
          </label>
        </div>
        <form
          className="row"
          onSubmit={(e) => {
            e.preventDefault();
            if (replayPath.trim()) openReplay();
          }}
        >
          <input aria-label="Replay file" placeholder="Path to a .mcstats file" value={replayPath} onChange={(e) => setReplayPath(e.target.value)} />
          <button type="submit" className="secondary" disabled={!replayPath.trim()}>
            Open Diagnostic Replay
          </button>
        </form>
        {replayError && <p role="alert">{replayError}</p>}
        {diagOpen && (
          <>
            <div className="views" role="tablist" aria-label="Diagnostics views">
              {[...store.views.values()].map((v) => (
                <span key={v.id} className="view-chip">
                  <button
                    role="tab"
                    aria-selected={v.id === view.id}
                    className={v.id === view.id ? "active" : "secondary"}
                    onClick={() => setViewId(v.id)}
                    title={v.id}
                  >
                    {v.kind === "live" ? "Live" : v.name}
                  </button>
                  {v.kind === "replay" && (
                    <button className="secondary" aria-label={`Close ${v.name}`} onClick={() => closeReplay(v.id)}>
                      x
                    </button>
                  )}
                </span>
              ))}
            </div>
            <DiagnosticsView key={view.id} view={view} root={root} connected={connected} />
          </>
        )}
      </section>

      {prompt && <PromptDialog key={prompt.id} prompt={prompt} onDone={(a) => answer(prompt, a)} />}
    </section>
  );
}
