# Beacon - Backlog

> Moved out of ARCHITECTURE.md in v0.4 (2026-10-15). Nothing here is committed or scheduled.
> Each item is revisited after the alpha (ARCHITECTURE.md section 14) with usage evidence from
> the team and collaborators. Design notes are kept so the ideas are not lost; review notes from
> the v0.3 architecture review are attached where relevant.

---

## B1. Visual graph authoring

Gameplay logic as node graphs (blocks with typed ports, connections, subgraphs), compiled to a
`@minecraft/server` TS runtime plus mcfunction. For designers and map makers; editable by agents.

| Package (TypeScript) | Role |
|---|---|
| `@beaconmc/graph-model` | Graph format (published spec), block registry, port compatibility |
| `@beaconmc/graph-runtime` | In-game signal dispatcher, bundled into the BP |
| `@beaconmc/graph-codegen` | `*.graph.json` -> TS + mcfunction; runs in the JS host as a generator |
| `@beaconmc/blocks-std` | Standard node library; blocks needing extra runtime libraries are optional packages |

- graph-model is bundled once and loaded in three places: JS host (build), daemon (MCP
  `graph.*` tools delegate to the host, JSON in/out), app (browser).
- Project metadata comes from `config.json`; `*.graph.json` holds only `graphs` and `definitions`.
- Graph `definitions` == `beacon add <kind>`; ports reference symbol kinds.

Review notes: a graph model, runtime, codegen, and block library are a product of their own.
The engine keeps the hooks it needs regardless (generators, single-writer document model,
symbol kinds), so adding graphs later does not require engine redesign.

## B2. Agent observability panel (ACP client + agent plugins)

A panel in the app (and a view in the VS Code extension) showing every AI agent working on
the project: sessions, subagent tree, status, plan, current tool call, files touched, and the
effect on `beacon check`.

```
AgentSession { id, agent (claude | codex | gemini | ...), origin, parentId?,
               status (running | awaiting-permission | idle | done | error),
               plan[], currentTool?, filesTouched[], diagnosticsDelta, usage? }
```

Sources: (1) ACP client for agents launched by Beacon; (2) Claude Code / Codex hook plugins
for agents started elsewhere (also the only reliable subagent-tree source; ACP has no
subagent concept); (3) attribution of calls to Beacon's own MCP tools.

Review notes: three integration surfaces tracking fast-moving external protocols, and a
forgeable event surface (hook events must be authenticated and sanitized before rendering).
Minimal v1 if revived: "files touched + `check` delta" from the file watcher plus MCP
attribution. Note: the Claude Code plugin as a **guardrail** (blocking PreToolUse hook) is
NOT in the backlog; it is in ARCHITECTURE.md 8.2.

## B3. Game capture for agents

Window-only capture of the Minecraft client (Windows Graphics Capture; ScreenCaptureKit on
macOS), low fps into an in-memory ring buffer, event-triggered frames (agent request,
content-log error, GameTest step, script `mark()`), token-economical delivery (change
detection, contact sheets, adaptive resolution, text-first pairing with inspector state,
WebP/JPEG). MCP tools `game.capture.now|watch|timeline|diff`.

Review notes, required if revived:
- Frames sent to an agent leave the machine (model provider): per-session consent, per-frame
  audit log entry, and a statement in the UI.
- Continuous capture (`watch`) only after human approval, never startable by an agent alone.
- OS-level indicator the agent cannot hide; rate and duration caps; optional HUD/chat redaction.
- In-game chat, coordinates, and other players' names are inside the window.
- ScreenCaptureKit permission is broader than one window on older macOS.
- Default to text state (inspector); pixels are the exception.
- Clean view before every capture or game check (user requirement, 2026-11-06): if the world is
  paused (pause menu) or the chat is open, the software closes it first (Esc), then captures, so
  frames are never a menu or a chat box. A check that needs the chat (the `<namespace> loaded`
  line) reads it first, then closes it. Needs the same input channel as the inspector (B4); no
  such channel exists yet, so Play today does not touch the game window.

## B4. Game inspector

Live view of game state over the debug/script bridge (entities, scoreboards, dynamic
properties, tags). Prerequisite for the text-first half of B3.

## B5. Cinematic editor

Timeline of camera keyframes (position, rotation, easing, fades), text/sound cues, previewed
live in the game through the dev bridge, compiled to `/camera` commands (mcfunction) or a
script-API sequence. Agents can author it from a description since it is plain data. Requested
by the one user-research respondent (ARCHITECTURE.md 2.3).

## B6. Native script-debug bridge

**Status: in progress; PR 1 to PR 4 built (`crates/debugger`: wire protocol, DAP server, REPL, stats, replay, profiler, reload; the desktop Debugger screen). What remains is the in-game confirmation on Windows (Bedrock, Education, BDS); see ARCHITECTURE 14.8 and [debugger-parity.md](debugger-parity.md).**
UI decision (2026-12-09): maintainer decision to put the debugger UI (home panel features, live
diagnostics, `.mcstats` replay, profiler) in a Debugger screen of the desktop app, linking
`beacon-debugger` directly; no VS Code needed.

New crate `beacon-debugger` speaks the minecraft-debugger wire protocol (verified against upstream
in [debugger-parity.md](debugger-parity.md), gated on `ProtocolVersion`): `beacon debug dap`
(standalone DAP adapter for any DAP client), `beacon debug attach` (REPL), `beacon debug replay`
(headless `.mcstats` playback), stats/profiler/replay in the app's Debugger screen, tests against
a mock game and BDS. Design in ARCHITECTURE.md 6.6. Not part of this effort, a later idea: MCP
`debug.*` tools for MCP clients. Fork policy from ARCHITECTURE.md 6.6 applies.

## B7. Evals

Benchmark of authoring tasks graded on: diagnostics clean; static assertions on emitted packs;
GameTests on headless BDS. BDS has no client: it verifies behavior and scripts, never
rendering, models, or particles. BDS downloaded with explicit, logged EULA acceptance, never
redistributed.

## B8. Blockbench and Snowstorm plugins

Via protocol, not embedding (both upstreams appear to be GPL-3.0, to verify). Plugins talk to
`beacon serve`: open/save models and particles in the project, hot reload, id autocomplete.

## B10. Text generation for non-JSON, non-TS files (needed)

**Status: slices 1 and 2 built (ARCHITECTURE 14.6): `.mcfunction` and `.lang` expander, `if`/comparisons/methods/f-strings, symbols, migrate. Open: migrating `.lang` templates that feed a merged output (per-source attribution), dict `foreach`, `_map.py` computed scopes.** Needed, not speculative. Requested by the team on 2026-10-19 after the phase-3
migrations. A way to *generate* `.mcfunction`, `.lang` and other text files from compact
source, the way the subfunctions / system_template text templating did: loops
(`for <i 1..11 1>:`), inline expressions (`eval:`), nested function definitions, function
trees, schedules.

Why: today `beacon migrate` freezes the oracle's expansion of subfunctions syntax into static
files (14.3), so a loop of 11 becomes 11 hand-maintained copies. Generators already cover
JSON and TS; text files have no equivalent besides writing a JS generator that emits strings.

Design notes:
- Runs in the JS host like generators (same sandbox, trust and cache rules), or as a small
  built-in expander with a fixed grammar (no code), whichever keeps `check`/LSP able to see
  definitions and references through it (rename of an id inside a loop must still work).
- `beacon migrate` would then translate subfunctions syntax into this form instead of freezing
  the expansion.
- Scope: `.mcfunction` and `.lang` first; other text formats on demand.

## B11. Package variants (needed)

**Status: slice 1 built (ARCHITECTURE 14.7): variant config, path excludes, `define`, world
name, derived UUIDs with their own release records, file names, `forbid` checks. Open: see
"Later slices" below.** Needed, not speculative: an Education map project had to ship a
second world without one optional feature (its audio, sound definitions, script code and
settings UI) next to the normal world, attached to every release. Without first-class support
it took nested build profiles, custom filters to strip files and registry entries after the
fact, a custom packer for the second archive, hand-derived UUIDs and a custom validator.

A **variant** is a named transform of a target's content and identity. Targets stay what they
are (artifact x edition, 4.4); a target lists the variants it also builds, and the base is
always built:

```jsonc
"beacon": {
  "variants": {
    "lite": {
      "suffix": "-lite",                       // file-name suffix (default "-<name>")
      "worldName": "My Map (Lite)",            // LevelName + levelname.txt (wins over the target's)
      "define": { "MUSIC": false },            // merged over the target's `define`
      "exclude": ["RP/sounds/**/music/**", "BP/functions/**/music/**"], // dropped before manifests
      "forbid":  ["RP/sounds/**/music/**"],    // must not ship (error), checked on the final packs
      "uuidSeed": "lite"                       // seed of the derived UUIDs (default: the name)
    }
  },
  "targets": {
    "world": { "edition": "bedrock", "artifact": "mcworld", "world": "worlds/main",
               "variants": ["lite"] }
  }
}
```

`beacon build --target world` (or `--all`) writes `dist/<project>-world.mcworld` and
`dist/<project>-world-lite.mcworld`: one command, predictable names for a CI upload step.
The config lives in `config.json`, which the project owns; nothing goes into build scripts or
CI files that a shared project template may overwrite.

Pipeline (5.1): plans are expanded per (target x variant). For a variant plan:

- **Content.** `exclude` drops items by destination (`BP/...`, `RP/...`, or
  `<output>/BP/...` to name one output) right after a plan's items are assembled (routed files,
  generator output, script bundle), before manifests and derived registries, so nothing
  references what was dropped. Static outputs are prebuilt and never filtered.
- **Code.** `define` reaches generators (`ctx.define`) and esbuild (`beacon.define.X`)
  exactly like a target's. Measured with esbuild 0.28.2: a `define`d `false` branch is kept
  as `if (false) { ... }` (its imports are tree-shaken, its literals are not) unless the bundle
  is built with `--minify-syntax`, which removes it and keeps names readable (later slice).
- **Identity.** Every UUID of a variant (pack headers, modules, script module, world template,
  skin pack) is derived: `blake3("beacon-variant\0" + seed + "\0" + release uuid)`, formatted
  as a v4-shaped UUID, the same scheme as dev UUIDs (4.2). Derivation is applied to a view of
  the lockfile, so every reference (BP -> RP dependency, world pack lists, template header)
  is rewritten by construction. Clients that cached one variant's packs never use them for the
  other. Static outputs keep their own UUIDs.
- **Versions.** A variant pack is a pack of its own: `beacon.lock.json` keeps its release
  records under `variants.<seed>` (absent when a project has no variants, so existing lockfiles
  are unchanged), and `beacon pack` decides its version from its own content hash (4.2.1).
- **Validation.** `forbid` globs are checked on the final pack content (after merge, derived
  registries and legacy filters); a match is `VariantForbidden` (error) and nothing ships.
- **Not on dev and skin pack targets** (slice 1): dev folders and the managed dev world are
  named per target, and a skin pack has no content to vary. `ConfigField` error.

Later slices (in order of evidence):

- Asset groups: drop `sound_definitions.json` entries whose sounds were excluded, `.lang` keys
  by prefix, and registry entries pointing into excluded paths (today `exclude` is path-level;
  a hand-written registry file keeps its entries).
- Source-level selection: `module.json` `variants: [...]` / `exceptVariants` so a module (an
  alternative dialogue set, a settings screen) exists only in some variants. Changes routed
  script entries, so the bundle key gains the variant.
- `--minify-syntax` for variant (or all release) bundles, decided together with its effect on
  content hashes of existing projects.
- `forbid` on content, not only paths: ids, lang keys and text patterns that must not appear.
- Pack display name per variant (`packMeta` overrides).
- Variants on `dev` targets (per-variant dev folders and dev worlds).

## B12. Static checks for errors that only show in the content log (needed)

Lessons from recent Bedrock and Education map work: each of these reached a release and was
found only in the in-game content log. The game cannot run on a build server, so static checks
are the only safety net there. Each item is a `beacon check` rule with its own code; all are
version-aware through the target's `targetVersion` and schema set (5.8).

- **Component field types** by `format_version`: an enum-string field given a boolean, an
  entity property whose default does not match its declared type. Needs typed component
  schemas, not only shape schemas.
- **Early-execution APIs**: top-level script code (module scope, before `world` is ready)
  calling APIs that throw in early execution, e.g. native constructors such as
  `MolangVariableMap`. Needs an "allowed in early execution" flag in the API index (8.4).
- **Events**: `triggerEvent` / `minecraft:trigger` / script event names that the target
  entity does not define (symbol table, 5.7).
- **Materials**: an entity material reference written as `name:parent` (inheritance syntax
  belongs only in `.material` files), or a material defined neither in the project nor in
  vanilla. Ships a per-version vanilla materials list, like the API index.
- **Particles**: `facing_camera_mode` values that leave a quad free to roll when the
  emitter's intent is a fixed plane (note-level hint with the alternatives).
- **Coplanar quads**: geometry cubes or particle planes lying exactly on block faces
  (integer coordinates) z-fight; a lint with a suggested epsilon offset.
- **Performance hints**: entities without `minecraft:conditional_bandwidth_optimization`;
  particle quads per tick estimated from emitter rates and lifetimes.
- **Project text rules** (opt-in, per project in `config.json`): no chat output
  (`tellraw`, `sendMessage`) when a project forbids it; actionbar length limits; no bold
  formatting code in dialogue text (bold widens lines, which then overflow without
  wrapping); `.lang` key parity across locales.
- **Script module versions**: manifest dependency versions vs the installed typings vs
  `min_engine_version`, and every used API present in the declared module version (extends
  the phase-4 API checks to the manifest side).

## B13. Release asset set (needed)

- **Release-ready output folder**: `beacon pack` already writes every target; add a
  `dist/release.json` (file name, target, variant, edition, pack UUIDs and versions,
  sha256) so any CI, or a person, uploads the same set. Motivation: draft releases on the
  hosting side do not trigger release workflows, so assets were attached by hand.
- **One version source**: `beacon pack --set-version` exists per pack; add a project-wide
  `--version` / `BEACON_VERSION` that stamps every manifest of a release in one step (with
  `versionPolicy: manual`).
- **Test world next to the release**: a "no packs" world linked to the dev packs plus the
  template and add-on outputs from one command with predictable names (`targets` +
  `embedPacks: false` cover most of it; the gap is a world whose pack lists point at the dev
  UUIDs, 4.2).
- **Project-owned build config**: everything a build needs stays in `config.json` and
  `module.json`. Projects synced from a shared template get their build scripts and CI
  workflows overwritten on every sync, so nothing project-specific may live there; `beacon
  init` templates should keep CI files generic (call `beacon pack`, upload `dist/`).
- **Debug switches stripped from release**: a target `define` such as `LOG: false` plus
  `--minify-syntax` (B11) removes logging code from release bundles; document the pattern.

## B14. World and art tooling (to decide: core or plugins)

Headless world-save operations that map projects needed: void or flat world generation,
removing everything outside a polygon play area, filling blocks, a top-down render of the map
with a legend (for review in pull requests), and headless screenshots or key art for store
pages. World *conversion* and block-level editing already have mature external tools; the
likely shape is a plugin (5.10) or an external tool driven by `beacon`, with only the world
generation that `beacon init` and the dev world need (14.2) in core.

## B15. In-game verification workflow

In-game checking is the bottleneck, and it is done by a person.

- **Test checklist per change**: from the diff of emitted packs between two builds (files,
  ids, lang keys, functions), produce a short list of what to check in game.
- **Content log import**: parse a pasted content log into diagnostics mapped back to source
  files (emit ledger + symbol table), so errors seen in game land in the same view as
  `beacon check`.

## B9. Other

- TUI for the CLI.
- `additionalPacks` RFC to the project-config-standard (purely additive; only after
  multi-pack has users).
- Shared content modules across projects (git/npm-distributed Beacon modules).
- UUID rotation command.
- In-game photo editing (better as a separate tool).
