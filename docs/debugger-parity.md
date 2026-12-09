# Debugger parity matrix and standalone design

Goal: Beacon works as a standalone Minecraft Bedrock script debugger, with feature parity with
the official VS Code extension "Minecraft Bedrock Debugger", and no VS Code required. This
document inventories every feature of the extension (where it lives upstream), says how Beacon
covers it and when, and records the design. Context: [ARCHITECTURE.md](ARCHITECTURE.md) 6.6 and
14.8, [BACKLOG.md](BACKLOG.md) B6.

- Upstream: [Mojang/minecraft-debugger](https://github.com/Mojang/minecraft-debugger), MIT,
  Copyright (C) Microsoft Corporation.
- Pinned reading: `ee78817a29386654348dc86719427aed1832c24e` (2026-02-05). The VS Code e2e in
  `integrations/vscode/test/e2e` still pins `c54af36` for the official adapter it runs (the
  oracle in the testing section); the two pins are independent.
- Paths in the matrix are relative to the upstream repository root.
- **Licensing.** Beacon reimplements the wire protocol and the behaviour from reading the
  source. It copies no code and no test fixtures (the upstream `test-source-maps` and `test/*.mcstats`
  are not reused; Beacon makes its own), so no MIT notice is needed. If code is ever ported,
  keep the Microsoft copyright header and add the MIT notice to `NOTICE` (ARCHITECTURE 6.6 and
  13).

Status values: `planned: PR n` (see the PR plan below), `n/a (reason)`. Nothing is built yet.

## 1. Parity matrix

Beacon names used below: `beacon-debugger` is the new crate `crates/debugger`; DAP is the Debug
Adapter Protocol; "REPL" is `beacon debug attach`; "app" is the desktop Debugger screen.

### 1.1 Attach configuration and config provider

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| Debug type and request | Type `minecraft-js`, request `attach` only (`package.json`, `src/session.ts` `attachRequest`). | DAP `attach` request accepts the same field names. Type string is irrelevant to a DAP client. | planned: PR 2 |
| `mode` | `connect` (default) or `listen` (`package.json`, `session.ts`). `listen`: the debugger is the server, the game connects (`/script debugger connect`, Bedrock client). `connect`: the game listens (BDS, `/script debugger listen`). | Same two modes and default. A failed attach (connect retries exhausted, listen error) is error 1004 "Failed to attach debugger to Minecraft." with the cause logged. | planned: PR 2 |
| `host` | Default `localhost` (`session.ts` `attachRequest`); only used by `connect`. | Same. | planned: PR 2 |
| `port` | Number; no default in the adapter, the initial config uses 19144 (`package.json`). Neither `port` nor `inputPort` gives error 1001 "invalid port". | Same error 1001 when `port` is missing or invalid, except when resolved from a Beacon project (`beaconTarget` / `beaconOutput` or `--project`), where it defaults to 19144 (the README's default port). The CLI `--port` defaults to 19144. | planned: PR 2 |
| `inputPort` | String; the config provider sets `${command:PromptForPort}` when `port` is absent, which runs the `extension.minecraft-js.getPort` input box (`src/config-provider.ts`, `src/extension.ts`). Parsed with `parseInt`. | A DAP client has no prompt: `inputPort` is accepted as a string port for config compatibility, never prompted. The REPL takes `--port`. | planned: PR 2 |
| `localRoot` | Normalised path of the scripts folder; base for relative paths when there is no source map, and for module maps. Provider default `${workspaceFolder}/scripts/` when absent (`config-provider.ts`, `package.json`). | Same field. When `beaconTarget` / `beaconOutput` is given, resolved from the debug mirror (below). With neither, defaults to `<cwd>/scripts`. | planned: PR 2 |
| `sourceMapRoot` | Folder with the `.map` files (or `.js` files with inline maps); enables source mapping (`session.ts`, `src/source-maps.ts`). | Same field. | planned: PR 2 |
| `generatedSourceRoot` | Folder of the emitted `.js`; defaults to `sourceMapRoot` (`source-maps.ts`). | Same field and default. | planned: PR 2 |
| `moduleMapping` | Object: module file name the game reports to a path of that module's `.js`; each gets its own source-map set rooted at `dirname(value)` and looked up by basename (`session.ts` `createModuleMap`, `mapStackFrames`). Used for modules shipped outside the pack. | Same semantics for stack traces and profiler captures. | planned: PR 2 |
| `targetModuleUuid` | Script module UUID from the pack manifest; kept only if it matches the UUID pattern, lowercased (`session.ts`, `src/utils.ts` `isUUID`). | Same. | planned: PR 2 |
| `passcode` | If set, used instead of prompting when the game requires one (`session.ts`). | Same field; no prompt in DAP (see handshake). | planned: PR 2 |
| `%localappdata%` expansion | Any top-level string arg that starts with `%localappdata%` (case-insensitive) is rewritten with `path.join(LOCALAPPDATA, rest)` (`session.ts` `resolveEnvironmentVariables`). | Same, from `LOCALAPPDATA`. If the variable is unset the session ends with a message naming the field. | planned: PR 2 |
| `launch` request | `launchRequest` is an empty stub: no launch, no response (`session.ts`). Declared `attach` configs only. | `launch` returns a clear error ("use attach"). Starting the game stays with the desktop app's Play. | n/a (not implemented upstream) |
| Default config provider | Fills `type`, `request` (`attach`), `name` ("Attach to Minecraft"), `localRoot`, and the port prompt, so F5 works without `launch.json` (`config-provider.ts`). | The DAP defaults above; `beacon debug-config` (existing) prints a full config for editors. | planned: PR 2 |
| Initial config and snippet | "Attach to Minecraft": connect, `localRoot` `${workspaceFolder}/scripts`, host localhost, port 19144 (`package.json` `initialConfigurations`, `configurationSnippets`). | `beacon debug-config --json` already prints the resolved config; PR 2 extends it with the new fields. | planned: PR 2 |
| `preLaunchTask` | Used in the README samples; VS Code feature, not the adapter's. | Editor concern. Beacon's own flow runs `beacon watch` or `beacon dev`. | n/a (editor feature) |
| Beacon project attach | Not upstream. | `beaconTarget` / `beaconOutput` (+ `project`) replace the roots: localRoot, sourceMapRoot, generatedSourceRoot and targetModuleUuid come from the debug mirror and the lockfile (ARCHITECTURE 6.6). Same for `beacon debug attach --project`. | planned: PR 2 |

### 1.2 Transport, framing, envelopes

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| Length-prefix framing | Each message is 8 lowercase hex digits plus `\n` (9 bytes), then the JSON, then `\n`; the length counts the JSON plus the trailing newline (`session.ts` `sendDebuggeeMessage`, `src/message-stream-parser.ts`). Reader takes 9 bytes, parses hex, reads that many bytes, `JSON.parse`. | `wire` module: same framing, incremental reader over a `Read`, writer behind a mutex. Rejects an unparsable prefix, and a length over a cap (decided in PR 2) instead of allocating blindly. | planned: PR 2 |
| Envelope: request | Adapter to game: `{"type":"request","request":{"request_seq":N,"command":"...","args":{...}}}`; `request_seq` is the DAP request seq (`session.ts` `makeRequestPayload`). | Same; the session keeps a pending map keyed by `request_seq`. | planned: PR 2 |
| Envelope: response | Game to adapter: `{"type":"response","request_seq":N,"body":...}` or with `"error"`; a response without a pending entry is ignored; an `error` logs "Debugee response error" and rejects (`session.ts` `handleDebugeeResponse`). | Same, with a request timeout (decided in PR 2) so a silent game cannot hang a DAP client. | planned: PR 2 |
| Envelope: event | Game to adapter: `{"type":"event","event":{"type":"<Name>",...}}` (`session.ts` `handleDebugeeEvent`). | Same. | planned: PR 2 |
| Adapter-to-game messages | Fire-and-forget messages have the shape `{"type":"<name>", ...}`: `protocol`, `resume`, `stopOnException`, `minecraftCommand`, `startProfiler`, `stopProfiler`, legacy `breakpoints` (`session.ts`, `breakpoints-legacy.ts`). | Typed message enum in `protocol`. | planned: PR 2 |
| Listen: socket | `net.Server.listen(port)`: all interfaces. The first connection closes the server (one session per listen). The game is the client (`session.ts` `listen`). | Listens on `127.0.0.1` by default; `listenAddress` / `--listen-address` opts in to other interfaces (remote devices). Deliberate deviation: upstream exposes the port on every interface. One connection, then the listener is closed. | planned: PR 2 |
| Connect: socket and retries | 3 attempts, 500 ms apart, then terminate with "failed to connect debugger" (`session.ts` `connect`, `_connectionRetryAttempts`, `_connectionRetryWaitMs`). | Same 3 x 500 ms. | planned: PR 2 |
| Socket close or error | Terminates the session (`TerminatedEvent`, notification "Session terminated, ...", status false) (`session.ts` `terminateSession`). | Same: DAP `terminated` event, REPL prints the reason and exits. | planned: PR 2 |
| Disconnect request | Closes the listening server and the socket, replies (`session.ts` `disconnectRequest`). | Same. | planned: PR 2 |
| Debug adapter hosting | The extension runs the adapter as a TCP DAP server on a random port inside the extension host (`src/server-debug-adapter-factory.ts`). | `beacon debug dap` (stdio) and `beacon debug dap --port N` (TCP on loopback). | planned: PR 2 |

### 1.3 Protocol versions and handshake

Protocol versions (`session.ts` `ProtocolVersion`): 1 initial; 2 adds `targetModuleUuid` to the
protocol event; 3 adds the plugin array (target selection); 4 the game may require a
passcode; 5 profiler captures (and the `minecraftCommand` shape change); 6 breakpoints as a
request the game can reject. The adapter implements 6.

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| `ProtocolEvent` | First event from the game: `type` `ProtocolEvent`, `version`, `plugins` (`name`, `module_uuid`), optional `require_passcode` (`session.ts` `handleProtocolEvent`). | `protocol` module parses it; everything else waits for it. | planned: PR 2 |
| Reply | Adapter sends `{"type":"protocol","version":<the game's version>,"target_module_uuid":...,"passcode":...}` (it echoes the game's version, not 6). Undefined fields are dropped by `JSON.stringify`. | Same, omitting absent fields. | planned: PR 2 |
| Version 1 and below | Terminates: "Downgrade Debugger Extension" (`session.ts` else branch). | Terminate with an error naming the version. | planned: PR 2 |
| Version above 6 | Terminates: "Upgrade Debugger Extension" (`session.ts`). | Terminate, naming the version and that Beacon supports up to 6. | planned: PR 2 |
| Version 2 | Completes with no target and no passcode. | Same. | planned: PR 2 |
| Version 3 to 6 | Passcode step, then plugin handling (next rows). | Same. | planned: PR 2 |
| `require_passcode` | If required: `passcode` arg, else an input box "Enter Passcode" (`session.ts` `promptForPasscode`). | Config `passcode`, else the DAP session ends asking for `passcode`; the REPL prompts on its TTY (hidden input). | planned: PR 2 |
| No plugins (diagnostics-only) | Empty or missing `plugins`: warning, connection completes with no target; debugging unavailable, stats still work (`session.ts`). | Same; the source-path checks and target are skipped. | planned: PR 2 |
| Target selection | `targetModuleUuid` valid and in the list: use it. In the list but not matching: warn, prompt. Exactly one plugin and no uuid: use it. Several and no uuid: warn, prompt (quick pick "Choose the Minecraft Add-On to debug", label = name, detail = uuid). Cancel: terminate "could not determine target". UUID compare is case sensitive against the lowercased arg (`session.ts`). | No quick pick in DAP: `targetModuleUuid` / `beaconTarget`, else the single plugin, else the session ends listing every plugin (name + uuid) so the user can set `targetModuleUuid`. The REPL offers a numbered choice on its TTY. | planned: PR 2 |
| Capabilities | `supportsCommands` from version 4, `supportsProfiler` from 5, `supportsBreakpointsAsRequest` from 6 (`session.ts` `getMinecraftCapabilities`). | Same flags, exposed to the REPL, the DAP custom requests and the app. | planned: PR 2 |
| Connection complete | Sends the reply, runs the source path checks (only with a target), builds source maps and the breakpoint handler, starts the file watcher, emits DAP `InitializedEvent`, optionally opens the diagnostics view (`session.ts` `onConnectionComplete`). | Same order. | planned: PR 2 |
| `configurationDone` | Sends `{"type":"resume"}`: the game pauses after the attach until the client has sent breakpoints and exception filters (`session.ts`). | Same; the REPL sends it after its initial setup (`resume` is implicit on `attach` start). | planned: PR 2 |

### 1.4 DAP surface

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| Capabilities | `supportsConfigurationDoneRequest`; exception filter `exceptions` labelled "All Exceptions", default off (`session.ts` `initializeRequest`). Lines and columns start at 1. | Same capabilities and 1-based positions. | planned: PR 2 |
| Exceptions | `setExceptionBreakpoints`: sends `{"type":"stopOnException","stopOnException":<filters non-empty>}` (`session.ts`). | Same; REPL `exceptions on/off`. | planned: PR 2 |
| Threads | The game sends `StoppedEvent` and `ThreadEvent` with `reason` and `thread`; the adapter tracks a set (removed on `exited`) and forwards the DAP event; `threads` returns `thread 0x<hex id>` (`session.ts`). | Same. | planned: PR 2 |
| `stackTrace` | Forwarded to the game as a request; frames `{id,name,filename,line,column}` mapped through source maps (module maps first); on a lookup error the frame has the name only; `totalFrames` = count (`session.ts` `stackTraceRequest`, `mapStackFrames`). | Same, including the name-only fallback. | planned: PR 2 |
| `scopes` | Forwarded; maps `{name,reference,expensive}` to DAP scopes (`session.ts`). | Same. | planned: PR 2 |
| `variables` | Forwarded; `{name,value,type,variablesReference,indexedVariables}`; the type is set on the variable (shown on hover) (`session.ts`). | Same. | planned: PR 2 |
| `evaluate` | Forwarded; the body is returned as is. Used by watches and hover. The README says immediate mode (a debug console that runs code) and changing variables are unsupported (`session.ts`, `README.md`). | Same: no `setVariable`, no REPL-style code execution; `evaluate` is forwarded for watch and hover. REPL `eval <expr>` uses the same request. | planned: PR 2 |
| Execution control | `continue`, `pause`, `next`, `stepIn`, `stepOut` are forwarded and the game body is returned (`session.ts`). | Same; REPL `c`, `p`, `n`, `s`, `o`. | planned: PR 2 |
| `breakpointsClearedFromFileDelete` | Custom request. VS Code does not send `setBreakpoints` when a file is deleted, so the extension watches `onDidChangeBreakpoints`, and for removed breakpoints of a file that no longer exists sends this request, which re-runs the handler with an empty list (`src/extension.ts` `handleBreakpointChanges`, `session.ts` `customRequest`). | Custom request kept with the same name and arguments (`source.path`) for VS Code parity; the REPL clears breakpoints of deleted files itself. | planned: PR 2 |
| Source breakpoints (`setBreakpoints`) | See 1.5. | See 1.5. | planned: PR 2 |
| Log output | `LogOutputEvent` carries internal logs (connect attempts, roots, source-map findings) and game prints (`session.ts` `log`). | DAP `output` events (category from the level); the REPL prints to stdout. | planned: PR 2 |
| `PrintEvent` | Game print: `message`, `logLevel`. Each `(file.js:N)` match of `\(([a-zA-Z0-9_\-./\\ ]+\.js):(\d+)\)` is looked up (column 0) and rewritten to `(./relative/file.ts:LINE) (file.js:N)`, relative to the workspace when possible; lookup errors are ignored; the output ends with one newline (`session.ts` `handlePrintEvent`). | Same rewrite, relative to the project root (or the DAP `localRoot` parent). | planned: PR 2 |
| `NotificationEvent` | Game notification: `message`, `logLevel`; shown as an info, warning or error popup (`session.ts` `showNotification`). | Info/warn/error: DAP `output` events with the category set; the app shows a toast; the REPL prints. | planned: PR 2 |
| Notifications from the adapter | "Listening for debugger connections on port", "Success! Debugger is now connected.", "Session terminated, ...", "Source maps enabled", and the source-path warnings (`session.ts`). | Same texts as log lines (no popups in DAP). | planned: PR 2 |
| Dedicated server and client scenarios | README: Bedrock client uses `listen`; BDS uses `connect` after `script debugger listen` (`README.md`). | Both modes tested against the mock and in the in-game test below. | planned: PR 2 |

### 1.5 Breakpoints

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| v6 request | For each `setBreakpoints`: cache the breakpoints per source path; map them to the generated file; add the cached breakpoints of every other source that maps to the same generated file; sort by generated line; send request `setBreakpoints` with `args` `{path: <generated path, forward slashes, relative to generatedSourceRoot (or localRoot without maps)>, breakpoints: [lines]}` (columns are dropped, lines only); an empty list removes the cache entry (`src/breakpoints.ts`). | `breakpoints` module, same algorithm. | planned: PR 2 |
| v6 response | Body `{breakpoints:[{verified}]}`; validated; the count must equal what was sent, else error; only the primary source's breakpoints are returned, `verified` from the game, unverified ones get the message "Breakpoint could not be set, source unknown to MC." (`breakpoints.ts`). | Same checks; errors become DAP error 1002 "Failed to set breakpoints for <path>"; the delete-file request fails with 1002 "Failed to clear breakpoints for <path>". | planned: PR 2 |
| Legacy (version below 6) | Fire-and-forget message per generated file, rebuilt from every cached source each time: `{"type":"breakpoints","breakpoints":{"path":<generated>,"breakpoints":[{"line":N,"column":0}] or omitted to clear}}`; the DAP response is an empty body (no `verified`) (`src/breakpoints-legacy.ts`). | Same messages. Because the game never confirms, the DAP response marks each requested breakpoint `verified: true` (a client needs the array); assumption, noted here. | planned: PR 2 |
| Handler choice | v6 handler when `supportsBreakpointsAsRequest`, else legacy (`session.ts`). | Same. | planned: PR 2 |
| Before connect | `setBreakpoints` before the handler exists throws. | DAP error response; the REPL queues breakpoints given before the handshake and sends them after `Initialized`. | planned: PR 2 |
| Position mapping | Original to generated via source map `generatedPositionFor` with bias fallback; no map: the position as is; unmapped line becomes 0 (`breakpoints.ts`, `source-maps.ts`). | Same. | planned: PR 2 |

### 1.6 Source maps

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| External maps | All `*.map` under `sourceMapRoot`, recursive, read lazily on first use and cached (`src/source-maps.ts` `SourceMapCache`). | `sourcemap` module with its own VLQ decoding (or a small permissive crate, decided in PR 2). | planned: PR 2 |
| Inline maps | When no `.map` exists under `sourceMapRoot`, load every `.js` there and decode the `//# sourceMappingURL=data:application/json;...base64,<data>` comment; `file` is set to the `.js` basename; a `.js` without the comment is an error (`source-maps.ts`, `session.ts` `checkSourceFilePaths`). | Same fallback. | planned: PR 2 |
| `file` default | A map without `file` uses its own name without `.map` (`source-maps.ts`). | Same. | planned: PR 2 |
| Generated path | `resolve(dirname(map), file)` made relative to `generatedSourceRoot` (default `sourceMapRoot`) and given to the game with forward slashes (`source-maps.ts`). | Same. | planned: PR 2 |
| Absolute vs relative `sources` | Relative: resolved against the map's folder. Absolute: kept, and later lookups use the absolute path (`preferAbsolute`). Lookups are keyed by normalised absolute path (Windows drive letter upper-cased) (`source-maps.ts`, `src/utils.ts`). | Same, including the drive-letter rule. | planned: PR 2 |
| Many sources, one file | Several originals may map to one generated file; the first map registered wins for generated-to-original lookups (`source-maps.ts`). | Same. | planned: PR 2 |
| Bias fallback | Starts at least-upper-bound; if no result, tries greatest-lower-bound, and if that works it becomes the new default ("sticky"); both directions (`source-maps.ts`). | Same. | planned: PR 2 |
| No source map | Original to generated: path relative to `localRoot`; generated to original: `resolve(localRoot, source)` (`source-maps.ts`). With `sourceMapRoot` set but no map for a file: generated path relative to `localRoot`, position as is; reverse lookup throws. | Same. | planned: PR 2 |
| Load errors | Missing `sourceMapRoot`: "Failed to load source maps, invalid path sourceMapRoot"; other failures wrap the internal error (`source-maps.ts`). | Same messages as log lines. | planned: PR 2 |
| Source path checks at connect | Only with a target. Logs roots; with `sourceMapRoot`: "Source maps enabled", looks for `.map` (else inline mode), for `.js` when inline (warn), for `.js` under `generatedSourceRoot` (warn). Without `sourceMapRoot`: "Source maps disabled", warns if no `.js` under `localRoot`, and warns if `.ts` files are present but no `sourceMapRoot` (`session.ts` `checkSourceFilePaths`). | Same checks and warnings. | planned: PR 2 |
| Source-map file watcher | Watches `sourceMapRoot/**/*.{map,js}` (or the reload glob / `localRoot/**/*.js`, below); on any create, change or delete, after the delay, clears the source-map cache (`session.ts` `createSourceMapFileWatcher`). | `notify`-style watcher or polling (decided in PR 3; if a crate is added it must be permissive). Beacon already knows when a build rewrote the mirror. | planned: PR 3 |

### 1.7 Reload, commands, settings

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| `reloadOnSourceChanges.enabled` | Setting, default false. When on, a source change triggers `say §aPerforming Auto-Reload` then `reload` as game commands (`package.json`, `session.ts`). | `reloadOnSourceChange` DAP attach option and `--reload-on-change` for the REPL; same two commands. | planned: PR 3 |
| `reloadOnSourceChanges.delay` | Milliseconds, default 100, minimum 0; debounce: each change restarts the timer (`package.json`, `session.ts`). | `reloadDelayMs`, same default and debounce. | planned: PR 3 |
| `reloadOnSourceChanges.globPattern` | Default empty. When set and reload is enabled: watch workspace-folder files matching the glob (first workspace folder). Else `sourceMapRoot/**/*.{map,js}`; else (reload on) `localRoot/**/*.js` (`session.ts`). | `reloadGlob`, relative to the project root. | planned: PR 3 |
| `showDiagnosticViewOnConnect` | Setting, default false: opens the live diagnostics view when connected (`package.json`, `session.ts`). | App setting: open the Debugger screen's diagnostics tab on connect. | planned: PR 4 |
| Command "Minecraft Reload" | `minecraft-debugger.minecraftReload`: sends the `reload` game command; keybinding `ctrl+shift+r` while debugging a js or ts editor. With no active session it shows an error (but still emits) (`package.json`, `src/extension.ts`). | DAP custom request `reload`; REPL `reload`; app button. No keybinding in Beacon (editors own that). | planned: PR 2 |
| Command "Minecraft Run Command" | `minecraft-debugger.runMinecraftCommand`, enabled in debug mode: input box, error "No command provided." when empty, re-checks the session (`src/extension.ts`). | DAP custom request `runCommand` `{command}`; REPL `cmd <text>`; app input. Empty command is an error. | planned: PR 2 |
| `minecraftCommand` message | Version below 5: `{"type":"minecraftCommand","command":"<text>","dimension_type":"overworld"}`. Version 5 and above: `{"type":"minecraftCommand","command":{"command":"<text>","dimension_type":"overworld"}}` (`session.ts` `onRunMinecraftCommand`). | Same shapes; the command is refused when `supportsCommands` is false (version below 4). | planned: PR 2 |
| Command "Show Live Stats" | `minecraft-debugger.liveDiagnostics`: opens the live diagnostics panel (`package.json`, `extension.ts`). | App: Debugger screen, Diagnostics tab. REPL `stats` prints a summary. | planned: PR 3 (stats in crate and REPL), PR 4 (app) |
| Command "Open Stats Replay" | `minecraft-debugger.replayDiagnostics`: file dialog filtered to `.mcstats`; error "No file selected."; opens a replay panel (`extension.ts`). | App: open file dialog; CLI `beacon debug replay <file> [--speed HZ]` (headless, prints stat updates); the app is the interactive replay UI; see 1.10. | planned: PR 3 (crate and REPL), PR 4 (app) |
| Command `getPort` | `extension.minecraft-js.getPort`: input box for the port (`extension.ts`). | n/a: no prompts in DAP; `--port` in the CLI. | n/a (VS Code prompt) |
| Extension activation | `onDebug`, `onCommand:extension.minecraft-js.getPort`; viewsContainer "Minecraft Debugger" (`package.json`). | n/a (VS Code packaging). | n/a (VS Code packaging) |
| Breakpoints language | Contributes breakpoints for `javascript` (`package.json`). | Editor concern. | n/a (VS Code packaging) |

### 1.8 Home panel

Upstream: `src/panels/home-view-provider.ts`, `webview-ui/src/home_panel/**`.

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| Status | Green or grey dot: "Minecraft Connected" / "Minecraft Disconnected"; queried on load (`controls/StatusSection.tsx`, message `request-debugger-status`). | App Debugger screen header; REPL prompt shows state. | planned: PR 4 |
| Capability flags | `supportsCommands`, `supportsProfiler` pushed with the status (`home-view-provider.ts` `setDebuggerStatus`). | Same flags on the app event. | planned: PR 4 |
| Actions section | Buttons "Show Live Diagnostics", "Open Diagnostic Replay", "Show Settings" (`controls/GeneralSection.tsx`). | App buttons; settings are the app's settings page. | planned: PR 4 |
| Command shortcuts | "Add Command Shortcut"; each is a text field plus Run (disabled unless connected and `supportsCommands`) and Delete; an empty command shows "Minecraft Command Shortcut can not be empty."; the list is stored in the webview state with the captures path (`controls/CommandSection.tsx`, `handlers/CommandHandlers.tsx`, `App.tsx`). | Same, stored per project in the app's settings (survives restarts). | planned: PR 4 |
| Profiler section | Captures path field plus Browse (folder dialog); Start Profiler / Stop Profiler toggle, disabled unless connected, `supportsProfiler` and a path is set; spinner while capturing; capturing flag reset on disconnect (`controls/ProfilerSection.tsx`, `handlers/ProfilerHandlers.tsx`). | Same. | planned: PR 4 |
| Capture list | Lists `.cpuprofile` files of the path, newest name first, refreshed on path change, new capture (which is auto-selected) and delete; click opens the file; Delete unlinks it (`home-view-provider.ts`, `ProfilerHandlers.tsx`). | Same; "open" reveals or opens the file with the system handler. | planned: PR 4 |

### 1.9 Profiler

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| Start | Message `{"type":"startProfiler","profiler":{"target_module_uuid":<target>}}` (`session.ts` `onStartProfiler`). Needs version 5. | `startProfiler` DAP custom request, REPL `profiler start`. | planned: PR 3 |
| Stop | Message `{"type":"stopProfiler","profiler":{"captures_path":<folder>,"target_module_uuid":<target>}}` (`session.ts` `onStopProfiler`). | `stopProfiler` `{capturesPath}`, REPL `profiler stop <dir>`. | planned: PR 3 |
| `ProfilerCapture` event | `capture_base_path`, `capture_data` (base64 of a cpuprofile JSON) (`session.ts` `handleProfilerCapture`). | `profiler` module. | planned: PR 3 |
| JS capture file | Writes the decoded data to `<capture_base_path>/Capture_<ISO time with ":" as "-">_JS.cpuprofile`; failures notify "Failed to write to temp file" (`session.ts` `writeProfilerCaptureToFile`). | Same file name. | planned: PR 3 |
| TS capture file | Parses the JSON; for each entry of `$vscode.locations` (`callFrame`, `locations[0]`) maps `callFrame.url` at `lineNumber - 1`, `columnNumber` through source maps (module maps by `url`); rewrites `callFrame` and `locations[0]` (line, column, `source.path`, `source.name` = last path segment split on backslash); then every node whose `callFrame.functionName` matches a rewritten one (keyed by name, last wins) gets that frame. If nothing was rewritten, no TS file. Writes `Capture_<time>_TS.cpuprofile` (`src/profiler-utils.ts`). | Same output. A capture without `$vscode.locations` yields only the JS file (upstream would throw on it). The name-collision behaviour is kept for output parity. | planned: PR 3 |
| Open result | Opens the TS file if written, else the JS file, in the editor (`session.ts`). | Returns both paths to the caller; the app opens the TS file; the REPL prints the paths. | planned: PR 3 |
| Viewing | VS Code opens `.cpuprofile` with its built-in flame chart viewer. | Beacon writes standard `.cpuprofile` files that other viewers (browser devtools, speedscope) open; no viewer in the app (note for PR 4). | n/a (viewer is the editor's; format kept) |

### 1.10 Diagnostics panel, stats and replay

Upstream: `src/stats/stats-provider.ts`, `src/stats/replay-stats-provider.ts`,
`src/panels/minecraft-diagnostics.ts`, `webview-ui/src/diagnostics_panel/**`. Needs a game
that sends statistics (README: 1.21.10 or above); the extension sends no subscribe message,
the game pushes `StatEvent2`.

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| `StatEvent2` model | Event `{type:"StatEvent2", tick, stats:[{name, values?, children?, should_aggregate}]}`; `values` are numbers or strings, the last is this tick's, earlier ones are previous ticks (`stats-provider.ts` `StatMessageModel`, `StatDataModel`). | `stats` module: same model, serde. | planned: PR 3 |
| Flattening | Depth first. `id` = lowercased `name`; `full_id` = parent `full_id` + `_` + `id`; each stat carries `parent_name`, `parent_id`, `parent_full_id`, `tick`, `values` (default `[]`) (`StatsProvider._fireStatUpdated`). | Same ids, since tab rules key off them. | planned: PR 3 |
| Aggregation | When `should_aggregate` is true, the children are not emitted; one extra stat with `id` `consolidated_data`, `full_id` `<...>_consolidated_data`, and `children_string_values` is emitted: for each child with values, `[name, string]` for a non-empty string first value, `[name, number]` for one number, `[name, v0, v1, ...]` for several numbers (`StatsProvider.aggregateData`). | Same. | planned: PR 3 |
| Message to the UI | Per stat: `{type:"statistic-updated", should_aggregate, values, children_string_values, id, name, group_name, group (parent id), full_id, group_full_id, time (tick)}`; replay also posts `{type:"speed-updated", speed}` and `{type:"pause-updated", paused}` (`panels/minecraft-diagnostics.ts`). A chart expands `values[i]` at tick `time - (n - 1 - i)`, applies a scalar, and keeps a tick window (`StatisticResolver.tsx`). | Same event model to the app (Tauri events); the app owns windows and scaling. | planned: PR 4 |
| Panel identity | One panel per stats source (id: `minecraftDiagnosticsLive` for live, the file path for a replay); reveals the existing one; title `Minecraft Diagnostics - [Live]` or `[<file name>]` (`minecraft-diagnostics.ts` `render`). | One Diagnostics tab for live, one per opened replay. | planned: PR 4 |
| Plugin selection box | "Script Plugin" dropdown filled from stats whose group is `handle_counts` (first one auto-selected); used by the two scripting tabs (`controls/StatGroupSelectionBox.tsx`, `App.tsx`). | Same. | planned: PR 4 |
| Client selection box | "Client" dropdown filled from stats whose group is `client_stats`; used by the two client tabs. | Same. | planned: PR 4 |
| Tab: World | Server. `entities` (parent empty): line chart "Entities", 30 s window. `chunks`: stacked line "Chunks Loaded", one series per nested child (for example a dimension's `ticking`, `loaded`, `loading`), 60 s (`prefabs/tabs/World.tsx`). | Same. | planned: PR 4 |
| Tab: Server - Memory | Server. `app_memory`: `used`, `free`; `runtime_memory`: `allocated`, `used`; four line charts in MB (bytes / 1e6), centred Y axis, 60 s (`ServerMemory.tsx`). | Same. | planned: PR 4 |
| Tab: Server - Timings | Server. `server_tick_timings`: `level_tick`, `script_tick`, `script_job_tick` as a stacked line in ms (microseconds / 1000) with a 50 ms target line, 10 s; `commands` (all children) stacked line "Commands Run", 10 s (`ServerTiming.tsx`). | Same. | planned: PR 4 |
| Tab: Server - Packets | Server. `packets`: `received` and `sent` line charts, 15 s; stacked bars per packet type from every stat whose parent matches `networking_packets_details_.*`, ids `received` and `sent`, zero values ignored, series named by the parent (`ServerPackets.tsx`). | Same. | planned: PR 4 |
| Tab: Server - Bandwidth | Server. `packets`: `received_bytes`, `sent_bytes`, line charts in KB, 15 s (`ServerBandwidth.tsx`). | Same. | planned: PR 4 |
| Tab: Server - Scripting Handle Counts | Server script (plugin box). `handle_counts_<plugin>`, id `entity`: absolute line "Entity Handles" and a difference line "Entity Changes" (mirrored Y axis), 30 s (`ServerScriptHandleCounts.tsx`). | Same. | planned: PR 4 |
| Tab: Server - Scripting Subscriber Counts | Server script (plugin box). `fine_grained_subscribers_<plugin>`, all children, stacked bars "Signal Subscribers", 15 s; a signal whose only value is 0 is hidden until it has been non-zero once (`ServerScriptSubscriberCounts.tsx`). | Same. | planned: PR 4 |
| Tab: Client - Timings | Client (client box). `<client>_client_frame_timings`: `avg_fps` line "FPS"; stacked line "Frame Timings" of `avg_server_simtick_time`, `avg_client_simtick_time`, `avg_begin_frame_time`, `avg_input_time`, `avg_render_time`, `avg_end_frame_time` in ms (microseconds / 1000), 10 s, with readable labels (`ClientTiming.tsx`). | Same. | planned: PR 4 |
| Tab: Client - Memory | Client (client box). `<client>_client_memory`: a table (Area, "Memory Usage (MB)") and a stacked line, MB, 10 s (`ClientMemory.tsx`). | Same. | planned: PR 4 |
| Tab: Global Dynamic Properties | Server. Stat whose parent matches `dynamic_property_values*`, id `consolidated_data`: a table of `children_string_values` (`DynamicProperties.tsx`, `controls/MinecraftDynamicPropertiesTable.tsx`). The `dynamic_properties` stats (for example `total_memory_used`, `save_velocity`) are in the stream but no tab charts them. | Same table. | planned: PR 4 |
| Tab: Editor Network Stats | Server. `editor_network_stats`, id `consolidated_data`: multi-column table, columns "Packet Type", "Sent Count", "Received Count", "Min Size", "Max Size", default sort by "Sent Count", 15 s, packet names not prettified (`EditorNetworkStats.tsx`, `controls/MinecraftMultiColumnStatisticTable.tsx`). | Same. | planned: PR 4 |
| Chart kinds | Line, stacked line, stacked bar, single-value table, multi-column table, dynamic properties table; Y axis `Absolute`, `Centered` or `Mirrored`; resolvers absolute, difference, nested, parent-name; value scalar and tick range (`controls/*`, `StatisticResolver.tsx`). | App charts with the same resolvers (a React chart library chosen in PR 4; permissive licence). | planned: PR 4 |
| Terminal summary | None upstream. | REPL `stats`: latest values of the key stats (tick time, entities, memory, packets). | planned: PR 3 |
| `.mcstats` format | Text, one record per line. Optional first line is a header JSON `{"encoding":"utf8"}` or `{"encoding":"base64-gzip"}` (an empty or unknown encoding is plain text); if the first line has a truthy `tick` it is data (no header). With `base64-gzip` every later line is base64 of gzip of one `StatEvent2` JSON (`replay-stats-provider.ts` `_onReadNextLineFromReplayStream`). Parse failures notify "Failed to parse replay header." / "Failed to decode replay data." / "Failed to process replay data.". | `stats` module reader and writer; unit tests on files Beacon makes itself. | planned: PR 3 |
| Replay clock | Tick-paced: simulated tick seeded from the first record; every 1000/f ms the head record is applied only if its `tick` equals the simulated tick, then the tick increments. Default 20 Hz, 5 to 160 Hz; the stream is read with backpressure (pause above 512 pending lines, resume below 256). Upstream stalls if a gap appears in the tick numbers (reading of the code); Beacon jumps to the next record's tick. | Same, with the gap fix (a deliberate improvement; covered by a test). | planned: PR 3 |
| Replay controls | Opens paused; play (`resume`: starts the stream on first use), pause, restart (stop, reset and reload the view), faster (x2, max 160), slower (/2, min 5), speed set from a number clamped 5 to 160; the view shows the speed as `<n>hz` (`replay-stats-provider.ts`, `ReplayControls.tsx`, `minecraft-diagnostics.ts` messages `restart`, `pause`, `resume`, `slower`, `faster`, `speed`). | Same controls in the app; `beacon debug replay <file> [--speed HZ]` plays the file headless and prints stat updates (speed clamped 5 to 160, default 20); the app is the interactive replay UI with these controls. | planned: PR 3 (crate, REPL), PR 4 (app) |
| Replay results | `start()` resolves with counts of lines read and events sent (used by the upstream tests). | Same counts returned by the crate API. | planned: PR 3 |

### 1.11 Setup, loopback and server settings

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| UWP loopback exemption, Bedrock | The Store app cannot reach localhost until exempted: `CheckNetIsolation.exe LoopbackExempt -a -p=S-1-15-2-1958404141-86561845-1752920682-3514627264-368642714-62675701-733520436` (`README.md`). | Documented in the in-game test below; `beacon doctor` may check it later (not committed). | planned: docs in PR 1 (this file), automation not planned |
| UWP loopback exemption, Preview | Same command with `S-1-15-2-424268864-5579737-879501358-346833251-474568803-887069379-4040235476` (`README.md`). | Documented below. | planned: docs in PR 1 |
| UWP loopback exemption, Education | Not in the upstream README: no SID is given. | Not documented with a SID. The in-game test says to verify on a machine with Education (for example by listing exemptions with `CheckNetIsolation.exe LoopbackExempt -s` and the package name) before relying on it. Do not invent one. | n/a (no SID upstream; verify in game) |
| BDS `allow-outbound-script-debugging` | `true` or `false`, default false: enables the `/script debugger connect` command (`README.md`). | Documented; not set by Beacon tooling today. | planned: docs in PR 1 |
| BDS `allow-inbound-script-debugging` | `true` or `false`, default false: enables `/script debugger listen` and opening a port (`README.md`). | Documented; needed for `connect` mode. | planned: docs in PR 1 |
| BDS `force-inbound-debug-port` | Number: locks the inbound port, sets the default, and blocks a different port in `/script debugger listen` (`README.md`). | Documented. | planned: docs in PR 1 |
| BDS other properties | `script-debugger-auto-attach=listen`, `script-debugger-auto-attach-timeout`, `script-debugger-listen-address`, `script-debugger-passcode` (verified against BDS 1.26.52.3, ARCHITECTURE 14.4). Not in the extension README. | Documented in ARCHITECTURE 14.4; the passcode ties to the handshake above. | planned: docs in PR 1 (already in 14.4) |
| Game command: connect | `/script debugger connect` (the README shows the bare form; the game answers "Debugger connected to host") (`README.md`). | Used with `beacon debug attach --mode listen`. | planned: docs in PR 1 |
| Game command: listen | `/script debugger listen <port>` on a BDS console; answer "Debugger listening" (`README.md`). | Used with `--mode connect`. | planned: docs in PR 1 |
| Default port | 19144 (`README.md`, `package.json`). | Default for both modes. | planned: PR 2 |
| Source layout guidance | Open the pack's folder; `localRoot` points at the folder holding the pack's scripts; TypeScript projects set `sourceMapRoot` and `generatedSourceRoot` (`README.md`). | The debug mirror makes this automatic (ARCHITECTURE 14.4). | planned: PR 2 |
| Release and CI | Semantic release, vitest, eslint (`package.json`, `release.config.js`). | n/a. | n/a (upstream packaging) |
| Telemetry | None found in the sources read. | None (ARCHITECTURE 1). | n/a |

## 2. Beacon design

**Crate.** New `crates/debugger` (package `beacon-debugger`): std threads, `serde_json`, no
async runtime. It depends on `beacon-engine` only for project resolution (the debug mirror and
the lockfile); there is no network code in the engine. Modules:

- `wire`: framing (1.2).
- `protocol` / `session`: the handshake, requests and events, capabilities, thread tracking.
- `breakpoints`: v6 request handler and the legacy handler (1.5).
- `sourcemap`: loading, lookups, bias fallback, inline maps (1.6).
- `dap`: the DAP server (Content-Length framing over stdio or TCP).
- `stats`: the `StatEvent2` model, aggregation, `.mcstats` read and write, the replay clock.
- `profiler`: capture writing and TS mapping (1.9).
- A mock game used by tests: a scripted wire endpoint (listen or connect) that plays a
  recorded conversation.

**CLI.** `beacon debug dap` is a stdio DAP adapter for Zed, Neovim, JetBrains, VS Code, Helix and
any other DAP client. `beacon debug dap --port N` is a TCP DAP server, bound to loopback.
`beacon debug attach` is a terminal REPL: breakpoints, stepping, stack, scopes and variables,
evaluate, game commands, reload, exceptions toggle, profiler, stats summary.
`beacon debug replay <file> [--speed HZ]` plays a `.mcstats` file headless and prints stat
updates (lands in PR 3). The existing
`beacon debug-config` stays.

**Beacon project integration.** A DAP attach may pass `beaconTarget` / `beaconOutput` (and
`project`) instead of roots. Beacon resolves `localRoot`, `sourceMapRoot`,
`generatedSourceRoot` and `targetModuleUuid` from the debug mirror and the lockfile
(ARCHITECTURE 6.6). The same applies to `beacon debug attach --project`.

**Prompts.** VS Code prompts have no DAP equivalent. Target selection uses `targetModuleUuid`
or `beaconTarget`, else the single plugin, else the session ends listing every plugin (name
and uuid). The passcode comes from the config, else the session ends asking for `passcode`;
the REPL prompts on its TTY instead.

**Deliberate deviations from upstream.**

- Listen mode binds `127.0.0.1` by default (upstream binds all interfaces). `listenAddress` /
  `--listen-address` opts in to remote devices.
- A missing `port` defaults to 19144 only when resolved from a Beacon project; otherwise it is error 1001, as upstream. The CLI `--port` defaults to 19144.
- Legacy (version below 6) breakpoint responses report `verified: true` because the game never
  answers.
- The replay clock does not stall on a tick gap.
- A profiler capture without `$vscode.locations` produces only the JS file instead of failing.

**VS Code commands** map to DAP custom requests (`runCommand`, `reload`, `startProfiler`,
`stopProfiler`) and REPL commands.

**UI.** The maintainer chose a Debugger screen in the existing desktop app (`apps/desktop`,
Tauri and React) for the home panel features, the live diagnostics charts, `.mcstats` replay
and the profiler. The app links `beacon-debugger` directly, as it links `beacon-serve`. No VS
Code is needed anywhere.

**Testing.**

- A mock game endpoint in the crate (scripted wire messages) covers handshake variants,
  breakpoints, stepping, prints, stats, captures and failures.
- The official adapter (the pinned `c54af36` build already used by the VS Code e2e) is run
  against the mock as an oracle for the mock: the same scripted game must drive both adapters to
  the same DAP-visible results.
- The existing BDS e2e harness (`integrations/vscode/test/e2e/run.mjs`) is pointed at
  `beacon debug dap` on Windows CI.

**PR plan.**

| PR | Content |
|---|---|
| 1 | This document and the design in ARCHITECTURE 6.6 and 14.8. Docs only. |
| 2 | Protocol, session, source maps, DAP server, REPL, log output, commands and reload requests. |
| 3 | Profiler, reload on source change (and the source-map watcher), stats and replay in the crate and the REPL, and `beacon debug replay <file> [--speed HZ]`. |
| 4 | Desktop Debugger screen. |

## 3. In-game test (Windows)

A person tests with a real game on Windows, Bedrock or Education. Port 19144 is used
throughout. A dev build with the debug mirror is needed (`beacon dev` or `beacon watch` on a
`dev` target); the commands below show the planned shapes and are final in PR 2.

**Once per machine (Store editions).** Microsoft Store apps are blocked from connecting to
`localhost` until exempted. From a command prompt:

- Bedrock: `CheckNetIsolation.exe LoopbackExempt -a -p=S-1-15-2-1958404141-86561845-1752920682-3514627264-368642714-62675701-733520436`
- Bedrock Preview: `CheckNetIsolation.exe LoopbackExempt -a -p=S-1-15-2-424268864-5579737-879501358-346833251-474568803-887069379-4040235476`
- Education: upstream gives no SID. **Verify in game**: try the steps below first; if the game
  cannot connect to localhost, find the Education package's SID, add it with the same
  `-a -p=` form, and record it here. Do not copy a Bedrock SID.

Remote device (another PC or a console-class device): skip the exemption, start the debugger
with `--listen-address 0.0.0.0` and open the port in the firewall.

**A. Game connects to Beacon (client game, `listen` mode).**

1. Start the game, open a world with the scripting pack (it must contain the dev build).
2. In the project folder: `beacon debug attach --mode listen --port 19144 --target dev` (or add
   `beaconTarget` to a DAP attach). Beacon prints "Listening on 127.0.0.1:19144".
3. In the game chat: `/script debugger connect`. Expect "Debugger connected to host" in the
   game, "Success! Debugger is now connected." in Beacon, and the protocol version printed.
4. Set a breakpoint in a `.ts` file on a line run by an event (REPL `break src/main.ts:12`, or
   in the editor), trigger it in game. Check:
   - the stop shows the TS file and line, not the bundle;
   - `stack`, scopes and variables show names and types; `eval` of a watch expression works;
   - `next`, `step`, `out` and `continue` behave; a breakpoint on a line with no code reports
     unverified;
   - `reload` and `cmd say hello` reach the game (version 4 or above);
   - a `console.log` or `world.sendMessage` print shows a `(src/file.ts:N)` location.
5. Disconnect (`quit` / editor stop) and confirm the game keeps running without the debugger.

**B. Dedicated server (`connect` mode).**

1. In `server.properties`: `allow-inbound-script-debugging=true` (add
   `force-inbound-debug-port=19144` to pin the port); optional `script-debugger-passcode`.
   Restart BDS with the dev build deployed.
2. In the BDS console: `script debugger listen 19144`; expect "Debugger listening".
3. `beacon debug attach --mode connect --host localhost --port 19144 --target dev`. With a
   passcode set, pass `--passcode` (REPL prompts if omitted).
4. Repeat the checks of A.4.

**C. Server to a remote debugger (`allow-outbound-script-debugging=true`).** BDS runs
`/script debugger connect` pointed at a Beacon listening with `--listen-address`. Take the
exact arguments from `/help script` on your build.

**What to check besides stepping.**

- With two script packs in the world and no `targetModuleUuid`, the session lists both names and
  UUIDs and asks for one (REPL numbered choice).
- With a wrong passcode the game refuses and Beacon says so.
- Killing the game ends the Beacon session with a reason, no hang.
- Windows firewall: the first `listen` on a non-loopback address prompts; allow private
  networks only.
- With profiler support (PR 3): `profiler start`, run the pack for a few seconds, `profiler
  stop <dir>`; both `_JS` and `_TS` `.cpuprofile` files appear and open in a flame-graph
  viewer.
- With diagnostics (PR 3): `stats` shows tick time, entities and memory; `beacon debug replay <file>`
  plays a recorded `.mcstats` file headless and prints stat updates.
