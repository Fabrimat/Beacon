//! Contract: diagnostics (6.3). Every diagnostic has a stable [`Code`]; workstreams add
//! variants here (with a doc string, which `beacon explain` renders), never ad-hoc strings.
//! SARIF 2.1 is the machine format; the compact text view is the default.

use crate::path::RelPath;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Note,
}

/// 1-based line/column; `None` when only the file is known.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Span {
    pub path: RelPath,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

/// A text edit shaped like an LSP `TextEdit` (6.3 fix-its).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fix {
    pub description: String,
    pub path: RelPath,
    /// Byte range in the file; `start == end` inserts.
    pub start: usize,
    pub end: usize,
    pub replacement: String,
    pub safe: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Diagnostic {
    pub code: Code,
    pub severity: Severity,
    pub message: String,
    pub span: Option<Span>,
    /// Other locations involved (e.g. the other file of a collision).
    pub related: Vec<Span>,
    pub fixes: Vec<Fix>,
}

impl Diagnostic {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: code.default_severity(),
            code,
            message: message.into(),
            span: None,
            related: Vec::new(),
            fixes: Vec::new(),
        }
    }

    pub fn at(mut self, path: RelPath, line: Option<u32>, column: Option<u32>) -> Self {
        self.span = Some(Span { path, line, column });
        self
    }

    pub fn related(mut self, path: RelPath) -> Self {
        self.related.push(Span {
            path,
            line: None,
            column: None,
        });
        self
    }
}

macro_rules! codes {
    ($( $(#[doc = $doc:literal])+ $name:ident = $id:literal, $sev:ident; )+) => {
        /// Stable diagnostic codes. The id string (`BCN0001`) never changes meaning.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Code { $( $(#[doc = $doc])+ $name, )+ }

        impl Code {
            pub const ALL: &[Code] = &[$(Code::$name),+];
            pub fn id(self) -> &'static str { match self { $(Code::$name => $id),+ } }
            pub fn default_severity(self) -> Severity { match self { $(Code::$name => Severity::$sev),+ } }
            /// Long explanation for `beacon explain`.
            pub fn doc(self) -> &'static str { match self { $(Code::$name => concat!($($doc, "\n"),+)),+ } }
            pub fn from_id(id: &str) -> Option<Code> {
                Self::ALL.iter().copied().find(|c| c.id().eq_ignore_ascii_case(id))
            }
        }
    };
}

impl serde::Serialize for Code {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.id())
    }
}

impl<'de> serde::Deserialize<'de> for Code {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let id = String::deserialize(d)?;
        Code::from_id(&id).ok_or_else(|| serde::de::Error::custom(format!("unknown code {id}")))
    }
}

codes! {
    /// `config.json` is missing, unreadable, or not valid JSON.
    ConfigInvalid = "BCN0001", Error;
    /// A `config.json` field has the wrong type or an invalid value (e.g. namespace `minecraft`).
    ConfigField = "BCN0002", Error;
    /// `module.json` is not valid JSON or does not match its schema.
    ModuleJsonInvalid = "BCN0003", Error;
    /// A file in a module matches no convention rule and no `module.json` path.
    /// Fix: rename it with a known suffix, or map it in `module.json` `paths`.
    UnknownSuffix = "BCN0010", Warning;
    /// Two items route to the same destination and neither declares a merge policy.
    /// Fix: rename one, or set `onConflict` in `module.json`.
    RouteCollision = "BCN0011", Error;
    /// Two destinations differ only by letter case; they collide on Windows and macOS.
    CaseFoldCollision = "BCN0012", Error;
    /// A path is not portable: reserved device name, trailing dot/space, `:` or a character
    /// Windows rejects.
    NonPortablePath = "BCN0013", Error;
    /// A module is not covered by any output's `include` globs.
    ModuleWithoutOutput = "BCN0014", Error;
    /// A target's `world` folder (or a `worlds` glob match) does not exist or is not a world
    /// (no `level.dat`).
    WorldNotFound = "BCN0015", Error;
    /// A static output's `bp`/`rp` folder is missing, outside the project, or has no valid
    /// `manifest.json`.
    StaticPackInvalid = "BCN0016", Error;
    /// Two packs (generated or static) share a header UUID; the game loads only one of them.
    DuplicatePackUuid = "BCN0017", Error;
    /// The same `.lang` key is defined twice across modules.
    LangDuplicateKey = "BCN0020", Error;
    /// JSON deep merge found two different scalar values for the same key.
    MergeConflict = "BCN0021", Error;
    /// A file taking part in a merge could not be read, or is not valid JSON.
    MergeInputInvalid = "BCN0022", Error;
    /// A `module.json` `hooks` entry names a function file that does not exist in the module.
    /// Fix: use the module-relative path without extension (`functions/loop`).
    HookUnknownFunction = "BCN0024", Error;
    /// A symlink, junction, or other reparse point inside the project was skipped. User code
    /// never sees files outside the project root.
    ReparsePointSkipped = "BCN0030", Note;
    /// A world's `level.dat` could not be read or edited (bad header or NBT, or a `levelDat`
    /// override with an unknown path or the wrong type).
    LevelDatInvalid = "BCN0031", Error;
    /// `embedPacks: false`: the world references packs that the artifact will not contain.
    EmbedPacksMissing = "BCN0032", Warning;
    /// The `marketplace` target's `art` folder lacks expected store or marketing art.
    ArtMissing = "BCN0033", Warning;
    /// A generator threw, failed to compile, or returned something that is not content.
    GeneratorError = "BCN0040", Error;
    /// A generator exceeded its time budget.
    GeneratorTimeout = "BCN0041", Error;
    /// A generator exceeded its memory limit.
    GeneratorOutOfMemory = "BCN0042", Error;
    /// A generator import could not be resolved (only relative paths, JSON and `beacon:*`
    /// modules are allowed).
    ImportUnresolved = "BCN0043", Error;
    /// The project has code to run (generators, plugins) and is not trusted. Run with
    /// `--trust` or trust it from the app/editor. Restricted mode still validates.
    Untrusted = "BCN0050", Error;
    /// esbuild was not found. Set `BEACON_ESBUILD`, or install it (`npm i -D esbuild`).
    BundlerMissing = "BCN0060", Error;
    /// The game-script bundle failed.
    BundleError = "BCN0061", Error;
    /// esbuild was found outside the pinned download (PATH or `node_modules`); its version is
    /// not the one Beacon pins, so bundles may differ across machines.
    BundlerUnpinned = "BCN0062", Note;
    /// A pinned tool download failed (network, HTTP status, or disk).
    DownloadFailed = "BCN0063", Error;
    /// A downloaded file does not match its pinned blake3 hash; it was discarded.
    DownloadHashMismatch = "BCN0064", Error;
    /// A download is needed but was not confirmed. Pass `--yes`, or run on a TTY to be asked.
    DownloadNeedsConfirm = "BCN0065", Error;
    /// `beacon.lock.json` would change but `--frozen` was given.
    LockfileFrozen = "BCN0070", Error;
    /// `beacon.lock.json` is not valid.
    LockfileInvalid = "BCN0071", Error;
    /// A `manifest.json` in a `packs.*` folder was edited by hand; it is generated output.
    ManifestDrift = "BCN0072", Warning;
    /// A pack's content changed since its last release but its version did not
    /// (`versionPolicy: "manual"`). Fix: `beacon pack --set-version <x.y.z>`.
    PackVersionStale = "BCN0073", Error;
    /// A new pack version is not greater than the last released one; versions are monotonic.
    PackVersionNotMonotonic = "BCN0074", Error;
    /// A pack changed since its last release; the next `beacon pack` will bump its version.
    PackReleaseBehind = "BCN0075", Warning;
    /// A file could not be written (locked by the game, permissions, path too long).
    EmitFailed = "BCN0080", Error;
    /// The emit ledger is missing or corrupt; no stale files were deleted.
    LedgerMissing = "BCN0081", Warning;
    /// An output folder (or a folder between it and its base) is a symlink or junction, so
    /// writes would land wherever it points. Untrusted builds refuse to write through it
    /// (error); trusted builds write and warn (e.g. a pack folder junctioned into com.mojang).
    OutputIsLink = "BCN0082", Warning;
    /// Generated agent docs (`AGENTS.md`) are out of date with the project. Fix: regenerate
    /// them (`beacon fix`).
    AgentDocsStale = "BCN0090", Error;
    /// `beacon migrate` found something it cannot convert (unknown legacy filter layout, a
    /// map feature with no Beacon equivalent, an unreadable `config.json`). Nothing is written.
    MigrateUnsupported = "BCN0100", Error;
    /// Migration flattened a legacy construct into plain files (e.g. a one-to-many map loop
    /// imported as its evaluated output). The result builds the same; the structure is lost.
    MigrateFlattened = "BCN0101", Warning;
    /// Migration dropped a legacy construct because Beacon derives it (e.g. conflict policies
    /// on `item_texture.json`) or because it had no effect on the output.
    MigrateDropped = "BCN0102", Warning;
    /// A legacy piece the migrator kept as-is and lists for porting by hand (pre-build script,
    /// generator candidate, env branch, Python plugin, Regolith filter).
    MigrateToPort = "BCN0103", Note;
    /// The migrated project does not build packs equal to the legacy output (`--oracle`).
    /// Each difference is listed; none are hidden.
    MigrateOracleDiff = "BCN0104", Error;
    /// The `migrate --out` directory is invalid: inside, equal to, or linked to the legacy
    /// project, or not empty without `--force`.
    MigrateOutInvalid = "BCN0105", Error;
    /// A legacy map read an environment variable; its value at migration time decided the
    /// output. Port the branch to a target `define` or `ctx.edition`.
    MigrateEnvRead = "BCN0106", Note;
    /// Migration kept a subfunctions `.mcfunction` source as it is: Beacon expands it at build
    /// time, and its expansion was checked equal to the legacy output. Its module's
    /// `scope.json` holds the scope names it reads.
    MigrateTranslated = "BCN0107", Note;
    /// A `legacy_filter` plugin (a Regolith filter run as an external process) failed or
    /// exited non-zero.
    LegacyFilterFailed = "BCN0120", Error;
    /// A `legacy_filter` wrote outside its temp directory or produced a path that is not
    /// portable; its output was discarded.
    LegacyFilterEscaped = "BCN0121", Error;
    /// The Claude Code `PreToolUse` hook denied a direct edit to a generated file (lockfile,
    /// generated manifest, generated doc section); use the owning `beacon` command instead.
    HookDenied = "BCN0130", Note;
    /// A reference names a namespaced id (entity, item, block, function, animation, texture,
    /// sound, lang key) that no output defines and the game does not ship. Fix: correct the
    /// id or define it.
    SymbolUnresolved = "BCN0140", Warning;
    /// The same id is defined twice across behavior packs (outputs or static packs); the game
    /// keeps one of them. Resource-pack overrides are not duplicates (4.3).
    SymbolDuplicate = "BCN0141", Error;
    /// An output references an id defined only in an output it does not list in `dependsOn`
    /// (4.3). Lint only: dependencies are never added automatically.
    SymbolCrossOutput = "BCN0142", Warning;
    /// A rename cannot be applied: the new id is invalid or already defined, or an occurrence
    /// is not editable (a static output, an id computed by a generator). Nothing was written.
    RenameBlocked = "BCN0143", Error;
    /// No API index is available for this `targetVersion` (not downloaded yet, or no pins for
    /// that version); component, vanilla-id and script-API checks were skipped. Fix: run
    /// `beacon api --fetch` (asks before downloading).
    ApiIndexMissing = "BCN0150", Note;
    /// A JSON component or field is not part of this game version's schema (misspelled,
    /// invented, or removed).
    ApiUnknownComponent = "BCN0151", Warning;
    /// A `minecraft:` id is not part of this game version's vanilla data.
    ApiUnknownVanillaId = "BCN0152", Warning;
    /// A script imports a name the `@minecraft/*` module version does not export.
    ApiUnknownScriptMember = "BCN0153", Error;
    /// A `scriptModules` version does not exist for this `targetVersion`, or differs from the
    /// installed npm typings.
    ApiScriptModuleVersion = "BCN0154", Error;
    /// A script uses an API marked `@deprecated` in this module version.
    ApiDeprecated = "BCN0155", Warning;
    /// The running `beacon serve` daemon has a different engine or protocol version and other
    /// clients are attached, so it was not restarted. Close them or run `beacon serve --stop`.
    ServeVersionMismatch = "BCN0160", Error;
    /// `beacon serve` could not be started or reached (lock held without a handshake, pipe or
    /// socket error, start timeout).
    ServeUnavailable = "BCN0161", Error;
    /// An MCP write tool needs a grant the operator did not give on the server command line
    /// (`beacon serve --stdio --mcp --allow edit,build,release,deploy`).
    GrantRequired = "BCN0162", Error;
    /// A file has unsaved changes in an editor; the edit was not written to disk. Save or
    /// revert the buffer, then retry.
    DocumentDirty = "BCN0163", Error;
    /// An edit was made against an old version of a file (another client or the disk changed
    /// it since it was read); nothing was written. Reload the file and retry.
    DocumentStale = "BCN0164", Error;
    /// A git-sourced plugin has no pin in `beacon.lock.json`. Fix: `beacon plugin update <id>`.
    PluginUnpinned = "BCN0170", Error;
    /// A pinned plugin's fetched tree does not match the content hash in the lockfile; it was
    /// not run.
    PluginHashMismatch = "BCN0171", Error;
    /// `beacon plugin update` failed: git missing, fetch failed, the ref does not exist, or it
    /// is not a full commit SHA or tag.
    PluginUpdateFailed = "BCN0172", Error;
    /// A Beacon debug configuration in `.vscode/launch.json` names an output or target that
    /// does not exist, or an output without scripts.
    LaunchConfigStale = "BCN0180", Warning;
    /// A GameTest failed on BDS (`beacon test`). The message is the test's failure text.
    GameTestFailed = "BCN0190", Error;
    /// A GameTest did not finish within its tick budget, or the whole run hit `--timeout`.
    GameTestTimeout = "BCN0191", Error;
    /// `beacon test` found no GameTests: no behavior pack registers one, the pack does not
    /// depend on `@minecraft/server-gametest`, or the test filter matched nothing.
    GameTestNone = "BCN0192", Warning;
    /// BDS is needed and the Minecraft EULA was not accepted. Fix: `beacon test --accept-eula`
    /// (or accept it in the app); the acceptance is logged, BDS is never redistributed.
    BdsEulaRequired = "BCN0193", Error;
    /// BDS did not start, rejected a pack, or exited before the tests finished; the console
    /// tail is in the message.
    BdsFailed = "BCN0194", Error;
    /// No Minecraft install was found for this edition (GDK, UWP or Education layouts), so
    /// Play cannot deploy or launch. Fix: Start Minecraft once, sign in and reach the main menu, then retry.
    MinecraftNotFound = "BCN0200", Warning;
    /// An update failed verification (signature, size or hash, or a version not newer than
    /// the installed one) and was discarded. Updates fail closed: nothing was installed.
    UpdateRejected = "BCN0210", Error;
    /// This build has no update key or no update feed, so the updater is off. Updates are
    /// never installed without a verified signature.
    UpdateDisabled = "BCN0211", Note;
    /// An `.mcfunction` template (subfunctions syntax) or its module's `scope.json` is
    /// malformed: bad indentation, a malformed block header, `UNPACK:SUBFUNCTION` not on line 1,
    /// a command where only definitions are allowed, a subfunction defined twice, or a
    /// construct Beacon does not expand (`if`, `functiontree`, `UNPACK:HERE`, `>`, `assert`):
    /// expand that part by hand or port it to a generator. Reported at the template's line.
    TemplateSyntax = "BCN0220", Error;
    /// An `eval` expression of an `.mcfunction` template failed (unknown name, missing key,
    /// wrong type) or uses syntax Beacon does not evaluate: only names, int/float/string
    /// literals, `x[i]`/`x['k']`, parentheses and `+ - *` are expanded; `foreach` takes lists.
    TemplateExpr = "BCN0221", Error;
    /// An `.mcfunction` template hit a limit (loop iterations, evaluated lines, output lines,
    /// files or bytes, block or expression nesting). Templates run untrusted, so every limit
    /// is an error, never a truncated output.
    TemplateLimit = "BCN0222", Error;
    /// A package variant ships a file one of its `forbid` globs matches (BACKLOG B11). The
    /// variant's artifacts are not written: add the path to the variant's `exclude`, or move
    /// the content to a module the variant does not build.
    VariantForbidden = "BCN0230", Error;
    /// Internal error; please report it.
    Internal = "BCN0999", Error;
}

/// Stable process exit codes (6.2).
pub mod exit {
    pub const OK: i32 = 0;
    /// Diagnostics with severity error.
    pub const DIAGNOSTICS: i32 = 1;
    pub const USAGE: i32 = 2;
    pub const UNTRUSTED: i32 = 3;
    pub const INTERNAL: i32 = 4;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_unique_and_documented() {
        let mut ids: Vec<_> = Code::ALL.iter().map(|c| c.id()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), Code::ALL.len());
        assert!(Code::ALL.iter().all(|c| !c.doc().trim().is_empty()));
        assert_eq!(Code::from_id("bcn0011"), Some(Code::RouteCollision));
    }
}
