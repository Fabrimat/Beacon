//! Terminal front end (`beacon debug attach`): one command per line, events printed as they
//! arrive. Works with a pipe on stdin too (scripts), where `wait` syncs with the game.

use crate::breakpoints::SourceBreakpoint;
use crate::config::{AttachConfig, normalize};
use crate::profiler;
use crate::protocol::{self, LogLevel, Plugin};
use crate::session::{Event, Frontend, Session};
use crate::stats::{StatData, StatsStore};
use beacon_engine::debug::Mode;
use beacon_engine::diag::exit;
use serde_json::{Value, json};
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a stop waits for its top frame before printing without it.
const STOP_FRAME_WAIT: Duration = Duration::from_secs(5);

const HELP: &str = "\
commands:
  b <file>:<line>    set a breakpoint (file relative to the current folder or absolute)
  d <file>:<line>    delete a breakpoint
  bl                 list breakpoints
  c                  start (first time) / continue
  n, s, o            step over, into, out
  p                  pause
  threads            list threads
  bt [thread]        stack trace (default: the stopped thread)
  f <n>              select frame n of the last stack trace
  scopes             scopes of the selected frame
  v <ref>            variables of a scope or object reference
  e <expr>           evaluate in the selected frame
  cmd <command>      run a game command (also `/<command>`)
  reload             run `reload`
  exc on|off         stop on exceptions
  request <name> [json]  debugger request (protocol 7+); the name may have spaces, args are JSON
                     starting at the first `{` or `[` (or quote the name: request \"A B\" {})
  profile start      start the script profiler (protocol 5+)
  profile stop [dir] stop it and save the capture (default <project>/.beacon/profiles)
  profiles [dir]     list saved captures
  stats [filter]     latest value of every statistic (name contains filter)
  stats on|off <collector...>  turn diagnostics collectors on or off (protocol 11+)
  wait [seconds]     wait for the next stop (default 30 s)
  q                  quit";

/// Shared output: the printer thread and the command loop write to the same stream.
pub type Out = Arc<Mutex<Box<dyn Write + Send>>>;

/// Escapes the control characters of text that may come from the game (prints, variables,
/// frame and plugin names, ...): C0 except `\n` and `\t`, DEL and C1 become `\xNN`, so game
/// text cannot move the cursor, clear the screen or set the window title. Always applied, not
/// only on a TTY: logs are read in terminals too.
pub fn escape_controls(text: &str) -> std::borrow::Cow<'_, str> {
    let bad = |c: char| {
        (c < ' ' && c != '\n' && c != '\t') || c == '\u{7f}' || ('\u{80}'..='\u{9f}').contains(&c)
    };
    if !text.chars().any(bad) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if bad(c) {
            out.push_str(&format!("\\x{:02x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out.into()
}

/// Every line the REPL prints goes through here (and through [`escape_controls`]).
fn say(out: &Out, text: &str) {
    let mut w = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(w, "{}", escape_controls(text));
    let _ = w.flush();
}

#[derive(Default)]
struct St {
    initialized: bool,
    terminated: bool,
    /// Stops seen so far; `wait` waits for this to pass `mark`.
    stops: u64,
    mark: u64,
    stopped_thread: Option<i64>,
    frames: Vec<Value>,
    frame: usize,
    configured: bool,
    /// Breakpoints per absolute source, in insertion order.
    breakpoints: Vec<(PathBuf, Vec<u32>)>,
    /// Profiler captures written so far; `profile stop` waits for this to grow.
    captures: u64,
    /// A `profile stop` is waiting for its capture.
    capturing: bool,
    /// Capture failures reported by the session while `capturing` (a capture that could not be
    /// written); other warnings do not count.
    capture_errors: u64,
}

type Shared = Arc<(Mutex<St>, Condvar)>;

fn st(s: &Shared) -> MutexGuard<'_, St> {
    s.0.lock().unwrap_or_else(|e| e.into_inner())
}

/// The one line source of a REPL. Commands and handshake prompts both read through it, one
/// line per lock, so a prompt never waits on a lock the command loop holds.
pub type Input = Arc<Mutex<Box<dyn BufRead + Send>>>;

/// The next line, without its line ending; `None` at end of input or on a read error.
fn read_line(input: &Input) -> Option<String> {
    let mut l = String::new();
    let n = input
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .read_line(&mut l)
        .ok()?;
    (n > 0).then(|| l.trim_end_matches(['\r', '\n']).to_owned())
}

struct ReplFrontend {
    tx: Mutex<Sender<Option<Event>>>,
    /// Prompts read the input; when it is a pipe they cannot (the pipe is the script).
    tty: bool,
    input: Input,
}

impl ReplFrontend {
    fn ask(&self, question: &str) -> Option<String> {
        eprint!("{question}");
        let _ = io::stderr().flush();
        let a = read_line(&self.input)?;
        let a = a.trim();
        (!a.is_empty()).then(|| a.to_owned())
    }
}

impl Frontend for ReplFrontend {
    fn event(&self, e: Event) {
        let _ = self
            .tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(Some(e));
    }

    fn passcode(&self) -> Result<Option<String>, String> {
        if !self.tty {
            return Err("the game requires a passcode: pass --passcode".into());
        }
        Ok(self.ask("Passcode: "))
    }

    fn select_target(&self, plugins: &[Plugin]) -> Result<Option<String>, String> {
        if !self.tty {
            return Err(format!(
                "{}; pass --target-module-uuid (or --target)",
                crate::dap::target_question(plugins)
                    .split(". Set")
                    .next()
                    .unwrap_or_default()
            ));
        }
        eprintln!("Choose the add-on to debug:");
        for (i, p) in plugins.iter().enumerate() {
            let line = format!("  {}: {} ({})", i + 1, p.name, p.module_uuid);
            eprintln!("{}", escape_controls(&line));
        }
        let pick = self.ask("Number: ").and_then(|n| n.parse::<usize>().ok());
        Ok(pick
            .and_then(|n| plugins.get(n.checked_sub(1)?))
            .map(|p| p.module_uuid.clone()))
    }
}

fn level_prefix(l: LogLevel) -> &'static str {
    match l {
        LogLevel::Error => "error: ",
        LogLevel::Warn => "warning: ",
        _ => "",
    }
}

fn frame_line(i: usize, f: &Value, selected: bool) -> String {
    let mark = if selected { "*" } else { " " };
    let name = f["name"].as_str().unwrap_or("?");
    match f["source"]["path"].as_str() {
        Some(p) => format!("{mark}#{i} {name} at {p}:{}:{}", f["line"], f["column"]),
        None => format!("{mark}#{i} {name} (no source)"),
    }
}

/// Prints events; on a stop, fetches and prints the mapped top frame.
fn printer(rx: mpsc::Receiver<Option<Event>>, session: Session, shared: Shared, out: Out) {
    // a notification that repeats the console line just printed (upstream logs some warnings
    // and also shows them as a pop-up) is printed once
    let mut last_output: Option<String> = None;
    while let Ok(Some(e)) = rx.recv() {
        let previous = last_output.take();
        match e {
            Event::Initialized => st(&shared).initialized = true,
            Event::Stopped { reason, thread } => {
                // bounded: a silent game must not freeze the event display
                let frames = session
                    .stack_trace_within(json!({"threadId": thread}), Some(STOP_FRAME_WAIT))
                    .ok()
                    .and_then(|b| b["stackFrames"].as_array().cloned())
                    .unwrap_or_default();
                let top = frames
                    .first()
                    .map(|f| format!(": {}", frame_line(0, f, false).trim_start()))
                    .unwrap_or_default();
                say(&out, &format!("stopped ({reason}) thread {thread}{top}"));
                let mut s = st(&shared);
                s.frames = frames;
                s.frame = 0;
                s.stopped_thread = Some(thread);
                s.stops += 1;
            }
            Event::Thread { reason, thread } => {
                say(&out, &format!("thread {thread} {reason}"));
            }
            Event::Output { text, level } => {
                let mut w = out.lock().unwrap_or_else(|e| e.into_inner());
                let _ = write!(w, "{}{}", level_prefix(level), escape_controls(&text));
                let _ = w.flush();
                last_output = Some(text);
            }
            Event::Notification { message, level } => {
                if previous.as_deref() != Some(format!("{message}\n").as_str()) {
                    say(&out, &format!("{}{message}", level_prefix(level)));
                }
            }
            Event::Terminated { .. } => st(&shared).terminated = true,
            Event::ProfilerCapture(files) => {
                let path = |p: &Option<PathBuf>| p.as_ref().map(|p| p.display().to_string());
                match (path(&files.js_path), path(&files.ts_path)) {
                    (js, Some(ts)) => say(
                        &out,
                        &format!(
                            "capture saved: {ts} (original sources), {}",
                            js.unwrap_or_default()
                        ),
                    ),
                    (Some(js), None) => say(&out, &format!("capture saved: {js}")),
                    (None, None) => {}
                }
                st(&shared).captures += 1;
            }
            Event::CaptureFailed => {
                let mut s = st(&shared);
                if s.capturing {
                    s.capture_errors += 1;
                }
            }
            Event::Stats(_) | Event::Schema(_) => {}
        }
        shared.1.notify_all();
    }
}

/// Waits until `done` holds or `timeout` passes; returns whether it holds.
fn wait_until(shared: &Shared, timeout: Option<Duration>, done: impl Fn(&St) -> bool) -> bool {
    let end = timeout.map(|t| Instant::now() + t);
    let mut g = st(shared);
    while !done(&g) {
        g = match end {
            None => shared.1.wait(g).unwrap_or_else(|e| e.into_inner()),
            Some(end) => {
                let now = Instant::now();
                if now >= end {
                    return false;
                }
                shared
                    .1
                    .wait_timeout(g, end - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            }
        };
    }
    true
}

/// Runs the REPL until `q` or end of input. `tty`: the input is interactive, so the handshake
/// may prompt on it. Returns the process exit code: 0, or 1 when the game could not be attached.
pub fn run(config: AttachConfig, input: Input, out: Out, tty: bool, cwd: &Path) -> i32 {
    let (tx, rx) = mpsc::channel();
    let quit = tx.clone();
    let fe = Arc::new(ReplFrontend {
        tx: Mutex::new(tx),
        tty,
        input: input.clone(),
    });
    let session = Session::new(fe);
    let store = Arc::new(StatsStore::default());
    session.stats().add_listener(store.clone());
    let shared: Shared = Arc::default();
    let printer = {
        let (s, sh, o) = (session.clone(), shared.clone(), out.clone());
        std::thread::spawn(move || printer(rx, s, sh, o))
    };
    let finish = |code: i32| {
        session.close();
        let _ = quit.send(None);
        let _ = printer.join();
        code
    };
    let listen = config.mode == Mode::Listen;
    let project_dir = config.working_dir.clone();
    if let Err(e) = session.attach(config) {
        say(&out, &format!("error: {}", e.message));
        return finish(exit::DIAGNOSTICS);
    }
    if listen && let Some(a) = session.listen_addr() {
        say(&out, &format!("listening on {a}"));
    }
    session.start();
    wait_until(&shared, None, |s| s.initialized || s.terminated);
    if st(&shared).terminated {
        return finish(exit::DIAGNOSTICS);
    }
    say(
        &out,
        &format!(
            "attached (protocol {}, target {}); set breakpoints, then `c` to start. `help` lists commands",
            session.version(),
            session.target().as_deref().unwrap_or("none")
        ),
    );
    let mut repl = Repl {
        session: &session,
        shared: &shared,
        out: &out,
        cwd,
        project: project_dir,
        store: &store,
    };
    while let Some(line) = read_line(&input) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if matches!(line, "q" | "quit" | "exit") {
            break;
        }
        if let Err(e) = repl.command(line) {
            say(&out, &format!("error: {e}"));
        }
    }
    finish(exit::OK)
}

/// `run` on the process's stdin/stdout.
pub fn run_stdio(config: AttachConfig, cwd: &Path) -> i32 {
    let tty = io::stdin().is_terminal();
    let out: Out = Arc::new(Mutex::new(Box::new(io::stdout())));
    let input: Input = Arc::new(Mutex::new(Box::new(io::BufReader::new(io::stdin()))));
    run(config, input, out, tty, cwd)
}

struct Repl<'a> {
    session: &'a Session,
    shared: &'a Shared,
    out: &'a Out,
    cwd: &'a Path,
    /// The project folder (captures go to `<project>/.beacon/profiles` by default).
    project: PathBuf,
    store: &'a StatsStore,
}

/// How long `profile stop` waits for the game's capture.
const CAPTURE_WAIT: Duration = Duration::from_secs(15);

/// Splits `request` arguments into the name and the optional JSON. A quoted name ends at its
/// closing quote; otherwise the name runs to the first `{` or `[`.
fn split_request(arg: &str) -> Result<(String, Option<Value>), String> {
    let arg = arg.trim();
    let (name, rest) = if arg.starts_with('"') {
        let mut it = serde_json::Deserializer::from_str(arg).into_iter::<String>();
        let name = it
            .next()
            .ok_or("expected a request name")?
            .map_err(|e| format!("bad quoted name: {e}"))?;
        (name, arg[it.byte_offset()..].trim())
    } else {
        match arg.find(['{', '[']) {
            Some(i) => (arg[..i].trim().to_owned(), arg[i..].trim()),
            None => (arg.to_owned(), ""),
        }
    };
    if name.is_empty() {
        return Err("expected a request name".into());
    }
    let args = match rest {
        "" => None,
        j => Some(serde_json::from_str::<Value>(j).map_err(|e| format!("bad JSON: {e}"))?),
    };
    Ok((name, args))
}

/// The compact form of a stat for the `stats` summary: its last value, or the row count of an
/// aggregated table.
fn stat_line(s: &StatData) -> Option<String> {
    if !s.children_string_values.is_empty() {
        return Some(format!(
            "{}: {} rows",
            s.full_id,
            s.children_string_values.len()
        ));
    }
    let last = s.values.last()?;
    Some(format!("{} = {}", s.full_id, last.to_js_string()))
}

impl Repl<'_> {
    fn say(&self, s: &str) {
        say(self.out, s);
    }

    /// The folder for captures: the argument (relative to the current folder), else
    /// `<project>/.beacon/profiles`.
    fn captures_dir(&self, arg: &str) -> PathBuf {
        if arg.is_empty() {
            profiler::default_captures_dir(&self.project)
        } else {
            normalize(&self.cwd.join(arg))
        }
    }

    fn thread(&self) -> i64 {
        st(self.shared)
            .stopped_thread
            .or_else(|| self.session.threads().first().copied())
            .unwrap_or(0)
    }

    fn frame_id(&self) -> Option<Value> {
        let s = st(self.shared);
        s.frames.get(s.frame).map(|f| f["id"].clone())
    }

    /// Resumes with a request; `wait` then waits for the stop after this one.
    fn resume(&self, command: &str) -> Result<(), String> {
        let thread = self.thread();
        {
            let mut s = st(self.shared);
            s.mark = s.stops;
            s.frames.clear();
        }
        self.session
            .passthrough(command, json!({"threadId": thread}))
            .map(|_| ())
    }

    fn location(&self, arg: &str) -> Result<(PathBuf, u32), String> {
        let (file, line) = arg.rsplit_once(':').ok_or("expected <file>:<line>")?;
        let line = line.trim().parse().map_err(|_| "bad line number")?;
        Ok((normalize(&self.cwd.join(file.trim())), line))
    }

    fn send_breakpoints(&self, file: &Path) -> Result<(), String> {
        let lines = st(self.shared)
            .breakpoints
            .iter()
            .find(|(p, _)| p == file)
            .map(|(_, l)| l.clone())
            .unwrap_or_default();
        let bps: Vec<SourceBreakpoint> = lines
            .iter()
            .map(|&line| SourceBreakpoint { line, column: None })
            .collect();
        let statuses = self.session.set_breakpoints(file, &bps)?;
        for (line, s) in lines.iter().zip(statuses) {
            let how = match (s.verified, s.message) {
                (true, _) => "verified".to_owned(),
                (false, Some(m)) => format!("unverified ({m})"),
                (false, None) => "unverified".to_owned(),
            };
            self.say(&format!("breakpoint {}:{line} {how}", file.display()));
        }
        Ok(())
    }

    fn command(&mut self, line: &str) -> Result<(), String> {
        if let Some(c) = line.strip_prefix('/') {
            return self.session.run_command(c);
        }
        let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
        let arg = arg.trim();
        let s = self.session;
        match cmd {
            "help" | "h" | "?" => self.say(HELP),
            "b" => {
                let (file, line) = self.location(arg)?;
                {
                    let mut g = st(self.shared);
                    let entry = match g.breakpoints.iter().position(|(p, _)| *p == file) {
                        Some(i) => &mut g.breakpoints[i].1,
                        None => {
                            g.breakpoints.push((file.clone(), Vec::new()));
                            &mut g.breakpoints.last_mut().expect("just pushed").1
                        }
                    };
                    if !entry.contains(&line) {
                        entry.push(line);
                        entry.sort_unstable();
                    }
                }
                self.send_breakpoints(&file)?;
            }
            "d" => {
                let (file, line) = self.location(arg)?;
                let found = {
                    let mut g = st(self.shared);
                    g.breakpoints
                        .iter_mut()
                        .find(|(p, _)| *p == file)
                        .is_some_and(|(_, l)| {
                            let n = l.len();
                            l.retain(|x| *x != line);
                            l.len() != n
                        })
                };
                if !found {
                    return Err(format!("no breakpoint at {}:{line}", file.display()));
                }
                self.send_breakpoints(&file)?;
                st(self.shared).breakpoints.retain(|(_, l)| !l.is_empty());
                self.say(&format!("deleted {}:{line}", file.display()));
            }
            "bl" => {
                let list = st(self.shared).breakpoints.clone();
                for (p, lines) in list {
                    for l in lines {
                        self.say(&format!("{}:{l}", p.display()));
                    }
                }
            }
            "c" | "continue" => {
                let first = !std::mem::replace(&mut st(self.shared).configured, true);
                if first {
                    st(self.shared).mark = 0;
                    s.configuration_done()?;
                } else {
                    self.resume("continue")?;
                }
            }
            "n" | "next" => self.resume("next")?,
            "s" | "step" => self.resume("stepIn")?,
            "o" | "out" => self.resume("stepOut")?,
            "p" | "pause" => {
                s.passthrough("pause", json!({"threadId": self.thread()}))?;
            }
            "threads" => {
                for t in s.threads() {
                    self.say(&format!("thread 0x{t:x} ({t})"));
                }
            }
            "bt" => {
                let thread = match arg {
                    "" => self.thread(),
                    t => t.parse().map_err(|_| "bad thread id")?,
                };
                let b = s.stack_trace(json!({"threadId": thread}))?;
                let frames = b["stackFrames"].as_array().cloned().unwrap_or_default();
                let mut g = st(self.shared);
                g.frames = frames;
                g.frame = 0;
                for (i, f) in g.frames.iter().enumerate() {
                    self.say(&frame_line(i, f, i == 0));
                }
            }
            "f" => {
                let n: usize = arg.parse().map_err(|_| "expected a frame number")?;
                let mut g = st(self.shared);
                let f = g.frames.get(n).cloned().ok_or("no such frame (run `bt`)")?;
                g.frame = n;
                drop(g);
                self.say(&frame_line(n, &f, true));
            }
            "scopes" => {
                let frame = self.frame_id().ok_or("no frame selected (run `bt`)")?;
                let b = s.scopes(json!({"frameId": frame}))?;
                for sc in b["scopes"].as_array().into_iter().flatten() {
                    let exp = if sc["expensive"] == true {
                        " (expensive)"
                    } else {
                        ""
                    };
                    self.say(&format!(
                        "{} ref={}{exp}",
                        sc["name"].as_str().unwrap_or("?"),
                        sc["variablesReference"]
                    ));
                }
            }
            "v" => {
                let r: i64 = arg.parse().map_err(|_| "expected a variables reference")?;
                let b = s.variables(json!({"variablesReference": r}))?;
                for v in b["variables"].as_array().into_iter().flatten() {
                    let ty = v["type"]
                        .as_str()
                        .map(|t| format!(": {t}"))
                        .unwrap_or_default();
                    let r = v["variablesReference"].as_i64().unwrap_or(0);
                    let r = if r != 0 {
                        format!(" [ref {r}]")
                    } else {
                        String::new()
                    };
                    self.say(&format!(
                        "{}{ty} = {}{r}",
                        v["name"].as_str().unwrap_or("?"),
                        v["value"]
                            .as_str()
                            .map_or_else(|| v["value"].to_string(), str::to_owned)
                    ));
                }
            }
            "e" => {
                if arg.is_empty() {
                    return Err("expected an expression".into());
                }
                let mut a = json!({"expression": arg, "context": "repl"});
                if let Some(f) = self.frame_id() {
                    a["frameId"] = f;
                }
                let b = s.passthrough("evaluate", a)?;
                let r = b["result"]
                    .as_str()
                    .map_or_else(|| b["result"].to_string(), str::to_owned);
                let vr = b["variablesReference"].as_i64().unwrap_or(0);
                let vr = if vr != 0 {
                    format!(" [ref {vr}]")
                } else {
                    String::new()
                };
                self.say(&format!("= {r}{vr}"));
            }
            "cmd" => {
                if arg.is_empty() {
                    return Err("expected a command".into());
                }
                s.run_command(arg.trim_start_matches('/'))?;
            }
            "reload" => s.run_command("reload")?,
            "request" => {
                let (name, args) = split_request(arg)?;
                let r = s.debugger_request(&name, args)?;
                self.say(&r.to_string());
            }
            "profile" => {
                let (sub, dir) = arg.split_once(' ').unwrap_or((arg, ""));
                if !s.capabilities().supports_profiler {
                    return Err(format!(
                        "the game's protocol version {} has no profiler (needs {})",
                        s.version(),
                        protocol::V_PROFILER
                    ));
                }
                match sub {
                    "start" => {
                        s.start_profiler()?;
                        self.say("profiler started; `profile stop` saves the capture");
                    }
                    "stop" => {
                        let dir = self.captures_dir(dir.trim());
                        let dir = profiler::prepare_captures_dir(&dir)
                            .map_err(|e| format!("cannot use {}: {e}", dir.display()))?;
                        let (before, errors) = {
                            let mut g = st(self.shared);
                            g.capturing = true;
                            (g.captures, g.capture_errors)
                        };
                        let sent = s.stop_profiler(&dir.to_string_lossy());
                        let got = sent.is_ok()
                            && wait_until(self.shared, Some(CAPTURE_WAIT), |g| {
                                g.captures > before || g.capture_errors > errors || g.terminated
                            });
                        let saved = {
                            let mut g = st(self.shared);
                            g.capturing = false;
                            g.captures > before
                        };
                        sent?;
                        if !saved {
                            return Err(if got {
                                "the capture was not saved".into()
                            } else {
                                format!("no capture arrived within {} s", CAPTURE_WAIT.as_secs())
                            });
                        }
                    }
                    _ => return Err("expected `profile start` or `profile stop [dir]`".into()),
                }
            }
            "profiles" => {
                let dir = self.captures_dir(arg);
                let names = match profiler::list_captures(&dir) {
                    Ok(n) => n,
                    // the default folder only exists after the first capture
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                    Err(e) => return Err(format!("cannot read {}: {e}", dir.display())),
                };
                if names.is_empty() {
                    self.say(&format!("no captures in {}", dir.display()));
                }
                for n in names {
                    self.say(&n);
                }
            }
            "stats" => match arg.split_once(' ').unwrap_or((arg, "")) {
                (mode @ ("on" | "off"), names) => {
                    let names: Vec<String> = names.split_whitespace().map(str::to_owned).collect();
                    if names.is_empty() {
                        return Err(format!("expected `stats {mode} <collector...>`"));
                    }
                    if s.version() < protocol::V_DIAGNOSTICS_SET_ACTIVE {
                        return Err(format!(
                            "the game's protocol version {} cannot activate collectors (needs {})",
                            s.version(),
                            protocol::V_DIAGNOSTICS_SET_ACTIVE
                        ));
                    }
                    s.set_diagnostics_active(&names, mode == "on")?;
                }
                _ => {
                    let filter = arg.to_lowercase();
                    let lines: Vec<String> = self
                        .store
                        .snapshot()
                        .iter()
                        .filter(|d| d.full_id.to_lowercase().contains(&filter))
                        .filter_map(stat_line)
                        .collect();
                    if lines.is_empty() && filter.is_empty() {
                        self.say("no statistics yet (the game sends them once collectors are on)");
                    } else if lines.is_empty() {
                        self.say("no statistics match");
                    }
                    for l in lines {
                        self.say(&l);
                    }
                }
            },
            "exc" => match arg {
                "on" => s.set_stop_on_exception(true)?,
                "off" => s.set_stop_on_exception(false)?,
                _ => return Err("expected `exc on` or `exc off`".into()),
            },
            "wait" => {
                let secs: f64 = if arg.is_empty() {
                    30.0
                } else {
                    arg.parse().map_err(|_| "expected seconds")?
                };
                let d = Duration::try_from_secs_f64(secs).map_err(|_| "expected seconds")?;
                let ok = wait_until(self.shared, Some(d), |g| g.stops > g.mark || g.terminated);
                if !ok {
                    return Err(format!("no stop within {secs} s"));
                }
                let mut g = st(self.shared);
                g.mark = g.stops;
            }
            _ => return Err(format!("unknown command `{cmd}` (try `help`)")),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{MockConfig, MockGame};

    fn input(text: &str) -> Input {
        Arc::new(Mutex::new(Box::new(io::Cursor::new(
            text.as_bytes().to_vec(),
        ))))
    }

    fn frontend(text: &str) -> ReplFrontend {
        ReplFrontend {
            tx: Mutex::new(mpsc::channel().0),
            tty: true,
            input: input(text),
        }
    }

    #[test]
    fn game_text_cannot_drive_the_terminal() {
        assert_eq!(escape_controls("plain\ttext\n"), "plain\ttext\n");
        assert_eq!(escape_controls("\u{1b}[2Jgone"), "\\x1b[2Jgone");
        // OSC 0 (window title) ended by BEL, and one ended by ST
        assert_eq!(
            escape_controls("\u{1b}]0;pwned\u{7}x"),
            "\\x1b]0;pwned\\x07x"
        );
        assert_eq!(
            escape_controls("\u{1b}]8;;http://e\u{1b}\\"),
            "\\x1b]8;;http://e\\x1b\\"
        );
        assert_eq!(
            escape_controls("a\rb\u{7f}\u{9b}c\u{a0}"),
            "a\\x0db\\x7f\\x9bc\u{a0}"
        );
        // the printer path: an Output event and a notification
        let buf = Arc::new(Mutex::new(Vec::new()));
        struct W(Arc<Mutex<Vec<u8>>>);
        impl Write for W {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let out: Out = Arc::new(Mutex::new(Box::new(W(buf.clone()))));
        say(&out, "name \u{1b}[2J");
        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert_eq!(text, "name \\x1b[2J\n");
    }

    #[test]
    fn request_names_may_have_spaces() {
        let ok = |a: &str| split_request(a).unwrap();
        assert_eq!(ok("Ping"), ("Ping".into(), None));
        assert_eq!(
            ok("Start CPU Profiler"),
            ("Start CPU Profiler".into(), None)
        );
        assert_eq!(
            ok(r#"Filter By System Entity System Profiler {"target": "client", "systemIds": []}"#),
            (
                "Filter By System Entity System Profiler".into(),
                Some(json!({"target": "client", "systemIds": []}))
            )
        );
        assert_eq!(ok("X [1, 2]").1, Some(json!([1, 2])));
        assert_eq!(
            ok(r#""A [B]" {"a": 1}"#),
            ("A [B]".into(), Some(json!({"a": 1})))
        );
        assert_eq!(ok(r#""A B""#).0, "A B");
        assert!(split_request("").is_err());
        assert!(split_request(r#"  {"a":1}"#).is_err());
        assert!(split_request("X {nope").is_err());
        assert!(split_request(r#""open"#).is_err());
    }

    #[test]
    fn stat_lines_are_compact() {
        use crate::stats::{StatMessage, flatten};
        let m = StatMessage::from_value(&json!({"tick": 1, "stats": [
            {"name": "a", "children": [{"name": "b", "values": [1, 2.5]}, {"name": "c"}]},
            {"name": "t", "should_aggregate": true, "children": [{"name": "k", "values": ["v"]}]},
        ]}))
        .unwrap();
        let lines: Vec<_> = flatten(&m).iter().filter_map(stat_line).collect();
        assert_eq!(lines, ["a_b = 2.5", "t_consolidated_data: 1 rows"]);
    }

    #[test]
    fn prompts_read_the_repl_input() {
        assert_eq!(frontend("secret\r\n").passcode(), Ok(Some("secret".into())));
        assert_eq!(frontend("").passcode(), Ok(None));
        let plugins = [
            Plugin {
                name: "A".into(),
                module_uuid: "u1".into(),
            },
            Plugin {
                name: "B".into(),
                module_uuid: "u2".into(),
            },
        ];
        assert_eq!(
            frontend("2\n").select_target(&plugins),
            Ok(Some("u2".into()))
        );
        assert_eq!(frontend("9\n").select_target(&plugins), Ok(None));
        let pipe = ReplFrontend {
            tty: false,
            ..frontend("2\n")
        };
        assert!(pipe.passcode().is_err());
    }

    /// Regression: the handshake prompts while the REPL owns the input; both must share it.
    #[test]
    fn interactive_prompts_do_not_deadlock() {
        let game = MockGame::listen(
            MockConfig {
                version: 7,
                plugins: vec![
                    ("A".into(), "11111111-2222-3333-4444-555555555555".into()),
                    ("B".into(), "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into()),
                ],
                require_passcode: true,
                passcode: Some("pw".into()),
                ..MockConfig::default()
            },
            "127.0.0.1:0",
        )
        .unwrap();
        let mut c = AttachConfig::new(std::env::temp_dir());
        c.host = "127.0.0.1".into();
        c.port = game.port();
        let buf = Arc::new(Mutex::new(Vec::new()));
        struct W(Arc<Mutex<Vec<u8>>>);
        impl Write for W {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let out: Out = Arc::new(Mutex::new(Box::new(W(buf.clone()))));
        let (done_tx, done_rx) = mpsc::channel();
        let cwd = std::env::temp_dir();
        std::thread::spawn(move || {
            let code = run(c, input("pw\n2\nthreads\nq\n"), out, true, &cwd);
            let _ = done_tx.send(code);
        });
        let code = done_rx
            .recv_timeout(Duration::from_secs(15))
            .expect("the REPL hung on a prompt");
        assert_eq!(code, 0);
        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(
            text.contains("attached (protocol 7, target aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee)"),
            "{text}"
        );
        // the mock records on its own thread: wait for the protocol reply
        let reply = game
            .wait_for(Duration::from_secs(5), |m| m["type"] == "protocol")
            .expect("no protocol reply");
        assert_eq!(reply["passcode"], "pw");
    }
}
