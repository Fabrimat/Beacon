//! One debugging session with the game: connection, handshake, request/response correlation,
//! threads, breakpoints, stack mapping and game output. Shared by the DAP server and the REPL,
//! which receive everything through [`Frontend`].
//!
//! Threads: `start` spawns one thread that owns the read half of the socket (after accepting
//! the connection, in listen mode). Requests block their caller until the game answers or the
//! session ends; a front end must never make a request from inside [`Frontend::event`], which
//! runs on that reader thread.

use crate::breakpoints::{self, Handler, Prepared, SourceBreakpoint};
use crate::config::AttachConfig;
use crate::diagnostics::DiagnosticsTabDescriptor;
use crate::profiler::{self, CaptureFiles};
use crate::protocol::{self, Capabilities, GameEvent, Incoming, LogLevel, Outgoing, Plugin};
use crate::reload::{self, SourceWatcher};
use crate::sourcemap::{Position, SourceMaps};
use crate::stats::{StatMessage, StatsProvider};
use crate::wire;
use beacon_engine::debug::Mode;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Write};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const CONNECT_ATTEMPTS: u32 = 3;
const CONNECT_RETRY_WAIT: Duration = Duration::from_millis(500);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEBUGGER_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `close` waits for the reader thread. A socket whose peer neither reads nor closes
/// can keep a blocked `recv` alive after `shutdown` on some systems (Winsock does not abort a
/// pending call from another handle); the thread is then left to end on its own.
const READER_JOIN_WAIT: Duration = Duration::from_secs(2);
/// How long `close` lets the writer thread write what is already queued.
const WRITER_DRAIN_WAIT: Duration = Duration::from_secs(2);

/// What a session tells its front end.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Handshake done: the front end may now send breakpoints, then `configuration_done`.
    Initialized,
    Stopped {
        reason: String,
        thread: i64,
    },
    Thread {
        reason: String,
        thread: i64,
    },
    /// Debug console text (game prints with mapped locations, session logs); ends with `\n`.
    Output {
        text: String,
        level: LogLevel,
    },
    /// A message upstream shows as a pop-up (game notifications, connection status).
    Notification {
        message: String,
        level: LogLevel,
    },
    /// Sent once per session; the reason is also sent as a `Notification` just before.
    Terminated {
        reason: String,
    },
    /// `StatEvent2`, raw. The session's [`StatsProvider`] (see [`Session::stats`]) has already
    /// flattened it for its listeners.
    Stats(Value),
    /// A profiler capture was written: the files, in the folder given to `stop_profiler`.
    ProfilerCapture(CaptureFiles),
    /// The capture asked for by `stop_profiler` arrived and could not be saved (sent after the
    /// `Notification` that says why). Not sent for a capture nobody asked for.
    CaptureFailed,
    /// The diagnostics tab descriptors changed (`SchemaEvent`, v9+); empty when the session
    /// clears them (attach, termination).
    Schema(Vec<Value>),
}

/// The front end: receives events and answers the handshake's questions. Prompts run on the
/// reader thread. `Err(reason)` ends the session with that reason (a front end that cannot ask,
/// like DAP); `Ok(None)` means "the user gave no answer", which upstream handles itself.
pub trait Frontend: Send + Sync {
    fn event(&self, e: Event);
    fn passcode(&self) -> Result<Option<String>, String>;
    fn select_target(&self, plugins: &[Plugin]) -> Result<Option<String>, String>;
}

/// Source maps are built on first use with the roots of the last completed handshake (before
/// that, upstream's empty `new SourceMaps('')`).
struct Maps {
    args: (PathBuf, Option<PathBuf>, Option<PathBuf>, bool),
    base: Option<SourceMaps>,
    /// moduleMapping key -> (mapped generated file, its maps).
    modules: BTreeMap<String, (String, Option<SourceMaps>)>,
}

impl Maps {
    fn new(args: (PathBuf, Option<PathBuf>, Option<PathBuf>, bool)) -> Self {
        Self {
            args,
            base: None,
            modules: BTreeMap::new(),
        }
    }
    fn base(&mut self) -> &mut SourceMaps {
        let (l, m, g, i) = self.args.clone();
        self.base.get_or_insert_with(|| SourceMaps::new(l, m, g, i))
    }
    /// The maps and the file name to look up for a frame of `filename` (upstream
    /// `mapStackFrames`: a mapped module uses the maps of its mapped file's folder).
    fn for_frame(&mut self, filename: &str) -> (&mut SourceMaps, String) {
        if !self.modules.contains_key(filename) {
            return (self.base(), filename.to_owned());
        }
        let local = self.args.0.clone();
        let (mapped, maps) = self.modules.get_mut(filename).expect("checked above");
        let p = Path::new(mapped.as_str());
        let name = p
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        (
            maps.get_or_insert_with(|| SourceMaps::for_module(local, p)),
            name,
        )
    }
}

struct State {
    config: AttachConfig,
    connected: bool,
    terminated: bool,
    version: i64,
    target: Option<String>,
    /// Insertion ordered, like upstream's `Set`.
    threads: Vec<i64>,
    listener: Option<ListenHandle>,
    /// Connect mode: the connected socket until `start` hands it to the reader.
    connected_stream: Option<TcpStream>,
    /// Watches the source files (upstream's source file watcher): see `reload`.
    watcher: Option<SourceWatcher>,
    /// Where the user asked for captures (`stop_profiler`); the only place they are written.
    captures_dir: Option<PathBuf>,
    /// Diagnostics tab descriptors from the last `SchemaEvent`.
    schema: Vec<Value>,
}

struct ListenHandle {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    listener: Option<TcpListener>,
}

struct Inner {
    frontend: Arc<dyn Frontend>,
    state: Mutex<State>,
    /// Queue of framed messages for the writer thread, which owns the socket's write half.
    /// Sending only enqueues, so no caller (and never `close`) waits on a blocked socket write;
    /// the queue keeps the order. `None` when there is no connection.
    writer: Mutex<Option<Sender<Vec<u8>>>>,
    /// Disconnects when the writer thread ends: `close` waits on it (bounded) so the queue
    /// drains before the socket is shut down.
    writer_done: Mutex<Option<mpsc::Receiver<()>>>,
    /// Another handle on the same socket, only for `shutdown`.
    shutdown: Mutex<Option<TcpStream>>,
    pending: Mutex<HashMap<u64, Sender<Result<Value, String>>>>,
    /// Debugger requests (v7+) waiting for their `debuggee-response`.
    debugger_pending: Mutex<HashMap<u64, Sender<Result<Value, String>>>>,
    seq: AtomicU64,
    maps: Mutex<Maps>,
    /// Set by the watcher: the source maps changed on disk and the cache must go.
    maps_dirty: Arc<AtomicBool>,
    /// Receives every `StatEvent2` and `SchemaEvent`.
    stats: Arc<StatsProvider>,
    breakpoints: Mutex<Option<Handler>>,
    /// The reader thread and a channel that disconnects when it ends (for a bounded join).
    reader: Mutex<Option<(JoinHandle<()>, mpsc::Receiver<()>)>>,
    /// Set by `close`: a connection accepted afterwards is shut down at once.
    closed: AtomicBool,
    /// Set by the first `attach`.
    attached: AtomicBool,
    /// Held across a whole `set_breakpoints` (prepare, game round trip, finish), so the game
    /// receives each file's sets in the order they were made.
    breakpoints_order: Mutex<()>,
}

/// Locks, ignoring poisoning: a panicked thread must not take the whole session down with it.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One attach to one game. Cheap to clone; every clone is the same session.
///
/// A session is single-use: `attach` works once, a second call is an error. A front end that
/// attaches again (DAP `attach` after `disconnect`, a new REPL run, a new desktop connection)
/// creates a new `Session`.
#[derive(Clone)]
pub struct Session {
    inner: Arc<Inner>,
}

/// Error of `attach`: a DAP error id and message (upstream ids: 1001 port, 1004 attach).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachError {
    pub id: i64,
    pub message: String,
}

impl Session {
    pub fn new(frontend: Arc<dyn Frontend>) -> Self {
        Self {
            inner: Arc::new(Inner {
                frontend,
                state: Mutex::new(State {
                    config: AttachConfig::new(PathBuf::new()),
                    connected: false,
                    terminated: false,
                    version: 0,
                    target: None,
                    threads: Vec::new(),
                    listener: None,
                    connected_stream: None,
                    watcher: None,
                    captures_dir: None,
                    schema: Vec::new(),
                }),
                writer: Mutex::new(None),
                writer_done: Mutex::new(None),
                shutdown: Mutex::new(None),
                pending: Mutex::new(HashMap::new()),
                debugger_pending: Mutex::new(HashMap::new()),
                seq: AtomicU64::new(0),
                maps: Mutex::new(Maps::new((PathBuf::new(), None, None, false))),
                maps_dirty: Arc::new(AtomicBool::new(false)),
                stats: Arc::new(StatsProvider::new("Live", "minecraftDiagnosticsLive")),
                breakpoints: Mutex::new(None),
                reader: Mutex::new(None),
                closed: AtomicBool::new(false),
                attached: AtomicBool::new(false),
                breakpoints_order: Mutex::new(()),
            }),
        }
    }

    fn log(&self, text: impl Into<String>, level: LogLevel) {
        let mut text = text.into();
        text.push('\n');
        self.inner.frontend.event(Event::Output { text, level });
    }

    /// Upstream `showNotification`: a pop-up, and the debug console too when `to_log`.
    fn notify(&self, message: impl Into<String>, level: LogLevel, to_log: bool) {
        let message = message.into();
        if to_log {
            self.log(message.clone(), level);
        }
        self.inner
            .frontend
            .event(Event::Notification { message, level });
    }

    /// Opens the connection (connect mode) or the listening socket (listen mode). Nothing is
    /// read until [`Session::start`], so the caller can answer its own client first.
    pub fn attach(&self, config: AttachConfig) -> Result<(), AttachError> {
        if self.inner.attached.swap(true, Ordering::SeqCst) {
            return Err(AttachError {
                id: 1007,
                message:
                    "This debug session was already attached; start a new session to attach again."
                        .into(),
            });
        }
        let failed = || AttachError {
            id: 1004,
            message: "Failed to attach debugger to Minecraft.".into(),
        };
        let (mode, host, port, listen) = (
            config.mode,
            config.host.clone(),
            config.port,
            config.listen_address.clone(),
        );
        lock(&self.inner.state).config = config;
        match mode {
            Mode::Listen => {
                let l = TcpListener::bind((listen.as_str(), port)).map_err(|e| {
                    self.log(
                        format!("Failed to listen on [{listen}] port [{port}]: {e}."),
                        LogLevel::Error,
                    );
                    failed()
                })?;
                let addr = l.local_addr().map_err(|_| failed())?;
                lock(&self.inner.state).listener = Some(ListenHandle {
                    addr,
                    stop: Arc::new(AtomicBool::new(false)),
                    listener: Some(l),
                });
                self.notify(
                    format!(
                        "Listening for debugger connections on port [{}].",
                        addr.port()
                    ),
                    LogLevel::Log,
                    false,
                );
                // the pop-up text is upstream's; the console also gets the bound address
                self.log(
                    format!("Listening for the game on [{addr}]."),
                    LogLevel::Log,
                );
                if !addr.ip().is_loopback() {
                    self.notify(
                        format!("Listening on [{addr}], reachable from other machines: whoever connects first is debugged as the game."),
                        LogLevel::Warn,
                        true,
                    );
                }
            }
            Mode::Connect => match self.connect(&host, port) {
                Some(s) => lock(&self.inner.state).connected_stream = Some(s),
                None => {
                    self.terminate("failed to connect debugger", LogLevel::Log);
                    self.log(
                        format!("Failed to connect to host [{host}] on port [{port}]."),
                        LogLevel::Error,
                    );
                    return Err(failed());
                }
            },
        }
        Ok(())
    }

    /// The port being listened on (listen mode, before the game connects).
    pub fn listen_port(&self) -> Option<u16> {
        self.listen_addr().map(|a| a.port())
    }

    /// The address being listened on (listen mode, before the game connects).
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        lock(&self.inner.state).listener.as_ref().map(|l| l.addr)
    }

    /// Whether `attach` was called (a session attaches once).
    pub fn was_attached(&self) -> bool {
        self.inner.attached.load(Ordering::SeqCst)
    }

    fn connect(&self, host: &str, port: u16) -> Option<TcpStream> {
        for attempt in 1..=CONNECT_ATTEMPTS {
            self.log(
                format!("Connecting to host [{host}] on port [{port}], attempt [{attempt}]."),
                LogLevel::Log,
            );
            let addrs = (host, port).to_socket_addrs().into_iter().flatten();
            for a in addrs {
                if let Ok(s) = TcpStream::connect_timeout(&a, CONNECT_TIMEOUT) {
                    return Some(s);
                }
            }
            thread::sleep(CONNECT_RETRY_WAIT);
        }
        None
    }

    /// Starts reading: in listen mode, accepts one connection and closes the listener first.
    pub fn start(&self) {
        let mut st = lock(&self.inner.state);
        let stream = st.connected_stream.take();
        let accept = st
            .listener
            .as_mut()
            .and_then(|l| Some((l.listener.take()?, l.stop.clone())));
        drop(st);
        let me = self.clone();
        // dropped when the thread ends, however it ends: `close` waits on it
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let h = match (stream, accept) {
            (Some(s), _) => thread::spawn(move || {
                let _done = done_tx;
                me.run(s)
            }),
            (None, Some((l, stop))) => thread::spawn(move || {
                let _done = done_tx;
                let s = l.accept();
                // the listener goes right away: one game per session
                drop(l);
                lock(&me.inner.state).listener = None;
                match s {
                    Ok(_) if stop.load(Ordering::SeqCst) => {}
                    Ok((s, _)) => me.run(s),
                    Err(e) => me.terminate(&e.to_string(), LogLevel::Log),
                }
            }),
            (None, None) => return,
        };
        *lock(&self.inner.reader) = Some((h, done_rx));
    }

    /// Reader loop of one connection.
    fn run(&self, s: TcpStream) {
        // a game that stops reading for this long is gone (upstream buffers without limit)
        let _ = s.set_write_timeout(Some(WRITE_TIMEOUT));
        match (s.try_clone(), s.try_clone()) {
            (Ok(w), Ok(h)) => {
                *lock(&self.inner.shutdown) = Some(h);
                let (tx, rx) = mpsc::channel::<Vec<u8>>();
                *lock(&self.inner.writer) = Some(tx);
                let (done_tx, done_rx) = mpsc::channel::<()>();
                *lock(&self.inner.writer_done) = Some(done_rx);
                let me = self.clone();
                // detached: it ends when the queue is dropped (`close_session`) or a write
                // fails; a write blocked on a peer that stopped reading must not hold up anyone
                thread::spawn(move || {
                    let _done = done_tx;
                    let mut w = w;
                    for b in rx {
                        if let Err(e) = w.write_all(&b).and_then(|()| w.flush()) {
                            me.terminate(&end_reason(&e), LogLevel::Log);
                            return;
                        }
                    }
                });
            }
            (Err(e), _) | (_, Err(e)) => return self.terminate(&e.to_string(), LogLevel::Log),
        }
        if self.inner.closed.load(Ordering::SeqCst) {
            self.close_session();
        }
        let mut r = io::BufReader::new(s);
        loop {
            match wire::read_message(&mut r) {
                // after termination nothing more is dispatched, whatever is still buffered
                Ok(Some(_)) if self.is_terminated() => return,
                Ok(Some(_)) if self.inner.closed.load(Ordering::SeqCst) => {
                    return self.terminate("socket closed", LogLevel::Log);
                }
                Ok(Some(v)) => self.receive(&v),
                Ok(None) => return self.terminate("socket closed", LogLevel::Log),
                Err(e) => return self.terminate(&end_reason(&e), LogLevel::Log),
            }
        }
    }

    fn receive(&self, v: &Value) {
        match Incoming::parse(v) {
            Incoming::Event(e) => self.game_event(e),
            Incoming::Response {
                request_seq,
                body,
                error,
            } => {
                let Some(tx) = lock(&self.inner.pending).remove(&request_seq) else {
                    return;
                };
                let r = match error {
                    Some(e) => {
                        self.log(format!("Debugee response error: {e}"), LogLevel::Error);
                        Err(e)
                    }
                    None => Ok(body),
                };
                let _ = tx.send(r);
            }
            Incoming::DebuggeeResponse(e) => {
                if !self.capabilities().supports_debugger_requests {
                    return self.log(
                        "Received debuggee-response from a Minecraft instance that should not support it.",
                        LogLevel::Warn,
                    );
                }
                let Some(seq) = e["request_seq"].as_u64() else {
                    return;
                };
                // a request that timed out is gone already
                let Some(tx) = lock(&self.inner.debugger_pending).remove(&seq) else {
                    return;
                };
                let r = if e["success"] == true {
                    Ok(e)
                } else {
                    Err(e["response_message"]
                        .as_str()
                        .unwrap_or("Debuggee request failed.")
                        .to_owned())
                };
                let _ = tx.send(r);
            }
            Incoming::Unknown(t) => self.log(
                format!("Debugee message error: Unknown message type: {t}"),
                LogLevel::Error,
            ),
            Incoming::Other => {}
        }
    }

    fn game_event(&self, e: GameEvent) {
        let f = &self.inner.frontend;
        match e {
            GameEvent::Stopped { reason, thread } => {
                self.track_thread(&reason, thread);
                f.event(Event::Stopped { reason, thread });
            }
            GameEvent::Thread { reason, thread } => {
                self.track_thread(&reason, thread);
                f.event(Event::Thread { reason, thread });
            }
            GameEvent::Print { message, level } => {
                let text = self.map_print(&message);
                f.event(Event::Output {
                    text: format!("{}\n", text.trim_end()),
                    level,
                });
            }
            GameEvent::Notification { message, level } => {
                f.event(Event::Notification { message, level })
            }
            GameEvent::Protocol(p) => self.handshake(p),
            GameEvent::Stat(v) => {
                if let Some(m) = StatMessage::from_value(&v) {
                    self.inner.stats.set_stats(&m);
                }
                f.event(Event::Stats(v));
            }
            GameEvent::ProfilerCapture(v) => self.handle_capture(&v),
            GameEvent::Schema(d) => {
                lock(&self.inner.state).schema = d.clone();
                self.inner
                    .stats
                    .set_schema(DiagnosticsTabDescriptor::list_from_values(&d));
                f.event(Event::Schema(d));
            }
        }
    }

    /// Upstream `clearSchema`: on attach and termination.
    fn clear_schema(&self) {
        let had = !std::mem::take(&mut lock(&self.inner.state).schema).is_empty();
        if had {
            self.inner.stats.clear_schema();
            self.inner.frontend.event(Event::Schema(Vec::new()));
        }
    }

    fn track_thread(&self, reason: &str, thread: i64) {
        let t = &mut lock(&self.inner.state).threads;
        if reason == "exited" {
            t.retain(|x| *x != thread);
        } else if !t.contains(&thread) {
            t.push(thread);
        }
    }

    /// Upstream `handleProtocolEvent`.
    fn handshake(&self, p: protocol::ProtocolInfo) {
        let v = p.version;
        if v > protocol::SUPPORTED_VERSION {
            return self.terminate(
                &format!("protocol unsupported. Upgrade Debugger Extension. Protocol Version: {v} is not supported by the current version of the Debugger."),
                LogLevel::Error,
            );
        }
        if v == protocol::V_TARGET_UUID {
            return self.complete(v, None, None);
        }
        if v < protocol::V_TARGET_SELECTION {
            return self.terminate(
                &format!("protocol unsupported. Downgrade Debugger Extension. Protocol Version: {v} is not supported by the current version of the Debugger."),
                LogLevel::Error,
            );
        }
        let configured = lock(&self.inner.state).config.passcode.clone();
        let passcode = if p.require_passcode {
            match configured {
                Some(pc) if !pc.is_empty() => Some(pc),
                _ => match self.inner.frontend.passcode() {
                    Ok(pc) => pc,
                    Err(e) => return self.terminate(&e, LogLevel::Error),
                },
            }
        } else {
            None
        };
        if p.plugins.is_empty() {
            self.notify(
                "No Minecraft behavior packs with scripts found. Debugging features are unavailable, but diagnostics are still available.",
                LogLevel::Warn,
                false,
            );
            return self.complete(v, None, passcode);
        }
        let configured = lock(&self.inner.state).config.target_module_uuid.clone();
        match configured {
            Some(t) if p.plugins.iter().any(|x| x.module_uuid == t) => {
                return self.complete(v, Some(t), passcode);
            }
            Some(t) => self.notify(
                format!("Minecraft Add-On script module not found with targetModuleUuid {t} specified in launch.json. Prompting for debug target."),
                LogLevel::Warn,
                false,
            ),
            None if p.plugins.len() == 1 => {
                return self.complete(v, Some(p.plugins[0].module_uuid.clone()), passcode);
            }
            None => self.notify(
                "The targetModuleUuid in launch.json is not set to a valid uuid. Set this to a script module uuid (manifest.json) to avoid the selection prompt.",
                LogLevel::Warn,
                false,
            ),
        }
        match self.inner.frontend.select_target(&p.plugins) {
            Ok(Some(t)) => self.complete(v, Some(t), passcode),
            Ok(None) => self.terminate(
                "could not determine target Minecraft Add-On. You must specify the targetModuleUuid.",
                LogLevel::Error,
            ),
            Err(e) => self.terminate(&e, LogLevel::Error),
        }
    }

    /// Upstream `onConnectionComplete`.
    fn complete(&self, version: i64, target: Option<String>, passcode: Option<String>) {
        let config = {
            let mut st = lock(&self.inner.state);
            st.target = target.clone();
            st.version = version;
            st.connected = true;
            st.config.clone()
        };
        let _ = self.send(Outgoing::Protocol {
            version,
            target_module_uuid: target.clone(),
            passcode,
        });
        let inline = target.is_some() && self.check_source_paths(&config);
        self.notify("Success! Debugger is now connected.", LogLevel::Log, false);
        {
            let mut m = lock(&self.inner.maps);
            *m = Maps::new((
                config.local_root.clone(),
                config.source_map_root.clone(),
                config.generated_source_root.clone(),
                inline,
            ));
            m.modules = config
                .module_mapping
                .iter()
                .map(|(k, v)| (k.clone(), (v.clone(), None)))
                .collect();
        }
        *lock(&self.inner.breakpoints) = Some(Handler::for_version(
            Capabilities::for_version(version).supports_breakpoints_as_request,
        ));
        let watcher = self.start_watcher(&config);
        {
            let mut st = lock(&self.inner.state);
            // a session ended meanwhile keeps no watcher (dropping it stops it)
            if !st.terminated {
                st.watcher = watcher;
            }
        }
        self.inner.frontend.event(Event::Initialized);
    }

    /// Upstream `checkSourceFilePaths`: logs and warnings only. Returns whether inline source
    /// maps are used (a `sourceMapRoot` without `.map` files).
    fn check_source_paths(&self, c: &AttachConfig) -> bool {
        let shown = |p: &Path| p.display().to_string();
        let local = shown(&c.local_root);
        if !local.is_empty() {
            self.log(format!("localRoot:[{local}]."), LogLevel::Log);
        }
        if let Some(m) = &c.source_map_root {
            self.log(format!("sourceMapRoot:[{}].", shown(m)), LogLevel::Log);
        }
        if let Some(g) = &c.generated_source_root {
            self.log(
                format!("generatedSourceRoot:[{}].", shown(g)),
                LogLevel::Log,
            );
        }
        let Some(maps) = &c.source_map_root else {
            self.log("Source maps disabled.", LogLevel::Log);
            if files_with_ext(&c.local_root, ".js") {
                self.log(
                    format!("Found .js files at localRoot:[{local}]."),
                    LogLevel::Log,
                );
            } else {
                self.notify(
                    "Failed to find .js files. Check that launch.json 'localRoot' cointains .js files.",
                    LogLevel::Warn,
                    true,
                );
            }
            if files_with_ext(&c.local_root, ".ts") {
                self.notify(
                    "Found .ts files at 'localRoot' but 'sourceMapRoot' is not defined.",
                    LogLevel::Warn,
                    true,
                );
            }
            return false;
        };
        let m = shown(maps);
        self.notify("Source maps enabled.", LogLevel::Log, true);
        let inline = !files_with_ext(maps, ".map");
        if inline {
            self.log(
                format!("Source maps (.map files) not found. Enabling inline source maps from sourceMapRoot:[{m}]."),
                LogLevel::Log,
            );
            if files_with_ext(maps, ".js") {
                self.log(
                    format!("Found .js files at sourceMapRoot:[{m}]."),
                    LogLevel::Log,
                );
            } else {
                self.notify(
                    format!("Inline source maps not found, failed to find .js files at sourceMapRoot:[{m}]."),
                    LogLevel::Warn,
                    true,
                );
            }
        } else {
            self.log(
                format!("Found .map files at sourceMapRoot:[{m}]."),
                LogLevel::Log,
            );
        }
        if let Some(g) = &c.generated_source_root {
            let g = shown(g);
            if files_with_ext(Path::new(&g), ".js") {
                self.log(
                    format!("Found .js files at generatedSourceRoot:[{g}]."),
                    LogLevel::Log,
                );
            } else {
                self.notify(
                    format!("Failed to find .js files at generatedSourceRoot:[{g}]."),
                    LogLevel::Warn,
                    true,
                );
            }
        }
        inline
    }

    /// Ends the session once: closes the sockets, fails pending requests, tells the front end.
    pub fn terminate(&self, reason: &str, level: LogLevel) {
        self.close_server();
        self.close_session();
        self.clear_schema();
        let first = {
            let mut st = lock(&self.inner.state);
            st.connected = false;
            st.version = 0;
            st.watcher = None;
            !std::mem::replace(&mut st.terminated, true)
        };
        // dropping the senders wakes every waiting request with an error
        lock(&self.inner.pending).clear();
        if first {
            // v1.61.0 also logs it unless it is a plain `Log`
            self.notify(
                format!("Session terminated, {reason}."),
                level,
                level != LogLevel::Log,
            );
            self.inner.frontend.event(Event::Terminated {
                reason: reason.to_owned(),
            });
        }
    }

    /// Stops listening; a pending accept is woken by a throwaway connection and discarded.
    fn close_server(&self) {
        let Some(l) = lock(&self.inner.state).listener.take() else {
            return;
        };
        l.stop.store(true, Ordering::SeqCst);
        if l.listener.is_none() {
            // an accept is running: wake it
            let ip = match l.addr.ip() {
                IpAddr::V4(i) if i.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(i) if i.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
                ip => ip,
            };
            let _ = TcpStream::connect_timeout(
                &SocketAddr::new(ip, l.addr.port()),
                Duration::from_secs(1),
            );
        }
    }

    /// Closes the game connection; the reader then ends the session ("socket closed").
    fn close_session(&self) {
        // dropping the queue ends the writer thread after its current write
        lock(&self.inner.writer).take();
        if let Some(s) = lock(&self.inner.shutdown).take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        if let Some(s) = lock(&self.inner.state).connected_stream.take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        let pending = std::mem::take(&mut *lock(&self.inner.debugger_pending));
        for tx in pending.into_values() {
            let _ = tx.send(Err("Debugger session disconnected.".into()));
        }
    }

    /// DAP `disconnect` / front end shutdown. Graceful: what is already queued for the game is
    /// written first (waiting at most [`WRITER_DRAIN_WAIT`]), then the connection closes, the
    /// reader is joined (at most [`READER_JOIN_WAIT`]) and the session ends ("socket closed")
    /// even if the reader is still stuck. [`Session::terminate`] is the immediate path.
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.close_server();
        // no more sends; the writer thread ends once the queue is written
        lock(&self.inner.writer).take();
        let done = lock(&self.inner.writer_done).take();
        if let Some(done) = done {
            let _ = done.recv_timeout(WRITER_DRAIN_WAIT);
        }
        self.close_session();
        let r = lock(&self.inner.reader).take();
        if let Some((h, done)) = r
            && h.thread().id() != thread::current().id()
        {
            match done.recv_timeout(READER_JOIN_WAIT) {
                Err(mpsc::RecvTimeoutError::Timeout) => {} // left to end on its own
                _ => {
                    let _ = h.join();
                }
            }
        }
        // idempotent: normally the reader has ended the session already; if it is stuck, this
        // still fails every pending request and tells the front end
        if self.was_attached() {
            self.terminate("socket closed", LogLevel::Log);
        }
    }

    /// Queues a message for the game. An error when there is no connection (upstream drops it
    /// silently). A failing write ends the session (like a socket `error` event), which fails
    /// every pending request and every later send.
    pub fn send(&self, msg: Outgoing) -> Result<(), String> {
        let bytes = wire::encode(&msg.to_json());
        let w = lock(&self.inner.writer);
        let tx = w.as_ref().ok_or("not connected")?;
        tx.send(bytes).map_err(|_| "not connected".to_owned())
    }

    /// Sends a request and waits for its response body. Errors: no connection, the game's
    /// `error`, or the session ending first.
    pub fn request(&self, command: &str, args: Value) -> Result<Value, String> {
        self.request_within(command, args, None)
    }

    /// `request` with an optional bound on the wait. Upstream waits for ever (and so do DAP
    /// requests here); bounded waits are for internal callers like the REPL's stop display.
    pub fn request_within(
        &self,
        command: &str,
        args: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        let seq = self.inner.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = mpsc::channel();
        lock(&self.inner.pending).insert(seq, tx);
        if let Err(e) = self.send(Outgoing::Request {
            request_seq: seq,
            command: command.into(),
            args,
        }) {
            lock(&self.inner.pending).remove(&seq);
            return Err(e);
        }
        let ended = || Err("the debug session ended".into());
        match timeout {
            None => rx.recv().unwrap_or_else(|_| ended()),
            Some(t) => match rx.recv_timeout(t) {
                Ok(r) => r,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    lock(&self.inner.pending).remove(&seq);
                    Err(format!(
                        "no answer to `{command}` within {} s",
                        t.as_secs_f64()
                    ))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => ended(),
            },
        }
    }

    pub fn is_connected(&self) -> bool {
        lock(&self.inner.state).connected
    }

    pub fn is_terminated(&self) -> bool {
        lock(&self.inner.state).terminated
    }

    /// Negotiated protocol version (0 before the handshake and after termination).
    pub fn version(&self) -> i64 {
        lock(&self.inner.state).version
    }

    pub fn capabilities(&self) -> Capabilities {
        Capabilities::for_version(self.version())
    }

    /// The script module being debugged (`None` before the handshake, at v2, and when the game
    /// has no scripts).
    pub fn target(&self) -> Option<String> {
        lock(&self.inner.state).target.clone()
    }

    pub fn threads(&self) -> Vec<i64> {
        lock(&self.inner.state).threads.clone()
    }

    /// Listening for the game (listen mode, not connected yet).
    pub fn is_listening(&self) -> bool {
        lock(&self.inner.state).listener.is_some()
    }

    /// Diagnostics tab descriptors of the last `SchemaEvent` (v9+), raw.
    pub fn diagnostics_schema(&self) -> Vec<Value> {
        lock(&self.inner.state).schema.clone()
    }

    /// v7+ debugger request: the whole `debuggee-response` payload when the game reports
    /// success, its `response_message` otherwise; times out after 10 s like upstream.
    pub fn debugger_request(&self, request: &str, args: Option<Value>) -> Result<Value, String> {
        if !self.capabilities().supports_debugger_requests {
            return Err(
                "Debugger requests are not supported by the connected Minecraft instance.".into(),
            );
        }
        let seq = self.inner.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = mpsc::channel();
        lock(&self.inner.debugger_pending).insert(seq, tx);
        let version = self.version();
        if let Err(e) = self.send(Outgoing::DebuggerRequest {
            request_seq: seq,
            request: request.into(),
            args,
            version,
        }) {
            lock(&self.inner.debugger_pending).remove(&seq);
            return Err(e);
        }
        match rx.recv_timeout(DEBUGGER_REQUEST_TIMEOUT) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&self.inner.debugger_pending).remove(&seq);
                Err(format!(
                    "Debugger request '{request}' timed out after {}ms.",
                    DEBUGGER_REQUEST_TIMEOUT.as_millis()
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("Debugger session disconnected.".into())
            }
        }
    }

    /// v11+: turns diagnostics collectors on or off; a no-op for older games, like upstream.
    pub fn set_diagnostics_active(
        &self,
        collector_names: &[String],
        active: bool,
    ) -> Result<(), String> {
        if self.version() < protocol::V_DIAGNOSTICS_SET_ACTIVE {
            return Ok(());
        }
        self.send(Outgoing::DiagnosticsSetActive {
            collector_names: collector_names.to_vec(),
            active,
        })
    }

    /// Upstream `sync-diagnostics-tabs`: one message for the active collectors, one for the
    /// inactive ones, each only when non-empty.
    pub fn sync_diagnostics_tabs(&self, states: &[(String, bool)]) -> Result<(), String> {
        let pick = |on: bool| -> Vec<String> {
            states
                .iter()
                .filter(|(_, a)| *a == on)
                .map(|(n, _)| n.clone())
                .collect()
        };
        let (active, inactive) = (pick(true), pick(false));
        if !active.is_empty() {
            self.set_diagnostics_active(&active, true)?;
        }
        if !inactive.is_empty() {
            self.set_diagnostics_active(&inactive, false)?;
        }
        Ok(())
    }

    /// The source maps, their cache dropped first if the watcher saw a change.
    fn maps(&self) -> MutexGuard<'_, Maps> {
        let mut m = lock(&self.inner.maps);
        if self.inner.maps_dirty.swap(false, Ordering::SeqCst) {
            if let Some(b) = m.base.as_mut() {
                b.clear_cache();
            }
            for (_, maps) in m.modules.values_mut() {
                if let Some(maps) = maps.as_mut() {
                    maps.clear_cache();
                }
            }
        }
        m
    }

    pub fn set_stop_on_exception(&self, on: bool) -> Result<(), String> {
        self.send(Outgoing::StopOnException(on))
    }

    /// DAP `configurationDone`: the game resumes after the attach pause.
    pub fn configuration_done(&self) -> Result<(), String> {
        self.send(Outgoing::Resume)
    }

    /// Runs a slash command (without the slash) in the overworld.
    pub fn run_command(&self, command: &str) -> Result<(), String> {
        let version = self.version();
        self.send(Outgoing::Command {
            command: command.into(),
            version,
        })
    }

    pub fn start_profiler(&self) -> Result<(), String> {
        let target_module_uuid = self.target();
        let version = self.version();
        self.send(Outgoing::StartProfiler {
            target_module_uuid,
            version,
        })
    }

    /// Asks the game to stop profiling and send its capture. `captures_path` is sent as is and
    /// remembered as the one folder captures are written into (relative to the working folder
    /// if relative): the game's own `capture_base_path` is never written to. The folder is
    /// created when the capture arrives; front ends can make it earlier with
    /// [`profiler::prepare_captures_dir`] to fail early.
    pub fn stop_profiler(&self, captures_path: &str) -> Result<(), String> {
        let target_module_uuid = self.target();
        let version = self.version();
        {
            let mut st = lock(&self.inner.state);
            let dir = st.config.working_dir.join(captures_path);
            st.captures_dir = Some(dir);
        }
        let sent = self.send(Outgoing::StopProfiler {
            captures_path: captures_path.into(),
            target_module_uuid,
            version,
        });
        if sent.is_err() {
            // nothing was asked of the game, so nothing is expected back
            lock(&self.inner.state).captures_dir = None;
        }
        sent
    }

    /// The folder the next capture will be written into: set by `stop_profiler`, used up by
    /// the capture it asked for.
    pub fn captures_folder(&self) -> Option<PathBuf> {
        lock(&self.inner.state).captures_dir.clone()
    }

    /// The game's profiler capture: written as `Capture_<time>_JS.cpuprofile` (and `_TS`) into
    /// the folder of the last `stop_profiler`, whatever folder the game names. Without such a
    /// request nothing is written.
    fn handle_capture(&self, v: &Value) {
        // a capture arriving after the session ended is not acted on
        if self.is_terminated() {
            return;
        }
        // one request, one capture: a later unsolicited capture finds no folder
        let Some(dir) = lock(&self.inner.state).captures_dir.take() else {
            return self.notify(
                "Ignored a profiler capture: no captures folder was requested (stop the profiler with a folder).",
                LogLevel::Warn,
                true,
            );
        };
        // the capture's own failures: a notification, then the marker
        let fail = |message: String, level: LogLevel, to_log: bool| {
            self.notify(message, level, to_log);
            self.inner.frontend.event(Event::CaptureFailed);
        };
        let Some(data) = v["capture_data"].as_str() else {
            return fail(
                "Ignored a profiler capture without data.".into(),
                LogLevel::Warn,
                true,
            );
        };
        let dir = match profiler::prepare_captures_dir(&dir) {
            Ok(d) => d,
            Err(e) => {
                return fail(
                    format!("Failed to write to temp file: {e}"),
                    LogLevel::Error,
                    true,
                );
            }
        };
        if let Some(g) = v["capture_base_path"].as_str()
            && !profiler::same_folder(g, &dir)
        {
            self.log(
                format!(
                    "The game named another capture folder [{g}]; writing into the requested one [{}].",
                    dir.display()
                ),
                LogLevel::Warn,
            );
        }
        let now = crate::clock::Utc::now();
        let r = {
            let mut maps = self.maps();
            profiler::write_capture(&dir, data, &now, |url, line, column| {
                let (m, name) = maps.for_frame(url);
                profiler::lookup_with(m, &name, line, column)
            })
        };
        // the session may have ended while the files were written
        if self.is_terminated() {
            return;
        }
        match r {
            Ok(files) => self.inner.frontend.event(Event::ProfilerCapture(files)),
            Err(e) => fail(e, LogLevel::Error, true),
        }
    }

    /// The provider every `StatEvent2` and `SchemaEvent` of this session goes through: add a
    /// listener to follow the game's statistics. Listeners run on the reader thread.
    pub fn stats(&self) -> Arc<StatsProvider> {
        self.inner.stats.clone()
    }

    /// Starts the source watcher the attach configuration asks for (see `reload`).
    fn start_watcher(&self, config: &AttachConfig) -> Option<SourceWatcher> {
        let opts = &config.reload;
        let plan = |o: &reload::ReloadOptions| {
            reload::plan(
                o,
                &config.working_dir,
                config.source_map_root.as_deref(),
                &config.local_root,
            )
        };
        let planned = plan(opts).or_else(|e| {
            self.log(format!("{e}; ignoring it."), LogLevel::Warn);
            plan(&reload::ReloadOptions {
                glob: None,
                ..opts.clone()
            })
        });
        let plan = planned.ok().flatten()?;
        let dirty = self.inner.maps_dirty.clone();
        let weak = Arc::downgrade(&self.inner);
        let enabled = opts.enabled;
        let watcher = reload::watch(
            plan,
            Duration::from_millis(opts.delay_ms),
            move || dirty.store(true, Ordering::SeqCst),
            move || {
                let Some(inner) = weak.upgrade() else { return };
                let me = Session { inner };
                // always drop the source map cache, and optionally reload the game
                me.inner.maps_dirty.store(true, Ordering::SeqCst);
                if enabled {
                    me.auto_reload();
                }
            },
        );
        match watcher {
            Ok(w) => Some(w),
            Err(e) => {
                self.log(
                    format!("Failed to watch the source files: {e}."),
                    LogLevel::Warn,
                );
                None
            }
        }
    }

    /// Upstream's reload after a source change: `say` then `reload`, which needs commands.
    fn auto_reload(&self) {
        if !self.capabilities().supports_commands {
            return;
        }
        for c in reload::RELOAD_COMMANDS {
            if self.run_command(c).is_err() {
                return;
            }
        }
    }

    /// Sets the breakpoints of one original source; the statuses are DAP `Breakpoint`s for
    /// exactly `bps` (see `breakpoints` for the per-version behaviour).
    pub fn set_breakpoints(
        &self,
        source: &Path,
        bps: &[SourceBreakpoint],
    ) -> Result<Vec<breakpoints::Status>, String> {
        let _order = lock(&self.inner.breakpoints_order);
        let prepared = {
            let mut h = lock(&self.inner.breakpoints);
            let h = h.as_mut().ok_or("Breakpoints handler not initialized.")?;
            let mut maps = self.maps();
            h.prepare(maps.base(), source, bps)?
        };
        match prepared {
            Prepared::Request {
                args,
                primary,
                source,
                clear,
            } => {
                let body = self.request("setBreakpoints", args)?;
                let mut h = lock(&self.inner.breakpoints);
                let h = h.as_mut().ok_or("Breakpoints handler not initialized.")?;
                h.finish(&primary, &source, clear, &body)
            }
            Prepared::Messages { messages, statuses } => {
                for m in messages {
                    // fire and forget, like upstream: no connection means nothing to tell
                    let _ = self.send(m);
                }
                Ok(statuses)
            }
        }
    }

    /// DAP `stackTrace` with frames mapped back to original sources.
    pub fn stack_trace(&self, args: Value) -> Result<Value, String> {
        self.stack_trace_within(args, None)
    }

    /// `stack_trace` with an optional bound on the wait for the game.
    pub fn stack_trace_within(
        &self,
        args: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        let body = self.request_within("stackTrace", args, timeout)?;
        let frames = body.as_array().ok_or("Invalid stack trace from debuggee")?;
        let mut maps = self.maps();
        let mapped: Vec<Value> = frames.iter().map(|f| map_frame(&mut maps, f)).collect();
        Ok(json!({"stackFrames": mapped, "totalFrames": frames.len()}))
    }

    pub fn scopes(&self, args: Value) -> Result<Value, String> {
        let body = self.request("scopes", args)?;
        let scopes = body
            .as_array()
            .ok_or("Invalid scopes from debuggee")?
            .iter()
            .map(|s| {
                json!({
                    "name": s["name"],
                    "variablesReference": s["reference"],
                    "expensive": s["expensive"].as_bool().unwrap_or(false),
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({ "scopes": scopes }))
    }

    pub fn variables(&self, args: Value) -> Result<Value, String> {
        let body = self.request("variables", args)?;
        let vars = body
            .as_array()
            .ok_or("Invalid variables from debuggee")?
            .iter()
            .map(|v| {
                let mut o = serde_json::Map::new();
                o.insert("name".into(), v["name"].clone());
                o.insert("value".into(), v["value"].clone());
                o.insert(
                    "variablesReference".into(),
                    json!(v["variablesReference"].as_i64().unwrap_or(0)),
                );
                if v["indexedVariables"].is_number() {
                    o.insert("indexedVariables".into(), v["indexedVariables"].clone());
                }
                // kept so clients can show the type on hover
                if !v["type"].is_null() {
                    o.insert("type".into(), v["type"].clone());
                }
                Value::Object(o)
            })
            .collect::<Vec<_>>();
        Ok(json!({ "variables": vars }))
    }

    /// `evaluate`, `continue`, `pause`, `next`, `stepIn`, `stepOut`: bodies pass through.
    pub fn passthrough(&self, command: &str, args: Value) -> Result<Value, String> {
        self.request(command, args)
    }

    /// Rewrites every `(file.js:N)` in a game print to `(<original>:<line>) (file.js:N)`;
    /// lookups that fail leave the text as is.
    fn map_print(&self, message: &str) -> String {
        let matches = js_locations(message);
        if matches.is_empty() {
            return message.to_owned();
        }
        let wd = lock(&self.inner.state).config.working_dir.clone();
        let mut maps = self.maps();
        let mut out = String::with_capacity(message.len() + 32);
        let mut last = 0;
        for m in matches {
            let pos = Position {
                line: m.line,
                column: 0,
            };
            let Ok(o) = maps.base().original_position(&m.file, pos) else {
                continue;
            };
            out.push_str(&message[last..m.start]);
            out.push_str(&format!(
                "({}:{}) ({}:{})",
                shown_relative(&o.source, &wd),
                o.line,
                m.file,
                m.line
            ));
            last = m.end;
        }
        out.push_str(&message[last..]);
        out
    }
}

/// One game stack frame as a DAP `StackFrame`; frames that do not map have no source.
fn map_frame(maps: &mut Maps, f: &Value) -> Value {
    let id = f["id"].clone();
    let name = f["name"].clone();
    let filename = f["filename"].as_str().unwrap_or_default();
    let pos = Position {
        line: f["line"].as_u64().unwrap_or(0) as u32,
        column: f["column"].as_u64().unwrap_or(0) as u32,
    };
    let (m, file) = maps.for_frame(filename);
    match m.original_position(&file, pos) {
        Ok(o) => {
            let path = o.source.to_string_lossy().into_owned();
            let base = o
                .source
                .file_name()
                .map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
            json!({
                "id": id, "name": name,
                "source": {"name": base, "path": path, "sourceReference": 0},
                "line": o.line, "column": o.column,
            })
        }
        Err(_) => json!({"id": id, "name": name, "line": 0, "column": 0}),
    }
}

/// Upstream shows mapped paths relative to the workspace (`./`-prefixed) when inside it.
fn shown_relative(p: &Path, wd: &Path) -> String {
    match p.strip_prefix(wd) {
        Ok(r) if !wd.as_os_str().is_empty() && !r.as_os_str().is_empty() => {
            let r = r
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            format!("./{r}")
        }
        _ => p.display().to_string(),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct JsLocation {
    start: usize,
    end: usize,
    file: String,
    line: u32,
}

/// Matches of `\(([a-zA-Z0-9_\-./\\ ]+\.js):(\d+)\)` (upstream's regex, without a regex crate:
/// `:` is outside the class, so the file is the whole run of class characters after `(`).
fn js_locations(s: &str) -> Vec<JsLocation> {
    let b = s.as_bytes();
    let class = |c: u8| c.is_ascii_alphanumeric() || b"_-./\\ ".contains(&c);
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'(' {
            i += 1;
            continue;
        }
        let f0 = i + 1;
        let mut j = f0;
        while j < b.len() && class(b[j]) {
            j += 1;
        }
        let file = &s[f0..j];
        let ok_file = file.len() > 3 && file.ends_with(".js");
        if ok_file && b.get(j) == Some(&b':') {
            let d0 = j + 1;
            let mut k = d0;
            while k < b.len() && b[k].is_ascii_digit() {
                k += 1;
            }
            if k > d0
                && b.get(k) == Some(&b')')
                && let Ok(line) = s[d0..k].parse::<u32>()
            {
                out.push(JsLocation {
                    start: i,
                    end: k + 1,
                    file: file.to_owned(),
                    line,
                });
                i = k + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Whether any entry under `dir` (recursive, symlinks not followed) ends with `ext`.
fn files_with_ext(dir: &Path, ext: &str) -> bool {
    if dir.as_os_str().is_empty() {
        return false;
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().ends_with(ext) {
                return true;
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(e.path());
            }
        }
    }
    false
}

/// The reason shown when the connection ends with an I/O error. A peer that closes its end can
/// surface as a reset or an abort (macOS and Windows report a close with unread data that way),
/// which is the same event as a clean close for the user: "socket closed", as on a clean EOF.
fn end_reason(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::BrokenPipe => "socket closed".into(),
        _ => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_location_scanner_matches_the_upstream_regex() {
        let m = js_locations("Error at f (main.js:12) and (sub/dir x.js:3)");
        assert_eq!(m.len(), 2);
        assert_eq!((m[0].file.as_str(), m[0].line), ("main.js", 12));
        assert_eq!((m[1].file.as_str(), m[1].line), ("sub/dir x.js", 3));
        assert_eq!(
            &"Error at f (main.js:12) and"[m[0].start..m[0].end],
            "(main.js:12)"
        );
        for none in [
            "(main.ts:1)",
            "(.js:1)",
            "(main.js:)",
            "(main.js:1",
            "(a:b.js:1)",
            "main.js:1",
            "(main.js:1x)",
        ] {
            assert!(js_locations(none).is_empty(), "{none}");
        }
        let m = js_locations("((a.js:1)");
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].start, 1);
    }

    #[test]
    fn relative_display() {
        let wd = Path::new("/p");
        assert_eq!(shown_relative(Path::new("/p/src/a.ts"), wd), "./src/a.ts");
        assert_eq!(shown_relative(Path::new("/q/a.ts"), wd), "/q/a.ts");
    }

    #[test]
    fn ext_search_is_recursive() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("a/b")).unwrap();
        std::fs::write(d.path().join("a/b/x.map"), "").unwrap();
        assert!(files_with_ext(d.path(), ".map"));
        assert!(!files_with_ext(d.path(), ".js"));
        assert!(!files_with_ext(&d.path().join("missing"), ".map"));
        assert!(!files_with_ext(Path::new(""), ".map"));
    }
}
