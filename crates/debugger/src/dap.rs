//! DAP server (Content-Length framed JSON) over stdio or TCP: one DAP connection at a time, a
//! fresh [`Session`] per `attach`.
//! Requests that wait for the game run on their own thread, so a slow or silent game never
//! blocks `disconnect`. Lines and columns are passed through unchanged: like upstream, the
//! adapter works 1-based and expects the client to as well.

use crate::breakpoints::SourceBreakpoint;
use crate::config::AttachConfig;
use crate::protocol::{LogLevel, Plugin};
use crate::session::{Event, Frontend, Session};
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

/// Largest accepted DAP message.
const MAX_LEN: usize = 64 * 1024 * 1024;

/// Writes DAP messages, numbering them.
struct Out {
    w: Mutex<Box<dyn Write + Send>>,
    seq: AtomicI64,
}

impl Out {
    fn send(&self, mut msg: Value) {
        msg["seq"] = json!(self.seq.fetch_add(1, Ordering::SeqCst) + 1);
        let body = msg.to_string();
        let mut w = self.w.lock().unwrap_or_else(|e| e.into_inner());
        // a closed client is noticed by the read loop
        let _ = write!(w, "Content-Length: {}\r\n\r\n{body}", body.len());
        let _ = w.flush();
    }

    fn event(&self, event: &str, body: Option<Value>) {
        let mut m = json!({"type": "event", "event": event});
        if let Some(b) = body {
            m["body"] = b;
        }
        self.send(m);
    }

    fn ok(&self, req: &Value, body: Option<Value>) {
        let mut m = json!({"type": "response", "request_seq": req["seq"], "command": req["command"], "success": true});
        if let Some(b) = body {
            m["body"] = b;
        }
        self.send(m);
    }

    fn err(&self, req: &Value, id: i64, message: &str) {
        self.send(json!({
            "type": "response", "request_seq": req["seq"], "command": req["command"],
            "success": false, "message": message,
            "body": {"error": {"id": id, "format": message, "showUser": true}},
        }));
    }

    fn output(&self, category: &str, text: String) {
        self.event(
            "output",
            Some(json!({"category": category, "output": text})),
        );
    }
}

/// Upstream `LogOutputEvent` categories.
fn category(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Error => "stderr",
        LogLevel::Warn => "console",
        _ => "stdout",
    }
}

struct DapFrontend(Arc<Out>);

impl Frontend for DapFrontend {
    fn event(&self, e: Event) {
        let o = &self.0;
        match e {
            Event::Initialized => o.event("initialized", None),
            Event::Stopped { reason, thread } => o.event(
                "stopped",
                Some(json!({"reason": reason, "threadId": thread})),
            ),
            Event::Thread { reason, thread } => o.event(
                "thread",
                Some(json!({"reason": reason, "threadId": thread})),
            ),
            Event::Output { text, level } => o.output(category(level), text),
            // upstream shows these as pop-ups; `important` is DAP's way to ask for one
            Event::Notification { message, .. } => o.output("important", format!("{message}\n")),
            Event::Terminated { .. } => o.event("terminated", None),
            // Beacon events for diagnostics and profiler front ends: the game's tab descriptors
            // (v9+) and the files of a written profiler capture
            Event::Schema(d) => o.event("diagnosticsSchema", Some(json!({ "descriptors": d }))),
            Event::ProfilerCapture(files) => o.event(
                "profilerCapture",
                Some(serde_json::to_value(files).unwrap_or(Value::Null)),
            ),
            // statistics are consumed through `Session::stats`, not over DAP
            Event::Stats(_) | Event::CaptureFailed => {}
        }
    }

    fn passcode(&self) -> Result<Option<String>, String> {
        Err("the game requires a passcode: set `passcode` in the attach configuration".into())
    }

    fn select_target(&self, plugins: &[Plugin]) -> Result<Option<String>, String> {
        Err(target_question(plugins))
    }
}

/// The message for a front end that cannot ask which script module to debug.
pub fn target_question(plugins: &[Plugin]) -> String {
    let list = plugins
        .iter()
        .map(|p| format!("{} ({})", p.name, p.module_uuid))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "could not determine the add-on to debug. The game runs: {list}. Set `targetModuleUuid` (or `beaconTarget`) in the attach configuration"
    )
}

/// Reads one DAP message: `Ok(None)` at end of stream.
fn read_message(r: &mut impl BufRead) -> io::Result<Option<Value>> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_owned());
    let mut len = None;
    let mut first = true;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return if first {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        first = false;
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        // only DAP's own headers: anything else (an HTTP request line, `Host:`, `Origin:`)
        // means the peer is not a DAP client, e.g. a browser aimed at the port, and the
        // connection fails before any request runs
        let (k, v) = line
            .split_once(':')
            .ok_or_else(|| bad("not a DAP header line"))?;
        let k = k.trim();
        if k.eq_ignore_ascii_case("content-length") {
            len = Some(
                v.trim()
                    .parse::<usize>()
                    .map_err(|_| bad("bad Content-Length"))?,
            );
        } else if !k.eq_ignore_ascii_case("content-type") {
            return Err(bad("unexpected header"));
        }
    }
    let len = len.ok_or_else(|| bad("missing Content-Length"))?;
    if len > MAX_LEN {
        return Err(bad("DAP message too large"));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    // a bad body is skipped, the stream itself is still in sync
    Ok(Some(serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

/// One DAP connection: reads requests until the client goes away, then closes the session and
/// joins every request thread.
pub fn serve(r: impl Read, w: impl Write + Send + 'static, cwd: PathBuf) {
    let out = Arc::new(Out {
        w: Mutex::new(Box::new(w)),
        seq: AtomicI64::new(0),
    });
    let frontend: Arc<dyn Frontend> = Arc::new(DapFrontend(out.clone()));
    // breakpoint requests run one after another, in arrival order, on their own thread: each
    // sends the complete set of a generated file, so a later set must never overtake an
    // earlier one on the way to the game
    let (bp_tx, bp_rx) = mpsc::channel::<BreakpointJob>();
    let bp_worker = {
        let out = out.clone();
        thread::spawn(move || {
            for (s, req, cmd, args) in bp_rx {
                set_breakpoints(&s, &out, &req, &cmd, &args);
            }
        })
    };
    let mut conn = Conn {
        session: Session::new(frontend.clone()),
        frontend,
        out,
        cwd,
        bp_tx,
    };
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    let mut r = BufReader::new(r);
    while let Ok(Some(req)) = read_message(&mut r) {
        if req["type"] != "request" {
            continue;
        }
        workers.retain(|h| !h.is_finished());
        if let Some(h) = handle(&mut conn, req) {
            workers.push(h);
        }
    }
    conn.session.close();
    drop(conn);
    // every session is closed, so waiting requests have failed and the threads end quickly;
    // the wait is bounded anyway, a thread still running after it is left to finish on its own
    let end = std::time::Instant::now() + WORKER_JOIN_WAIT;
    for h in std::iter::once(bp_worker).chain(workers) {
        while !h.is_finished() && std::time::Instant::now() < end {
            thread::sleep(std::time::Duration::from_millis(20));
        }
        if h.is_finished() {
            let _ = h.join();
        }
    }
}

/// How long a closed DAP connection waits for its request threads.
const WORKER_JOIN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

type BreakpointJob = (Session, Value, String, Value);

/// State of one DAP connection.
struct Conn {
    /// The current session; replaced by a fresh one when the client attaches again.
    session: Session,
    frontend: Arc<dyn Frontend>,
    out: Arc<Out>,
    cwd: PathBuf,
    bp_tx: mpsc::Sender<BreakpointJob>,
}

/// Serves DAP on stdin/stdout.
pub fn serve_stdio(cwd: PathBuf) {
    serve(io::stdin(), io::stdout(), cwd);
}

/// Serves DAP connections on `host:port`, one after another; `bound` gets the actual address.
pub fn serve_tcp(
    host: &str,
    port: u16,
    cwd: PathBuf,
    bound: impl FnOnce(SocketAddr),
) -> io::Result<()> {
    let l = TcpListener::bind((host, port))?;
    bound(l.local_addr()?);
    loop {
        let (s, _) = l.accept()?;
        let w = s.try_clone()?;
        serve(s, w, cwd.clone());
    }
}

/// Handles one request; the game-bound ones return their thread.
fn handle(conn: &mut Conn, req: Value) -> Option<JoinHandle<()>> {
    let cmd = req["command"].as_str().unwrap_or_default().to_owned();
    let args = req.get("arguments").cloned().unwrap_or(Value::Null);
    let (out, cwd) = (&conn.out.clone(), conn.cwd.clone());
    let cwd = cwd.as_path();
    let session = &conn.session.clone();
    match cmd.as_str() {
        "initialize" => {
            // deviation: upstream also rejects a missing `pathFormat`; only a different one is
            if args["pathFormat"].as_str().is_some_and(|f| f != "path") {
                out.err(&req, 2018, "debug adapter only supports native paths");
            } else {
                out.ok(
                    &req,
                    Some(json!({
                        "supportsConfigurationDoneRequest": true,
                        "exceptionBreakpointFilters": [
                            {"filter": "exceptions", "label": "All Exceptions", "default": false}
                        ],
                    })),
                );
            }
        }
        "launch" => out.err(
            &req,
            1000,
            "launch is not supported: start the game, then use `attach`",
        ),
        "attach" => match AttachConfig::from_dap(&args, cwd) {
            Err((id, m)) => out.err(&req, id, &m),
            Ok(c) => {
                // a session attaches once: attaching again (after `disconnect`, or over a live
                // game like upstream, which closes the old connection) takes a new one
                if conn.session.was_attached() {
                    conn.session.close();
                    conn.session = Session::new(conn.frontend.clone());
                }
                match conn.session.attach(c) {
                    Ok(()) => {
                        out.ok(&req, None);
                        conn.session.start();
                    }
                    Err(e) => out.err(&req, e.id, &e.message),
                }
            }
        },
        "setExceptionBreakpoints" => {
            let on = args["filters"].as_array().is_some_and(|f| !f.is_empty());
            let _ = session.set_stop_on_exception(on);
            out.ok(&req, None);
        }
        "configurationDone" => {
            let _ = session.configuration_done();
            out.ok(&req, None);
        }
        "threads" => {
            let threads: Vec<Value> = session
                .threads()
                .into_iter()
                .map(|t| json!({"id": t, "name": format!("thread 0x{t:x}")}))
                .collect();
            out.ok(&req, Some(json!({ "threads": threads })));
        }
        "disconnect" => {
            session.close();
            out.ok(&req, None);
        }
        "runCommand" | "reload" => {
            let command = if cmd == "reload" {
                Some("reload")
            } else {
                args["command"].as_str()
            };
            let r = match command {
                None | Some("") => Err("No command provided.".to_owned()),
                Some(_) if !session.is_connected() => {
                    Err("Error running command: No active Minecraft Debugger session.".into())
                }
                Some(_) if !session.capabilities().supports_commands => Err(format!(
                    "the game's protocol version {} does not take commands (needs 4)",
                    session.version()
                )),
                Some(c) => session.run_command(c),
            };
            respond(out, &req, r.map(|()| None), 1006);
        }
        // upstream's name is `debugger-request`; `debuggerRequest` is the DAP-style alias
        "debugger-request" | "debuggerRequest" => {
            let s = session.clone();
            let o = out.clone();
            return Some(thread::spawn(move || {
                let r = match args["request"].as_str() {
                    Some(name) => {
                        let a = args.get("args").filter(|a| !a.is_null()).cloned();
                        s.debugger_request(name, a)
                    }
                    None => Err("`request` is required".into()),
                };
                respond(&o, &req, r.map(Some), 1003);
            }));
        }
        "diagnosticsSchema" => {
            let d = session.diagnostics_schema();
            out.ok(&req, Some(json!({ "descriptors": d })));
        }
        "setDiagnosticsActive" => {
            let names: Option<Vec<String>> = args["collectorNames"].as_array().map(|a| {
                a.iter()
                    .filter_map(|n| n.as_str().map(str::to_owned))
                    .collect()
            });
            let r = match (names, args["active"].as_bool()) {
                (Some(n), Some(a)) => session.set_diagnostics_active(&n, a),
                _ => Err("expected `collectorNames` (array) and `active` (boolean)".into()),
            };
            respond(out, &req, r.map(|()| None), 1006);
        }
        "syncDiagnosticsTabs" => {
            let r = match args["collectorStates"].as_object() {
                Some(m) => {
                    let states: Vec<(String, bool)> = m
                        .iter()
                        .map(|(k, v)| (k.clone(), v.as_bool().unwrap_or(false)))
                        .collect();
                    session.sync_diagnostics_tabs(&states)
                }
                None => Err("expected `collectorStates` (object)".into()),
            };
            respond(out, &req, r.map(|()| None), 1006);
        }
        "startProfiler" | "stopProfiler" => {
            let r = if !session.capabilities().supports_profiler {
                Err(format!(
                    "the game's protocol version {} has no profiler (needs 5)",
                    session.version()
                ))
            } else if cmd == "startProfiler" {
                session.start_profiler()
            } else {
                match args["capturesPath"].as_str().filter(|p| !p.is_empty()) {
                    // the folder is made now, so a bad one fails the request; captures are
                    // written only there and come back as `profilerCapture` events
                    Some(p) => crate::profiler::prepare_captures_dir(&cwd.join(p))
                        .map_err(|e| format!("Cannot use the captures folder {p}: {e}"))
                        .and_then(|dir| session.stop_profiler(&dir.to_string_lossy())),
                    None => Err("`capturesPath` is required".into()),
                }
            };
            respond(out, &req, r.map(|()| None), 1006);
        }
        "setBreakpoints" | "breakpointsClearedFromFileDelete" => {
            let _ = conn.bp_tx.send((session.clone(), req, cmd, args));
        }
        "stackTrace" | "scopes" | "variables" | "evaluate" | "continue" | "pause" | "next"
        | "stepIn" | "stepOut" => {
            let (s, o) = (session.clone(), out.clone());
            return Some(thread::spawn(move || {
                let r = match cmd.as_str() {
                    "stackTrace" => s.stack_trace(args),
                    "scopes" => s.scopes(args),
                    "variables" => s.variables(args),
                    c => s.passthrough(c, args),
                };
                // a passthrough with no body answers without one, like upstream
                respond(&o, &req, r.map(|b| (!b.is_null()).then_some(b)), 1003);
            }));
        }
        _ => out.err(&req, 1014, "unrecognized request"),
    }
    None
}

fn respond(out: &Out, req: &Value, r: Result<Option<Value>, String>, id: i64) {
    match r {
        Ok(b) => out.ok(req, b),
        Err(e) => out.err(req, id, &e),
    }
}

fn set_breakpoints(s: &Session, out: &Out, req: &Value, cmd: &str, args: &Value) {
    let Some(path) = args["source"]["path"].as_str().filter(|p| !p.is_empty()) else {
        // upstream answers an empty list (and nothing at all for the file-delete request)
        let body = (cmd == "setBreakpoints").then(|| json!({"breakpoints": []}));
        return out.ok(req, body);
    };
    let bps: Vec<SourceBreakpoint> = if cmd == "setBreakpoints" {
        args["breakpoints"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|b| SourceBreakpoint {
                line: b["line"].as_u64().unwrap_or(0) as u32,
                column: b["column"].as_u64().map(|c| c as u32),
            })
            .collect()
    } else {
        Vec::new()
    };
    match s.set_breakpoints(Path::new(path), &bps) {
        Ok(st) if cmd == "setBreakpoints" => {
            let list: Vec<Value> = st.iter().map(|b| b.to_json()).collect();
            out.ok(req, Some(json!({ "breakpoints": list })));
        }
        Ok(_) => out.ok(req, None),
        Err(e) => {
            out.output(category(LogLevel::Error), format!("{e}\n"));
            let verb = if cmd == "setBreakpoints" {
                "set"
            } else {
                "clear"
            };
            out.err(
                req,
                1002,
                &format!("Failed to {verb} breakpoints for {path}."),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dap_framing() {
        let raw = b"Content-Length: 2\r\n\r\n{}content-length:3\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n[1]";
        let mut r = BufReader::new(&raw[..]);
        assert_eq!(read_message(&mut r).unwrap(), Some(json!({})));
        assert_eq!(read_message(&mut r).unwrap(), Some(json!([1])));
        assert_eq!(read_message(&mut r).unwrap(), None);
        for bad in [
            &b"Content-Length: x\r\n\r\n"[..],
            b"Nope: 1\r\n\r\n{}",
            b"Content-Length: 99999999999\r\n\r\n",
            b"Content-Length: 5\r\n\r\n{}",
            b"POST / HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}",
            b"Content-Length: 2\r\nHost: x\r\n\r\n{}",
            b"Content-Length: 2\r\nOrigin: http://e\r\n\r\n{}",
        ] {
            assert!(read_message(&mut BufReader::new(bad)).is_err());
        }
        // bad JSON is skipped as null, framing stays intact
        let mut r = BufReader::new(&b"Content-Length: 1\r\n\r\n{Content-Length: 2\r\n\r\n{}"[..]);
        assert_eq!(read_message(&mut r).unwrap(), Some(Value::Null));
        assert_eq!(read_message(&mut r).unwrap(), Some(json!({})));
    }

    #[test]
    fn target_question_lists_every_plugin() {
        let q = target_question(&[
            Plugin {
                name: "A".into(),
                module_uuid: "u1".into(),
            },
            Plugin {
                name: "B".into(),
                module_uuid: "u2".into(),
            },
        ]);
        assert!(q.contains("A (u1), B (u2)") && q.contains("targetModuleUuid"));
    }
}
