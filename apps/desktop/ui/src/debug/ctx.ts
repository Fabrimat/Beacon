// What a diagnostics tab gets from the screen: the view's statistics, the selected client and
// script plugin, and the few things it can ask the app to do.
import { useSyncExternalStore } from "react";
import { type DebugRequestResult, api, errorText } from "../api";
import type { StatStore } from "./model";

export interface TabCtx {
  stats: StatStore;
  /** The open project (exports go to its `.beacon/exports`); null without one. */
  root: string | null;
  /** The live session (replays have no game to ask). */
  live: boolean;
  client: string;
  plugin: string;
  runCommand: (command: string) => void;
  exportCsv: (name: string, headers: string[], rows: string[][]) => Promise<string>;
}

export type RequestTarget = "client" | "server";

const key = (request: string, target?: RequestTarget) => JSON.stringify([request, target]);

/**
 * The debugger requests of the Entity Systems and CPU profiler tabs: one in flight per request
 * name (a duplicate is ignored), and the latest answer per request and target.
 */
class RequestBoard {
  private inflight = new Map<string, RequestTarget | undefined>();
  private results = new Map<string, DebugRequestResult | { error: string }>();
  private subs = new Set<() => void>();
  private version = 0;

  subscribe = (f: () => void) => {
    this.subs.add(f);
    return () => this.subs.delete(f);
  };
  getSnapshot = () => this.version;
  private touch() {
    this.version++;
    this.subs.forEach((f) => f());
  }

  isInFlight(request: string) {
    return this.inflight.has(request);
  }

  result(request: string, target?: RequestTarget) {
    return this.results.get(key(request, target));
  }

  /** Resolves with the answer (also kept for `result`); null when this request is already in flight. */
  async send(request: string, args?: { target?: RequestTarget } & Record<string, unknown>) {
    if (this.inflight.has(request)) return null;
    const target = args?.target;
    this.inflight.set(request, target);
    this.touch();
    let out: DebugRequestResult | { error: string };
    try {
      out = await api.debugRequest(request, args);
    } catch (e) {
      out = { error: errorText(e) };
    }
    this.results.set(key(request, target), out);
    this.inflight.delete(request);
    this.touch();
    return out;
  }

  reset() {
    this.inflight.clear();
    this.results.clear();
    this.touch();
  }
}

export const requests = new RequestBoard();

export function useRequests(): RequestBoard {
  useSyncExternalStore(requests.subscribe, requests.getSnapshot);
  return requests;
}

/** The banner text of a request's outcome, as upstream words it. */
export function banner(
  r: DebugRequestResult | { error: string } | undefined,
  who: string,
  idle: string,
): { tone: "neutral" | "success" | "error"; title: string; message: string } {
  if (!r) return { tone: "neutral", title: `Waiting for ${who.toLowerCase()} response`, message: idle };
  if ("error" in r && !("status" in r)) return { tone: "error", title: `${who} error`, message: `Error: ${r.error}` };
  const d = r as DebugRequestResult;
  if (d.status === "ok") return { tone: "success", title: `${who} success`, message: d.response?.response_message ?? "Success" };
  return { tone: "error", title: `${who} failure`, message: `Failed: ${d.error ?? ""}` };
}
