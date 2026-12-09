# Debugger parity matrix and standalone design

Goal: Beacon works as a standalone Minecraft Bedrock script debugger, with feature parity with
the official VS Code extension "Minecraft Bedrock Debugger", and no VS Code required. This
document inventories every feature of the extension (where it lives upstream), says how Beacon
covers it and when, and records the design. Context: [ARCHITECTURE.md](ARCHITECTURE.md) 6.6 and
14.8, [BACKLOG.md](BACKLOG.md) B6.

- Upstream: [Mojang/minecraft-debugger](https://github.com/Mojang/minecraft-debugger), MIT,
  Copyright (C) Microsoft Corporation.
- Pinned reading: tag `v1.61.0` = `ac0b5899d6a845dd893ebded7f6d39ec23702103` (2026-11-10), the
  latest released extension. Upstream `main` was rewound (the earlier reading `ee78817a29386654348dc86719427aed1832c24e`
  of 2026-02-05 is no longer on it), so the release tag is the reference. The VS Code e2e in
  `integrations/vscode/test/e2e` pins `c54af36` for the official adapter it runs (the oracle in
  the testing section); `c54af36` is contained in `v1.61.0` and already speaks protocol 11.
- Paths in the matrix are relative to the upstream repository root.
- **Licensing.** Beacon reimplements the wire protocol and the behaviour from reading the
  source. It copies no code and no test fixtures (the upstream `test-source-maps` and `test/*.mcstats`
  are not reused; Beacon makes its own). Because several parts reproduce its behaviour closely
  (protocol shapes, handshake, breakpoint merging, source-map lookups, message texts, and in
  the desktop app some formatting helpers and constants), upstream's MIT notice is in `NOTICE`.
  If code is ever ported, also keep the Microsoft copyright header (ARCHITECTURE 6.6 and 13).

Status values: `done (PR n)`, `planned: PR n` (see the PR plan below), `n/a (reason)`. PR 2 is
built: the crate is `crates/debugger` (`beacon-debugger`), wired into the CLI by
`crates/cli/src/debug.rs`; ARCHITECTURE 14.8 has the as-built summary.

## 1. Parity matrix

Beacon names used below: `beacon-debugger` is the crate in `crates/debugger` (added in PR 2); DAP is the Debug
Adapter Protocol; "REPL" is `beacon debug attach`; "app" is the desktop Debugger screen.

### 1.1 Attach configuration and config provider

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| Debug type and request | Type `minecraft-js`, request `attach` only; the debugger now declares languages `javascript` and `typescript` (`package.json`, `src/session.ts` `attachRequest`). | DAP `attach` request accepts the same field names. Type string and languages are irrelevant to a DAP client. | done (PR 2) |
| `mode` | `connect` (default) or `listen` (`package.json`, `session.ts`). `listen`: the debugger is the server, the game connects (`/script debugger connect`, Bedrock client). `connect`: the game listens (BDS, `/script debugger listen`). | Same two modes and default. A new attach clears any cached diagnostics schema (`clearSchema`, same on terminate). A failed attach (connect retries exhausted, listen error) is error 1004 "Failed to attach debugger to Minecraft." with the cause logged. | done (PR 2) |
| `host` | Default `localhost` (`session.ts` `attachRequest`); only used by `connect`. | Same. | done (PR 2) |
| `port` | Number; no default in the adapter, the initial config uses 19144 (`package.json`). Neither `port` nor `inputPort` gives error 1001 "invalid port". | Same error 1001 when `port` is missing or invalid (port 0, as upstream, falls back to `inputPort`), except when a DAP attach names `beaconTarget` / `beaconOutput`, where the project gives 19144 (the README's default port). The REPL's `--port` defaults to 19144. | done (PR 2) |
| `inputPort` | String; the config provider sets `${command:PromptForPort}` when `port` is absent, which runs the `extension.minecraft-js.getPort` input box (`src/config-provider.ts`, `src/extension.ts`). Parsed with `parseInt`. | A DAP client has no prompt: `inputPort` is accepted as a string port for config compatibility, parsed like `parseInt` (leading digits), never prompted. The REPL takes `--port`. | done (PR 2) |
| `localRoot` | Normalised path of the scripts folder; base for relative paths when there is no source map, and for module maps. Provider default `${workspaceFolder}/scripts/` when absent (`config-provider.ts`, `package.json`). | Same field. When `beaconTarget` / `beaconOutput` is given, resolved from the debug mirror (below). With neither, empty, as in the upstream adapter (the `${workspaceFolder}/scripts/` default is the config provider's). The REPL resolves the project's dev target when no root is given. | done (PR 2) |
| `sourceMapRoot` | Folder with the `.map` files (or `.js` files with inline maps); enables source mapping (`session.ts`, `src/source-maps.ts`). | Same field. | done (PR 2) |
| `generatedSourceRoot` | Folder of the emitted `.js`; defaults to `sourceMapRoot` (`source-maps.ts`). | Same field and default. | done (PR 2) |
| `moduleMapping` | Object: module file name the game reports to a path of that module's `.js`; each gets its own source-map set rooted at `dirname(value)` and looked up by basename (`session.ts` `createModuleMap`, `mapStackFrames`). Used for modules shipped outside the pack. | Same semantics for stack traces and profiler captures. | done (PR 2) |
| `targetModuleUuid` | Script module UUID from the pack manifest; kept only if it matches the UUID pattern, lowercased (`session.ts`, `src/utils.ts` `isUUID`). | Same. | done (PR 2) |
| `passcode` | If set, used instead of prompting when the game requires one (`session.ts`). | Same field; no prompt in DAP (see handshake). | done (PR 2) |
| `%localappdata%` / `%appdata%` expansion | Any top-level string arg that starts with `%localappdata%` (case-insensitive) is rewritten with `path.join(LOCALAPPDATA, rest)`; in v1.61.0 the same for `%appdata%` with `APPDATA` (Roaming) (`session.ts` `resolveEnvironmentVariables`; the README's default packs folder is now `%appdata%\Minecraft Bedrock\Users\Shared\games\com.mojang`). | Same, from `LOCALAPPDATA` and `APPDATA`; an unset variable joins onto an empty base, as upstream. | done (PR 2) |
| `launch` request | `launchRequest` is an empty stub: no launch, no response (`session.ts`). Declared `attach` configs only. | `launch` returns error 1000 "launch is not supported: start the game, then use `attach`". Starting the game stays with the desktop app's Play. | done (PR 2) |
| Default config provider | Fills `type`, `request` (`attach`), `name` ("Attach to Minecraft"), `localRoot`, and the port prompt, so F5 works without `launch.json` (`config-provider.ts`). | The DAP defaults above; `beacon debug-config` (existing) prints a full config for editors. | done (PR 2) |
| Initial config and snippet | "Attach to Minecraft": connect, `localRoot` `${workspaceFolder}/scripts`, host localhost, port 19144 (`package.json` `initialConfigurations`, `configurationSnippets`). | `beacon debug-config --json` prints the resolved config, unchanged by PR 2 (its resolution now lives in `crates/engine/src/debug.rs` `resolve`, shared with the debugger). | done (PR 2) |
| `preLaunchTask` | Used in the README samples; VS Code feature, not the adapter's. | Editor concern. Beacon's own flow runs `beacon watch` or `beacon dev`. | n/a (editor feature) |
| Beacon project attach | Not upstream. | `beaconTarget` / `beaconOutput` (+ `project`) fill the roots, `targetModuleUuid`, port, mode and host from the debug mirror and the lockfile (ARCHITECTURE 6.6); explicit fields win. A name that does not resolve is DAP error 1005. `beacon debug attach` does the same with `--project`, `--target`, `--output` (a `--target` / `--output` that does not resolve is exit 2). | done (PR 2) |

### 1.2 Transport, framing, envelopes

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| Length-prefix framing | Each message is 8 lowercase hex digits plus `\n` (9 bytes), then the JSON, then `\n`; the length counts the JSON plus the trailing newline (`session.ts` `sendDebuggeeMessage`, `src/message-stream-parser.ts`). Reader takes 9 bytes, parses hex, reads that many bytes, `JSON.parse`. | `wire` module: same framing, incremental reader over a `Read`, writer behind a mutex. The prefix must be exactly 8 hex digits and `\n`; a length over 256 MiB is rejected instead of allocating blindly. Either ends the session. | done (PR 2) |
| Envelope: request | Adapter to game: `{"type":"request","request":{"request_seq":N,"command":"...","args":{...}}}`; `request_seq` is the DAP request seq (`session.ts` `makeRequestPayload`). | Same shape; the session numbers requests itself (`request_seq` is its own counter, not the DAP seq) and keeps a pending map keyed by it. | done (PR 2) |
| Envelope: response | Game to adapter: `{"type":"response","request_seq":N,"body":...}` or with `"error"`; a response without a pending entry is ignored; an `error` logs "Debugee response error" and rejects (`session.ts` `handleDebugeeResponse`). | Same (no timeout, as upstream): a silent game leaves the request pending until disconnect, which fails every pending request; the REPL's automatic stack trace on a stop waits at most 5 s. | done (PR 2) |
| Envelope: event | Game to adapter: `{"type":"event","event":{"type":"<Name>",...}}`; dispatched through a registry keyed by event type (`StoppedEvent`, `ThreadEvent`, `PrintEvent`, `NotificationEvent`, `ProtocolEvent`, `StatEvent2`, `ProfilerCapture`, `SchemaEvent`); an unregistered type is only warned about (`session.ts` `registerServerEvents`, `src/protocol-events.ts` `DebuggeeEventRegistry`). | Same dispatch; unknown event types are skipped (upstream only warns on its own console). | done (PR 2) |
| Envelope: debuggee-response | Version 7 and above: `{"type":"debuggee-response","event":{"request_seq":N,"success":bool,"response_message":string,"args":any}}` answers a `debugger-request`; it is ignored with a warning when the game's version is below 7 (`session.ts` `receiveDebugeeMessage`, `protocol-events.ts` `DebuggeeResponseEnvelope`). Any other envelope type is logged as "Unknown message type". | Same. | done (PR 2) |
| Adapter-to-game messages | Fire-and-forget messages have the shape `{"type":"<name>", ...}`: `protocol`, `resume`, `stopOnException`, `minecraftCommand`, `startProfiler`, `stopProfiler`, `breakpoints` (legacy handler), `diagnostics-set-active` (version 11); plus the request envelopes `request` and `debugger-request` (`session.ts`, `breakpoints-legacy.ts`, `src/protocol-events.ts` `OutgoingEventType`). | Typed message enum in `protocol`. | done (PR 2) |
| Message shapes by version | Protocol 8 ("new serialization tech (Cereal)") flattened several messages. `minecraftCommand`: below 5 flat `{command:<text>, dimension_type}`, 5 to 7 nested `{command:{command, dimension_type}}`, 8 and above flat again. `startProfiler` / `stopProfiler`: below 8 nested under `profiler`, 8 and above flat (`target_module_uuid`, `captures_path`). `debugger-request`: version 7 nested `{request:{request_seq, request, args}}`, 8 and above flat `{request_seq, request, args}`. `breakpoints` (legacy handler): v1.61.0 always sends the flat form `{path, breakpoints}`; the earlier reading sent it nested `{breakpoints:{path, breakpoints}}` (`session.ts`, `src/requests/request-manager.ts`, `breakpoints-legacy.ts`; the types named `...Legacy...` in `protocol-events.ts` are the nested ones). `request` and `protocol` shapes are unchanged. | One writer per message with the version switch in one place. For the legacy breakpoints message (only used below version 6) follow v1.61.0 (flat); no game below 6 is in reach to confirm, so this is an open point. | done (PR 2) |
| Listen: socket | `net.Server.listen(port)`: all interfaces. The first connection closes the server (one session per listen). The game is the client (`session.ts` `listen`). | Listens on `127.0.0.1` by default; `listenAddress` / `--listen-address` opts in to other interfaces (remote devices), with a warning notice that the port is reachable from other machines. The bound address is logged ("Listening for the game on [addr].") next to upstream's port notice. Deliberate deviation: upstream exposes the port on every interface. One connection, then the listener is closed. | done (PR 2) |
| Connect: socket and retries | 3 attempts, 500 ms apart, then terminate with "failed to connect debugger" (`session.ts` `connect`, `_connectionRetryAttempts`, `_connectionRetryWaitMs`). | Same 3 x 500 ms (each attempt also has a 5 s connect timeout). | done (PR 2) |
| Socket close or error | Terminates the session (`TerminatedEvent`, notification "Session terminated, ...", status false) (`session.ts` `terminateSession`). | Same, once per session: the notice "Session terminated, <reason>." (also logged unless the level is Log), then DAP `terminated`; every pending request fails. The REPL prints the reason; later commands report that the session is gone. | done (PR 2) |
| Disconnect request | Closes the listening server and the socket, replies (`session.ts` `disconnectRequest`). | Same. | done (PR 2) |
| Debug adapter hosting | The extension runs the adapter as a TCP DAP server on a random port inside the extension host (`src/server-debug-adapter-factory.ts`). | `beacon debug dap` (stdio) and `beacon debug dap --port N [--host H]` (TCP, default `127.0.0.1`, connections served one after another; `--port 0` prints `DAP_PORT=<port>`; a non-loopback `--host` prints a warning, since nothing authenticates DAP clients). Header lines other than `Content-Length` and `Content-Type` (for example an HTTP request line, `Host`, `Origin`) fail the connection, so a browser aimed at the port cannot drive it. One `Session` per attach: attaching again on a DAP connection takes a fresh session (a `Session` attached twice returns error 1007). | done (PR 2) |

### 1.3 Protocol versions and handshake

Protocol versions (`src/protocol-events.ts` `ProtocolVersion`, `DEBUGGER_PROTOCOL_VERSION` = 11):
1 initial; 2 adds `targetModuleUuid` to the protocol event; 3 adds the plugin array (target
selection); 4 the game may require a passcode; 5 profiler captures (and the `minecraftCommand`
shape change); 6 breakpoints as a request the game can reject; 7 debugger requests (the game
can reject or answer with args); 8 new serialization (Cereal): several messages become flat
(see "Message shapes by version"); 9 native (C++) diagnostics descriptors sent as `SchemaEvent`;
10 `is_empty_tab` added to the descriptor; 11 per-tab diagnostics activation
(`diagnostics-set-active`). The adapter implements 11 and replies with the game's version.

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| `ProtocolEvent` | First event from the game: `type` `ProtocolEvent`, `version`, `plugins` (`name`, `module_uuid`), optional `require_passcode` (`session.ts` `handleProtocolEvent`). | `protocol` module parses it; everything else waits for it. | done (PR 2) |
| Reply | Adapter sends `{"type":"protocol","version":<the game's version>,"target_module_uuid":...,"passcode":...}` (it echoes the game's version, not 11). Undefined fields are dropped by `JSON.stringify`. | Same, omitting absent fields. | done (PR 2) |
| Version 1 and below | Terminates: "Downgrade Debugger Extension" (`session.ts` else branch). | Terminate with an error naming the version. | done (PR 2) |
| Version above 11 | Terminates: "Upgrade Debugger Extension" (`session.ts`, `DEBUGGER_PROTOCOL_VERSION`). | Terminate, naming the version and that Beacon supports up to 11. | done (PR 2) |
| Version 2 | Completes with no target and no passcode. | Same. | done (PR 2) |
| Version 3 to 11 | Passcode step, then plugin handling (next rows). | Same. | done (PR 2) |
| `require_passcode` | If required: `passcode` arg, else an input box "Enter Passcode" (`session.ts` `promptForPasscode`). | Config `passcode`, else the DAP session ends asking for `passcode`; the REPL prompts on its TTY (input is echoed), and on a pipe ends asking for `--passcode`. | done (PR 2) |
| No plugins (diagnostics-only) | Empty or missing `plugins`: warning, connection completes with no target; debugging unavailable, stats still work (`session.ts`). | Same; the source-path checks and target are skipped. | done (PR 2) |
| Target selection | `targetModuleUuid` valid and in the list: use it. In the list but not matching: warn, prompt. Exactly one plugin and no uuid: use it. Several and no uuid: warn, prompt (quick pick "Choose the Minecraft Add-On to debug", label = name, detail = uuid). Cancel: terminate "could not determine target". UUID compare is case sensitive against the lowercased arg (`session.ts`). | No quick pick in DAP: `targetModuleUuid` / `beaconTarget`, else the single plugin, else the session ends listing every plugin (name + uuid) so the user can set `targetModuleUuid`. The REPL offers a numbered choice on its TTY. | done (PR 2) |
| Capabilities | `supportsCommands` from version 4, `supportsProfiler` from 5, `supportsBreakpointsAsRequest` from 6, `supportsDebuggerRequests` from 7 (`session.ts` `getMinecraftCapabilities`); the diagnostics schema and activation depend on 9 and 11 (below). | Same four flags (`Capabilities` in `crates/debugger/src/protocol.rs`); the schema simply arrives from 9 and activation messages are skipped below 11. DAP `runCommand` / `reload` need commands (4), `startProfiler` / `stopProfiler` need the profiler (5). | done (PR 2) |
| Connection complete | Sends the reply, runs the source path checks (only with a target), builds source maps and the breakpoint handler, starts the file watcher, emits DAP `InitializedEvent`, optionally opens the diagnostics view (`session.ts` `onConnectionComplete`). | Same order. | done (PR 2) |
| `configurationDone` | Sends `{"type":"resume"}`: the game pauses after the attach until the client has sent breakpoints and exception filters (`session.ts`). | Same; the REPL sends `resume` on its first `c`, so breakpoints can be set before the game runs. | done (PR 2) |
| Debugger requests (version 7) | A client (the diagnostics webview, or any DAP caller) sends the custom DAP request `debugger-request` with `{request:<name>, args?}`; the adapter wraps it in a `debugger-request` envelope with the DAP `request_seq`, waits for the matching `debuggee-response` (default timeout 10 s: error "Debugger request '<name>' timed out after 10000ms."), and returns the whole response envelope as the body. Without version 7: error 1003 "Debugger requests are not supported by the connected Minecraft instance."; a failed response (`success` false) is error 1003 with `response_message`; on disconnect every pending request is rejected with "Debugger session disconnected." (`session.ts` `customRequest`, `src/requests/request-manager.ts`, `debugger-request-schema.ts`). | `debugger-request` custom request (alias `debuggerRequest`) with the same arguments, timeout and errors; the game-side `request_seq` is the session's own counter. REPL `request <name> [json]`. Request names and args are the game's, not interpreted by the adapter. | done (PR 2) |
| `DebuggerRequestResult` | The webview side: posts `debugger-request` messages, tracks in-flight requests (a duplicate with the same name is ignored), keeps the latest result per request and target (`client` or `server`, from `args.target`), and shows a banner: neutral "Waiting for client response", "Client success" with the game's `response_message`, "Client failure" or "Client error" (`webview-ui/src/diagnostics_panel/utilities/useDebuggerRequests.ts`, `controls/DebuggerRequestResult.tsx`; `src/requests/debugger-request-handler.ts` posts `debugger-request-result` with `status` ok or error, "No active debug session" when there is none). | App: same in-flight rule and result banner, with "failure" when the game answered with a failure or the transport failed, and "error" when the app refused (no session, unknown request); the crate's request API (`Session::debugger_request`) returns the whole response payload (`request_seq`, `success`, `response_message`, `args`). | done (PR 2: crate API); done (PR 4) |
| `SchemaEvent` (version 9) | Event `{type:"SchemaEvent", descriptors:[DiagnosticsTabDescriptor]}`: the game describes diagnostics tabs natively. The provider caches the latest schema and replays it to a listener that attaches later; an attach or terminate clears it (empty array) (`protocol-events.ts`, `src/diagnostics-schema.ts`, `src/stats/stats-provider.ts` `setSchema`, `clearSchema`). Descriptor fields: `name`, `stat_group_id`, `data_source` (`server`, `client`, `server_script`), `display_type` (`line_chart`, `stacked_line_chart`, `stacked_bar_chart`, `table`, `multi_column_table`, `dynamic_properties_table`), optional `title`, `y_label`, `tick_range`, `value_scalar`, `target_value`, `key_label`, `value_labels`, `show_search_box`, `statistic_id`, `statistic_ids`, `is_empty_tab` (version 10). The wire form is Cereal with snake_case names. | The session keeps the raw descriptors (`Session::diagnostics_schema`), clears them on attach and terminate, and emits the DAP custom event `diagnosticsSchema` `{descriptors}` on every change; the custom request `diagnosticsSchema` returns them. The typed descriptor model is `crates/debugger/src/diagnostics.rs` (PR 3). | done (PR 2: parsing and cache); done (PR 3, crate) |
| `diagnostics-set-active` (version 11) | Message `{type:"diagnostics-set-active", collector_names:[...], active:bool}` turns the collectors of a tab on or off in the game. Sent only at version 11 or above. On panel load the webview syncs all tabs: one message with every active collector, one with every inactive one (`session.ts` `onSetDiagnosticsActive`, `onSyncDiagnosticsTabs`, `sendDiagnosticsSetActive`). | DAP custom requests `setDiagnosticsActive` `{collectorNames, active}` and `syncDiagnosticsTabs` `{collectorStates: {name: bool}}` (one message for the active collectors, one for the inactive ones); skipped below version 11. REPL `stats on` / `stats off <collector>` later. | done (PR 2: DAP and crate); planned: PR 3 (REPL) |

### 1.4 DAP surface

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| Capabilities | `supportsConfigurationDoneRequest`; exception filter `exceptions` labelled "All Exceptions", default off (`session.ts` `initializeRequest`). Lines and columns start at 1. | Same capabilities and 1-based positions. | done (PR 2) |
| Exceptions | `setExceptionBreakpoints`: sends `{"type":"stopOnException","stopOnException":<filters non-empty>}` (`session.ts`). | Same; REPL `exc on` / `exc off`. | done (PR 2) |
| Threads | The game sends `StoppedEvent` and `ThreadEvent` with `reason` and `thread`; the adapter tracks a set (removed on `exited`) and forwards the DAP event; `threads` returns `thread 0x<hex id>` (`session.ts`). | Same. | done (PR 2) |
| `stackTrace` | Forwarded to the game as a request; frames `{id,name,filename,line,column}` mapped through source maps (module maps first); on a lookup error the frame has the name only; `totalFrames` = count (`session.ts` `stackTraceRequest`, `mapStackFrames`). | Same, including the name-only fallback. | done (PR 2) |
| `scopes` | Forwarded; maps `{name,reference,expensive}` to DAP scopes (`session.ts`). | Same. | done (PR 2) |
| `variables` | Forwarded; `{name,value,type,variablesReference,indexedVariables}`; the type is set on the variable (shown on hover) (`session.ts`). | Same. | done (PR 2) |
| `evaluate` | Forwarded; the body is returned as is. Used by watches and hover. The README says immediate mode (a debug console that runs code) and changing variables are unsupported (`session.ts`, `README.md`). | Same: no `setVariable`, no REPL-style code execution; `evaluate` is forwarded for watch and hover. REPL `e <expr>` uses the same request (context `repl`, selected frame). | done (PR 2) |
| Execution control | `continue`, `pause`, `next`, `stepIn`, `stepOut` are forwarded and the game body is returned (`session.ts`). | Same; REPL `c`, `p`, `n`, `s`, `o`. | done (PR 2) |
| `breakpointsClearedFromFileDelete` | Custom request. VS Code does not send `setBreakpoints` when a file is deleted, so the extension watches `onDidChangeBreakpoints`, and for removed breakpoints of a file that no longer exists sends this request, which re-runs the handler with an empty list (`src/extension.ts` `handleBreakpointChanges`, `session.ts` `customRequest`). | Custom request kept with the same name and arguments (`source.path`) for VS Code parity; it runs in the same ordered queue as `setBreakpoints` (1.5). | done (PR 2) |
| Source breakpoints (`setBreakpoints`) | See 1.5. | See 1.5. | done (PR 2) |
| Log output | `LogOutputEvent` carries internal logs (connect attempts, roots, source-map findings) and game prints (`session.ts` `log`). | DAP `output` events with upstream's `LogOutputEvent` categories (Error `stderr`, Warn `console`, others `stdout`); the REPL prints to stdout with control characters escaped. | done (PR 2) |
| `PrintEvent` | Game print: `message`, `logLevel`. Each `(file.js:N)` match of `\(([a-zA-Z0-9_\-./\\ ]+\.js):(\d+)\)` is looked up (column 0) and rewritten to `(./relative/file.ts:LINE) (file.js:N)`, relative to the workspace when possible; lookup errors are ignored; the output ends with one newline (`session.ts` `handlePrintEvent`). | Same rewrite (each match replaced in place), relative to the working folder: the DAP `project` argument or the adapter's folder (`--project` / current directory), with `./` when inside it. | done (PR 2) |
| `NotificationEvent` | Game notification: `message`, `logLevel`; shown as an info, warning or error popup (`session.ts` `showNotification`). | DAP `output` event with category `important` (clients show it prominently); the app shows a toast; the REPL prints it with `warning:` / `error:` prefixes. | done (PR 2) |
| Notifications from the adapter | "Listening for debugger connections on port", "Success! Debugger is now connected.", "Session terminated, ...", "Source maps enabled", and the source-path warnings (`session.ts`). | Same texts as DAP `output` events with category `important`; the REPL prints a notice that repeats the line just logged only once. | done (PR 2) |
| Dedicated server and client scenarios | README: Bedrock client uses `listen`; BDS uses `connect` after `script debugger listen` (`README.md`). | Both modes tested against the mock; the in-game run is section 3. | done (PR 2; in-game run pending) |

### 1.5 Breakpoints

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| v6 request | For each `setBreakpoints`: cache the breakpoints per source path; map them to the generated file; add the cached breakpoints of every other source that maps to the same generated file; sort by generated line; send request `setBreakpoints` with `args` `{path: <generated path, forward slashes, relative to generatedSourceRoot (or localRoot without maps)>, breakpoints: [lines]}` (columns are dropped, lines only); an empty list removes the cache entry (`src/breakpoints.ts`). | `breakpoints` module, same algorithm. Breakpoint requests run one at a time in arrival order (a queue per DAP connection and a lock in the session), so a later set never overtakes an earlier one on the way to the game. | done (PR 2) |
| v6 response | Body `{breakpoints:[{verified}]}`; validated; the count must equal what was sent, else error; only the primary source's breakpoints are returned, `verified` from the game, unverified ones get the message "Breakpoint could not be set, source unknown to MC." (`breakpoints.ts`). | Same checks; errors become DAP error 1002 "Failed to set breakpoints for <path>." with the cause on `stderr` output; the delete-file request fails with 1002 "Failed to clear breakpoints for <path>.". | done (PR 2) |
| Legacy (version below 6) | Fire-and-forget message per generated file, rebuilt from every cached source each time: v1.61.0 sends `{"type":"breakpoints","path":<generated>,"breakpoints":[{"line":N,"column":0}] or omitted to clear}` (flat; see "Message shapes by version"); the DAP response is an empty body (no `verified`) (`src/breakpoints-legacy.ts`). | Same messages. Because the game never confirms, the DAP response marks each requested breakpoint `verified: true` (a client needs the array); assumption, noted here. | done (PR 2) |
| Handler choice | v6 handler when `supportsBreakpointsAsRequest`, else legacy (`session.ts`). | Same. | done (PR 2) |
| Before connect | `setBreakpoints` before the handler exists throws. | DAP error response "Breakpoints handler not initialized."; the REPL reads no command before the handshake completes. | done (PR 2) |
| Position mapping | Original to generated via source map `generatedPositionFor` with bias fallback; no map: the position as is; unmapped line becomes 0 (`breakpoints.ts`, `source-maps.ts`). | Same. | done (PR 2) |

### 1.6 Source maps

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| External maps | All `*.map` under `sourceMapRoot`, recursive, read lazily on first use and cached (`src/source-maps.ts` `SourceMapCache`). | `sourcemap` module with its own VLQ decoding (no crate). | done (PR 2) |
| Inline maps | When no `.map` exists under `sourceMapRoot`, load every `.js` there and decode the `//# sourceMappingURL=data:application/json;...base64,<data>` comment; `file` is set to the `.js` basename; a `.js` without the comment is an error (`source-maps.ts`, `session.ts` `checkSourceFilePaths`). | Same fallback. | done (PR 2) |
| `file` default | A map without `file` uses its own name without `.map` (`source-maps.ts`). | Same. | done (PR 2) |
| Generated path | `resolve(dirname(map), file)` made relative to `generatedSourceRoot` (default `sourceMapRoot`) and given to the game with forward slashes (`source-maps.ts`). | Same. | done (PR 2) |
| Absolute vs relative `sources` | Relative: resolved against the map's folder. Absolute: kept, and later lookups use the absolute path (`preferAbsolute`). Lookups are keyed by normalised absolute path (Windows drive letter upper-cased) (`source-maps.ts`, `src/utils.ts`). | Same, including the drive-letter rule. | done (PR 2) |
| Many sources, one file | Several originals may map to one generated file; the first map registered wins for generated-to-original lookups (`source-maps.ts`). | Same. | done (PR 2) |
| Bias fallback | Starts at least-upper-bound; if no result, tries greatest-lower-bound, and if that works it becomes the new default ("sticky"); both directions (`source-maps.ts`). | Same. | done (PR 2) |
| No source map | Original to generated: path relative to `localRoot`; except that a `.ts` file with no map (or no `sourceMapRoot`) is an error in v1.61.0: "Could not find source map for <file>. Did you forget to build or are you trying to debug a file from a different project?" (`source-maps.ts`). Generated to original: `resolve(localRoot, source)`. With `sourceMapRoot` set but no map for a file: generated path relative to `localRoot`, position as is; reverse lookup throws. | Same, including the `.ts` error (surfaced as the 1002 breakpoint error). | done (PR 2) |
| Load errors | Missing `sourceMapRoot`: "Failed to load source maps, invalid path sourceMapRoot"; other failures wrap the internal error (`source-maps.ts`). | Same messages as log lines. | done (PR 2) |
| Source path checks at connect | Only with a target. Logs roots; with `sourceMapRoot`: "Source maps enabled", looks for `.map` (else inline mode), for `.js` when inline (warn), for `.js` under `generatedSourceRoot` (warn). Without `sourceMapRoot`: "Source maps disabled", warns if no `.js` under `localRoot`, and warns if `.ts` files are present but no `sourceMapRoot` (`session.ts` `checkSourceFilePaths`). | Same checks and warnings. | done (PR 2) |
| Source-map file watcher | Watches `sourceMapRoot/**/*.{map,js}` (or the reload glob / `localRoot/**/*.js`, below); on any create, change or delete, after the delay, clears the source-map cache (`session.ts` `createSourceMapFileWatcher`). | Watcher on the folder of the first matching rule (glob, `sourceMapRoot`, `localRoot`); the map cache is dropped at once on a change and again after the delay. | done (PR 2: `sourceMapRoot` watcher; PR 3: reload variants) |

### 1.7 Reload, commands, settings

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| `reloadOnSourceChanges.enabled` | Setting, default false. When on, a source change triggers `say §aPerforming Auto-Reload` then `reload` as game commands (`package.json`, `session.ts`). | `reloadOnSourceChanges {enabled}` DAP attach option and `--reload-on-change` for `beacon debug attach`; same two commands (`say` then `reload`), sent only if the game takes commands (protocol 4+). | done (PR 3) |
| `reloadOnSourceChanges.delay` | Milliseconds, default 100, minimum 0; debounce: each change restarts the timer (`package.json`, `session.ts`). | `reloadOnSourceChanges.delay` and `--reload-delay MS`, same default (100) and minimum (0); the debounce restarts on each change. | done (PR 3) |
| `reloadOnSourceChanges.globPattern` | Default empty. When set and reload is enabled: watch workspace-folder files matching the glob (first workspace folder). Else `sourceMapRoot/**/*.{map,js}`; else (reload on) `localRoot/**/*.js` (`session.ts`). | `reloadOnSourceChanges.globPattern` and `--reload-glob`, relative to the project root. Only creations, changes and removals count, not reads. | done (PR 3) |
| `showDiagnosticViewOnConnect` | Setting, default false: opens the live diagnostics view when connected (`package.json`, `session.ts`). | App: opens the Debugger screen's diagnostics tab on connect; the flag and tab states are persisted in the app webview's `localStorage` (tab states global), not app settings. | done (PR 4) |
| Command "Minecraft Reload" | `minecraft-debugger.minecraftReload`: sends the `reload` game command; keybinding `ctrl+shift+r` while debugging a js or ts editor. With no active session it shows an error (but still emits) (`package.json`, `src/extension.ts`). | DAP custom request `reload`; REPL `reload`; app button. No keybinding in Beacon (editors own that). | done (PR 2) |
| Command "Minecraft Run Command" | `minecraft-debugger.runMinecraftCommand`, enabled in debug mode: input box, error "No command provided." when empty, re-checks the session (`src/extension.ts`). | DAP custom request `runCommand` `{command}`; REPL `cmd <text>` or `/<text>`; app input. Empty command is an error ("No command provided."). | done (PR 2) |
| `minecraftCommand` message | Below version 5: `{"type":"minecraftCommand","command":"<text>","dimension_type":"overworld"}`. Versions 5 to 7: `{"type":"minecraftCommand","command":{"command":"<text>","dimension_type":"overworld"}}`. Version 8 and above: flat again, as below version 5 (`session.ts` `onRunMinecraftCommand`). | Same shapes; the command is refused when `supportsCommands` is false (version below 4). | done (PR 2) |
| Command "Show Live Stats" | `minecraft-debugger.liveDiagnostics`: opens the live diagnostics panel (`package.json`, `extension.ts`; the panel now also gets the event emitter and the extension's global state for tab activation). | crate and REPL done (PR 3): REPL `stats`, `stats on <collector...>` and `stats off <collector...>`. App: Debugger screen, Diagnostics tab (PR 4). | done (PR 3, crate and REPL); done (PR 4) |
| Command "Open Stats Replay" | `minecraft-debugger.replayDiagnostics`: file dialog filtered to `.mcstats`; error "No file selected."; opens a replay panel (`extension.ts`). | crate and CLI done (PR 3): `beacon debug replay <file> [--speed HZ] [--json]` (speed 0 plays unpaced). App: opened by typed path in the Debug screen (no file dialog by app policy); the file must exist, be a regular file of at most 256 MiB; at most 8 replays open, one view per file. Interactive replay UI: see 1.10. | done (PR 3, crate and CLI); done (PR 4) |
| Command `getPort` | `extension.minecraft-js.getPort`: input box for the port (`extension.ts`). | n/a: no prompts in DAP; `--port` in the CLI. | n/a (VS Code prompt) |
| Extension activation | `onDebug`, `onCommand:extension.minecraft-js.getPort`; viewsContainer "Minecraft Debugger" (`package.json`). | n/a (VS Code packaging). | n/a (VS Code packaging) |
| Breakpoints language | Contributes breakpoints for `javascript` (`package.json`). | Editor concern. | n/a (VS Code packaging) |
| Packaging changes since the first reading | Node engine `^24` (was `^20`), a `typescript` language on the debugger, release tooling bumps, new icons `button_enabled.png` / `button_disabled.png` (the tab toggle), a CONTRIBUTING "Build" section, and no new settings or commands in `package.json` (the four commands and the four `minecraft-debugger.*` settings are unchanged). | n/a. | n/a (upstream packaging) |

### 1.8 Home panel

Upstream: `src/panels/home-view-provider.ts`, `webview-ui/src/home_panel/**`.

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| Status | Three states in v1.61.0: green "Minecraft Connected"; yellow "Minecraft Disconnected (Session Active)" while the adapter is listening (`isListening` is true when the listen server exists, set on listen, connect, terminate and status requests); grey "Minecraft Disconnected (No Active Session)". Queried on load (`controls/StatusSection.tsx`, `App.css` `.status-circle.listening`, `home-view-provider.ts`, message `request-debugger-status`). | App Debugger screen header with the same three states; REPL prompt shows state. The status carries a sequence number, so a late reply never overrides a newer state. | done (PR 4) |
| Capability flags | `supportsCommands`, `supportsProfiler` and `isListening` pushed with the status (`home-view-provider.ts` `setDebuggerStatus`). | Same flags on the app event. | done (PR 4) |
| Actions section | Buttons "Show Live Diagnostics", "Open Diagnostic Replay", "Show Settings" (`controls/GeneralSection.tsx`). | App buttons; settings are the app's settings page. | done (PR 4) |
| Command shortcuts | "Add Command Shortcut"; each is a text field plus Run (disabled unless connected and `supportsCommands`) and Delete; an empty command shows "Minecraft Command Shortcut cannot be empty." (wording in v1.61.0); the list is stored in the webview state with the captures path (`controls/CommandSection.tsx`, `handlers/CommandHandlers.tsx`, `App.tsx`). | Same, per project in `localStorage`; an empty one shows "Minecraft Command Shortcut cannot be empty." | done (PR 4) |
| Profiler section | Captures path field plus Browse (folder dialog); Start Profiler / Stop Profiler toggle, disabled unless connected, `supportsProfiler` and a path is set; spinner while capturing; capturing flag reset on disconnect (`controls/ProfilerSection.tsx`, `handlers/ProfilerHandlers.tsx`). | Folder is typed text (empty means `<project>/.beacon/profiles`), remembered per project; needs an open project; relative folders stay inside the project (no `..`); absolute folders allowed without `..`; symlinked folders refused. | done (PR 4) |
| Capture list | Lists `.cpuprofile` files of the path, newest name first, refreshed on path change, new capture (which is auto-selected) and delete; click opens the file; Delete unlinks it (`home-view-provider.ts`, `ProfilerHandlers.tsx`). | Same; "open" shows the full path with a copy button (no shell open by app policy). | done (PR 4) |

### 1.9 Profiler

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| Start | Message `{"type":"startProfiler","target_module_uuid":<target>}` at version 8 and above; below 8 `{"type":"startProfiler","profiler":{"target_module_uuid":<target>}}` (`session.ts` `onStartProfiler`). Needs version 5. | `startProfiler` DAP request, REPL `profile start`. | done (PR 3 for REPL); done (PR 4) for app |
| Stop | Message `{"type":"stopProfiler","captures_path":<folder>,"target_module_uuid":<target>}` at version 8 and above; below 8 both fields sit under `profiler` (`session.ts` `onStopProfiler`). | `stopProfiler {capturesPath}` (created and canonicalized, relative to the working folder), REPL `profile stop [dir]` (default `<project>/.beacon/profiles`). Captures are written only into this folder; a different `capture_base_path` from the game is ignored with a warning; captures over 64 MiB are refused, over 32 MiB are not source-mapped. | done (PR 3) |
| `ProfilerCapture` event | `capture_base_path`, `capture_data` (base64 of a cpuprofile JSON) (`session.ts` `handleProfilerCapture`). | `profiler` module; session event `ProfilerCapture(CaptureFiles)`, DAP event `profilerCapture {jsPath, tsPath?}`. | done (PR 3) |
| JS capture file | Writes the decoded data to `<capture_base_path>/Capture_<ISO time with ":" as "-">_JS.cpuprofile`; failures notify "Failed to write to temp file" (`session.ts` `writeProfilerCaptureToFile`). | Same name, `Capture_<ISO time with ":" as "-">_JS.cpuprofile`, created new (never overwritten). | done (PR 3) |
| TS capture file | Parses the JSON; for each entry of `$vscode.locations` (`callFrame`, `locations[0]`) maps `callFrame.url` at `lineNumber - 1`, `columnNumber` through source maps (module maps by `url`); rewrites `callFrame` and `locations[0]` (line, column, `source.path`, `source.name` = last path segment split on backslash); then every node whose `callFrame.functionName` matches a rewritten one (keyed by name, last wins) gets that frame. If nothing was rewritten, no TS file. Writes `Capture_<time>_TS.cpuprofile` (`src/profiler-utils.ts`). | Same output and mapping rules (JSON keys sorted). No `$vscode.locations` or `nodes`: only the JS file. | done (PR 3) |
| Open result | Opens the TS file if written, else the JS file, in the editor (`session.ts`). | The REPL prints both paths; DAP sends both in `profilerCapture`; the app (PR 4) shows them. | done (PR 3) / done (PR 4) |
| Viewing | VS Code opens `.cpuprofile` with its built-in flame chart viewer. | Beacon writes standard `.cpuprofile` files that other viewers (browser devtools, speedscope) open; no viewer in the app; path plus copy button. | done (PR 4) |

### 1.10 Diagnostics panel, stats and replay

Upstream: `src/stats/stats-provider.ts`, `src/stats/replay-stats-provider.ts`,
`src/panels/minecraft-diagnostics.ts`, `webview-ui/src/diagnostics_panel/**`. Needs a game
that sends statistics (README: 1.21.10 or above). Below protocol 11 the extension sends no
subscribe message and the game pushes `StatEvent2`; at 11 a tab is switched on and off per
collector (`diagnostics-set-active`). Client statistics also need the in-game setting "Creator,
Script Diagnostics Settings, Enable Client Diagnostics" (`App.tsx` tooltip, `README.md`).
In v1.61.0 the game can also describe its own tabs (`SchemaEvent`) and scripts can push
custom diagnostics (`@minecraft/debug-utilities` `DiagnosticsManager`, `README.md`).

| Feature | Extension behaviour (upstream file) | Beacon design | Status |
|---|---|---|---|
| `StatEvent2` model | Event `{type:"StatEvent2", tick, stats:[{name, values?, children?, should_aggregate}]}`; `values` are numbers or strings, the last is this tick's, earlier ones are previous ticks (`stats-provider.ts` `StatMessageModel`, `StatDataModel`). | `stats` module: same model, serde. | done (PR 3, crate) |
| Flattening | Depth first. `id` = the stat `name` as sent (v1.61.0 no longer lowercases it; the earlier reading did); `full_id` = parent `full_id` + `_` + `id`; each stat carries `parent_name`, `parent_id`, `parent_full_id`, `tick`, `values` (default `[]`). Children are visited once per event (the earlier reading visited them once per listener, duplicating stats with several listeners) (`StatsProvider._fireStatUpdated`). | Same ids, since tab rules key off them; one traversal per event. | done (PR 3, crate) |
| Aggregation | When `should_aggregate` is true, the children are not emitted; one extra stat with `id` `consolidated_data`, `full_id` `<...>_consolidated_data`, `parent_full_id` = the aggregated stat's own `full_id`, and `children_string_values` is emitted. In v1.61.0 every child with values becomes `[name, ...every value as a string]` (the earlier reading kept a non-empty string first value, or numbers only) (`StatsProvider.aggregateData`). | Same. | done (PR 3, crate) |
| Message to the UI | Per stat: `{type:"statistic-updated", should_aggregate, values, children_string_values, id, name, group_name, group (parent id), full_id, group_full_id, time (tick)}`; in v1.61.0 they are queued and posted as `{type:"statistic-updated-batch", events:[...]}` at most every 16 ms. The panel also posts `diagnostics-schema` (`{schema}`), `diagnostics-tab-state` (`{tabName, active}`), `debugger-request-result`, and for replay `speed-updated` / `pause-updated` (`panels/minecraft-diagnostics.ts`). A chart expands `values[i]` at tick `time - (n - 1 - i)`, applies a scalar, and keeps a tick window (`StatisticResolver.tsx`, `StatisticProvider.tsx`). | Same event model to the app (Tauri events), batched; the app owns windows and scaling. | done (PR 4) |
| Panel identity | One panel per stats source (id: `minecraftDiagnosticsLive` for live, the file path for a replay); reveals the existing one; title `Minecraft Diagnostics - [Live]` or `[<file name>]`; the panel forwards webview messages `run-minecraft-command`, `debugger-request`, `set-diagnostics-active`, `sync-diagnostics-tabs`, `export-data` (`minecraft-diagnostics.ts` `render`). | One Diagnostics tab for live, one per opened replay. | done (PR 4) |
| Tab list and activation | A vertical tab list sorted by name (the earlier reading had a horizontal panel set). Live panels show an enable toggle per tab; a disabled tab shows "Enable this tab to start receiving its diagnostics data." and its choice is stored per user (`minecraftDiagnosticsTabStates`, a map of tab name to boolean, in the extension's global state) and replayed on load; replay panels have no toggles and every tab is on. A toggle sends `set-diagnostics-active` with the tab's collector names (each prefab lists its collectors: `StatisticPrefab.collectorName`) (`webview-ui/src/diagnostics_panel/App.tsx`, `prefabs/TabPrefab.ts`, `StatisticPrefab.ts`, `minecraft-diagnostics.ts`). | The set-active message is PR 2 (above); tab states live in the app webview's `localStorage` (global, not per project); the REPL has `stats on` / `off`. | done (PR 4) |
| Dynamic tabs | Descriptors from `SchemaEvent` become tabs: a descriptor whose name matches a prefab replaces it; several descriptors with one name become several views in one tab (the last upstream change, "multiple views per script dynamic tabs"); new names are appended; a descriptor with `is_empty_tab` shows no view. A tab with a `client` source gets the Client box, one with `server_script` the Script Plugin box. The view is chosen from `display_type` (line, stacked line, stacked bar, table, multi-column table, dynamic properties table) with provider and resolver derived from the descriptor (`tick_range` default 200 ticks, `value_scalar`, `target_value`, `value_labels`, `show_search_box`) (`webview-ui/src/diagnostics_panel/DynamicTab.tsx`, `App.tsx`). | Same merge rules in the app; the crate exposes the parsed descriptors. | done (PR 3, crate); done (PR 4) |
| Script diagnostics | Custom diagnostics pushed by scripts use the group `scripting_stats_root`; a descriptor with that group and a `statistic_id` selects its own view: for tables only `consolidated_data` updates with rows; for charts the numeric series of that stat (filtered by `statistic_ids`); older flat packets are folded: a line chart matches the stat id, a table gets one row `[name, ...values]` (`table` keeps the last value only) (`src/stats/script-diagnostics.ts`, `StatisticProvider.tsx` `ScriptStatisticProvider`). Script tables update incrementally by row. | `stats` module: the same resolver as a pure function with unit tests on Beacon-made events. | done (PR 3, crate) |
| Table search | A "Search table" text box (case-insensitive substring over every cell) on the single-value, multi-column and dynamic properties tables when the descriptor asks for it (`show_search_box`) (`src/table-search.ts` `matchesTableSearch`, `controls/MinecraftStatisticTable.tsx`, `MinecraftMultiColumnStatisticTable.tsx`, `MinecraftDynamicPropertiesTable.tsx`; the Global Dynamic Properties prefab turns it on). | Pure function in `stats` (tested); the box is UI. | done (PR 3, crate); done (PR 4) |
| CSV export | The webview builds a CSV (header row, values quoted when they contain a comma, quote or newline, quotes doubled, rows joined with newline) and posts `export-data` `{format:"csv", mimeType, suggestedFileName, content}`; the host asks for a save location (default in the first workspace folder, filter "CSV Files"), writes UTF-8 and shows "Exported diagnostics data to <path>" (`exporters/TableCsvExporter.ts`, `utilities/exportData.ts`, `minecraft-diagnostics.ts` `handleExportDataMessage`). Used by the Entity Systems tabs (below). | `stats` module: CSV writer with the same quoting; the app writes to `<project>/.beacon/exports` under Beacon-made names (`<table>-<time>.csv`, `entity-trends-`, `system-trends-`, `entity-system-profiler-`), created new, at most 32 MiB, bounded input; the matrix CSV goes from the game straight to the file; quoting exactly as upstream (no formula guard, as upstream); the REPL writes a path given by the user. | done (PR 3, crate); done (PR 4) |
| Y axis scale dropdown | Line and stacked line charts have a "Y Axis Scale" dropdown: Linear, Square Root, Power, Logarithmic, Symmetric Logarithmic (time and UTC were dropped); the stacked line chart gained it, and World's chunk chart starts on Square Root and labels each section at the latest tick (`controls/YAxisStyleDropdown.tsx`, `StatisticResolver.tsx` `YAxisStyle`, `MinecraftStatisticStackedLineChart.tsx`, `prefabs/tabs/World.tsx`). | Same options in the app charts. | done (PR 4) |
| Grouped tables and sparklines | `MinecraftGroupedStatisticTable`: rows grouped by a key (display modes flat or grouped, collapsible groups with per-group count and sum or average column aggregations, sort column, order ascending or descending, type alphabetical or numerical, row selection with a header checkbox, optional per-row action and expandable row details); a `SparklineCell` draws each row's recent trend (a history of about 8 update ticks per point, a sample every 12 ticks, bounds that expand fast and contract slowly) (`controls/MinecraftGroupedStatisticTable.tsx`, `controls/SparklineCell.tsx`). | App table component with the same behaviour. | done (PR 4) |
| Plugin selection box | "Script Plugin" dropdown filled from stats whose group is `handle_counts` (first one auto-selected); used by the two scripting tabs (`controls/StatGroupSelectionBox.tsx`, `App.tsx`). | Same. | done (PR 4) |
| Client selection box | "Client" dropdown filled from stats whose group is `client_stats`; used by the client tabs; a "?" tooltip says to enable "Creator > Script Diagnostics Settings > Enable Client Diagnostics" when no player shows (`controls/StatGroupSelectionBox.tsx`, `App.tsx`). | Same. | done (PR 4) |
| Tab: World | Server. `entities` (stat group `entities`; the provider also accepts the root-level stat named `entities`): line chart "Entities", 30 s window. `chunks`: stacked line "Chunks Loaded", one series per nested child (for example a dimension's `ticking`, `loaded`, `loading`), 60 s, Square Root axis, section labels (`prefabs/tabs/World.tsx`). | Same. | done (PR 4) |
| Tab: Server - Memory | Server. `app_memory`: `used`, `free`; `runtime_memory`: `allocated`, `used`; four line charts in MB (bytes / 1e6), centred Y axis, 60 s (`ServerMemory.tsx`). | Same. | done (PR 4) |
| Tab: Server - Timings | Server. `server_tick_timings`: `level_tick`, `script_tick`, `script_job_tick` as a stacked line in ms (microseconds / 1000) with a 50 ms target line, 10 s; `commands` (all children) stacked line "Commands Run", 10 s (`ServerTiming.tsx`). | Same. | done (PR 4) |
| Tab: Server - Packets | Server. `packets`: `received` and `sent` line charts, 15 s; stacked bars per packet type from every stat whose parent matches `networking_packets_details_.*`, ids `received` and `sent`, zero values ignored, series named by the parent (`ServerPackets.tsx`). | Same. | done (PR 4) |
| Tab: Server - Bandwidth | Server. `packets`: `received_bytes`, `sent_bytes`, line charts in KB, 15 s (`ServerBandwidth.tsx`). | Same. | done (PR 4) |
| Tab: Server - Scripting Handle Counts | Server script (plugin box). `handle_counts_<plugin>`, id `entity`: absolute line "Entity Handles" and a difference line "Entity Changes" (mirrored Y axis), 30 s (`ServerScriptHandleCounts.tsx`). | Same. | done (PR 4) |
| Tab: Server - Scripting Subscriber Counts | Server script (plugin box). `fine_grained_subscribers_<plugin>`, all children, stacked bars "Signal Subscribers", 15 s; a signal whose only value is 0 is hidden until it has been non-zero once (`ServerScriptSubscriberCounts.tsx`). | Same. | done (PR 4) |
| Tab: Client - Timings | Client (client box). `<client>_client_frame_timings`: `avg_fps` line "FPS"; stacked line "Frame Timings" of `avg_server_simtick_time`, `avg_client_simtick_time`, `avg_begin_frame_time`, `avg_input_time`, `avg_render_time`, `avg_end_frame_time` in ms (microseconds / 1000), 10 s, with readable labels (`ClientTiming.tsx`). | Same. | done (PR 4) |
| Tab: Client - Memory | Client (client box). `<client>_client_memory`: a table (Area, "Memory Usage (MB)") and a stacked line, MB, 10 s (`ClientMemory.tsx`). | Same. | done (PR 4) |
| Tab: Global Dynamic Properties | Server. Stat whose parent matches `dynamic_property_values*`, id `consolidated_data`: a table of `children_string_values`, now with a search box (`DynamicProperties.tsx`, `controls/MinecraftDynamicPropertiesTable.tsx`). The `dynamic_properties` stats (for example `total_memory_used`, `save_velocity`) are in the stream but no tab charts them. | Same table. | done (PR 4) |
| Tab: Editor Network Stats | Server. `editor_network_stats`, id `consolidated_data`: multi-column table, columns "Packet Type", "Sent Count", "Received Count", "Sent Total Size", "Received Total Size", "Min Size", "Max Size" (two columns added), default sort by "Sent Count", 15 s, packet names not prettified. Table actions "Reset", "Pause", "Resume" run the game commands `/editorservertest payloadmetrics clear`, `pause`, `resume` through `run-minecraft-command` (`EditorNetworkStats.tsx`, `controls/MinecraftMultiColumnStatisticTable.tsx`). | Same; the actions use the crate's `runCommand`. | done (PR 4) |
| Tab: Server - Entity Systems | Server. Entity Systems profiler (below) over the stat groups `server_ecs_categories`, `server_ecs_entities`, `server_ecs_systems`, requests sent with `args.target` `server`; usable only when the game reports ECS version 5 or above (`prefabs/tabs/ServerEntitySystems.tsx`, `EntitySystemsProfiler.tsx`). | Same. | done (PR 4) |
| Tab: Client - Entity Systems | Client (client box). The same profiler over `<client>_client_ecs_categories`, `_entities`, `_systems`, `args.target` `client` (`prefabs/tabs/ClientEntitySystems.tsx`). | Same. | done (PR 4) |
| Entity Systems profiler | Debugger requests: "Start Entity System Profiler" (the response `args` is the game's ECS version, which gates features: 1 baseline, 2 system filtering, 3 entity details and row trends, 4 entity-system matrix CSV, 5 server profiler), "Stop Entity System Profiler", "Clear Entity System Profiler", "Filter Multi Entity System Profiler" (`entityIds`), "Filter Single Entity System Profiler", "Filter By System Entity System Profiler" (`systemIds`), "Request CSV Entity System Profiler" (`csvArgs` `groupEntities`, `groupSystems`; the response `args` is the CSV text). UI: filter mode (no filter, by entity, by single entity, by system), trend duration (15 s to 10 min), timing unit (ns, us, ms; entities default ms, systems default us), flat or grouped views, grouped tables with sparklines and a system category legend ("INVALID CATEGORY" for uncategorised), per-entity details (position X, Y, Z, dimension, and a teleport button that runs `/execute in <dimension> run tp "<client>" x y z`), CSV export of entity or system trends (`TimingUnit, GroupKey, Category, SampleIndex, ElapsedSeconds, TrendValue`, files `entity-trends-<time>.csv` and `system-trends-<time>.csv`) and of the entity-system matrix (`entity-system-profiler-<time>.csv`) (`prefabs/tabs/EntitySystemsProfiler.tsx`). | Request layer and CSV in the crate (names and args as upstream); tables and controls in the app. | done (PR 3, crate); done (PR 4) |
| Tab: Client - CPU Profiler | Client (client box). Debugger requests "Start CPU Profiler" and "Stop CPU Profiler" (buttons plus the result banner) feed a flame stream chart. The chart reads stat groups matching `.*<client>.*whisker.*` with the groups `low`, `mid`, `high` and `indents` (the `indents` rows give each scope's path and depth); capture window 5, 10 or 30 s, tree depth (all or root), time unit (ms, us, ns), lane display (range and midline, or midline only) (`prefabs/tabs/ClientCPUProfiler.tsx`, `controls/MinecraftProfilerFlameStreamChart.tsx`). This is the in-game client profiler; it is separate from the script profiler (1.9). | Requests and group parsing in the crate; chart in the app. | done (PR 3, crate); done (PR 4) |
| Chart kinds | Line, stacked line, stacked bar, single-value table, multi-column table, grouped table, dynamic properties table, flame stream chart; Y axis `Absolute`, `Centered` or `Mirrored`; resolvers absolute, difference, nested, parent-name; value scalar and tick range (`controls/*`, `StatisticResolver.tsx`). | App charts with the same resolvers, hand-made SVG with no chart library; `pow` is identity, as upstream's d3 scalePow with exponent 1. | done (PR 4) |
| Terminal summary | None upstream. | REPL `stats [filter]`: the latest value of every stat (last value, or the row count of an aggregated table). | done (PR 3) |
| `.mcstats` format | Text, one record per line. Optional first line is a header JSON `{"encoding":"utf8"}` or `{"encoding":"base64-gzip"}` (an empty or unknown encoding is plain text); if the first line has a truthy `tick` it is data (no header). With `base64-gzip` every later line is base64 of gzip of one `StatEvent2` JSON (`replay-stats-provider.ts` `_onReadNextLineFromReplayStream`). Parse failures notify "Failed to parse replay header." / "Failed to decode replay data." / "Failed to process replay data.". | `stats` module reader and writer; unit tests on files Beacon makes itself. | done (PR 3, crate) |
| Replay clock | Tick-paced: simulated tick seeded from the first record; every 1000/f ms the head record is applied only if its `tick` equals the simulated tick, then the tick increments. Default 20 Hz, 5 to 160 Hz; the stream is read with backpressure (pause above 512 pending lines, resume below 256). Upstream stalls if a gap appears in the tick numbers (reading of the code); Beacon jumps to the next record's tick. | Same, with the gap fix (a deliberate improvement; covered by a test). Records over 8 MiB decompressed are an error; the pending budget is 64 MiB. | done (PR 3, crate) |
| Replay controls | Opens paused; play (`resume`: starts the stream on first use), pause, restart (stop, reset and reload the view), faster (x2, max 160), slower (/2, min 5), speed set from a number clamped 5 to 160; the view shows the speed as `<n>hz` (`replay-stats-provider.ts`, `ReplayControls.tsx`, `minecraft-diagnostics.ts` messages `restart`, `pause`, `resume`, `slower`, `faster`, `speed`). | Same controls in the app; `beacon debug replay <file> [--speed HZ]` plays the file headless and prints stat updates (speed clamped 5 to 160, default 20); the app is the interactive replay UI with these controls. The crate's `ReplayStatsProvider` has `restart` with the other controls. | done (PR 3 crate; PR 4 app UI) |
| Replay results | `start()` resolves with counts of lines read and events sent (used by the upstream tests). | `ReplayStatsProvider::wait()` and `results()` return lines read and events sent. | done (PR 3) |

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
| Default port | 19144 (`README.md`, `package.json`). | Default for both modes. | done (PR 2) |
| Source layout guidance | Open the pack's folder; `localRoot` points at the folder holding the pack's scripts; TypeScript projects set `sourceMapRoot` and `generatedSourceRoot` (`README.md`). | The debug mirror makes this automatic (ARCHITECTURE 14.4). | done (PR 2) |
| Release and CI | Semantic release, vitest, eslint (`package.json`, `release.config.js`). | n/a. | n/a (upstream packaging) |
| Telemetry | None found in the sources read. | None (ARCHITECTURE 1). | n/a |

## 2. Beacon design

**Crate.** `crates/debugger` (`beacon-debugger`): std threads, `serde_json`, `notify` (the
source-map watcher, as in beacon-serve), no async runtime. It depends on `beacon-engine` only
for project resolution (the debug mirror and the lockfile, `crates/engine/src/debug.rs`
`resolve`); there is no network code in the engine. Modules (`crates/debugger/src`):

- `wire.rs`: framing (1.2).
- `protocol.rs`: typed messages, protocol versions 1 to 11 and their message shapes, capabilities.
- `session.rs`: connection, handshake, requests and events, debugger requests, diagnostics
  schema and activation, thread tracking, stack mapping, print rewriting, the source-map
  watcher. One `Session` is one attach.
- `config.rs`: the attach configuration (upstream fields plus `project`, `beaconTarget`,
  `beaconOutput`, `listenAddress`).
- `breakpoints.rs`: v6 request handler and the legacy handler (1.5).
- `sourcemap.rs`: loading, lookups, bias fallback, inline maps (1.6).
- `dap.rs`: the DAP server (Content-Length framing over stdio or TCP).
- `repl.rs`: the terminal front end.
- `mock.rs` (feature `mock`) and `crates/debugger/examples/mock_game.rs`: a scriptable game
  endpoint (listen or connect) for tests and manual runs.
- PR 3 (built): modules `stats`, `diagnostics`, `replay`, `profiler`, `reload` and `clock` in
  `crates/debugger/src`. `stats` holds the `StatEvent2` model, aggregation, the diagnostics
  descriptor model and script resolver, table search, CSV writer, `.mcstats` read and write, and
  the replay clock; `profiler` holds capture writing and TS mapping (1.9).

**CLI.** `beacon debug dap` is a stdio DAP adapter for Zed, Neovim, JetBrains, VS Code, Helix and
any other DAP client. `beacon debug dap --port N` is a TCP DAP server, bound to loopback.
`beacon debug attach` is a terminal REPL (`help` lists the commands): `b` / `d` / `bl`
breakpoints, `c`, `n`, `s`, `o`, `p`, `threads`, `bt`, `f`, `scopes`, `v`, `e`, `cmd` or
`/<command>`, `reload`, `exc on|off`, `request <name> [json]`, `wait [seconds]` (for scripts on
a pipe), `q`. Profiler and stats commands were added in PR 3. Every game-sourced string it prints has
control characters escaped (`\x1b` and so on), so game text cannot drive the terminal.
`beacon debug replay <file> [--speed HZ]` plays a `.mcstats` file headless and prints stat
updates (PR 3). The existing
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
- DAP error responses where upstream sends none (game errors, `launch`, unknown requests,
  `breakpointsClearedFromFileDelete` without a path); a `pathFormat` other than `path` is
  rejected, a missing one accepted.
- Messages sent with no connection fail the caller instead of vanishing; a write blocked for 30 s
  ends the session.
- `PrintEvent` rewriting replaces each match in place (upstream's string replace mangles a
  location that appears twice).
- The notice "Session terminated, ..." is sent before the DAP `terminated` event.
- Game notifications are DAP `output` events with category `important`.
- Game requests carry the session's own `request_seq`, not the DAP seq.
- The replay clock does not stall on a tick gap.
- A profiler capture without `$vscode.locations` produces only the JS file instead of failing.

**Desktop app deviations.**

- Only the current tab is mounted; history lives in a store outside React, so nothing is lost.
- Export CSV on every table.
- The game resumes automatically when the app attaches (noted in the UI).
- Tooltips and tick spacing differ cosmetically (bars report the bucket maximum).
- General chart history is 2 minutes (profiler lanes 10 minutes).
- Per-view bounds of 2000 series and 2,000,000 points, with a dropped-data note.
- The flame chart uses a separate label column, evenly spaced time ticks, and omits the parent/child ratios upstream computes but never shows.
- No file dialogs, shell or fs plugins (app policy), so paths are typed.

**VS Code commands** map to DAP custom requests (`runCommand`, `reload`, `startProfiler`,
`stopProfiler`, `debugger-request` / `debuggerRequest`, `diagnosticsSchema`,
`setDiagnosticsActive`, `syncDiagnosticsTabs`, `breakpointsClearedFromFileDelete`) and REPL
commands; the DAP custom event `diagnosticsSchema` carries the descriptors.

**UI.** The maintainer chose a Debugger screen in the existing desktop app (`apps/desktop`,
Tauri and React) for the home panel features, the live diagnostics charts, `.mcstats` replay
and the profiler. The app links `beacon-debugger` directly, as it links `beacon-serve`. No VS
Code is needed anywhere.

**Testing.**

- A mock game endpoint in the crate (scripted wire messages) covers handshake variants,
  breakpoints, stepping, prints, debugger requests, diagnostics messages and failures
  (`crates/debugger/tests`, `crates/cli/tests/debug.rs`).
- The official adapter, built from the v1.61.0 release by
  `integrations/vscode/test/e2e/build-adapter.mjs`, is run against the mock as an oracle for the
  mock (`integrations/vscode/test/e2e/oracle-mock.mjs`): the same scripted game must drive both
  adapters to the same DAP-visible results and the same game messages.
- The existing BDS e2e harness (`integrations/vscode/test/e2e/run.mjs`) runs a second time with
  `ADAPTER=beacon` against `beacon debug dap --port 0` on Windows CI
  (`.github/workflows/vscode-e2e.yml`, step "Debugger e2e (beacon adapter)").

**PR plan.**

| PR | Content |
|---|---|
| 1 | This document and the design in ARCHITECTURE 6.6 and 14.8. Docs only. |
| 2 (done) | Protocol 1 to 11 plumbing (version-dependent message shapes, debugger requests, `SchemaEvent` parsing, `diagnostics-set-active`), session, source maps, DAP server, REPL, log output, commands and reload requests, the source-map watcher. |
| 3 (built) | Profiler, reload on source change, stats (aggregation, descriptor model, script diagnostics resolver, table search, CSV) and replay in the crate and the REPL, and `beacon debug replay <file> [--speed HZ]`. |
| 4 (built) | Desktop Debugger screen (home panel, tabs and dynamic views, Entity Systems and CPU profiler views, charts, grouped tables, CSV dialog). |

## 3. In-game test (Windows)

A person tests with a real game on Windows, Bedrock or Education. Port 19144 is used
throughout. A dev build with the debug mirror is needed (`beacon build` or `beacon watch` on a
`dev` target). The commands below are the PR 2 ones.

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
   `beaconTarget` to a DAP attach). Beacon prints "listening on 127.0.0.1:19144".
3. In the game chat: `/script debugger connect`. Expect "Debugger connected to host" in the
   game, "Success! Debugger is now connected." in Beacon, and the protocol version printed.
4. Set a breakpoint in a `.ts` file on a line run by an event (REPL `b src/main.ts:12`, or
   in the editor), then `c` to let the game run, and trigger it in game. Check:
   - the stop shows the TS file and line, not the bundle;
   - `bt`, `scopes` and `v <ref>` show names and types; `e <expr>` works;
   - `n`, `s`, `o` and `c` behave; a breakpoint on a line with no code reports
     unverified;
   - `reload` and `cmd say hello` reach the game (version 4 or above);
   - a `console.log` or `world.sendMessage` print shows a `(src/file.ts:N)` location.
5. Disconnect (`q` / editor stop) and confirm the game keeps running without the debugger.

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

- With two script packs in the world and no `targetModuleUuid` (and no `--target`), the
  session lists both names and UUIDs and asks for one (REPL numbered choice).
- With a wrong passcode the game refuses and Beacon says so.
- Killing the game ends the Beacon session with a reason, no hang.
- Windows firewall: the first `listen` on a non-loopback address prompts; allow private
  networks only.
- With profiler support (PR 3): `profiler start`, run the pack for a few seconds, `profiler
  stop <dir>`; both `_JS` and `_TS` `.cpuprofile` files appear and open in a flame-graph
  viewer.
- With diagnostics (PR 3): `stats` shows tick time, entities and memory; `beacon debug replay <file>`
  plays a recorded `.mcstats` file headless and prints stat updates.
