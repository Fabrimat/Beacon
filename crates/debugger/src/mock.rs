//! A scriptable stand-in for the game's script debugger, for tests and manual runs
//! (`examples/mock_game.rs`). It speaks the wire protocol from the game's side: announces a
//! `ProtocolEvent` on connect, records every message it receives, answers requests from a
//! script, and can push events.

use crate::wire;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, BufReader};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// What the mock announces and how it answers.
#[derive(Debug, Clone)]
pub struct MockConfig {
    pub version: i64,
    /// `(name, module_uuid)`.
    pub plugins: Vec<(String, String)>,
    pub require_passcode: bool,
    /// The passcode it accepts; a `protocol` reply with another one closes the connection.
    pub passcode: Option<String>,
    /// Generated file -> lines that verify (`setBreakpoints` and legacy `breakpoints`).
    pub verified: Vec<(String, Vec<u32>)>,
    /// Request command -> response body (`stackTrace`, `scopes`, `variables`, `evaluate`,
    /// `continue`, ...). Unlisted commands answer with no body.
    pub bodies: HashMap<String, Value>,
    /// Request command -> error text.
    pub errors: HashMap<String, String>,
    /// After `resume` (and after a `continue` request), report a breakpoint stop on this thread.
    pub stop_on_resume: Option<i64>,
    /// Debugger request (v7+) -> `Ok(args)` answers with success, `Err(message)` without.
    /// Unlisted requests succeed with no `args`.
    pub debugger_responses: HashMap<String, Result<Value, String>>,
    /// Diagnostics tab descriptors sent as a `SchemaEvent` right after the protocol reply.
    pub schema: Option<Vec<Value>>,
    /// `StatEvent2` messages sent right after the protocol reply (after the schema).
    pub stat_events: Vec<Value>,
    /// Answers `stopProfiler` with a `ProfilerCapture` event.
    pub capture: Option<MockCapture>,
}

/// The capture a mock game sends when the profiler stops.
#[derive(Debug, Clone)]
pub struct MockCapture {
    /// Base64 `capture_data`.
    pub data: String,
    /// `capture_base_path` to claim; `None` echoes the `captures_path` the debugger sent.
    pub base_path: Option<String>,
}

impl Default for MockConfig {
    fn default() -> Self {
        Self {
            version: 6,
            plugins: vec![(
                "Test Pack".into(),
                "11111111-2222-3333-4444-555555555555".into(),
            )],
            require_passcode: false,
            passcode: None,
            verified: Vec::new(),
            bodies: HashMap::new(),
            errors: HashMap::new(),
            stop_on_resume: None,
            debugger_responses: HashMap::new(),
            schema: None,
            stat_events: Vec::new(),
            capture: None,
        }
    }
}

impl MockConfig {
    /// A stopped game with one frame in `file` at `line`, one scope and two variables.
    pub fn with_stop(mut self, file: &str, line: u32) -> Self {
        self.verified.push((file.into(), vec![line]));
        self.stop_on_resume = Some(1);
        self.bodies.insert(
            "stackTrace".into(),
            json!([{"id": 0, "name": "tick", "filename": file, "line": line, "column": 4}]),
        );
        self.bodies.insert(
            "scopes".into(),
            json!([{"name": "Local", "reference": 7, "expensive": false}]),
        );
        self.bodies.insert(
            "variables".into(),
            json!([
                {"name": "count", "value": "3", "type": "number", "variablesReference": 0},
                {"name": "list", "value": "Array(2)", "type": "object", "variablesReference": 8, "indexedVariables": 2},
            ]),
        );
        self.bodies.insert(
            "evaluate".into(),
            json!({"result": "6", "type": "number", "variablesReference": 0}),
        );
        self
    }
}

#[derive(Default)]
struct Shared {
    received: Vec<Value>,
    writer: Option<TcpStream>,
    connected: bool,
    closed: bool,
}

/// A running mock game. Dropping it closes the connection.
pub struct MockGame {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    addr: Option<SocketAddr>,
    thread: Option<JoinHandle<()>>,
}

fn lock(m: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl MockGame {
    /// Listens on `addr` (port 0 for any) and serves the first connection.
    pub fn listen(cfg: MockConfig, addr: impl ToSocketAddrs) -> io::Result<Self> {
        let l = TcpListener::bind(addr)?;
        let local = l.local_addr()?;
        let shared = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let sh = shared.clone();
        let thread = thread::spawn(move || {
            if let Ok((s, _)) = l.accept() {
                drop(l);
                serve(&cfg, &sh, s);
            }
        });
        Ok(Self {
            shared,
            addr: Some(local),
            thread: Some(thread),
        })
    }

    /// Connects to a listening debugger, retrying for up to `patience`.
    pub fn connect(cfg: MockConfig, addr: SocketAddr, patience: Duration) -> io::Result<Self> {
        let end = Instant::now() + patience;
        let s = loop {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
                Ok(s) => break s,
                Err(e) if Instant::now() >= end => return Err(e),
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        };
        let shared = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let sh = shared.clone();
        let thread = thread::spawn(move || serve(&cfg, &sh, s));
        Ok(Self {
            shared,
            addr: None,
            thread: Some(thread),
        })
    }

    /// The listening port (`listen` only).
    pub fn port(&self) -> u16 {
        self.addr.map_or(0, |a| a.port())
    }

    /// Every message received so far, in order.
    pub fn received(&self) -> Vec<Value> {
        lock(&self.shared.0).received.clone()
    }

    /// Waits for a received message matching `pred`.
    pub fn wait_for(&self, timeout: Duration, pred: impl Fn(&Value) -> bool) -> Option<Value> {
        let (m, cv) = &*self.shared;
        let end = Instant::now() + timeout;
        let mut g = lock(m);
        loop {
            if let Some(v) = g.received.iter().find(|v| pred(v)) {
                return Some(v.clone());
            }
            let now = Instant::now();
            if now >= end {
                return None;
            }
            g = cv
                .wait_timeout(g, end - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Waits until the debugger closed the connection (or the mock did).
    pub fn wait_closed(&self, timeout: Duration) -> bool {
        let (m, cv) = &*self.shared;
        let end = Instant::now() + timeout;
        let mut g = lock(m);
        while !g.closed {
            let now = Instant::now();
            if now >= end {
                return false;
            }
            g = cv
                .wait_timeout(g, end - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    /// Sends `{type: "event", event}`.
    pub fn send_event(&self, event: Value) {
        send(&self.shared.0, &json!({"type": "event", "event": event}));
    }

    /// Sends any raw message (malformed-input tests).
    pub fn send_raw(&self, msg: &Value) {
        send(&self.shared.0, msg);
    }

    /// Closes the connection from the game's side.
    pub fn close(&self) {
        if let Some(s) = lock(&self.shared.0).writer.as_ref() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for MockGame {
    fn drop(&mut self) {
        self.close();
        // a listener still in `accept` is woken by a throwaway connection, which it serves
        // until that connection's end of stream
        if !lock(&self.shared.0).connected
            && let Some(a) = self.addr
        {
            let ip = if a.ip().is_unspecified() {
                Ipv4Addr::LOCALHOST.into()
            } else {
                a.ip()
            };
            drop(TcpStream::connect_timeout(
                &SocketAddr::new(ip, a.port()),
                Duration::from_secs(1),
            ));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn send(m: &Mutex<Shared>, msg: &Value) {
    if let Some(s) = lock(m).writer.as_mut() {
        let _ = wire::write_message(s, msg);
    }
}

fn event(m: &Mutex<Shared>, e: Value) {
    send(m, &json!({"type": "event", "event": e}));
}

fn serve(cfg: &MockConfig, shared: &(Mutex<Shared>, Condvar), s: TcpStream) {
    let (m, cv) = shared;
    {
        let mut g = lock(m);
        g.writer = s.try_clone().ok();
        g.connected = true;
    }
    let plugins: Vec<Value> = cfg
        .plugins
        .iter()
        .map(|(name, uuid)| json!({"name": name, "module_uuid": uuid}))
        .collect();
    let mut hello = json!({"type": "ProtocolEvent", "version": cfg.version, "plugins": plugins});
    if cfg.require_passcode {
        hello["require_passcode"] = json!(true);
    }
    event(m, hello);
    let mut r = BufReader::new(s);
    while let Ok(Some(msg)) = wire::read_message(&mut r) {
        {
            let mut g = lock(m);
            g.received.push(msg.clone());
        }
        cv.notify_all();
        answer(cfg, m, &msg);
    }
    let mut g = lock(m);
    g.closed = true;
    if let Some(s) = g.writer.take() {
        let _ = s.shutdown(Shutdown::Both);
    }
    drop(g);
    cv.notify_all();
}

fn verified(cfg: &MockConfig, path: &str, line: u64) -> bool {
    cfg.verified
        .iter()
        .any(|(p, ls)| p == path && ls.iter().any(|l| u64::from(*l) == line))
}

fn stop(cfg: &MockConfig, m: &Mutex<Shared>) {
    if let Some(t) = cfg.stop_on_resume {
        event(
            m,
            json!({"type": "ThreadEvent", "reason": "started", "thread": t}),
        );
        event(
            m,
            json!({"type": "StoppedEvent", "reason": "breakpoint", "thread": t}),
        );
    }
}

fn answer(cfg: &MockConfig, m: &Mutex<Shared>, msg: &Value) {
    match msg["type"].as_str() {
        // a wrong passcode closes the connection
        Some("protocol")
            if cfg.require_passcode && msg["passcode"].as_str() != cfg.passcode.as_deref() =>
        {
            if let Some(s) = lock(m).writer.as_ref() {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
        Some("protocol") => {
            if let Some(d) = &cfg.schema {
                event(m, json!({"type": "SchemaEvent", "descriptors": d}));
            }
            for e in &cfg.stat_events {
                event(m, e.clone());
            }
        }
        Some("stopProfiler") => {
            if let Some(c) = &cfg.capture {
                // v8+ sends `captures_path` flat, older versions under `profiler`
                let p = if msg["profiler"].is_object() {
                    &msg["profiler"]
                } else {
                    msg
                };
                let base = c
                    .base_path
                    .clone()
                    .or_else(|| p["captures_path"].as_str().map(str::to_owned));
                event(
                    m,
                    json!({"type": "ProfilerCapture", "capture_base_path": base, "capture_data": c.data}),
                );
            }
        }
        Some("resume") => stop(cfg, m),
        Some("debugger-request") => {
            // v8+ sends the fields flat, older versions under `request`
            let r = if msg["request"].is_object() {
                &msg["request"]
            } else {
                msg
            };
            let name = r["request"].as_str().unwrap_or_default();
            let mut e = json!({"request_seq": r["request_seq"]});
            match cfg.debugger_responses.get(name) {
                Some(Err(msg)) => {
                    e["success"] = json!(false);
                    e["response_message"] = json!(msg);
                }
                Some(Ok(args)) => {
                    e["success"] = json!(true);
                    e["args"] = args.clone();
                }
                None => e["success"] = json!(true),
            }
            // the payload sits under `event`, where the official adapter reads it
            send(m, &json!({"type": "debuggee-response", "event": e}));
        }
        Some("request") => {
            let r = &msg["request"];
            let seq = r["request_seq"].clone();
            let cmd = r["command"].as_str().unwrap_or_default();
            let reply = if let Some(e) = cfg.errors.get(cmd) {
                json!({"type": "response", "request_seq": seq, "error": e})
            } else if cmd == "setBreakpoints" {
                let path = r["args"]["path"].as_str().unwrap_or_default();
                let bps: Vec<Value> = r["args"]["breakpoints"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|l| json!({"verified": verified(cfg, path, l.as_u64().unwrap_or(0))}))
                    .collect();
                json!({"type": "response", "request_seq": seq, "body": {"breakpoints": bps}})
            } else {
                match cfg.bodies.get(cmd) {
                    Some(b) => json!({"type": "response", "request_seq": seq, "body": b}),
                    None => json!({"type": "response", "request_seq": seq}),
                }
            };
            send(m, &reply);
            if cmd == "continue" {
                stop(cfg, m);
            }
        }
        _ => {}
    }
}
