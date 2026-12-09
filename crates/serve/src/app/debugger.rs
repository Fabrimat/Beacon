//! The Debug screen's core: one live script-debugger session and any number of `.mcstats`
//! replays, on top of `beacon-debugger` (the parity table is `docs/debugger-parity.md`, 1.7-1.10).
//!
//! ```text
//! webview --invoke debug_*--> AppCore (this file) --> beacon_debugger::Session / ReplayStatsProvider
//! webview <--events (emit)--- pump thread, one per view: events, prompts, 16 ms stat batches
//! ```
//!
//! - **Costs nothing until used.** `AppCore` holds an empty [`DebugHost`]; a session or a replay
//!   creates its pump thread when it is opened, and closing it (detach, termination, replay
//!   close) ends the thread and drops every handle. No watcher and no socket exist before that.
//! - **No locks across slow calls.** `attach` (connect retries), `debugger_request` (10 s),
//!   `close` and replay `stop` (join a thread) always run with the host mutex released.
//! - **Prompts** (passcode, target selection) are the session's `Frontend` questions: the reader
//!   thread blocks on a channel until `debug_prompt_answer`, a timeout, or a detach.
//! - **Untrusted text.** Everything the game sends (output, stat names and values, schema,
//!   request answers, plugin names) passes [`sanitize`] before it reaches the webview.
//! - Files are written only by Beacon, under names Beacon makes: captures by the crate (into the
//!   folder asked for), CSV exports into `<project>/.beacon/exports` (`create_new`, size cap).

use super::{AppCore, AppError, AppResult, MAX_TEXT, events, sanitize, sanitize_value};
use beacon_debugger::config::{AttachConfig, Explicit};
use beacon_debugger::diagnostics::{
    self, DiagnosticsTabDescriptor, PrefabTab, RequestTarget, TimingUnit, TrendRow, merge_tabs,
};
use beacon_debugger::profiler;
use beacon_debugger::protocol::{Capabilities, LogLevel, Plugin};
use beacon_debugger::reload::{self, ReloadOptions};
use beacon_debugger::replay::ReplayStatsProvider;
use beacon_debugger::session::{Event, Frontend, Session};
use beacon_debugger::stats::{ListenerId, StatBatcher, StatData, StatUpdate, StatsListener};
use beacon_engine::debug::Mode;
use beacon_engine::diag::Code;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How the app pushes an event to the webview (`app.emit` in the shell, a recorder in tests).
/// Called from the session's reader thread and the pumps: it must not block.
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// The view id of the live session; a replay's id is its canonical path.
pub const LIVE_VIEW: &str = "live";
/// Stat updates are posted at most this often (the reference panel's flush delay).
const FLUSH: Duration = Duration::from_millis(beacon_debugger::stats::STAT_BATCH_FLUSH_DELAY_MS);
/// How long a passcode or target prompt waits for the user.
pub const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);
/// Replays open at once.
pub const MAX_REPLAYS: usize = 8;
/// Largest `.mcstats` file the app opens.
pub const MAX_REPLAY_BYTES: u64 = 256 << 20;
/// Largest CSV the app writes.
pub const MAX_EXPORT_BYTES: usize = 32 << 20;
/// Bounds of what the webview may hand over to be written (before the CSV is built).
pub const MAX_EXPORT_ROWS: usize = 200_000;
pub const MAX_EXPORT_COLUMNS: usize = 64;
pub const MAX_EXPORT_CELL: usize = 4096;
pub const MAX_TREND_VALUES: usize = 2000;

/// The tabs the app ships (upstream v1.61.0's prefabs): name and the collectors each one turns on.
/// The scripting, client, entity-systems and editor tabs list none (as upstream does).
const PREFABS: &[(&str, &[&str])] = &[
    ("World", &["entities", "chunks"]),
    ("Server - Memory", &["app_memory", "runtime_memory"]),
    ("Server - Timings", &["server_tick_timings", "commands"]),
    (
        "Server - Packets",
        &["packets", "networking_packets_details"],
    ),
    ("Server - Bandwidth", &["packets"]),
    ("Server - Scripting Handle Counts", &[]),
    ("Server - Scripting Subscriber Counts", &[]),
    ("Server - Entity Systems", &[]),
    ("Client - Timings", &[]),
    ("Client - Memory", &[]),
    ("Client - Entity Systems", &[]),
    ("Client - CPU Profiler", &[]),
    ("Global Dynamic Properties", &[]),
    ("Editor Network Stats", &[]),
];

/// The debugger requests the webview may send (the Entity Systems and CPU profiler tabs). The
/// matrix CSV request is not one of them: its answer is a whole file, so it never crosses the
/// webview (`debug_export_matrix` asks and writes in one go).
const REQUESTS: &[&str] = &[
    diagnostics::REQ_START_ENTITY_SYSTEM_PROFILER,
    diagnostics::REQ_STOP_ENTITY_SYSTEM_PROFILER,
    diagnostics::REQ_CLEAR_ENTITY_SYSTEM_PROFILER,
    diagnostics::REQ_FILTER_MULTI_ENTITY,
    diagnostics::REQ_FILTER_SINGLE_ENTITY,
    diagnostics::REQ_FILTER_BY_SYSTEM,
    diagnostics::REQ_START_CPU_PROFILER,
    diagnostics::REQ_STOP_CPU_PROFILER,
];

fn prefab_tabs() -> Vec<PrefabTab> {
    PREFABS
        .iter()
        .map(|(n, c)| PrefabTab {
            name: (*n).into(),
            collector_names: c.iter().map(|c| (*c).into()).collect(),
        })
        .collect()
}

fn bad(msg: impl AsRef<str>) -> AppError {
    AppError::new(Code::ConfigField, msg.as_ref())
}

fn failed(msg: impl AsRef<str>) -> AppError {
    AppError::new(Code::EmitFailed, msg.as_ref())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// [`sanitize`], without the copy work for the common clean string.
fn clean(s: &str) -> String {
    if s.len() <= MAX_TEXT && !s.chars().any(char::is_control) {
        s.to_owned()
    } else {
        sanitize(s)
    }
}

fn level_name(l: LogLevel) -> &'static str {
    match l {
        LogLevel::Verbose => "verbose",
        LogLevel::Log => "log",
        LogLevel::Warn => "warn",
        LogLevel::Error => "error",
        LogLevel::Stop => "stop",
    }
}

// ---------------------------------------------------------------------------------------------
// Wire types of the commands.
// ---------------------------------------------------------------------------------------------

/// What the Session panel's attach form sends. Fields left out fall back to the open project's
/// Beacon defaults (`root`), then to the debugger's own (port 19144, `localhost`, loopback).
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AttachRequest {
    /// The open project: working folder, source maps and the target's defaults.
    pub root: Option<PathBuf>,
    /// `connect` (the app connects to a listening game) or `listen`.
    pub mode: Option<Mode>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub listen_address: Option<String>,
    pub passcode: Option<String>,
    /// Debug this module of the game; without one the handshake picks or asks.
    pub target_module_uuid: Option<String>,
    pub beacon_target: Option<String>,
    pub beacon_output: Option<String>,
    pub reload_on_change: bool,
    pub reload_delay_ms: Option<u64>,
    pub reload_glob: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DebugState {
    /// A game is connected and the handshake is done.
    Connected,
    /// "Disconnected (session active)": listening, no game yet.
    Listening,
    /// No session.
    None,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugStatus {
    /// Orders statuses: stamped when the state was read, so a webview that hears one late (an
    /// event and an invoke answer can cross) keeps the newer. 0 before any.
    pub seq: u64,
    pub state: DebugState,
    /// The session exists and has not ended (the Disconnect button is useful).
    pub active: bool,
    /// Negotiated protocol version (0 when not connected).
    pub version: i64,
    pub capabilities: Capabilities,
    pub target: Option<String>,
    /// Where the app listens (listen mode, before a game connects).
    pub listen_addr: Option<String>,
    pub port: Option<u16>,
}

impl DebugStatus {
    fn none() -> Self {
        DebugStatus {
            seq: 0,
            state: DebugState::None,
            active: false,
            version: 0,
            capabilities: Capabilities::default(),
            target: None,
            listen_addr: None,
            port: None,
        }
    }

    fn of(s: &Session) -> Self {
        let ended = s.is_terminated();
        let state = if ended {
            DebugState::None
        } else if s.is_connected() {
            DebugState::Connected
        } else if s.is_listening() {
            DebugState::Listening
        } else {
            DebugState::None
        };
        DebugStatus {
            seq: 0,
            state,
            active: s.was_attached() && !ended,
            version: s.version(),
            capabilities: s.capabilities(),
            target: s.target().map(|t| clean(&t)),
            listen_addr: s.listen_addr().map(|a| a.to_string()),
            port: s.listen_port(),
        }
    }
}

/// Numbers every status the app reports, in the order the state was read.
#[derive(Default)]
pub(super) struct StatusClock(Mutex<u64>);

impl StatusClock {
    /// Reads the state and stamps it under one lock, so stamps follow the reads.
    fn stamp(&self, read: impl FnOnce() -> DebugStatus) -> DebugStatus {
        let mut n = lock(&self.0);
        let mut s = read();
        *n += 1;
        s.seq = *n;
        s
    }
}

/// A debugger request's outcome (the result banner of the Entity Systems and CPU profiler tabs).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugRequestResult {
    pub request: String,
    /// `ok` (the game succeeded: `response` is its payload) or `failure` (`error` says why).
    pub status: &'static str,
    pub response: Option<Value>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureList {
    /// The folder listed (absolute).
    pub dir: String,
    /// `.cpuprofile` files, newest name first.
    pub files: Vec<CaptureFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureFile {
    pub name: String,
    /// The file's path, joined the way this system writes paths.
    pub path: String,
}

/// What `debug_export_matrix` did: where the file went, and the game's answer without the CSV.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatrixExport {
    pub path: Option<String>,
    pub result: DebugRequestResult,
}

/// A replay view: its id is the canonical path of the file.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugOpenReplay {
    pub id: String,
    pub name: String,
    pub speed: f64,
    pub paused: bool,
    /// The file was already open: its view is reused (one view per provider).
    pub reused: bool,
}

/// One row of a trend export (`debug_export_trends`).
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrendRowIn {
    pub group_key: String,
    pub category: String,
    pub trend_values: Vec<f64>,
}

// ---------------------------------------------------------------------------------------------
// Per-view plumbing: batched stats, schema and replay state, pump thread.
// ---------------------------------------------------------------------------------------------

enum Msg {
    /// The batcher got its first update since the last flush.
    Flush,
    Event(Event),
    Stop,
}

/// What one view (live or a replay) listens with: collects stat updates for the pump and emits
/// schema and replay state right away. Callbacks run on the reader or replay thread.
struct ViewCtx {
    view: String,
    emit: Emit,
    /// Live view only: stamps the statuses the pump emits.
    clock: Option<Arc<StatusClock>>,
    batcher: StatBatcher,
    armed: AtomicBool,
    tx: Sender<Msg>,
}

impl ViewCtx {
    fn new(view: &str, emit: Emit, clock: Option<Arc<StatusClock>>, tx: Sender<Msg>) -> Arc<Self> {
        Arc::new(ViewCtx {
            view: view.into(),
            emit,
            clock,
            batcher: StatBatcher::default(),
            armed: AtomicBool::new(false),
            tx,
        })
    }

    fn flush(&self) {
        self.armed.store(false, Ordering::SeqCst);
        let batch = self.batcher.drain();
        if batch.is_empty() {
            return;
        }
        let events: Vec<Value> = batch.iter().map(update_json).collect();
        (self.emit)(
            events::DEBUG_STATS,
            json!({ "view": self.view, "events": events }),
        );
    }

    fn replay(&self, kind: &str, value: Value) {
        (self.emit)(
            events::DEBUG_REPLAY,
            json!({ "view": self.view, "kind": kind, "value": value }),
        );
    }
}

impl StatsListener for ViewCtx {
    fn on_stat_updated(&self, stat: &StatData) {
        self.batcher.on_stat_updated(stat);
        // one wake-up per batch: nothing polls while the game is quiet
        if !self.armed.swap(true, Ordering::SeqCst) {
            let _ = self.tx.send(Msg::Flush);
        }
    }
    fn on_speed_updated(&self, hz: f64) {
        self.replay("speed", json!(hz));
    }
    fn on_pause_updated(&self, paused: bool) {
        self.replay("paused", json!(paused));
    }
    fn on_stopped(&self) {
        self.replay("stopped", json!(true));
    }
    fn on_notification(&self, message: &str) {
        self.replay("notice", json!(clean(message)));
    }
    fn on_schema_received(&self, schema: &[DiagnosticsTabDescriptor]) {
        (self.emit)(
            events::DEBUG_SCHEMA,
            json!({ "view": self.view, "tabs": tabs_json(schema) }),
        );
    }
}

/// The statistic update of the reference panel's `statistic-updated`, every string sanitized.
fn update_json(u: &StatUpdate) -> Value {
    let values: Vec<Value> = u
        .values
        .iter()
        .map(|v| match v {
            beacon_debugger::stats::StatValue::Text(t) => Value::String(clean(t)),
            n => serde_json::to_value(n).unwrap_or(Value::Null),
        })
        .collect();
    let rows: Vec<Vec<String>> = u
        .children_string_values
        .iter()
        .map(|r| r.iter().map(|c| clean(c)).collect())
        .collect();
    json!({
        "should_aggregate": u.should_aggregate,
        "values": values,
        "children_string_values": rows,
        "id": clean(&u.id),
        "name": clean(&u.name),
        "group_name": clean(&u.group_name),
        "group": clean(&u.group),
        "full_id": clean(&u.full_id),
        "group_full_id": clean(&u.group_full_id),
        "time": u.time,
    })
}

/// The merged tab list of a schema (prefabs replaced or extended by the game's descriptors),
/// as the webview renders it. Collector names are a `merge_tabs` output; text is sanitized.
fn tabs_json(schema: &[DiagnosticsTabDescriptor]) -> Vec<Value> {
    merge_tabs(&prefab_tabs(), schema)
        .iter()
        .filter_map(|t| serde_json::to_value(t).ok())
        .map(|v| sanitize_value(&v))
        .collect()
}

struct Pump {
    tx: Sender<Msg>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl Pump {
    fn spawn(ctx: Arc<ViewCtx>, rx: Receiver<Msg>, session: Option<Session>) -> Pump {
        let tx = ctx.tx.clone();
        let handle = thread::spawn(move || pump(&ctx, &rx, session.as_ref()));
        Pump {
            tx,
            handle: Mutex::new(Some(handle)),
        }
    }

    fn stop(&self) {
        let _ = self.tx.send(Msg::Stop);
        let h = lock(&self.handle).take();
        if let Some(h) = h
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
    }
}

/// Ends the pump when it returns `true`.
fn on_event(ctx: &ViewCtx, session: Option<&Session>, e: Event) -> bool {
    let out = |kind: &str, level: LogLevel, text: &str| {
        (ctx.emit)(
            events::DEBUG_OUTPUT,
            json!({ "kind": kind, "level": level_name(level), "text": clean(text) }),
        );
    };
    match e {
        Event::Output { text, level } => out("output", level, &text),
        Event::Notification { message, level } => out("notification", level, &message),
        Event::Initialized => {
            if let Some(s) = session {
                // nothing to configure here (no breakpoints): let the game run
                let _ = s.configuration_done();
                let st = match &ctx.clock {
                    Some(c) => c.stamp(|| DebugStatus::of(s)),
                    None => DebugStatus::of(s),
                };
                (ctx.emit)(events::DEBUG_STATUS, json!(st));
            }
        }
        Event::Terminated { .. } => {
            let st = match &ctx.clock {
                Some(c) => c.stamp(DebugStatus::none),
                None => DebugStatus::none(),
            };
            (ctx.emit)(events::DEBUG_STATUS, json!(st));
            return true;
        }
        Event::ProfilerCapture(f) => {
            let path = |p: &Option<PathBuf>| p.as_ref().map(|p| p.to_string_lossy().into_owned());
            (ctx.emit)(
                events::DEBUG_PROFILER,
                json!({ "jsPath": path(&f.js_path), "tsPath": path(&f.ts_path) }),
            );
        }
        // raw stats come through the provider; there are no breakpoints or threads in the app; a
        // capture failure already arrived as a notification
        Event::Stats(_)
        | Event::Stopped { .. }
        | Event::Thread { .. }
        | Event::Schema(_)
        | Event::CaptureFailed => {}
    }
    false
}

fn pump(ctx: &ViewCtx, rx: &Receiver<Msg>, session: Option<&Session>) {
    while let Ok(m) = rx.recv() {
        match m {
            Msg::Stop => return,
            Msg::Event(e) => {
                if on_event(ctx, session, e) {
                    return;
                }
            }
            Msg::Flush => {
                // let the rest of this tick's updates in, then post them as one batch
                let end = Instant::now() + FLUSH;
                loop {
                    match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                        Err(_) => break,
                        Ok(Msg::Stop) => return,
                        Ok(Msg::Flush) => {}
                        Ok(Msg::Event(e)) => {
                            if on_event(ctx, session, e) {
                                return;
                            }
                        }
                    }
                }
                ctx.flush();
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Prompts.
// ---------------------------------------------------------------------------------------------

struct Pending {
    tx: Sender<Option<String>>,
    /// For target selection: the only answers accepted.
    allowed: Option<Vec<String>>,
}

/// The session's questions, asked of the user through `debug_prompt_answer`.
struct Prompts {
    emit: Emit,
    timeout: Duration,
    /// Process-wide, so an id never means two prompts (a late answer or close of an old
    /// session cannot reach a new one).
    next: Arc<AtomicU64>,
    /// Set by a detach: nothing is asked afterwards (the reader may be on its way to the next
    /// question when the first one is cancelled).
    cancelled: AtomicBool,
    pending: Mutex<HashMap<u64, Pending>>,
}

impl Prompts {
    fn ask(&self, kind: &str, plugins: &[Plugin]) -> Option<String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = mpsc::channel();
        let allowed =
            (kind == "target").then(|| plugins.iter().map(|p| p.module_uuid.clone()).collect());
        {
            let mut g = lock(&self.pending);
            if self.cancelled.load(Ordering::SeqCst) {
                return None;
            }
            g.insert(id, Pending { tx, allowed });
        }
        let plugins: Vec<Value> = plugins
            .iter()
            .map(|p| json!({ "name": clean(&p.name), "moduleUuid": clean(&p.module_uuid) }))
            .collect();
        (self.emit)(
            events::DEBUG_PROMPT,
            json!({ "id": id, "kind": kind, "plugins": plugins }),
        );
        let answer = rx.recv_timeout(self.timeout).ok().flatten();
        if lock(&self.pending).remove(&id).is_some() {
            // timed out: the dialog goes away
            self.closed(id);
        }
        answer
    }

    fn closed(&self, id: u64) {
        (self.emit)(
            events::DEBUG_PROMPT,
            json!({ "id": id, "kind": "closed", "plugins": [] }),
        );
    }

    /// `None` is "cancel": the session goes on without an answer.
    fn answer(&self, id: u64, answer: Option<String>) -> AppResult<()> {
        let mut g = lock(&self.pending);
        let Some(p) = g.get(&id) else {
            return Err(bad("that prompt is no longer open"));
        };
        let answer = answer
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty());
        // the game gets its own spelling of the UUID, not the webview's
        let answer = match (&answer, &p.allowed) {
            (Some(a), Some(allowed)) => match allowed.iter().find(|x| x.eq_ignore_ascii_case(a)) {
                Some(x) => Some(x.clone()),
                None => return Err(bad("that add-on is not one the game listed")),
            },
            _ => answer,
        };
        let p = g.remove(&id).expect("checked above");
        drop(g);
        let _ = p.tx.send(answer);
        self.closed(id);
        Ok(())
    }

    /// A detach: every waiting question ends with no answer.
    fn cancel_all(&self) {
        let all: Vec<u64> = {
            let mut g = lock(&self.pending);
            self.cancelled.store(true, Ordering::SeqCst);
            g.drain().map(|(id, _)| id).collect()
        };
        for id in all {
            self.closed(id);
        }
    }
}

struct LiveFrontend {
    tx: Sender<Msg>,
    prompts: Arc<Prompts>,
}

impl Frontend for LiveFrontend {
    fn event(&self, e: Event) {
        let _ = self.tx.send(Msg::Event(e));
    }
    fn passcode(&self) -> Result<Option<String>, String> {
        Ok(self.prompts.ask("passcode", &[]))
    }
    fn select_target(&self, plugins: &[Plugin]) -> Result<Option<String>, String> {
        Ok(self.prompts.ask("target", plugins))
    }
}

// ---------------------------------------------------------------------------------------------
// The host.
// ---------------------------------------------------------------------------------------------

struct Live {
    session: Session,
    prompts: Arc<Prompts>,
    pump: Pump,
    ctx: Arc<ViewCtx>,
    listener: ListenerId,
    /// Which tabs the webview has switched on (a collector stays on while any of its tabs is).
    tabs: Mutex<BTreeMap<String, bool>>,
}

impl Live {
    /// Ends everything: waiting prompts first (the reader thread may be blocked in one, and
    /// `close` would wait for it), then the sockets, then the pump.
    fn stop(&self) {
        self.prompts.cancel_all();
        self.session.close();
        self.session.stats().remove_listener(self.listener);
        self.pump.stop();
    }
}

struct ReplayView {
    replay: Arc<ReplayStatsProvider>,
    ctx: Arc<ViewCtx>,
    pump: Pump,
    listener: ListenerId,
}

impl ReplayView {
    fn stop(&self) {
        self.replay.stop();
        self.replay.provider().remove_listener(self.listener);
        self.pump.stop();
    }
}

#[derive(Default)]
struct HostState {
    live: Option<Arc<Live>>,
    attaching: bool,
    replays: BTreeMap<String, Arc<ReplayView>>,
}

/// The Debug screen's state inside [`AppCore`]: empty until something is opened.
#[derive(Default)]
pub(super) struct DebugHost {
    state: Mutex<HostState>,
    prompt_timeout: Mutex<Option<Duration>>,
    clock: Arc<StatusClock>,
    prompt_ids: Arc<AtomicU64>,
    /// Bumped by a detach or shutdown: an attach that started earlier does not install itself.
    epoch: AtomicU64,
}

/// Clears `attaching` however `debug_attach` ends.
struct Attaching<'a>(&'a DebugHost);

impl Drop for Attaching<'_> {
    fn drop(&mut self) {
        lock(&self.0.state).attaching = false;
    }
}

impl AppCore {
    /// How long a passcode or target prompt waits (default [`PROMPT_TIMEOUT`]); for tests.
    pub fn debug_set_prompt_timeout(&self, d: Duration) {
        *lock(&self.debug.prompt_timeout) = Some(d);
    }

    fn debug_live(&self) -> AppResult<Arc<Live>> {
        let live = lock(&self.debug.state).live.clone();
        match live {
            Some(l) if !l.session.is_terminated() => Ok(l),
            _ => Err(bad("No active debug session.")),
        }
    }

    /// The live session's state. A session that has ended is dropped here.
    pub fn debug_status(&self) -> DebugStatus {
        let live = lock(&self.debug.state).live.clone();
        let Some(live) = live else {
            return self.debug.clock.stamp(DebugStatus::none);
        };
        if live.session.is_terminated() {
            let gone = {
                let mut g = lock(&self.debug.state);
                match &g.live {
                    Some(l) if Arc::ptr_eq(l, &live) => g.live.take(),
                    _ => None,
                }
            };
            if let Some(l) = gone {
                l.stop();
            }
            return self.debug.clock.stamp(DebugStatus::none);
        }
        self.debug.clock.stamp(|| DebugStatus::of(&live.session))
    }

    /// Opens the live session: connects to the game (`connect`) or starts listening (`listen`);
    /// the handshake continues on the session's reader thread and shows up as
    /// `DEBUG_STATUS` / `DEBUG_PROMPT` events. An existing session is ended first.
    pub fn debug_attach(&self, req: AttachRequest, emit: Emit) -> AppResult<DebugStatus> {
        let config = attach_config(&req)?;
        {
            let mut g = lock(&self.debug.state);
            if g.attaching {
                return Err(bad("an attach is already in progress"));
            }
            g.attaching = true;
        }
        let _guard = Attaching(&self.debug);
        let epoch = self.debug.epoch.load(Ordering::SeqCst);
        let old = lock(&self.debug.state).live.take();
        if let Some(old) = old {
            old.stop();
        }
        let timeout = lock(&self.debug.prompt_timeout).unwrap_or(PROMPT_TIMEOUT);
        let (tx, rx) = mpsc::channel();
        let prompts = Arc::new(Prompts {
            emit: emit.clone(),
            timeout,
            next: self.debug.prompt_ids.clone(),
            cancelled: AtomicBool::new(false),
            pending: Mutex::default(),
        });
        let session = Session::new(Arc::new(LiveFrontend {
            tx: tx.clone(),
            prompts: prompts.clone(),
        }));
        let ctx = ViewCtx::new(LIVE_VIEW, emit.clone(), Some(self.debug.clock.clone()), tx);
        let listener = session.stats().add_listener(ctx.clone());
        let pump = Pump::spawn(ctx.clone(), rx, Some(session.clone()));
        let live = Arc::new(Live {
            session: session.clone(),
            prompts,
            pump,
            ctx,
            listener,
            tabs: Mutex::default(),
        });
        // `attach` may retry the connection for a while: no lock is held here
        if let Err(e) = session.attach(config) {
            live.stop();
            return Err(failed(e.message));
        }
        {
            let mut g = lock(&self.debug.state);
            // a disconnect or a closing window while this attach was in flight wins
            if self.debug.epoch.load(Ordering::SeqCst) != epoch {
                drop(g);
                live.stop();
                return Err(bad("the attach was cancelled"));
            }
            session.start();
            g.live = Some(live);
        }
        // the answer carries the state; later changes arrive as events with higher numbers
        Ok(self.debug.clock.stamp(|| DebugStatus::of(&session)))
    }

    /// Ends the live session (and answers `none`); a replay is left open.
    pub fn debug_disconnect(&self) -> DebugStatus {
        self.debug.epoch.fetch_add(1, Ordering::SeqCst);
        let live = lock(&self.debug.state).live.take();
        if let Some(live) = live {
            live.stop();
            let st = self.debug.clock.stamp(DebugStatus::none);
            (live.ctx.emit)(events::DEBUG_STATUS, json!(st));
            return st;
        }
        self.debug.clock.stamp(DebugStatus::none)
    }

    /// Ends the live session and every replay (the window closes).
    pub fn debug_shutdown(&self) {
        self.debug_disconnect();
        let all = std::mem::take(&mut lock(&self.debug.state).replays);
        for r in all.into_values() {
            r.stop();
        }
    }

    pub fn debug_prompt_answer(&self, id: u64, answer: Option<String>) -> AppResult<()> {
        self.debug_live()?.prompts.answer(id, answer)
    }

    /// Runs a game command (a leading `/` is dropped).
    pub fn debug_command(&self, command: &str) -> AppResult<()> {
        let c = command.trim();
        let c = c.strip_prefix('/').unwrap_or(c).trim();
        if c.is_empty() {
            return Err(bad("command is empty"));
        }
        let live = self.debug_live()?;
        if !live.session.capabilities().supports_commands {
            return Err(bad(
                "the connected game does not support commands (protocol 4 or newer)",
            ));
        }
        live.session.run_command(c).map_err(failed)
    }

    /// `say` then `reload`, as the source watcher does after a change.
    pub fn debug_reload(&self) -> AppResult<()> {
        let live = self.debug_live()?;
        if !live.session.capabilities().supports_commands {
            return Err(bad(
                "the connected game does not support commands (protocol 4 or newer)",
            ));
        }
        for c in reload::RELOAD_COMMANDS {
            live.session.run_command(c).map_err(failed)?;
        }
        Ok(())
    }

    /// One of the Entity Systems / CPU profiler requests, answered by the game (10 s at most).
    pub fn debug_request(
        &self,
        request: &str,
        args: Option<Value>,
    ) -> AppResult<DebugRequestResult> {
        if !REQUESTS.contains(&request) {
            return Err(bad("unknown debugger request"));
        }
        let live = self.debug_live()?;
        let session = live.session.clone();
        drop(live);
        // the answer may take seconds: nothing is locked
        Ok(match session.debugger_request(request, args) {
            Ok(v) => DebugRequestResult {
                request: request.into(),
                status: "ok",
                response: Some(sanitize_value(&v)),
                error: None,
            },
            Err(e) => DebugRequestResult {
                request: request.into(),
                status: "failure",
                response: None,
                error: Some(clean(&e)),
            },
        })
    }

    // ---- diagnostics tabs ----------------------------------------------------------------

    fn debug_schema(&self, view: &str) -> AppResult<Vec<DiagnosticsTabDescriptor>> {
        if view == LIVE_VIEW {
            let live = lock(&self.debug.state).live.clone();
            return Ok(live.map(|l| l.session.stats().schema()).unwrap_or_default());
        }
        let r = lock(&self.debug.state).replays.get(view).cloned();
        r.map(|r| r.replay.provider().schema())
            .ok_or_else(|| bad("that replay is not open"))
    }

    /// The merged tabs of a view: the built-in tabs, replaced or extended by the game's schema.
    pub fn debug_tabs(&self, view: &str) -> AppResult<Vec<Value>> {
        Ok(tabs_json(&self.debug_schema(view)?))
    }

    /// The webview's tab switches (`name -> on`), after a schema or a connection: turns each
    /// collector on if any tab using it is on. A no-op below protocol 11, like upstream.
    pub fn debug_tabs_sync(&self, states: BTreeMap<String, bool>) -> AppResult<()> {
        let live = self.debug_live()?;
        let merged = merge_tabs(&prefab_tabs(), &live.session.stats().schema());
        let mut collectors: BTreeMap<String, bool> = BTreeMap::new();
        for t in &merged {
            let on = states.get(&clean(t.name())) == Some(&true);
            for c in t.collector_names() {
                *collectors.entry(c.clone()).or_default() |= on;
            }
        }
        *lock(&live.tabs) = states;
        let list: Vec<(String, bool)> = collectors.into_iter().collect();
        live.session.sync_diagnostics_tabs(&list).map_err(failed)
    }

    /// One tab switched on or off. Off leaves a collector running while another tab needs it.
    pub fn debug_tab_active(&self, tab: &str, active: bool) -> AppResult<()> {
        let live = self.debug_live()?;
        let merged = merge_tabs(&prefab_tabs(), &live.session.stats().schema());
        // the webview knows the sanitized names
        let Some(this) = merged.iter().find(|t| clean(t.name()) == tab) else {
            return Err(bad("unknown diagnostics tab"));
        };
        let mut states = lock(&live.tabs);
        states.insert(tab.to_owned(), active);
        let wanted: Vec<String> = this
            .collector_names()
            .iter()
            .filter(|c| {
                active
                    || !merged.iter().any(|o| {
                        clean(o.name()) != tab
                            && states.get(&clean(o.name())) == Some(&true)
                            && o.collector_names().contains(c)
                    })
            })
            .cloned()
            .collect();
        drop(states);
        if wanted.is_empty() {
            return Ok(());
        }
        live.session
            .set_diagnostics_active(&wanted, active)
            .map_err(failed)
    }

    // ---- profiler -------------------------------------------------------------------------

    /// Where captures go: needs the open project (as exports do). Empty is
    /// `<project>/.beacon/profiles`; a relative folder is relative to the project and may not
    /// leave it (no `..`, no root or drive part); an absolute folder is the user's own choice
    /// (like the folder picker and the CLI) but may not contain `..`. `.beacon` and the
    /// default folder may not be links.
    fn captures_dir(root: Option<&Path>, dir: Option<&str>) -> AppResult<PathBuf> {
        let root = root.ok_or_else(|| bad("open a project to use the profiler's captures"))?;
        let root = crate::discovery::canonical_root(root);
        if !root.join("config.json").is_file() {
            return Err(bad("open a project to use the profiler's captures"));
        }
        let dir = dir.map(str::trim).filter(|d| !d.is_empty());
        let Some(d) = dir else {
            refuse_link(&root.join(".beacon"))?;
            let p = profiler::default_captures_dir(&root);
            refuse_link(&p)?;
            return Ok(p);
        };
        let p = Path::new(d);
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(bad("the captures folder may not contain `..`"));
        }
        if p.is_absolute() {
            return Ok(p.to_path_buf());
        }
        if p.components()
            .any(|c| matches!(c, Component::RootDir | Component::Prefix(_)))
        {
            return Err(bad(
                "give the captures folder as an absolute path or one inside the project",
            ));
        }
        Ok(root.join(p))
    }

    pub fn debug_profiler_start(&self) -> AppResult<()> {
        let live = self.debug_live()?;
        if !live.session.capabilities().supports_profiler {
            return Err(bad(
                "the connected game does not support the profiler (protocol 5 or newer)",
            ));
        }
        live.session.start_profiler().map_err(failed)
    }

    /// Stops the profiler; the capture arrives later as `DEBUG_PROFILER` and is written into the
    /// folder (created here, so a bad path fails now). Returns the folder.
    pub fn debug_profiler_stop(
        &self,
        root: Option<PathBuf>,
        dir: Option<String>,
    ) -> AppResult<String> {
        let live = self.debug_live()?;
        if !live.session.capabilities().supports_profiler {
            return Err(bad(
                "the connected game does not support the profiler (protocol 5 or newer)",
            ));
        }
        let want = Self::captures_dir(root.as_deref(), dir.as_deref())?;
        let dir = profiler::prepare_captures_dir(&want)
            .map_err(|e| failed(format!("cannot use the captures folder: {e}")))?;
        let shown = dir.to_string_lossy().into_owned();
        live.session.stop_profiler(&shown).map_err(failed)?;
        Ok(shown)
    }

    pub fn debug_captures(
        &self,
        root: Option<PathBuf>,
        dir: Option<String>,
    ) -> AppResult<CaptureList> {
        let dir = Self::captures_dir(root.as_deref(), dir.as_deref())?;
        let mut files = profiler::list_captures(&dir).unwrap_or_default();
        files.reverse();
        Ok(CaptureList {
            dir: dir.to_string_lossy().into_owned(),
            files: files
                .iter()
                .map(|f| CaptureFile {
                    name: clean(f),
                    path: dir.join(f).to_string_lossy().into_owned(),
                })
                .collect(),
        })
    }

    pub fn debug_capture_delete(
        &self,
        root: Option<PathBuf>,
        dir: Option<String>,
        name: &str,
    ) -> AppResult<()> {
        let dir = Self::captures_dir(root.as_deref(), dir.as_deref())?;
        profiler::delete_capture(&dir, name).map_err(|e| failed(format!("cannot delete: {e}")))
    }

    // ---- exports --------------------------------------------------------------------------

    /// `<project>/.beacon/exports` of the open project (the one `project_open` accepted, not any
    /// folder); not created here.
    fn exports_dir(root: &Path) -> AppResult<PathBuf> {
        let root = crate::discovery::canonical_root(root);
        if !root.join("config.json").is_file() {
            return Err(bad(
                "open a project to export into its .beacon/exports folder",
            ));
        }
        let beacon = root.join(".beacon");
        refuse_link(&beacon)?;
        let dir = beacon.join("exports");
        refuse_link(&dir)?;
        Ok(dir)
    }

    fn write_export(root: &Path, file_name: &str, content: &str) -> AppResult<PathBuf> {
        if content.len() > MAX_EXPORT_BYTES {
            return Err(bad("the export is too large"));
        }
        let dir = Self::exports_dir(root)?;
        std::fs::create_dir_all(&dir).map_err(|e| failed(format!("cannot create exports: {e}")))?;
        let (stem, ext) = file_name.rsplit_once('.').unwrap_or((file_name, "csv"));
        for n in 1..100 {
            let name = if n == 1 {
                file_name.to_owned()
            } else {
                format!("{stem}-{n}.{ext}")
            };
            let path = dir.join(&name);
            // never replaces a file (or follows a link in its place)
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    f.write_all(content.as_bytes())
                        .map_err(|e| failed(format!("cannot write the export: {e}")))?;
                    return Ok(path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(failed(format!("cannot write the export: {e}"))),
            }
        }
        Err(failed("too many exports with that name"))
    }

    /// A table as CSV (header row, quoted cells) into `<project>/.beacon/exports`; the file is
    /// `<name>-<UTC time>.csv` with `name` reduced to letters, digits and `-`.
    pub fn debug_export_csv(
        &self,
        root: PathBuf,
        name: &str,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    ) -> AppResult<String> {
        if headers.len() > MAX_EXPORT_COLUMNS
            || rows.len() > MAX_EXPORT_ROWS
            || headers.iter().any(|h| h.len() > MAX_EXPORT_CELL)
            || rows.iter().any(|r| {
                r.len() > MAX_EXPORT_COLUMNS || r.iter().any(|c| c.len() > MAX_EXPORT_CELL)
            })
        {
            return Err(bad("the table is too large to export"));
        }
        let slug: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .take(40)
            .collect();
        let slug = slug.trim_matches('-');
        let slug = if slug.is_empty() { "table" } else { slug };
        let stamp = beacon_debugger::clock::Utc::now().export_stamp();
        let csv = diagnostics::export_csv_text(&headers, &rows);
        let p = Self::write_export(&root, &format!("{slug}-{stamp}.csv"), &csv)?;
        Ok(p.to_string_lossy().into_owned())
    }

    /// The Entity Systems trend export (`entity-trends-<time>.csv` or `system-trends-...`).
    pub fn debug_export_trends(
        &self,
        root: PathBuf,
        entities: bool,
        unit: &str,
        rows: Vec<TrendRowIn>,
    ) -> AppResult<String> {
        let unit = match unit {
            "ns" => TimingUnit::Ns,
            "us" => TimingUnit::Us,
            "ms" => TimingUnit::Ms,
            _ => return Err(bad("unit must be ns, us or ms")),
        };
        if rows.len() > MAX_EXPORT_ROWS
            || rows.iter().any(|r| {
                r.trend_values.len() > MAX_TREND_VALUES
                    || r.group_key.len() > MAX_EXPORT_CELL
                    || r.category.len() > MAX_EXPORT_CELL
            })
        {
            return Err(bad("the trend data is too large to export"));
        }
        let rows: Vec<TrendRow> = rows
            .into_iter()
            .map(|r| TrendRow {
                group_key: r.group_key,
                category: r.category,
                trend_values: r.trend_values,
            })
            .collect();
        let csv =
            diagnostics::trend_csv(&rows, unit, diagnostics::SPARKLINE_SAMPLE_INTERVAL_SECONDS);
        let name = diagnostics::trend_file_name(entities, &beacon_debugger::clock::Utc::now());
        let p = Self::write_export(&root, &name, &csv)?;
        Ok(p.to_string_lossy().into_owned())
    }

    /// Asks the game for the entity-system matrix CSV and writes it as
    /// `entity-system-profiler-<time>.csv`, byte for byte. The CSV is a whole file (it can be
    /// far over [`MAX_TEXT`]), so it goes from the game to the file without passing the webview;
    /// the result carries the game's answer without it. `target` is `server` or `client`.
    pub fn debug_export_matrix(
        &self,
        root: PathBuf,
        target: &str,
        group_entities: bool,
        group_systems: bool,
    ) -> AppResult<MatrixExport> {
        let target = match target {
            "server" => RequestTarget::Server,
            "client" => RequestTarget::Client,
            _ => return Err(bad("target must be server or client")),
        };
        // a bad project fails before the game is asked
        Self::exports_dir(&root)?;
        let live = self.debug_live()?;
        let session = live.session.clone();
        drop(live);
        let request = diagnostics::REQ_CSV_ENTITY_SYSTEM_PROFILER;
        let args = diagnostics::csv_request_args(target, group_entities, group_systems);
        let outcome = |status, response, error: Option<String>| DebugRequestResult {
            request: request.into(),
            status,
            response,
            error: error.map(|e| clean(&e)),
        };
        // the answer may take seconds: nothing is locked
        let v = match session.debugger_request(request, Some(args)) {
            Ok(v) => v,
            Err(e) => {
                return Ok(MatrixExport {
                    path: None,
                    result: outcome("failure", None, Some(e)),
                });
            }
        };
        let Some(csv) = v["args"].as_str() else {
            return Ok(MatrixExport {
                path: None,
                result: outcome(
                    "failure",
                    None,
                    Some("The game answered without CSV data.".into()),
                ),
            });
        };
        let name = diagnostics::matrix_file_name(&beacon_debugger::clock::Utc::now());
        let path = Self::write_export(&root, &name, csv)?;
        let message = v["response_message"].as_str().map(clean);
        Ok(MatrixExport {
            path: Some(path.to_string_lossy().into_owned()),
            result: outcome(
                "ok",
                Some(json!({ "success": true, "response_message": message })),
                None,
            ),
        })
    }

    // ---- replay ---------------------------------------------------------------------------

    /// Opens a `.mcstats` file as a view (paused; `debug_replay_control` plays it). The path is
    /// typed by the user: it must be an existing regular file of at most [`MAX_REPLAY_BYTES`].
    /// A file that is already open keeps its view.
    pub fn debug_replay_open(&self, path: &str, emit: Emit) -> AppResult<DebugOpenReplay> {
        let p = Path::new(path.trim());
        let meta = std::fs::metadata(p).map_err(|e| bad(format!("cannot open the replay: {e}")))?;
        if !meta.is_file() {
            return Err(bad("the replay path is not a file"));
        }
        if meta.len() > MAX_REPLAY_BYTES {
            return Err(bad("the replay file is too large"));
        }
        let canon = crate::discovery::canonical_root(p);
        let id = canon.to_string_lossy().into_owned();
        let summary = |r: &ReplayView, reused: bool| DebugOpenReplay {
            id: id.clone(),
            name: clean(&r.replay.provider().name),
            speed: r.replay.speed(),
            paused: r.replay.is_paused(),
            reused,
        };
        {
            let g = lock(&self.debug.state);
            if let Some(r) = g.replays.get(&id) {
                return Ok(summary(r, true));
            }
            if g.replays.len() >= MAX_REPLAYS {
                return Err(bad(format!("at most {MAX_REPLAYS} replays can be open")));
            }
        }
        let replay = Arc::new(ReplayStatsProvider::new(&canon));
        let (tx, rx) = mpsc::channel();
        let ctx = ViewCtx::new(&id, emit, None, tx);
        let listener = replay.provider().add_listener(ctx.clone());
        let view = Arc::new(ReplayView {
            replay,
            ctx: ctx.clone(),
            pump: Pump::spawn(ctx, rx, None),
            listener,
        });
        let opened = summary(&view, false);
        let raced = {
            let mut g = lock(&self.debug.state);
            match g.replays.get(&id) {
                Some(_) => Some(view.clone()),
                None => {
                    g.replays.insert(id.clone(), view);
                    None
                }
            }
        };
        if let Some(extra) = raced {
            extra.stop();
        }
        Ok(opened)
    }

    /// `action`: `resume` (starts a replay that never ran), `pause`, `restart`, `slower`,
    /// `faster`, `speed` (`value` is the number of ticks per second, clamped 5 to 160).
    pub fn debug_replay_control(
        &self,
        id: &str,
        action: &str,
        value: Option<String>,
    ) -> AppResult<()> {
        let r = lock(&self.debug.state)
            .replays
            .get(id)
            .cloned()
            .ok_or_else(|| bad("that replay is not open"))?;
        // `restart` joins the pacing thread: the host is not locked
        match action {
            "resume" => r.replay.resume(),
            "pause" => r.replay.pause(),
            "restart" => {
                r.replay.restart();
                // a stop puts the rate back to the default without saying so
                r.ctx.replay("speed", json!(r.replay.speed()));
            }
            "slower" => r.replay.slower(),
            "faster" => r.replay.faster(),
            "speed" => r.replay.set_speed(&value.unwrap_or_default()),
            _ => return Err(bad("unknown replay action")),
        }
        Ok(())
    }

    pub fn debug_replay_close(&self, id: &str) -> AppResult<()> {
        let r = lock(&self.debug.state).replays.remove(id);
        if let Some(r) = r {
            r.stop();
        }
        Ok(())
    }
}

/// The attach configuration of a request: the debugger's defaults, the project's on top, the
/// user's explicit fields over both.
fn attach_config(req: &AttachRequest) -> AppResult<AttachConfig> {
    let root = match &req.root {
        Some(r) => crate::discovery::canonical_root(r),
        None => std::env::current_dir().unwrap_or_default(),
    };
    let mut c = AttachConfig::new(root.clone());
    fn text(v: &Option<String>) -> Option<&str> {
        v.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
    if let Some(m) = req.mode {
        c.mode = m;
    }
    if let Some(h) = text(&req.host) {
        c.host = h.into();
    }
    if let Some(p) = req.port {
        c.port = p;
    }
    if let Some(a) = text(&req.listen_address) {
        c.listen_address = a.into();
    }
    c.passcode = req.passcode.clone().filter(|p| !p.is_empty());
    c.set_target(text(&req.target_module_uuid));
    c.reload = ReloadOptions {
        enabled: req.reload_on_change,
        delay_ms: req.reload_delay_ms.unwrap_or(reload::DEFAULT_DELAY_MS),
        glob: text(&req.reload_glob).map(str::to_owned),
    };
    if req.root.is_some() {
        let explicit = Explicit {
            target: c.target_module_uuid.is_some(),
            port: req.port.is_some(),
            mode: req.mode.is_some(),
            host: text(&req.host).is_some(),
            ..Explicit::default()
        };
        c.apply_project(
            &root,
            text(&req.beacon_target),
            text(&req.beacon_output),
            &explicit,
        )
        .map_err(|e| bad(format!("Failed to resolve the Beacon project: {e}")))?;
    }
    Ok(c)
}

/// An existing link where the app is about to create or write is refused: it could point out
/// of the project.
fn refuse_link(p: &Path) -> AppResult<()> {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() => Err(bad(format!(
            "{} is a link; the app does not write through links",
            p.display()
        ))),
        _ => Ok(()),
    }
}
