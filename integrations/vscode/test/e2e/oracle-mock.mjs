// Mock faithfulness oracle: drives the OFFICIAL minecraft-debugger adapter (built by
// build-adapter.mjs) and `beacon debug dap` through the same DAP flow against the mock game
// (crates/debugger/examples/mock_game.rs, which listens like a game in `connect` mode), then
// diffs what each adapter answered and what each sent to the game.
// env: BEACON (beacon executable, default `beacon`), MOCK_GAME (default
//      ../../target/debug/examples/mock_game, `cargo build -p beacon-debugger --features mock
//      --example mock_game`), ORACLE_TIMEOUT (seconds per request, default 10).
// Exit code 0 when both adapters agree, 1 otherwise.
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createConnection } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, "../../../..");
const adapterJs = resolve(here, "../../.e2e/adapter.js");
const beacon = process.env.BEACON ?? "beacon";
const exe = process.platform === "win32" ? ".exe" : "";
const mockGame = process.env.MOCK_GAME ?? join(repo, "target/debug/examples", `mock_game${exe}`);
const timeoutMs = Number(process.env.ORACLE_TIMEOUT ?? 10) * 1000;
const VERSION = process.env.ORACLE_VERSION ?? "6";
const PLUGIN = "11111111-2222-3333-4444-555555555555";

const children = [];
const kill = () => children.forEach((c) => c.kill());

/** Spawns `cmd` and resolves with the number printed after `key=` on stdout. */
function spawnPort(cmd, args, key, opts = {}) {
  const ch = spawn(cmd, args, { stdio: ["ignore", "pipe", "pipe"], ...opts });
  children.push(ch);
  const port = new Promise((res, rej) => {
    let out = "";
    ch.stdout.on("data", (d) => {
      out += d;
      const m = new RegExp(`${key}=(\\d+)`).exec(out);
      if (m) res(Number(m[1]));
    });
    ch.on("exit", (c) => rej(new Error(`${cmd} exited (${c}) before printing ${key}`)));
    ch.on("error", rej);
  });
  return { ch, port };
}

/** Minimal DAP client over TCP. */
function dapClient(port) {
  const sock = createConnection(port, "127.0.0.1");
  sock.on("error", () => {});
  let seq = 1;
  let buf = Buffer.alloc(0);
  const pending = new Map();
  const events = [];
  const waiters = [];
  sock.on("data", (d) => {
    buf = Buffer.concat([buf, d]);
    for (;;) {
      const h = buf.indexOf("\r\n\r\n");
      if (h < 0) return;
      const len = Number(/Content-Length: (\d+)/i.exec(buf.subarray(0, h).toString())[1]);
      if (buf.length < h + 4 + len) return;
      const m = JSON.parse(buf.subarray(h + 4, h + 4 + len).toString());
      buf = buf.subarray(h + 4 + len);
      if (m.type === "response") pending.get(m.request_seq)?.(m);
      else if (m.type === "event") {
        events.push(m);
        waiters.splice(0).forEach((w) => w());
      }
    }
  });
  const req = (command, args) =>
    new Promise((res) => {
      const s = seq++;
      const t = setTimeout(() => res({ timeout: true, command }), timeoutMs);
      pending.set(s, (m) => {
        clearTimeout(t);
        res(m);
      });
      const j = JSON.stringify({ seq: s, type: "request", command, arguments: args });
      sock.write(`Content-Length: ${Buffer.byteLength(j)}\r\n\r\n${j}`);
    });
  const event = async (name) => {
    const end = Date.now() + timeoutMs;
    for (;;) {
      const i = events.findIndex((x) => x.event === name);
      if (i >= 0) return events.splice(i, 1)[0];
      if (Date.now() > end) return { timeout: true, event: name };
      await Promise.race([new Promise((r) => waiters.push(r)), new Promise((r) => setTimeout(r, 200))]);
    }
  };
  return { req, event, close: () => sock.destroy() };
}

/** What a DAP response says, without fields that legitimately differ. */
const answer = (r) => (r.timeout ? "NO RESPONSE" : { success: r.success, body: r.body ?? null, message: r.message ?? null });

async function runFlow(name, adapterPort, gamePort, gameLog, work) {
  const c = dapClient(adapterPort);
  const main = join(work, "main.js");
  const out = {};
  out.initialize = answer(await c.req("initialize", { adapterID: "minecraft-js", linesStartAt1: true, columnsStartAt1: true, pathFormat: "path" }));
  out.attach = answer(
    await c.req("attach", { type: "minecraft-js", request: "attach", mode: "connect", host: "127.0.0.1", port: gamePort, localRoot: work }),
  );
  out.initialized = (await c.event("initialized")).timeout ? "NO EVENT" : "ok";
  out.setBreakpoints = answer(await c.req("setBreakpoints", { source: { path: main }, breakpoints: [{ line: 3 }, { line: 2 }] }));
  out.setExceptionBreakpoints = answer(await c.req("setExceptionBreakpoints", { filters: [] }));
  out.configurationDone = answer(await c.req("configurationDone", {}));
  const stopped = await c.event("stopped");
  out.stopped = stopped.timeout ? "NO EVENT" : stopped.body;
  out.threads = answer(await c.req("threads", {}));
  const st = await c.req("stackTrace", { threadId: 1, startFrame: 0, levels: 20 });
  out.stackTrace = answer(st);
  // paths relative to the workspace: the two runs use different temp folders
  for (const f of out.stackTrace.body?.stackFrames ?? []) if (f.source?.path) f.source.path = relative(work, f.source.path);
  out.scopes = answer(await c.req("scopes", { frameId: 0 }));
  out.variables = answer(await c.req("variables", { variablesReference: 7 }));
  out.evaluate = answer(await c.req("evaluate", { expression: "count * 2", frameId: 0, context: "repl" }));
  // v7+ debugger request (custom DAP request); the game-side request_seq differs by design
  out.debuggerRequest = answer(await c.req("debugger-request", { request: "ping", args: { a: 1 } }));
  if (out.debuggerRequest.body?.request_seq !== undefined) delete out.debuggerRequest.body.request_seq;
  out.continue = answer(await c.req("continue", { threadId: 1 }));
  out.disconnect = answer(await c.req("disconnect", {}));
  c.close();
  await new Promise((r) => setTimeout(r, 300));
  // what reached the game (request_seq differs by design: upstream reuses the DAP seq)
  out.game = gameLog().map((m) => {
    if (m.request && typeof m.request === "object") delete m.request.request_seq;
    if (m.type === "debugger-request") delete m.request_seq;
    return m;
  });
  console.log(`--- ${name}\n${JSON.stringify(out, null, 1)}`);
  return out;
}

async function one(name, startAdapter) {
  const work = mkdtempSync(join(tmpdir(), `beacon-oracle-${name}-`));
  writeFileSync(join(work, "main.js"), "let a = 1;\nlet b = 2;\nlet c = a + b;\n");
  try {
    const game = spawnPort(mockGame, ["--listen", "0", "--version", VERSION, "--plugin", `Test Pack=${PLUGIN}`, "--stop", "main.js:3"], "MOCK_PORT");
    const log = [];
    let pendingLine = "";
    game.ch.stderr.on("data", (d) => {
      pendingLine += d;
      const lines = pendingLine.split("\n");
      pendingLine = lines.pop();
      for (const l of lines) if (l.trim().startsWith("{")) log.push(JSON.parse(l));
    });
    const gamePort = await game.port;
    const ad = startAdapter();
    const adapterPort = await ad.port;
    return await runFlow(name, adapterPort, gamePort, () => log, work);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

function diff(a, b, path = "") {
  if (JSON.stringify(a) === JSON.stringify(b)) return [];
  if (a && b && typeof a === "object" && typeof b === "object") {
    const keys = new Set([...Object.keys(a), ...Object.keys(b)]);
    return [...keys].flatMap((k) => diff(a[k], b[k], `${path}/${k}`));
  }
  return [`${path || "/"}: official=${JSON.stringify(a)} beacon=${JSON.stringify(b)}`];
}

async function main() {
  if (!existsSync(adapterJs)) throw new Error("run `node test/e2e/build-adapter.mjs` first");
  if (!existsSync(mockGame)) throw new Error(`mock game not built at ${mockGame}`);
  const official = await one("official", () => spawnPort(process.execPath, [adapterJs, "0"], "ADAPTER_PORT", { cwd: dirname(adapterJs) }));
  const ours = await one("beacon", () => spawnPort(beacon, ["debug", "dap", "--port", "0"], "DAP_PORT"));
  const d = diff(official, ours);
  if (d.length) {
    console.log(`DIFF (${d.length}):\n${d.join("\n")}`);
    process.exitCode = 1;
  } else console.log("SAME: both adapters agree");
}

main()
  .catch((e) => {
    console.error(`FAIL ${e.message}`);
    process.exitCode = 1;
  })
  .finally(() => {
    kill();
    setTimeout(() => process.exit(), 300);
  });
