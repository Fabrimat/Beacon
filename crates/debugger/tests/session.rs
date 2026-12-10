//! Session against the mock game: handshake matrix, connection modes, messages, termination.
#![cfg(feature = "mock")]

use beacon_debugger::config::AttachConfig;
use beacon_debugger::mock::{MockConfig, MockGame};
use beacon_debugger::protocol::{LogLevel, Plugin};
use beacon_debugger::session::{Event, Frontend, Session};
use beacon_engine::debug::Mode;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const T: Duration = Duration::from_secs(10);
const P1: &str = "11111111-2222-3333-4444-555555555555";
const P2: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

/// Records events; answers prompts from a script and counts them.
struct Rec {
    events: Mutex<Vec<Event>>,
    cv: Condvar,
    passcode: Result<Option<String>, String>,
    target: Result<Option<String>, String>,
    asked: Mutex<Vec<&'static str>>,
}

impl Rec {
    fn new() -> Arc<Self> {
        Self::answering(Err("no passcode".into()), Err("no target".into()))
    }
    fn answering(
        passcode: Result<Option<String>, String>,
        target: Result<Option<String>, String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::default(),
            cv: Condvar::new(),
            passcode,
            target,
            asked: Mutex::default(),
        })
    }
    fn wait(&self, pred: impl Fn(&Event) -> bool) -> Option<Event> {
        let end = Instant::now() + T;
        let mut g = self.events.lock().unwrap();
        loop {
            if let Some(e) = g.iter().find(|e| pred(e)) {
                return Some(e.clone());
            }
            let now = Instant::now();
            if now >= end {
                return None;
            }
            g = self.cv.wait_timeout(g, end - now).unwrap().0;
        }
    }
    /// Initialized or Terminated, whichever comes first.
    fn outcome(&self) -> Event {
        self.wait(|e| matches!(e, Event::Initialized | Event::Terminated { .. }))
            .expect("handshake outcome")
    }
    fn events(&self) -> Vec<Event> {
        self.events.lock().unwrap().clone()
    }
    fn notices(&self, level: LogLevel) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                Event::Notification { message, level: l } if l == level => Some(message),
                _ => None,
            })
            .collect()
    }
}

impl Frontend for Rec {
    fn event(&self, e: Event) {
        self.events.lock().unwrap().push(e);
        self.cv.notify_all();
    }
    fn passcode(&self) -> Result<Option<String>, String> {
        self.asked.lock().unwrap().push("passcode");
        self.passcode.clone()
    }
    fn select_target(&self, plugins: &[Plugin]) -> Result<Option<String>, String> {
        assert!(!plugins.is_empty());
        self.asked.lock().unwrap().push("target");
        self.target.clone()
    }
}

fn config(port: u16) -> AttachConfig {
    let mut c = AttachConfig::new(std::env::temp_dir());
    c.host = "127.0.0.1".into();
    c.port = port;
    c
}

fn plugins(uuids: &[&str]) -> Vec<(String, String)> {
    uuids
        .iter()
        .enumerate()
        .map(|(i, u)| (format!("Pack {i}"), (*u).to_owned()))
        .collect()
}

/// Attaches (connect mode) to a fresh mock and waits for the handshake outcome.
fn attach(
    mock: MockConfig,
    rec: &Arc<Rec>,
    edit: impl FnOnce(&mut AttachConfig),
) -> (Session, MockGame, Event) {
    let game = MockGame::listen(mock, "127.0.0.1:0").unwrap();
    let s = Session::new(rec.clone());
    let mut c = config(game.port());
    edit(&mut c);
    s.attach(c).unwrap();
    s.start();
    let out = rec.outcome();
    (s, game, out)
}

fn protocol_reply(game: &MockGame) -> Option<Value> {
    game.wait_for(Duration::from_millis(300), |m| m["type"] == "protocol")
}

#[test]
fn handshake_matrix() {
    struct Case {
        name: &'static str,
        version: i64,
        plugins: Vec<(String, String)>,
        require: bool,
        configured_passcode: Option<&'static str>,
        configured_target: Option<&'static str>,
        rec: Arc<Rec>,
        /// Expected protocol reply, `None` when the session must terminate.
        reply: Option<Value>,
        reason: &'static str,
        asked: &'static [&'static str],
    }
    let typed = || Rec::answering(Ok(Some("typed".into())), Ok(Some(P2.into())));
    let cases = vec![
        Case {
            name: "v0",
            version: 0,
            plugins: plugins(&[P1]),
            require: false,
            configured_passcode: None,
            configured_target: None,
            rec: Rec::new(),
            reply: None,
            reason: "Downgrade Debugger Extension. Protocol Version: 0",
            asked: &[],
        },
        Case {
            name: "v1",
            version: 1,
            plugins: plugins(&[P1]),
            require: false,
            configured_passcode: None,
            configured_target: None,
            rec: Rec::new(),
            reply: None,
            reason: "Downgrade Debugger Extension. Protocol Version: 1",
            asked: &[],
        },
        Case {
            name: "v2 completes without a target",
            version: 2,
            plugins: plugins(&[P1, P2]),
            require: true,
            configured_passcode: None,
            configured_target: Some(P1),
            rec: Rec::new(),
            reply: Some(json!({"type": "protocol", "version": 2})),
            reason: "",
            asked: &[],
        },
        Case {
            name: "v3 one plugin",
            version: 3,
            plugins: plugins(&[P1]),
            require: false,
            configured_passcode: None,
            configured_target: None,
            rec: Rec::new(),
            reply: Some(json!({"type": "protocol", "version": 3, "target_module_uuid": P1})),
            reason: "",
            asked: &[],
        },
        Case {
            name: "v4 configured passcode",
            version: 4,
            plugins: plugins(&[P1]),
            require: true,
            configured_passcode: Some("pw"),
            configured_target: None,
            rec: Rec::new(),
            reply: Some(
                json!({"type": "protocol", "version": 4, "target_module_uuid": P1, "passcode": "pw"}),
            ),
            reason: "",
            asked: &[],
        },
        Case {
            name: "v4 prompted passcode",
            version: 4,
            plugins: plugins(&[P1]),
            require: true,
            configured_passcode: None,
            configured_target: None,
            rec: typed(),
            reply: Some(
                json!({"type": "protocol", "version": 4, "target_module_uuid": P1, "passcode": "typed"}),
            ),
            reason: "",
            asked: &["passcode"],
        },
        Case {
            name: "v4 passcode cannot be asked",
            version: 4,
            plugins: plugins(&[P1]),
            require: true,
            configured_passcode: None,
            configured_target: None,
            rec: Rec::new(),
            reply: None,
            reason: "no passcode",
            asked: &["passcode"],
        },
        Case {
            name: "v4 passcode not required",
            version: 4,
            plugins: plugins(&[P1]),
            require: false,
            configured_passcode: Some("pw"),
            configured_target: None,
            rec: Rec::new(),
            reply: Some(json!({"type": "protocol", "version": 4, "target_module_uuid": P1})),
            reason: "",
            asked: &[],
        },
        Case {
            name: "v5 no plugins: diagnostics only",
            version: 5,
            plugins: vec![],
            require: false,
            configured_passcode: None,
            configured_target: Some(P1),
            rec: Rec::new(),
            reply: Some(json!({"type": "protocol", "version": 5})),
            reason: "",
            asked: &[],
        },
        Case {
            name: "v6 two plugins, selection",
            version: 6,
            plugins: plugins(&[P1, P2]),
            require: false,
            configured_passcode: None,
            configured_target: None,
            rec: typed(),
            reply: Some(json!({"type": "protocol", "version": 6, "target_module_uuid": P2})),
            reason: "",
            asked: &["target"],
        },
        Case {
            name: "v6 two plugins, cannot ask",
            version: 6,
            plugins: plugins(&[P1, P2]),
            require: false,
            configured_passcode: None,
            configured_target: None,
            rec: Rec::new(),
            reply: None,
            reason: "no target",
            asked: &["target"],
        },
        Case {
            name: "v6 two plugins, no answer",
            version: 6,
            plugins: plugins(&[P1, P2]),
            require: false,
            configured_passcode: None,
            configured_target: None,
            rec: Rec::answering(Ok(None), Ok(None)),
            reply: None,
            reason: "could not determine target Minecraft Add-On",
            asked: &["target"],
        },
        Case {
            name: "v6 configured target (any case)",
            version: 6,
            plugins: plugins(&[P1, P2]),
            require: false,
            configured_passcode: None,
            configured_target: Some("AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE"),
            rec: Rec::new(),
            reply: Some(json!({"type": "protocol", "version": 6, "target_module_uuid": P2})),
            reason: "",
            asked: &[],
        },
        Case {
            name: "v6 configured target not running",
            version: 6,
            plugins: plugins(&[P1]),
            require: false,
            configured_passcode: None,
            configured_target: Some(P2),
            rec: Rec::answering(Err("x".into()), Ok(Some(P1.into()))),
            reply: Some(json!({"type": "protocol", "version": 6, "target_module_uuid": P1})),
            reason: "",
            asked: &["target"],
        },
        Case {
            name: "v6 configured target not a uuid",
            version: 6,
            plugins: plugins(&[P1]),
            require: false,
            configured_passcode: None,
            configured_target: Some("not-a-uuid"),
            rec: Rec::new(),
            reply: Some(json!({"type": "protocol", "version": 6, "target_module_uuid": P1})),
            reason: "",
            asked: &[],
        },
        Case {
            name: "v7",
            version: 7,
            plugins: plugins(&[P1]),
            require: false,
            configured_passcode: None,
            configured_target: None,
            rec: Rec::new(),
            reply: Some(json!({"type": "protocol", "version": 7, "target_module_uuid": P1})),
            reason: "",
            asked: &[],
        },
        Case {
            name: "v8",
            version: 8,
            plugins: plugins(&[P1, P2]),
            require: false,
            configured_passcode: None,
            configured_target: Some(P2),
            rec: Rec::new(),
            reply: Some(json!({"type": "protocol", "version": 8, "target_module_uuid": P2})),
            reason: "",
            asked: &[],
        },
        Case {
            name: "v9",
            version: 9,
            plugins: vec![],
            require: false,
            configured_passcode: None,
            configured_target: None,
            rec: Rec::new(),
            reply: Some(json!({"type": "protocol", "version": 9})),
            reason: "",
            asked: &[],
        },
        Case {
            name: "v10",
            version: 10,
            plugins: plugins(&[P1, P2]),
            require: false,
            configured_passcode: None,
            configured_target: None,
            rec: typed(),
            reply: Some(json!({"type": "protocol", "version": 10, "target_module_uuid": P2})),
            reason: "",
            asked: &["target"],
        },
        Case {
            name: "v11",
            version: 11,
            plugins: plugins(&[P1]),
            require: true,
            configured_passcode: Some("pw"),
            configured_target: None,
            rec: Rec::new(),
            reply: Some(
                json!({"type": "protocol", "version": 11, "target_module_uuid": P1, "passcode": "pw"}),
            ),
            reason: "",
            asked: &[],
        },
        Case {
            name: "v12",
            version: 12,
            plugins: plugins(&[P1]),
            require: false,
            configured_passcode: None,
            configured_target: None,
            rec: Rec::new(),
            reply: None,
            reason: "Upgrade Debugger Extension. Protocol Version: 12",
            asked: &[],
        },
    ];
    for c in cases {
        let mock = MockConfig {
            version: c.version,
            plugins: c.plugins.clone(),
            require_passcode: c.require,
            passcode: c
                .reply
                .as_ref()
                .and_then(|r| r["passcode"].as_str().map(str::to_owned)),
            ..MockConfig::default()
        };
        let (s, game, out) = attach(mock, &c.rec, |a| {
            a.passcode = c.configured_passcode.map(str::to_owned);
            a.set_target(c.configured_target);
        });
        assert_eq!(*c.rec.asked.lock().unwrap(), c.asked, "{}", c.name);
        match &c.reply {
            Some(r) => {
                assert_eq!(out, Event::Initialized, "{}", c.name);
                assert_eq!(protocol_reply(&game).as_ref(), Some(r), "{}", c.name);
                assert_eq!(s.version(), c.version, "{}", c.name);
                assert_eq!(
                    s.target().as_deref(),
                    r["target_module_uuid"].as_str(),
                    "{}",
                    c.name
                );
            }
            None => {
                match &out {
                    Event::Terminated { reason } => {
                        assert!(reason.contains(c.reason), "{}: {reason}", c.name)
                    }
                    e => panic!("{}: {e:?}", c.name),
                }
                assert_eq!(protocol_reply(&game), None, "{}", c.name);
                assert!(!s.is_connected());
            }
        }
        s.close();
    }
}

#[test]
fn handshake_warnings_follow_upstream() {
    let rec = Rec::new();
    let (s, _g, _) = attach(
        MockConfig {
            plugins: vec![],
            ..MockConfig::default()
        },
        &rec,
        |_| {},
    );
    assert!(
        rec.notices(LogLevel::Warn)[0]
            .starts_with("No Minecraft behavior packs with scripts found.")
    );
    s.close();
    let rec = Rec::answering(Err("x".into()), Ok(Some(P1.into())));
    let (s, _g, _) = attach(
        MockConfig {
            plugins: plugins(&[P1, P2]),
            ..MockConfig::default()
        },
        &rec,
        |_| {},
    );
    assert!(
        rec.notices(LogLevel::Warn)[0]
            .starts_with("The targetModuleUuid in launch.json is not set")
    );
    assert!(
        rec.notices(LogLevel::Log)
            .contains(&"Success! Debugger is now connected.".to_owned())
    );
    s.close();
    // a chosen target checks the roots: no sourceMapRoot and no .js under localRoot
    let rec = Rec::new();
    let (s, _g, _) = attach(MockConfig::default(), &rec, |_| {});
    let w = rec.notices(LogLevel::Warn);
    assert!(
        w.iter().any(|m| m.starts_with("Failed to find .js files.")),
        "{w:?}"
    );
    s.close();
}

#[test]
fn capabilities_and_messages_by_version() {
    let flat =
        json!({"type": "minecraftCommand", "command": "say hi", "dimension_type": "overworld"});
    let nested = json!({"type": "minecraftCommand", "command": {"command": "say hi", "dimension_type": "overworld"}});
    for (v, cmd) in [
        (4, flat.clone()),
        (5, nested.clone()),
        (7, nested),
        (8, flat.clone()),
        (11, flat),
    ] {
        let rec = Rec::new();
        let (s, game, _) = attach(
            MockConfig {
                version: v,
                ..MockConfig::default()
            },
            &rec,
            |_| {},
        );
        let caps = s.capabilities();
        assert!(caps.supports_commands);
        assert_eq!(caps.supports_profiler, v >= 5);
        assert_eq!(caps.supports_breakpoints_as_request, v >= 6);
        s.run_command("say hi").unwrap();
        s.set_stop_on_exception(true).unwrap();
        s.set_stop_on_exception(false).unwrap();
        s.configuration_done().unwrap();
        s.start_profiler().unwrap();
        s.stop_profiler("/caps").unwrap();
        game.wait_for(T, |m| m["type"] == "stopProfiler").unwrap();
        let got: Vec<Value> = game.received().into_iter().skip(1).collect();
        let (start, stop) = if v >= 8 {
            (
                json!({"type": "startProfiler", "target_module_uuid": P1}),
                json!({"type": "stopProfiler", "captures_path": "/caps", "target_module_uuid": P1}),
            )
        } else {
            (
                json!({"type": "startProfiler", "profiler": {"target_module_uuid": P1}}),
                json!({"type": "stopProfiler", "profiler": {"captures_path": "/caps", "target_module_uuid": P1}}),
            )
        };
        assert_eq!(
            got,
            [
                cmd,
                json!({"type": "stopOnException", "stopOnException": true}),
                json!({"type": "stopOnException", "stopOnException": false}),
                json!({"type": "resume"}),
                start,
                stop,
            ]
        );
        s.close();
    }
    let rec = Rec::new();
    let (s, _g, _) = attach(MockConfig::default(), &rec, |_| {});
    assert!(s.capabilities().supports_breakpoints_as_request);
    s.close();
}

#[test]
fn requests_events_and_threads() {
    let rec = Rec::new();
    let mut mock = MockConfig::default().with_stop("main.js", 3);
    mock.errors.insert("pause".into(), "cannot pause".into());
    let (s, game, _) = attach(mock, &rec, |_| {});
    // requests carry their own sequence numbers and pass bodies through
    let e = s
        .passthrough("evaluate", json!({"expression": "1+5"}))
        .unwrap();
    assert_eq!(e["result"], "6");
    let r = game
        .wait_for(T, |m| m["request"]["command"] == "evaluate")
        .unwrap();
    assert_eq!(r["request"]["args"], json!({"expression": "1+5"}));
    assert!(r["request"]["request_seq"].is_u64());
    // game errors come back as errors and are logged
    assert_eq!(
        s.passthrough("pause", json!({"threadId": 1})),
        Err("cannot pause".into())
    );
    rec.wait(|e| matches!(e, Event::Output { text, level: LogLevel::Error } if text == "Debugee response error: cannot pause\n"))
        .unwrap();
    // scopes and variables reshaped for DAP, types kept
    assert_eq!(
        s.scopes(json!({"frameId": 0})).unwrap(),
        json!({"scopes": [{"name": "Local", "variablesReference": 7, "expensive": false}]})
    );
    assert_eq!(
        s.variables(json!({"variablesReference": 7})).unwrap(),
        json!({"variables": [
            {"name": "count", "value": "3", "variablesReference": 0, "type": "number"},
            {"name": "list", "value": "Array(2)", "variablesReference": 8, "indexedVariables": 2, "type": "object"},
        ]})
    );
    // configurationDone resumes; the mock then stops on thread 1
    s.configuration_done().unwrap();
    rec.wait(|e| {
        *e == Event::Stopped {
            reason: "breakpoint".into(),
            thread: 1,
        }
    })
    .unwrap();
    game.send_event(json!({"type": "ThreadEvent", "reason": "started", "thread": 9}));
    game.send_event(json!({"type": "ThreadEvent", "reason": "started", "thread": 4}));
    game.send_event(json!({"type": "ThreadEvent", "reason": "exited", "thread": 9}));
    game.send_event(json!({"type": "NotificationEvent", "message": "hey", "logLevel": 2}));
    game.send_event(json!({"type": "PrintEvent", "message": "plain text  \n\n", "logLevel": 3}));
    game.send_event(json!({"type": "StatEvent2", "tick": 5}));
    rec.wait(|e| matches!(e, Event::Stats(_))).unwrap();
    assert_eq!(s.threads(), [1, 4]);
    let ev = rec.events();
    assert!(ev.contains(&Event::Notification {
        message: "hey".into(),
        level: LogLevel::Warn
    }));
    assert!(ev.contains(&Event::Output {
        text: "plain text\n".into(),
        level: LogLevel::Error
    }));
    s.close();
}

#[test]
fn terminate_once_on_socket_close() {
    let rec = Rec::new();
    let (s, game, _) = attach(MockConfig::default(), &rec, |_| {});
    game.close();
    rec.wait(|e| matches!(e, Event::Terminated { .. })).unwrap();
    s.close();
    s.terminate("again", LogLevel::Log);
    let terms: Vec<_> = rec
        .events()
        .into_iter()
        .filter(|e| matches!(e, Event::Terminated { .. }))
        .collect();
    assert_eq!(
        terms,
        [Event::Terminated {
            reason: "socket closed".into()
        }]
    );
    assert!(
        rec.notices(LogLevel::Log)
            .contains(&"Session terminated, socket closed.".to_owned())
    );
    assert!(!s.is_connected());
    assert!(s.passthrough("evaluate", json!({})).is_err());
    assert!(s.configuration_done().is_err());
}

#[test]
fn pending_requests_fail_when_the_game_goes_away() {
    // a game that never answers
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let game = std::thread::spawn(move || {
        let (mut g, _) = l.accept().unwrap();
        let hello = json!({"type": "event", "event": {"type": "ProtocolEvent", "version": 6, "plugins": []}});
        g.write_all(&beacon_debugger::wire::encode(&hello)).unwrap();
        // read the protocol reply and the request, then hang up
        let mut r = std::io::BufReader::new(g.try_clone().unwrap());
        beacon_debugger::wire::read_message(&mut r).unwrap();
        beacon_debugger::wire::read_message(&mut r).unwrap();
        g.shutdown(std::net::Shutdown::Both).unwrap();
    });
    let rec = Rec::new();
    let s = Session::new(rec.clone());
    s.attach(config(port)).unwrap();
    s.start();
    assert_eq!(rec.outcome(), Event::Initialized);
    assert!(s.passthrough("evaluate", json!({})).is_err());
    game.join().unwrap();
    s.close();
}

#[test]
fn malformed_game_input_ends_the_session_cleanly() {
    for garbage in [&b"zzzzzzzz\n{}\n"[..], b"ffffffff\n", b"00000003\n{]\n"] {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let g = garbage.to_vec();
        let game = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.write_all(&g).unwrap();
            let mut sink = Vec::new();
            let _ = s.read_to_end(&mut sink);
        });
        let rec = Rec::new();
        let s = Session::new(rec.clone());
        s.attach(config(port)).unwrap();
        s.start();
        assert!(matches!(rec.outcome(), Event::Terminated { .. }));
        s.close();
        game.join().unwrap();
    }
    // well-framed nonsense is ignored
    let rec = Rec::new();
    let (s, game, _) = attach(MockConfig::default(), &rec, |_| {});
    for v in [
        json!(null),
        json!({"type": "event", "event": {"type": "StoppedEvent", "thread": "x"}}),
        json!({"type": "response", "request_seq": 999, "body": 1}),
        json!({"type": "response", "request_seq": -1}),
        json!({"type": "event", "event": {"type": "Unknown"}}),
    ] {
        game.send_raw(&v);
    }
    game.send_event(json!({"type": "ThreadEvent", "reason": "started", "thread": 2}));
    rec.wait(|e| matches!(e, Event::Thread { thread: 2, .. }))
        .unwrap();
    // a second ProtocolEvent runs the handshake again, as upstream: an unreadable version is
    // too old and ends the session; nothing sent after it is dispatched
    game.send_event(json!({"type": "ProtocolEvent", "version": "six"}));
    game.send_event(json!({"type": "ThreadEvent", "reason": "started", "thread": 3}));
    let end = rec.wait(|e| matches!(e, Event::Terminated { .. })).unwrap();
    assert!(matches!(end, Event::Terminated { reason } if reason.contains("Downgrade")));
    s.close();
    assert!(
        !rec.events()
            .iter()
            .any(|e| matches!(e, Event::Thread { thread: 3, .. }))
    );
}

#[test]
fn connect_retries() {
    // a port nobody listens on yet; the game shows up after the first attempt
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let late = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        MockGame::listen(MockConfig::default(), ("127.0.0.1", port)).unwrap()
    });
    let rec = Rec::new();
    let s = Session::new(rec.clone());
    s.attach(config(port)).unwrap();
    let _game = late.join().unwrap();
    s.start();
    assert_eq!(rec.outcome(), Event::Initialized);
    // how many attempts it took depends on how fast the OS refuses (slow on Windows)
    assert!(
        rec.events()
            .iter()
            .any(|e| matches!(e, Event::Output { text, .. } if text.contains("attempt [1]")))
    );
    s.close();
}

#[test]
fn connect_gives_up_after_three_attempts() {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let rec = Rec::new();
    let s = Session::new(rec.clone());
    let e = s.attach(config(port)).unwrap_err();
    assert_eq!(e.id, 1004);
    assert_eq!(e.message, "Failed to attach debugger to Minecraft.");
    let attempts = rec
        .events()
        .iter()
        .filter(
            |e| matches!(e, Event::Output { text, .. } if text.starts_with("Connecting to host")),
        )
        .count();
    assert_eq!(attempts, 3);
    assert_eq!(
        rec.outcome(),
        Event::Terminated {
            reason: "failed to connect debugger".into()
        }
    );
}

#[test]
fn listen_accepts_one_connection() {
    let rec = Rec::new();
    let s = Session::new(rec.clone());
    let mut c = config(0);
    c.mode = Mode::Listen;
    s.attach(c).unwrap();
    let port = s.listen_port().unwrap();
    assert!(
        rec.notices(LogLevel::Log)[0].starts_with("Listening for debugger connections on port")
    );
    s.start();
    let game = MockGame::connect(MockConfig::default(), ([127, 0, 0, 1], port).into(), T).unwrap();
    assert_eq!(rec.outcome(), Event::Initialized);
    assert!(protocol_reply(&game).is_some());
    // the listener is gone once the game is in
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    s.close();
    assert!(game.wait_closed(T));
}

#[test]
fn close_while_listening_does_not_hang() {
    let rec = Rec::new();
    let s = Session::new(rec.clone());
    let mut c = config(0);
    c.mode = Mode::Listen;
    s.attach(c).unwrap();
    s.start();
    s.close();
    assert!(!s.is_connected());
}

#[test]
fn debugger_requests_by_version() {
    for v in [7, 8, 11] {
        let rec = Rec::new();
        let mut mock = MockConfig {
            version: v,
            ..MockConfig::default()
        };
        mock.debugger_responses
            .insert("ping".into(), Ok(json!({"pong": 1})));
        mock.debugger_responses
            .insert("bad".into(), Err("no such entity".into()));
        let (s, game, _) = attach(mock, &rec, |_| {});
        assert!(s.capabilities().supports_debugger_requests);
        let ok = s.debugger_request("ping", Some(json!({"a": 1}))).unwrap();
        assert_eq!(ok["success"], true);
        assert_eq!(ok["args"], json!({"pong": 1}));
        assert!(ok["request_seq"].is_u64());
        assert_eq!(
            s.debugger_request("bad", None),
            Err("no such entity".into())
        );
        let sent = game
            .wait_for(T, |m| m["type"] == "debugger-request")
            .unwrap();
        let seq = ok["request_seq"].clone();
        if v >= 8 {
            assert_eq!(
                sent,
                json!({"type": "debugger-request", "request_seq": seq, "request": "ping", "args": {"a": 1}})
            );
        } else {
            assert_eq!(
                sent,
                json!({"type": "debugger-request", "request": {"request_seq": seq, "request": "ping", "args": {"a": 1}}})
            );
        }
        s.close();
    }
    // before v7: refused locally, and a stray response is only a warning
    let rec = Rec::new();
    let (s, game, _) = attach(MockConfig::default(), &rec, |_| {});
    assert_eq!(
        s.debugger_request("ping", None),
        Err("Debugger requests are not supported by the connected Minecraft instance.".into())
    );
    game.send_raw(
        &json!({"type": "debuggee-response", "event": {"request_seq": 1, "success": true}}),
    );
    game.send_raw(&json!({"type": "mystery"}));
    rec.wait(|e| matches!(e, Event::Output { text, level: LogLevel::Warn } if text.starts_with("Received debuggee-response")))
        .unwrap();
    rec.wait(|e| matches!(e, Event::Output { text, level: LogLevel::Error } if text == "Debugee message error: Unknown message type: mystery\n"))
        .unwrap();
    s.close();
}

#[test]
fn pending_debugger_requests_fail_on_disconnect() {
    // a v8 game that never answers debugger requests
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (seen_tx, seen) = std::sync::mpsc::channel();
    let game = std::thread::spawn(move || {
        let (mut g, _) = l.accept().unwrap();
        let hello = json!({"type": "event", "event": {"type": "ProtocolEvent", "version": 8, "plugins": []}});
        g.write_all(&beacon_debugger::wire::encode(&hello)).unwrap();
        let mut r = std::io::BufReader::new(g.try_clone().unwrap());
        while let Ok(Some(m)) = beacon_debugger::wire::read_message(&mut r) {
            let _ = seen_tx.send(m);
        }
    });
    let rec = Rec::new();
    let s = Session::new(rec.clone());
    s.attach(config(port)).unwrap();
    s.start();
    assert_eq!(rec.outcome(), Event::Initialized);
    let s2 = s.clone();
    let waiting = std::thread::spawn(move || s2.debugger_request("slow", None));
    // close only once the request is with the game
    loop {
        let m = seen
            .recv_timeout(T)
            .expect("the debugger request never arrived");
        if m["type"] == "debugger-request" {
            break;
        }
    }
    s.close();
    assert_eq!(
        waiting.join().unwrap(),
        Err("Debugger session disconnected.".into())
    );
    game.join().unwrap();
}

#[test]
fn diagnostics_schema_and_activation() {
    let schema = vec![
        json!({"name": "Tab", "stat_group_id": "g", "data_source": "server", "display_type": "table", "is_empty_tab": true}),
    ];
    for v in [9, 10, 11] {
        let rec = Rec::new();
        let (s, game, _) = attach(
            MockConfig {
                version: v,
                schema: Some(schema.clone()),
                ..MockConfig::default()
            },
            &rec,
            |_| {},
        );
        rec.wait(|e| *e == Event::Schema(schema.clone())).unwrap();
        assert_eq!(s.diagnostics_schema(), schema);
        s.set_diagnostics_active(&["a".into()], true).unwrap();
        s.sync_diagnostics_tabs(&[("x".into(), true), ("y".into(), false), ("z".into(), true)])
            .unwrap();
        s.run_command("marker").unwrap();
        game.wait_for(T, |m| m["type"] == "minecraftCommand")
            .unwrap();
        let active: Vec<Value> = game
            .received()
            .into_iter()
            .filter(|m| m["type"] == "diagnostics-set-active")
            .collect();
        if v >= 11 {
            assert_eq!(
                active,
                [
                    json!({"type": "diagnostics-set-active", "collector_names": ["a"], "active": true}),
                    json!({"type": "diagnostics-set-active", "collector_names": ["x", "z"], "active": true}),
                    json!({"type": "diagnostics-set-active", "collector_names": ["y"], "active": false}),
                ]
            );
        } else {
            assert!(active.is_empty(), "v{v}: {active:?}");
        }
        // the schema goes with the session
        game.close();
        rec.wait(|e| matches!(e, Event::Terminated { .. })).unwrap();
        assert!(s.diagnostics_schema().is_empty());
        assert_eq!(
            rec.events()
                .iter()
                .filter(|e| **e == Event::Schema(vec![]))
                .count(),
            1
        );
        s.close();
    }
}

#[test]
fn source_map_changes_clear_the_cache() {
    // the esbuild fixture, copied so its map can change under the session
    let fx =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sourcemap/esbuild");
    let d = tempfile::tempdir().unwrap();
    for sub in ["src", "out"] {
        std::fs::create_dir_all(d.path().join(sub)).unwrap();
        for f in std::fs::read_dir(fx.join(sub)).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), d.path().join(sub).join(f.file_name())).unwrap();
        }
    }
    let rec = Rec::new();
    let (s, game, _) = attach(MockConfig::default(), &rec, |c| {
        c.local_root = d.path().join("src");
        c.source_map_root = Some(d.path().join("out"));
        c.generated_source_root = Some(d.path().join("out"));
    });
    let main = d.path().join("src/main.ts");
    let bp = [beacon_debugger::breakpoints::SourceBreakpoint {
        line: 3,
        column: None,
    }];
    let generated = |s: &Session| {
        s.set_breakpoints(&main, &bp).unwrap();
        let last = game
            .received()
            .into_iter()
            .rev()
            .find(|m| m["request"]["command"] == "setBreakpoints")
            .unwrap();
        last["request"]["args"]["breakpoints"][0].as_u64().unwrap()
    };
    assert_eq!(generated(&s), 11);
    // one more generated line in front of everything: what a rebuild would do
    let map = d.path().join("out/main.js.map");
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&map).unwrap()).unwrap();
    let m = format!(";{}", v["mappings"].as_str().unwrap());
    v["mappings"] = json!(m);
    std::fs::write(&map, v.to_string()).unwrap();
    let end = Instant::now() + T;
    loop {
        if generated(&s) == 12 {
            break;
        }
        assert!(Instant::now() < end, "the map change was never picked up");
        std::thread::sleep(Duration::from_millis(100));
    }
    s.close();
}

#[test]
fn close_does_not_wait_for_a_blocked_write() {
    // a game that announces itself, then never reads again
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (release_tx, release) = std::sync::mpsc::channel::<()>();
    let game = std::thread::spawn(move || {
        let (mut g, _) = l.accept().unwrap();
        let hello = json!({"type": "event", "event": {"type": "ProtocolEvent", "version": 6, "plugins": []}});
        g.write_all(&beacon_debugger::wire::encode(&hello)).unwrap();
        let _ = release.recv();
    });
    let rec = Rec::new();
    let s = Session::new(rec.clone());
    s.attach(config(port)).unwrap();
    s.start();
    assert_eq!(rec.outcome(), Event::Initialized);
    // far more than the socket buffers hold: the writer thread blocks on it, while sending
    // itself only queues
    let t0 = Instant::now();
    s.run_command(&"x".repeat(16 * 1024 * 1024)).unwrap();
    s.run_command("after").unwrap();
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "send waited {:?}",
        t0.elapsed()
    );
    std::thread::sleep(Duration::from_millis(300));
    let t0 = Instant::now();
    s.close();
    // bounded: at most the drain wait plus the reader wait; this peer neither reads nor closes
    assert!(
        t0.elapsed() < Duration::from_secs(8),
        "close waited {:?}",
        t0.elapsed()
    );
    assert_eq!(s.run_command("late"), Err("not connected".into()));
    // once the game goes away, the session ends for good
    let _ = release_tx.send(());
    game.join().unwrap();
    rec.wait(|e| matches!(e, Event::Terminated { .. }))
        .expect("no termination after the game left");
}

#[test]
fn a_session_attaches_once() {
    let rec = Rec::new();
    let (s, game, _) = attach(MockConfig::default(), &rec, |_| {});
    let e = s.attach(config(game.port())).unwrap_err();
    assert_eq!(e.id, 1007);
    assert!(e.message.contains("already attached"));
    // the first connection is untouched
    assert!(s.is_connected());
    s.close();
}

#[test]
fn close_writes_what_was_queued() {
    const N: usize = 200;
    for _ in 0..5 {
        let rec = Rec::new();
        let (s, game, _) = attach(MockConfig::default(), &rec, |_| {});
        for i in 0..N {
            s.run_command(&format!("say {i}")).unwrap();
        }
        // close right away: the queue drains before the socket closes
        s.close();
        assert!(game.wait_closed(T));
        let got: Vec<String> = game
            .received()
            .into_iter()
            .filter(|m| m["type"] == "minecraftCommand")
            .map(|m| m["command"]["command"].as_str().unwrap().to_owned())
            .collect();
        let want: Vec<String> = (0..N).map(|i| format!("say {i}")).collect();
        assert_eq!(got, want);
    }
}

/// A front end that holds the reader thread inside one event, so `close` cannot join it.
struct Stuck {
    rec: Arc<Rec>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Frontend for Stuck {
    fn event(&self, e: Event) {
        let hold = matches!(&e, Event::Output { text, .. } if text == "hold\n");
        self.rec.event(e);
        if hold {
            let _ = self.release.lock().unwrap().recv();
        }
    }
    fn passcode(&self) -> Result<Option<String>, String> {
        self.rec.passcode()
    }
    fn select_target(&self, p: &[Plugin]) -> Result<Option<String>, String> {
        self.rec.select_target(p)
    }
}

#[test]
fn close_ends_the_session_even_when_the_reader_is_stuck() {
    let game = MockGame::listen(MockConfig::default(), "127.0.0.1:0").unwrap();
    let rec = Rec::new();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let s = Session::new(Arc::new(Stuck {
        rec: rec.clone(),
        release: Mutex::new(release_rx),
    }));
    s.attach(config(game.port())).unwrap();
    s.start();
    assert_eq!(rec.outcome(), Event::Initialized);
    // the reader is held in the event of this print, so the answer to the request below is
    // never read
    game.send_event(json!({"type": "PrintEvent", "message": "hold", "logLevel": 1}));
    rec.wait(|e| matches!(e, Event::Output { text, .. } if text == "hold\n"))
        .unwrap();
    let s2 = s.clone();
    let waiting = std::thread::spawn(move || s2.passthrough("pause", json!({"threadId": 1})));
    std::thread::sleep(Duration::from_millis(200));
    let t0 = Instant::now();
    s.close();
    assert!(
        t0.elapsed() < Duration::from_secs(8),
        "close waited {:?}",
        t0.elapsed()
    );
    // the reader is still held, yet the session ended and the request failed
    rec.wait(|e| matches!(e, Event::Terminated { .. }))
        .expect("no termination with a stuck reader");
    assert!(waiting.join().unwrap().is_err());
    let _ = release_tx.send(());
}

// ---------------------------------------------------------------------------------------------
// Stats, profiler captures, reload on change.
// ---------------------------------------------------------------------------------------------

fn fixtures() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sourcemap/esbuild")
}

/// A capture with one location in `main.js` (compiled line 12, which maps to `main.ts:3`).
fn capture_json() -> Value {
    let frame = json!({"functionName": "main", "scriptId": "1", "url": "main.js", "lineNumber": 12, "columnNumber": 0});
    json!({
        "nodes": [{"id": 1, "callFrame": frame}],
        "$vscode": {"locations": [{
            "callFrame": frame,
            "locations": [{"lineNumber": 12, "columnNumber": 0, "source": {"name": "main.js", "path": "main.js"}}],
        }]},
    })
}

fn capture_event(base: &str, data: &Value) -> Value {
    json!({
        "type": "ProfilerCapture",
        "capture_base_path": base,
        "capture_data": beacon_debugger::replay::base64_encode(data.to_string().as_bytes()),
    })
}

#[derive(Default)]
struct StatLog(Mutex<Vec<String>>);
impl beacon_debugger::stats::StatsListener for StatLog {
    fn on_stat_updated(&self, s: &beacon_debugger::stats::StatData) {
        self.0
            .lock()
            .unwrap()
            .push(format!("{}@{}", s.full_id, s.tick));
    }
    fn on_schema_received(&self, d: &[beacon_debugger::diagnostics::DiagnosticsTabDescriptor]) {
        self.0.lock().unwrap().push(format!("schema:{}", d.len()));
    }
}

#[test]
fn stat_events_reach_the_session_provider() {
    let rec = Rec::new();
    let schema = vec![
        json!({"name": "T", "stat_group_id": "g", "data_source": "server", "display_type": "table", "later": 1}),
    ];
    let (s, game, _) = attach(
        MockConfig {
            version: 9,
            schema: Some(schema),
            ..MockConfig::default()
        },
        &rec,
        |_| {},
    );
    rec.wait(|e| matches!(e, Event::Schema(d) if d.len() == 1))
        .unwrap();
    // a listener added after the schema gets the cached one
    let log = Arc::new(StatLog::default());
    s.stats().add_listener(log.clone());
    assert_eq!(*log.0.lock().unwrap(), ["schema:1"]);
    assert_eq!(s.stats().schema()[0].extra["later"], 1);
    game.send_event(json!({"type": "StatEvent2", "tick": 7, "stats": [
        {"name": "server", "children": [{"name": "mem", "values": [1]}]},
    ]}));
    // sparse events do not disturb the reader
    game.send_event(json!({"type": "StatEvent2", "tick": 8}));
    rec.wait(|e| matches!(e, Event::Stats(v) if v["tick"] == 8))
        .unwrap();
    assert_eq!(
        *log.0.lock().unwrap(),
        ["schema:1", "server@7", "server_mem@7"]
    );
    game.close();
    rec.wait(|e| matches!(e, Event::Terminated { .. })).unwrap();
    assert!(log.0.lock().unwrap().contains(&"schema:0".to_string()));
    s.close();
}

#[test]
fn captures_go_only_into_the_requested_folder() {
    let d = tempfile::tempdir().unwrap();
    let wanted = d.path().join("wanted");
    let evil = d.path().join("evil");
    std::fs::create_dir(&evil).unwrap();
    let data = capture_json();
    let rec = Rec::new();
    let (s, game, _) = attach(
        MockConfig {
            version: 8,
            ..MockConfig::default()
        },
        &rec,
        |c| {
            c.local_root = fixtures();
            c.source_map_root = Some(fixtures().join("out"));
            c.working_dir = d.path().to_owned();
        },
    );
    // no request yet: a capture is ignored, nothing is written anywhere
    game.send_event(capture_event(evil.to_str().unwrap(), &data));
    rec.wait(|e| matches!(e, Event::Notification { message, .. } if message.contains("no captures folder")))
        .unwrap();
    assert_eq!(std::fs::read_dir(&evil).unwrap().count(), 0);
    assert!(!wanted.exists());
    // the game names another folder than the one asked for: the asked one is used
    s.stop_profiler(wanted.to_str().unwrap()).unwrap();
    game.send_event(capture_event(evil.to_str().unwrap(), &data));
    let Some(Event::ProfilerCapture(files)) = rec.wait(|e| matches!(e, Event::ProfilerCapture(_)))
    else {
        unreachable!()
    };
    let wanted = dunce::canonicalize(&wanted).unwrap();
    let (js, ts) = (
        files.js_path.unwrap(),
        files.ts_path.expect("mapped through the esbuild maps"),
    );
    assert_eq!(js.parent(), Some(wanted.as_path()));
    assert_eq!(ts.parent(), Some(wanted.as_path()));
    let name = |p: &std::path::Path| p.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name(&js).starts_with("Capture_") && name(&js).ends_with("_JS.cpuprofile"),
        "{js:?}"
    );
    assert!(name(&ts).ends_with("_TS.cpuprofile"), "{ts:?}");
    assert_eq!(
        std::fs::read_dir(&evil).unwrap().count(),
        0,
        "the game's folder is never written"
    );
    assert!(rec.events().iter().any(
        |e| matches!(e, Event::Output { text, .. } if text.contains("another capture folder"))
    ));
    let ts_json: Value = serde_json::from_str(&std::fs::read_to_string(&ts).unwrap()).unwrap();
    assert_eq!(ts_json["nodes"][0]["callFrame"]["lineNumber"], 3);
    assert!(
        ts_json["nodes"][0]["callFrame"]["url"]
            .as_str()
            .unwrap()
            .ends_with("main.ts")
    );
    assert_eq!(std::fs::read_dir(&wanted).unwrap().count(), 2);
    // the request is used up: another capture is not written
    assert_eq!(s.captures_folder(), None);
    game.send_event(capture_event(wanted.to_str().unwrap(), &data));
    game.send_event(json!({"type": "NotificationEvent", "message": "after", "logLevel": 1}));
    rec.wait(|e| matches!(e, Event::Notification { message, .. } if message == "after"))
        .unwrap();
    assert_eq!(std::fs::read_dir(&wanted).unwrap().count(), 2);
    s.close();
}

#[test]
fn captures_use_module_mapping_maps() {
    // a mapped module is looked up in the maps next to its mapped file, by that file's name
    let d = tempfile::tempdir().unwrap();
    let out = d.path().join("caps");
    let rec = Rec::new();
    let (s, game, _) = attach(
        MockConfig {
            version: 8,
            ..MockConfig::default()
        },
        &rec,
        |c| {
            c.local_root = fixtures();
            c.source_map_root = Some(fixtures().join("nowhere"));
            c.module_mapping.insert(
                "@mod/main.js".into(),
                fixtures()
                    .join("out/main.js")
                    .to_string_lossy()
                    .into_owned(),
            );
        },
    );
    let mut data = capture_json();
    data["$vscode"]["locations"][0]["callFrame"]["url"] = json!("@mod/main.js");
    s.stop_profiler(out.to_str().unwrap()).unwrap();
    game.send_event(capture_event(out.to_str().unwrap(), &data));
    let Some(Event::ProfilerCapture(files)) = rec.wait(|e| matches!(e, Event::ProfilerCapture(_)))
    else {
        unreachable!()
    };
    assert!(files.ts_path.is_some(), "{files:?}");
    s.close();
}

fn command_texts(game: &MockGame) -> Vec<String> {
    game.received()
        .iter()
        .filter(|m| m["type"] == "minecraftCommand")
        .filter_map(|m| {
            m["command"]["command"]
                .as_str()
                .or_else(|| m["command"].as_str())
                .map(str::to_owned)
        })
        .collect()
}

fn wait_commands(game: &MockGame, n: usize) -> Vec<String> {
    let end = Instant::now() + T;
    loop {
        let c = command_texts(game);
        if c.len() >= n || Instant::now() > end {
            return c;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_burst_of_source_changes_reloads_once() {
    let d = tempfile::tempdir().unwrap();
    let scripts = d.path().join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("main.js"), "0").unwrap();
    let rec = Rec::new();
    let (s, game, _) = attach(
        MockConfig {
            version: 8,
            ..MockConfig::default()
        },
        &rec,
        |c| {
            c.local_root = scripts.clone();
            c.working_dir = d.path().to_owned();
            c.reload = beacon_debugger::reload::ReloadOptions {
                enabled: true,
                delay_ms: 250,
                glob: None,
            };
        },
    );
    // let the watcher settle, then rewrite the file ten times in a burst
    std::thread::sleep(Duration::from_millis(300));
    for i in 1..=10 {
        std::fs::write(scripts.join("main.js"), format!("{i}")).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
    let got = wait_commands(&game, 2);
    assert_eq!(got, ["say §aPerforming Auto-Reload", "reload"]);
    // and nothing more for a while: one reload for the whole burst
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(command_texts(&game).len(), 2);
    // a file that is not .js is not a source change
    std::fs::write(scripts.join("notes.txt"), "x").unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(command_texts(&game).len(), 2);
    // a later change reloads again
    std::fs::write(scripts.join("main.js"), "later").unwrap();
    assert_eq!(wait_commands(&game, 4).len(), 4);
    s.close();
}

#[test]
fn reload_glob_and_old_protocols() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("watched")).unwrap();
    std::fs::create_dir_all(d.path().join("other")).unwrap();
    let reload = || beacon_debugger::reload::ReloadOptions {
        enabled: true,
        delay_ms: 50,
        glob: Some("watched/**/*.txt".into()),
    };
    // glob relative to the project root; unrelated files do not count
    let rec = Rec::new();
    let (s, game, _) = attach(
        MockConfig {
            version: 8,
            ..MockConfig::default()
        },
        &rec,
        |c| {
            c.working_dir = d.path().to_owned();
            c.reload = reload();
        },
    );
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(d.path().join("other/a.txt"), "x").unwrap();
    std::fs::write(d.path().join("watched/a.js"), "x").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(command_texts(&game).is_empty());
    std::fs::write(d.path().join("watched/a.txt"), "x").unwrap();
    assert_eq!(
        wait_commands(&game, 2),
        ["say §aPerforming Auto-Reload", "reload"]
    );
    s.close();
    // protocol 3 has no commands: the change is noticed, nothing is sent
    let rec = Rec::new();
    let (s, game, _) = attach(
        MockConfig {
            version: 3,
            ..MockConfig::default()
        },
        &rec,
        |c| {
            c.working_dir = d.path().to_owned();
            c.reload = reload();
        },
    );
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(d.path().join("watched/b.txt"), "x").unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert!(command_texts(&game).is_empty());
    s.close();
}

#[test]
fn a_failed_stop_request_expects_no_capture() {
    // never attached: the send fails, so no folder is remembered
    let s = Session::new(Rec::new());
    assert!(s.stop_profiler("somewhere").is_err());
    assert_eq!(s.captures_folder(), None);
}
