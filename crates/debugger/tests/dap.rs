//! DAP server end to end over TCP against the mock game.
#![cfg(feature = "mock")]

use beacon_debugger::dap;
use beacon_debugger::mock::{MockConfig, MockGame};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const T: Duration = Duration::from_secs(10);

struct Client {
    w: TcpStream,
    rx: Receiver<Value>,
    seq: i64,
    /// Events seen so far (responses are matched as they come).
    events: Vec<Value>,
    server: Option<JoinHandle<()>>,
}

impl Client {
    /// A DAP server for one connection, `cwd` as its working folder.
    fn start(cwd: &Path) -> Self {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let cwd = cwd.to_path_buf();
        let server = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let w = s.try_clone().unwrap();
            dap::serve(s, w, cwd);
        });
        let s = TcpStream::connect(addr).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            loop {
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let line = line.trim();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(v) = line.strip_prefix("Content-Length: ") {
                        len = v.parse().unwrap();
                    }
                }
                let mut b = vec![0; len];
                r.read_exact(&mut b).unwrap();
                if tx.send(serde_json::from_slice(&b).unwrap()).is_err() {
                    return;
                }
            }
        });
        Self {
            w: s,
            rx,
            seq: 0,
            events: Vec::new(),
            server: Some(server),
        }
    }

    fn next(&mut self, end: Instant) -> Option<Value> {
        let left = end.saturating_duration_since(Instant::now());
        match self.rx.recv_timeout(left) {
            Ok(m) => {
                if m["type"] == "event" {
                    self.events.push(m.clone());
                }
                Some(m)
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => None,
        }
    }

    fn req(&mut self, command: &str, args: Value) -> Value {
        self.seq += 1;
        let body =
            json!({"seq": self.seq, "type": "request", "command": command, "arguments": args})
                .to_string();
        write!(self.w, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let end = Instant::now() + T;
        loop {
            let m = self
                .next(end)
                .unwrap_or_else(|| panic!("no response to {command}"));
            if m["type"] == "response" && m["request_seq"] == self.seq {
                assert_eq!(m["command"], command);
                return m;
            }
        }
    }

    /// Sends many requests in one write (pipelined); returns the responses in arrival order.
    fn pipelined(&mut self, reqs: &[(&str, Value)]) -> Vec<Value> {
        let mut buf = String::new();
        let mut want = Vec::new();
        for (command, args) in reqs {
            self.seq += 1;
            want.push(self.seq);
            let body =
                json!({"seq": self.seq, "type": "request", "command": command, "arguments": args})
                    .to_string();
            buf.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        }
        self.w.write_all(buf.as_bytes()).unwrap();
        let end = Instant::now() + T;
        let mut got = Vec::new();
        while got.len() < want.len() {
            let m = self.next(end).expect("missing pipelined responses");
            if m["type"] == "response" && want.contains(&m["request_seq"].as_i64().unwrap()) {
                got.push(m);
            }
        }
        got
    }

    fn event(&mut self, name: &str) -> Value {
        let end = Instant::now() + T;
        loop {
            if let Some(i) = self.events.iter().position(|e| e["event"] == name) {
                return self.events.remove(i);
            }
            self.next(end).unwrap_or_else(|| panic!("no {name} event"));
        }
    }

    fn finish(mut self) {
        let _ = self.w.shutdown(std::net::Shutdown::Both);
        self.server.take().unwrap().join().unwrap();
    }
}

fn attach(c: &mut Client, game: &MockGame, extra: Value) -> Value {
    let mut a = json!({"type": "minecraft-js", "request": "attach", "mode": "connect", "host": "127.0.0.1", "port": game.port()});
    for (k, v) in extra.as_object().unwrap() {
        a[k] = v.clone();
    }
    c.req("attach", a)
}

#[test]
fn dap_session_without_source_lookups() {
    let d = tempfile::tempdir().unwrap();
    let game =
        MockGame::listen(MockConfig::default().with_stop("main.js", 3), "127.0.0.1:0").unwrap();
    let mut c = Client::start(d.path());
    let init = c.req("initialize", json!({"adapterID": "minecraft-js", "linesStartAt1": true, "columnsStartAt1": true, "pathFormat": "path"}));
    assert_eq!(
        init["body"],
        json!({"supportsConfigurationDoneRequest": true, "exceptionBreakpointFilters": [{"filter": "exceptions", "label": "All Exceptions", "default": false}]})
    );
    assert_eq!(c.req("launch", json!({}))["success"], false);
    assert_eq!(attach(&mut c, &game, json!({}))["success"], true);
    c.event("initialized");
    assert_eq!(
        c.req(
            "setExceptionBreakpoints",
            json!({"filters": ["exceptions"]})
        )["success"],
        true
    );
    assert_eq!(c.req("configurationDone", json!({}))["success"], true);
    let st = c.event("stopped");
    assert_eq!(st["body"], json!({"reason": "breakpoint", "threadId": 1}));
    assert_eq!(
        c.req("threads", json!({}))["body"],
        json!({"threads": [{"id": 1, "name": "thread 0x1"}]})
    );
    assert_eq!(
        c.req("scopes", json!({"frameId": 0}))["body"]["scopes"],
        json!([{"name": "Local", "variablesReference": 7, "expensive": false}])
    );
    let v = c.req("variables", json!({"variablesReference": 7}));
    assert_eq!(v["body"]["variables"][1]["type"], "object");
    assert_eq!(v["body"]["variables"][1]["indexedVariables"], 2);
    let e = c.req(
        "evaluate",
        json!({"expression": "count * 2", "frameId": 0, "context": "repl"}),
    );
    assert_eq!(e["body"]["result"], "6");
    let r = c.req("continue", json!({"threadId": 1}));
    assert_eq!(r["success"], true);
    assert!(r.get("body").is_none());
    c.event("stopped");
    for step in ["next", "stepIn", "stepOut", "pause"] {
        assert_eq!(
            c.req(step, json!({"threadId": 1}))["success"],
            true,
            "{step}"
        );
    }
    assert_eq!(
        c.req("runCommand", json!({"command": "say hi"}))["success"],
        true
    );
    assert_eq!(c.req("reload", json!({}))["success"], true);
    assert_eq!(c.req("startProfiler", json!({}))["success"], true);
    assert_eq!(
        c.req("stopProfiler", json!({"capturesPath": "caps"}))["success"],
        true
    );
    assert_eq!(c.req("stopProfiler", json!({}))["success"], false);
    let unknown = c.req("frobnicate", json!({}));
    assert_eq!(unknown["body"]["error"]["id"], 1014);
    // file-delete clears go through the breakpoints handler; without a path there is nothing to do
    assert_eq!(
        c.req("breakpointsClearedFromFileDelete", json!({"source": {}}))["success"],
        true
    );
    assert_eq!(
        c.req("setBreakpoints", json!({"source": {}}))["body"],
        json!({"breakpoints": []})
    );
    assert_eq!(c.req("disconnect", json!({}))["success"], true);
    c.event("terminated");
    assert!(game.wait_closed(T));
    let got = game.received();
    let types: Vec<&str> = got.iter().map(|m| m["type"].as_str().unwrap()).collect();
    assert_eq!(types[..3], ["protocol", "stopOnException", "resume"]);
    assert!(got.contains(&json!({"type": "minecraftCommand", "command": {"command": "say hi", "dimension_type": "overworld"}})));
    assert!(got.contains(&json!({"type": "minecraftCommand", "command": {"command": "reload", "dimension_type": "overworld"}})));
    assert!(got.contains(&json!({"type": "stopProfiler", "profiler": {"captures_path": dunce::canonicalize(d.path()).unwrap().join("caps").to_str().unwrap(), "target_module_uuid": "11111111-2222-3333-4444-555555555555"}})));
    c.finish();
}

#[test]
fn dap_errors() {
    let d = tempfile::tempdir().unwrap();
    let mut mock = MockConfig::default();
    mock.errors
        .insert("evaluate".into(), "ReferenceError: nope".into());
    mock.version = 3;
    let game = MockGame::listen(mock, "127.0.0.1:0").unwrap();
    let mut c = Client::start(d.path());
    let bad = c.req("initialize", json!({"pathFormat": "uri"}));
    assert_eq!(bad["body"]["error"]["id"], 2018);
    let port = c.req("attach", json!({"inputPort": "nope"}));
    assert_eq!(port["success"], false);
    assert_eq!(
        port["message"],
        "Failed to attach to Minecraft, invalid port \"nope\"."
    );
    // nothing listens on the game's port
    let free = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let refused = c.req("attach", json!({"host": "127.0.0.1", "port": free}));
    assert_eq!(refused["body"]["error"]["id"], 1004);
    c.event("terminated");
    c.finish();

    let mut c = Client::start(d.path());
    assert_eq!(attach(&mut c, &game, json!({}))["success"], true);
    c.event("initialized");
    let e = c.req("evaluate", json!({"expression": "nope"}));
    assert_eq!(e["success"], false);
    assert_eq!(e["message"], "ReferenceError: nope");
    // protocol 3 takes no commands and has no profiler
    assert_eq!(
        c.req("runCommand", json!({"command": "say hi"}))["success"],
        false
    );
    assert_eq!(c.req("startProfiler", json!({}))["success"], false);
    // the stderr output event carries the game's error
    assert!(c.events.iter().any(|e| e["body"]["category"] == "stderr"
        && e["body"]["output"] == "Debugee response error: ReferenceError: nope\n"));
    c.finish();
    assert!(game.wait_closed(T));
}

#[test]
fn dap_cannot_prompt() {
    let d = tempfile::tempdir().unwrap();
    let game = MockGame::listen(
        MockConfig {
            plugins: vec![
                ("A".into(), "11111111-2222-3333-4444-555555555555".into()),
                ("B".into(), "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into()),
            ],
            ..MockConfig::default()
        },
        "127.0.0.1:0",
    )
    .unwrap();
    let mut c = Client::start(d.path());
    assert_eq!(attach(&mut c, &game, json!({}))["success"], true);
    c.event("terminated");
    let said: Vec<String> = c
        .events
        .iter()
        .filter(|e| e["body"]["category"] == "important")
        .map(|e| e["body"]["output"].as_str().unwrap().to_owned())
        .collect();
    let last = said.last().unwrap();
    assert!(
        last.starts_with("Session terminated, could not determine the add-on to debug."),
        "{last}"
    );
    assert!(last.contains(
        "A (11111111-2222-3333-4444-555555555555), B (aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee)"
    ));
    c.finish();
}

/// Full flow including breakpoints and the mapped stack (no source maps: `localRoot` only).
#[test]
fn dap_session_with_breakpoints_and_stack() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.js"), "a\nb\nc\n").unwrap();
    let game =
        MockGame::listen(MockConfig::default().with_stop("main.js", 3), "127.0.0.1:0").unwrap();
    let mut c = Client::start(d.path());
    c.req("initialize", json!({"pathFormat": "path"}));
    attach(&mut c, &game, json!({"localRoot": d.path()}));
    c.event("initialized");
    let main = d.path().join("main.js");
    let sb = c.req(
        "setBreakpoints",
        json!({"source": {"path": main}, "breakpoints": [{"line": 3}, {"line": 2}]}),
    );
    assert_eq!(
        sb["body"]["breakpoints"],
        json!([{"verified": false, "message": "Breakpoint could not be set, source unknown to MC."}, {"verified": true}])
    );
    let req = game
        .wait_for(T, |m| m["request"]["command"] == "setBreakpoints")
        .unwrap();
    assert_eq!(
        req["request"]["args"],
        json!({"path": "main.js", "breakpoints": [2, 3]})
    );
    c.req("configurationDone", json!({}));
    c.event("stopped");
    let st = c.req("stackTrace", json!({"threadId": 1}));
    let top = &st["body"]["stackFrames"][0];
    assert_eq!(top["line"], 3);
    assert_eq!(top["source"]["name"], "main.js");
    assert_eq!(Path::new(top["source"]["path"].as_str().unwrap()), main);
    assert_eq!(st["body"]["totalFrames"], 1);
    c.req(
        "breakpointsClearedFromFileDelete",
        json!({"source": {"path": main}}),
    );
    let clear = game
        .wait_for(T, |m| {
            m["request"]["command"] == "setBreakpoints"
                && m["request"]["args"]["breakpoints"] == json!([])
        })
        .unwrap();
    assert_eq!(clear["request"]["args"]["path"], "main.js");
    c.req("disconnect", json!({}));
    c.finish();
}

/// Real esbuild maps: two sources bundled into one `main.js`, statuses per source, mapped stack
/// and game prints.
#[test]
fn dap_with_esbuild_maps() {
    let fx = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sourcemap/esbuild");
    let (math, main) = (fx.join("src/math.ts"), fx.join("src/main.ts"));
    // math.ts:2 -> main.js:3, main.ts:3 -> main.js:11; the game only knows line 11
    let mut mock = MockConfig::default().with_stop("main.js", 11);
    mock.bodies.insert(
        "stackTrace".into(),
        json!([
            {"id": 0, "name": "add", "filename": "main.js", "line": 3, "column": 2},
            {"id": 1, "name": "(anonymous)", "filename": "main.js", "line": 11, "column": 12},
            {"id": 2, "name": "native", "filename": "nowhere.js", "line": 1, "column": 0},
        ]),
    );
    let game = MockGame::listen(mock, "127.0.0.1:0").unwrap();
    let mut c = Client::start(&fx);
    c.req("initialize", json!({"pathFormat": "path"}));
    attach(
        &mut c,
        &game,
        json!({"localRoot": fx.join("src"), "sourceMapRoot": fx.join("out"), "generatedSourceRoot": fx.join("out")}),
    );
    c.event("initialized");
    let a = c.req(
        "setBreakpoints",
        json!({"source": {"path": main}, "breakpoints": [{"line": 3}]}),
    );
    assert_eq!(a["body"]["breakpoints"], json!([{"verified": true}]));
    let b = c.req(
        "setBreakpoints",
        json!({"source": {"path": math}, "breakpoints": [{"line": 2}]}),
    );
    assert_eq!(
        b["body"]["breakpoints"],
        json!([{"verified": false, "message": "Breakpoint could not be set, source unknown to MC."}])
    );
    // the second request carries both sources' lines, sorted
    let reqs: Vec<Value> = game
        .received()
        .into_iter()
        .filter(|m| m["request"]["command"] == "setBreakpoints")
        .map(|m| m["request"]["args"].clone())
        .collect();
    assert_eq!(
        reqs,
        [
            json!({"path": "main.js", "breakpoints": [11]}),
            json!({"path": "main.js", "breakpoints": [3, 11]})
        ]
    );
    c.req("configurationDone", json!({}));
    c.event("stopped");
    let st = c.req("stackTrace", json!({"threadId": 1}));
    let f = &st["body"]["stackFrames"];
    assert_eq!(f[0]["source"]["name"], "math.ts");
    assert_eq!(f[0]["line"], 2);
    assert_eq!(f[1]["source"]["name"], "main.ts");
    assert_eq!(f[1]["line"], 3);
    assert_eq!(Path::new(f[1]["source"]["path"].as_str().unwrap()), main);
    assert!(f[2].get("source").is_none());
    assert_eq!(st["body"]["totalFrames"], 3);
    // game prints get the original location, relative to the working folder
    game.send_event(json!({"type": "PrintEvent", "message": "boom at (main.js:11) and (other.js:1)\n", "logLevel": 1}));
    let out = loop {
        let e = c.event("output");
        if e["body"]["output"].as_str().unwrap().starts_with("boom") {
            break e;
        }
    };
    assert_eq!(out["body"]["category"], "stdout");
    assert_eq!(
        out["body"]["output"],
        "boom at (./src/main.ts:3) (main.js:11) and (other.js:1)\n"
    );
    c.req("disconnect", json!({}));
    c.finish();
}

/// v7+ debugger requests and v9+/v11 diagnostics through DAP custom requests and events.
#[test]
fn dap_debugger_requests_and_diagnostics() {
    let d = tempfile::tempdir().unwrap();
    let schema = vec![
        json!({"name": "Tab", "stat_group_id": "g", "data_source": "server", "display_type": "line_chart"}),
    ];
    let mut mock = MockConfig {
        version: 11,
        schema: Some(schema.clone()),
        ..MockConfig::default()
    };
    mock.debugger_responses
        .insert("ping".into(), Ok(json!({"pong": true})));
    mock.debugger_responses
        .insert("bad".into(), Err("nope".into()));
    let game = MockGame::listen(mock, "127.0.0.1:0").unwrap();
    let mut c = Client::start(d.path());
    attach(&mut c, &game, json!({}));
    c.event("initialized");
    let ev = c.event("diagnosticsSchema");
    assert_eq!(ev["body"]["descriptors"], json!(schema));
    assert_eq!(
        c.req("diagnosticsSchema", json!({}))["body"]["descriptors"],
        json!(schema)
    );
    for name in ["debugger-request", "debuggerRequest"] {
        let r = c.req(name, json!({"request": "ping", "args": {"x": 1}}));
        assert_eq!(r["success"], true, "{r}");
        assert_eq!(r["body"]["args"], json!({"pong": true}));
        assert_eq!(r["body"]["success"], true);
    }
    let bad = c.req("debugger-request", json!({"request": "bad"}));
    assert_eq!(bad["success"], false);
    assert_eq!(bad["message"], "nope");
    assert_eq!(bad["body"]["error"]["id"], 1003);
    assert_eq!(
        c.req(
            "setDiagnosticsActive",
            json!({"collectorNames": ["a"], "active": false})
        )["success"],
        true
    );
    assert_eq!(
        c.req(
            "syncDiagnosticsTabs",
            json!({"collectorStates": {"b": true}})
        )["success"],
        true
    );
    assert_eq!(c.req("setDiagnosticsActive", json!({}))["success"], false);
    game.wait_for(T, |m| m["collector_names"] == json!(["b"]))
        .unwrap();
    assert!(game.received().contains(
        &json!({"type": "diagnostics-set-active", "collector_names": ["a"], "active": false})
    ));
    c.req("disconnect", json!({}));
    c.finish();
}

/// Pipelined setBreakpoints for many sources bundled into one file: the game must end up with
/// every source's lines, and the responses come back in request order.
#[test]
fn dap_breakpoints_keep_their_order() {
    const K: usize = 8;
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("src")).unwrap();
    std::fs::create_dir_all(d.path().join("out")).unwrap();
    let srcs: Vec<_> = (0..K)
        .map(|i| d.path().join(format!("src/s{i}.ts")))
        .collect();
    for s in &srcs {
        std::fs::write(s, "let a=1;\n").unwrap();
    }
    std::fs::write(d.path().join("out/main.js"), "let a=1;\n".repeat(K)).unwrap();
    // source i, line 1 -> main.js line i + 1
    let mappings = std::iter::once("AAAA")
        .chain(std::iter::repeat_n("ACAA", K - 1))
        .collect::<Vec<_>>()
        .join(";");
    let map = json!({"version": 3, "file": "main.js", "names": [], "mappings": mappings,
        "sources": (0..K).map(|i| format!("../src/s{i}.ts")).collect::<Vec<_>>()});
    std::fs::write(d.path().join("out/main.js.map"), map.to_string()).unwrap();
    let mut mock = MockConfig::default();
    mock.verified
        .push(("main.js".into(), (1..=K as u32).collect()));
    let game = MockGame::listen(mock, "127.0.0.1:0").unwrap();
    let mut c = Client::start(d.path());
    attach(
        &mut c,
        &game,
        json!({"localRoot": d.path().join("src"), "sourceMapRoot": d.path().join("out")}),
    );
    c.event("initialized");
    for round in 0..20 {
        let clear: Vec<(&str, Value)> = srcs
            .iter()
            .map(|s| {
                (
                    "setBreakpoints",
                    json!({"source": {"path": s}, "breakpoints": []}),
                )
            })
            .collect();
        c.pipelined(&clear);
        let set: Vec<(&str, Value)> = srcs
            .iter()
            .map(|s| {
                (
                    "setBreakpoints",
                    json!({"source": {"path": s}, "breakpoints": [{"line": 1}]}),
                )
            })
            .collect();
        let resp = c.pipelined(&set);
        let seqs: Vec<i64> = resp
            .iter()
            .map(|r| r["request_seq"].as_i64().unwrap())
            .collect();
        let mut sorted = seqs.clone();
        sorted.sort_unstable();
        assert_eq!(seqs, sorted, "round {round}: responses out of order");
        assert!(
            resp.iter()
                .all(|r| r["body"]["breakpoints"] == json!([{"verified": true}]))
        );
        let last = game
            .received()
            .into_iter()
            .rev()
            .find(|m| m["request"]["command"] == "setBreakpoints")
            .unwrap();
        assert_eq!(
            last["request"]["args"]["breakpoints"],
            json!((1..=K).collect::<Vec<_>>()),
            "round {round}"
        );
    }
    c.req("disconnect", json!({}));
    c.finish();
}

/// An HTTP request (a browser aimed at the port) fails the connection before any request runs.
#[test]
fn dap_rejects_http() {
    let d = tempfile::tempdir().unwrap();
    let game = TcpListener::bind("127.0.0.1:0").unwrap();
    game.set_nonblocking(true).unwrap();
    let port = game.local_addr().unwrap().port();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let cwd = d.path().to_path_buf();
    let server = std::thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        let w = s.try_clone().unwrap();
        dap::serve(s, w, cwd);
    });
    let body = json!({"seq": 1, "type": "request", "command": "attach",
        "arguments": {"host": "127.0.0.1", "port": port}})
    .to_string();
    let mut s = TcpStream::connect(addr).unwrap();
    // before the server drops the connection: macOS refuses socket options on a reset socket
    s.set_read_timeout(Some(T)).unwrap();
    write!(
        s,
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    // the server drops the connection without answering
    server.join().unwrap();
    let mut rest = Vec::new();
    let _ = s.read_to_end(&mut rest);
    assert!(rest.is_empty(), "{}", String::from_utf8_lossy(&rest));
    assert!(game.accept().is_err(), "the adapter connected to the game");
}

/// Attaching again on one DAP connection takes a fresh session each time.
#[test]
fn dap_attach_again() {
    let d = tempfile::tempdir().unwrap();
    let mut c = Client::start(d.path());
    // attach, disconnect, attach: the second session works
    let g1 =
        MockGame::listen(MockConfig::default().with_stop("main.js", 1), "127.0.0.1:0").unwrap();
    assert_eq!(attach(&mut c, &g1, json!({}))["success"], true);
    c.event("initialized");
    c.req("disconnect", json!({}));
    c.event("terminated");
    let g2 =
        MockGame::listen(MockConfig::default().with_stop("main.js", 1), "127.0.0.1:0").unwrap();
    assert_eq!(attach(&mut c, &g2, json!({}))["success"], true);
    c.event("initialized");
    assert_eq!(
        c.req("evaluate", json!({"expression": "1"}))["body"]["result"],
        "6"
    );
    // attach over a live game: the old session ends (like upstream), and the new one still
    // reports its own end
    let g3 = MockGame::listen(MockConfig::default(), "127.0.0.1:0").unwrap();
    assert_eq!(attach(&mut c, &g3, json!({}))["success"], true);
    c.event("terminated");
    c.event("initialized");
    assert!(g2.wait_closed(T));
    g3.close();
    c.event("terminated");
    c.finish();
}

#[test]
fn dap_profiler_capture_event_and_reload_option() {
    use beacon_debugger::mock::MockCapture;
    let d = tempfile::tempdir().unwrap();
    let scripts = d.path().join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("main.js"), "0").unwrap();
    let data = json!({"nodes": [], "$vscode": {"locations": []}});
    let game = MockGame::listen(
        MockConfig {
            version: 8,
            capture: Some(MockCapture {
                data: beacon_debugger::replay::base64_encode(data.to_string().as_bytes()),
                // the game claims a folder the user never asked for
                base_path: Some(d.path().join("elsewhere").to_string_lossy().into_owned()),
            }),
            ..MockConfig::default()
        },
        "127.0.0.1:0",
    )
    .unwrap();
    let mut c = Client::start(d.path());
    let extra = json!({
        "localRoot": scripts,
        "reloadOnSourceChanges": {"enabled": true, "delay": 50},
    });
    assert_eq!(attach(&mut c, &game, extra)["success"], true);
    c.event("initialized");
    // a capture folder that cannot be made fails the request
    std::fs::write(d.path().join("file"), "x").unwrap();
    let bad = c.req("stopProfiler", json!({"capturesPath": "file/sub"}));
    assert_eq!(bad["success"], false);
    assert_eq!(c.req("startProfiler", json!({}))["success"], true);
    assert_eq!(
        c.req("stopProfiler", json!({"capturesPath": "caps"}))["success"],
        true
    );
    let ev = c.event("profilerCapture");
    let js = ev["body"]["jsPath"].as_str().unwrap();
    assert!(
        js.contains("caps") && js.ends_with("_JS.cpuprofile"),
        "{js}"
    );
    assert!(ev["body"].get("tsPath").is_none(), "{ev}");
    assert!(std::path::Path::new(js).is_file());
    assert!(!d.path().join("elsewhere").exists());
    // the reload option is wired: a changed script runs `say` and `reload`
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(scripts.join("main.js"), "1").unwrap();
    let seen = game.wait_for(T, |m| m["command"] == "reload");
    assert!(seen.is_some(), "no reload after a source change");
    assert_eq!(c.req("disconnect", json!({}))["success"], true);
    c.event("terminated");
    c.finish();
}
