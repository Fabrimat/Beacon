//! The desktop app's Debug screen core (`AppCore::debug_*`) against the mock game: both attach
//! modes, prompts, commands, the profiler, batched stats, schema and tabs, debugger requests,
//! exports, replays, and that a detach frees everything.
//!
//! No daemon is involved, so this is a normal harness (tests run in parallel; every game and
//! every listening socket is on an ephemeral loopback port).

use beacon_debugger::mock::{MockCapture, MockConfig, MockGame};
use beacon_debugger::replay::{Encoding, ReplayWriter, base64_encode};
use beacon_engine::debug::Mode;
use beacon_serve::app::{AppCore, AttachRequest, DebugState, Emit, TrendRowIn, events};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const T: Duration = Duration::from_secs(10);
const P1: &str = "11111111-2222-3333-4444-555555555555";
const P2: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

/// Collects every emitted event; tests wait for the ones they expect.
#[derive(Default)]
struct Rec {
    log: Mutex<Vec<(String, Value)>>,
    cv: Condvar,
}

impl Rec {
    fn emit(self: &Arc<Self>) -> Emit {
        let me = self.clone();
        Arc::new(move |name, payload| {
            me.log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((name.to_owned(), payload));
            me.cv.notify_all();
        })
    }

    fn all(&self, name: &str) -> Vec<Value> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
            .collect()
    }

    fn wait(&self, name: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + T;
        let mut g = self.log.lock().unwrap();
        loop {
            if let Some((_, v)) = g.iter().find(|(n, v)| n == name && pred(v)) {
                return v.clone();
            }
            let now = Instant::now();
            assert!(now < end, "no {name} event matched; got {:?}", *g);
            g = self.cv.wait_timeout(g, end - now).unwrap().0;
        }
    }

    fn wait_state(&self, state: &str) {
        self.wait(events::DEBUG_STATUS, |v| v["state"] == state);
    }
}

fn core() -> AppCore {
    AppCore::new(PathBuf::from("beacon"))
}

fn connect_req(game: &MockGame) -> AttachRequest {
    AttachRequest {
        mode: Some(Mode::Connect),
        host: Some("127.0.0.1".into()),
        port: Some(game.port()),
        ..AttachRequest::default()
    }
}

fn listen_req() -> AttachRequest {
    AttachRequest {
        mode: Some(Mode::Listen),
        listen_address: Some("127.0.0.1".into()),
        port: Some(0),
        ..AttachRequest::default()
    }
}

fn game(cfg: MockConfig) -> MockGame {
    MockGame::listen(cfg, "127.0.0.1:0").unwrap()
}

fn v(version: i64) -> MockConfig {
    MockConfig {
        version,
        ..MockConfig::default()
    }
}

fn wait_until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + T;
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn types(g: &MockGame) -> Vec<String> {
    g.received()
        .iter()
        .map(|m| m["type"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn nothing_exists_before_an_attach() {
    let c = core();
    let s = c.debug_status();
    assert_eq!(s.state, DebugState::None);
    assert!(!s.active);
    assert!(
        c.debug_command("say hi")
            .is_err_and(|e| e.message.contains("No active"))
    );
    assert!(c.debug_tabs("live").unwrap().len() >= 14, "built-in tabs");
}

#[test]
fn connect_mode_attaches_and_lets_the_game_run() {
    let g = game(v(11));
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    rec.wait_state("connected");
    let s = c.debug_status();
    assert_eq!(s.state, DebugState::Connected);
    assert_eq!(s.version, 11);
    assert!(s.capabilities.supports_commands && s.capabilities.supports_profiler);
    assert_eq!(s.target.as_deref(), Some(P1));
    // the app has nothing to configure: the game is resumed after the handshake
    g.wait_for(T, |m| m["type"] == "resume").expect("resume");
    // an attach while attached replaces the session
    let g2 = game(v(6));
    c.debug_attach(connect_req(&g2), rec.emit()).unwrap();
    assert!(g.wait_closed(T), "the first session was closed");
    c.debug_disconnect();
}

#[test]
fn listen_mode_is_disconnected_until_the_game_connects() {
    let rec = Arc::new(Rec::default());
    let c = core();
    let st = c.debug_attach(listen_req(), rec.emit()).unwrap();
    assert_eq!(st.state, DebugState::Listening);
    assert!(st.active);
    let port = st.port.expect("bound port");
    assert_ne!(port, 0);
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    assert_eq!(c.debug_status().state, DebugState::Listening);
    let g = MockGame::connect(v(8), addr, T).unwrap();
    rec.wait_state("connected");
    assert_eq!(c.debug_status().version, 8);
    c.debug_disconnect();
    assert!(g.wait_closed(T));
    rec.wait_state("none");
}

#[test]
fn a_dead_port_is_an_error_not_a_session() {
    let rec = Arc::new(Rec::default());
    let c = core();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let err = c
        .debug_attach(
            AttachRequest {
                mode: Some(Mode::Connect),
                host: Some("127.0.0.1".into()),
                port: Some(port),
                ..AttachRequest::default()
            },
            rec.emit(),
        )
        .unwrap_err();
    assert!(err.message.contains("Failed to attach"), "{}", err.message);
    assert_eq!(c.debug_status().state, DebugState::None);
}

#[test]
fn the_passcode_prompt_round_trips() {
    let g = game(MockConfig {
        version: 6,
        require_passcode: true,
        passcode: Some("s3cret".into()),
        ..MockConfig::default()
    });
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    let p = rec.wait(events::DEBUG_PROMPT, |p| p["kind"] == "passcode");
    let id = p["id"].as_u64().unwrap();
    c.debug_prompt_answer(id, Some("s3cret".into())).unwrap();
    rec.wait(events::DEBUG_PROMPT, |p| {
        p["kind"] == "closed" && p["id"] == id
    });
    rec.wait_state("connected");
    // an answered prompt cannot be answered again
    assert!(c.debug_prompt_answer(id, Some("x".into())).is_err());
    c.debug_disconnect();
}

#[test]
fn the_target_prompt_accepts_only_a_listed_add_on() {
    let g = game(MockConfig {
        version: 6,
        plugins: vec![
            ("One".into(), P1.into()),
            ("Two <b>x</b>".into(), P2.into()),
        ],
        ..MockConfig::default()
    });
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    let p = rec.wait(events::DEBUG_PROMPT, |p| p["kind"] == "target");
    assert_eq!(p["plugins"].as_array().unwrap().len(), 2);
    assert_eq!(p["plugins"][1]["moduleUuid"], P2);
    let id = p["id"].as_u64().unwrap();
    let wrong = c.debug_prompt_answer(id, Some("ffffffff-0000-0000-0000-000000000000".into()));
    assert!(wrong.is_err(), "not a listed add-on");
    // still open after the refusal
    c.debug_prompt_answer(id, Some(P2.into())).unwrap();
    rec.wait_state("connected");
    assert_eq!(c.debug_status().target.as_deref(), Some(P2));
    c.debug_disconnect();
}

#[test]
fn an_unanswered_prompt_times_out_and_cancel_ends_the_wait() {
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_set_prompt_timeout(Duration::from_millis(150));
    let g = game(MockConfig {
        version: 6,
        require_passcode: true,
        passcode: Some("x".into()),
        ..MockConfig::default()
    });
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    let p = rec.wait(events::DEBUG_PROMPT, |p| p["kind"] == "passcode");
    // nobody answers: the dialog is closed by the timeout and the session ends
    rec.wait(events::DEBUG_PROMPT, |q| {
        q["kind"] == "closed" && q["id"] == p["id"]
    });
    rec.wait_state("none");

    // cancel: an answer of None ends the wait at once
    c.debug_set_prompt_timeout(Duration::from_secs(60));
    let g2 = game(MockConfig {
        version: 6,
        require_passcode: true,
        passcode: Some("x".into()),
        ..MockConfig::default()
    });
    let rec2 = Arc::new(Rec::default());
    c.debug_attach(connect_req(&g2), rec2.emit()).unwrap();
    let p = rec2.wait(events::DEBUG_PROMPT, |p| p["kind"] == "passcode");
    c.debug_prompt_answer(p["id"].as_u64().unwrap(), None)
        .unwrap();
    rec2.wait_state("none");
    // a detach while a prompt is open cancels it (no 60 s wait)
    let g3 = game(MockConfig {
        version: 6,
        require_passcode: true,
        passcode: Some("x".into()),
        ..MockConfig::default()
    });
    let rec3 = Arc::new(Rec::default());
    c.debug_attach(connect_req(&g3), rec3.emit()).unwrap();
    let p = rec3.wait(events::DEBUG_PROMPT, |p| p["kind"] == "passcode");
    let t0 = Instant::now();
    c.debug_disconnect();
    assert!(t0.elapsed() < Duration::from_secs(5));
    rec3.wait(events::DEBUG_PROMPT, |q| {
        q["kind"] == "closed" && q["id"] == p["id"]
    });
}

#[test]
fn commands_and_reload_reach_the_game() {
    let g = game(v(8));
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    rec.wait_state("connected");
    c.debug_command("/say hello").unwrap();
    c.debug_command("  time set day ").unwrap();
    assert!(c.debug_command("   ").is_err());
    assert!(c.debug_command("/").is_err());
    c.debug_reload().unwrap();
    wait_until("the commands", || {
        g.received()
            .iter()
            .filter(|m| m["type"] == "minecraftCommand")
            .count()
            == 4
    });
    let cmds: Vec<String> = g
        .received()
        .iter()
        .filter(|m| m["type"] == "minecraftCommand")
        .map(|m| m["command"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        cmds,
        [
            "say hello",
            "time set day",
            "say §aPerforming Auto-Reload",
            "reload"
        ]
    );
    c.debug_disconnect();
}

#[test]
fn an_old_game_cannot_run_commands_or_profile() {
    let g = game(v(3));
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    rec.wait_state("connected");
    assert!(c.debug_command("say hi").is_err());
    assert!(c.debug_reload().is_err());
    assert!(c.debug_profiler_start().is_err());
    assert!(c.debug_profiler_stop(None, Some("x".into())).is_err());
    c.debug_disconnect();
}

fn project() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn capture_data() -> String {
    let frame = json!({"functionName": "main", "scriptId": "1", "url": "main.js", "lineNumber": 12, "columnNumber": 0});
    let profile = json!({"nodes": [{"id": 1, "callFrame": frame}]});
    base64_encode(profile.to_string().as_bytes())
}

#[test]
fn a_profiler_capture_is_written_into_the_project_and_listed() {
    let g = game(MockConfig {
        version: 8,
        capture: Some(MockCapture {
            data: capture_data(),
            base_path: None,
        }),
        ..MockConfig::default()
    });
    let rec = Arc::new(Rec::default());
    let p = project();
    std::fs::write(p.path().join("config.json"), "{}").unwrap();
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    rec.wait_state("connected");
    c.debug_profiler_start().unwrap();
    g.wait_for(T, |m| m["type"] == "startProfiler")
        .expect("start");
    let dir = c
        .debug_profiler_stop(Some(p.path().to_path_buf()), None)
        .unwrap();
    assert!(Path::new(&dir).ends_with(".beacon/profiles") || dir.contains("profiles"));
    let ev = rec.wait(events::DEBUG_PROFILER, |_| true);
    let js = ev["jsPath"].as_str().unwrap();
    assert!(Path::new(js).is_file(), "{js}");
    assert!(Path::new(js).starts_with(Path::new(&dir)));
    let list = c
        .debug_captures(Some(p.path().to_path_buf()), None)
        .unwrap();
    assert_eq!(list.files.len(), 1, "{list:?}");
    assert!(list.files[0].name.ends_with(".cpuprofile"));
    assert_eq!(
        Path::new(&list.files[0].path),
        Path::new(&list.dir).join(&list.files[0].name)
    );
    // only plain capture names are deleted
    for bad in ["../x.cpuprofile", "a/b.cpuprofile", "notes.txt"] {
        assert!(
            c.debug_capture_delete(Some(p.path().to_path_buf()), None, bad)
                .is_err(),
            "{bad}"
        );
    }
    c.debug_capture_delete(Some(p.path().to_path_buf()), None, &list.files[0].name)
        .unwrap();
    assert!(
        c.debug_captures(Some(p.path().to_path_buf()), None)
            .unwrap()
            .files
            .is_empty()
    );
    // an explicit folder, relative to the project
    let d2 = c
        .debug_captures(Some(p.path().to_path_buf()), Some("mine".into()))
        .unwrap();
    assert!(d2.dir.ends_with("mine") && d2.files.is_empty());
    c.debug_disconnect();
}

fn stat_event(tick: i64, v: f64) -> Value {
    json!({"type": "StatEvent2", "tick": tick, "stats": [
        {"name": "packets", "children": [
            {"name": "received", "values": [v]},
            {"name": "<i>bad\u{1b}[31m name</i>", "values": ["x\u{7}y"]},
        ]},
    ]})
}

#[test]
fn stats_arrive_batched_and_sanitized_with_the_schema_and_tabs() {
    let schema = vec![
        json!({"name": "Mine", "stat_group_id": "grp", "data_source": "server", "display_type": "line_chart", "title": "A", "tick_range": 100}),
        json!({"name": "Mine", "stat_group_id": "grp2", "data_source": "client", "display_type": "table"}),
        json!({"name": "Empty", "stat_group_id": "e", "data_source": "server", "display_type": "table", "is_empty_tab": true}),
        // replaces the built-in tab of that name
        json!({"name": "World", "stat_group_id": "entities", "data_source": "server", "display_type": "line_chart"}),
    ];
    let n = 60;
    let g = game(MockConfig {
        version: 11,
        schema: Some(schema),
        stat_events: (0..n).map(|t| stat_event(t, t as f64)).collect(),
        ..MockConfig::default()
    });
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    let count = || {
        rec.all(events::DEBUG_STATS)
            .iter()
            .map(|b| b["events"].as_array().unwrap().len())
            .sum::<usize>()
    };
    wait_until("every update", || count() >= 3 * n as usize);
    let batches = rec.all(events::DEBUG_STATS);
    assert!(
        batches.len() < n as usize,
        "{} batches for {n} messages: not batched",
        batches.len()
    );
    assert!(batches.iter().all(|b| b["view"] == "live"));
    let all: Vec<Value> = batches
        .iter()
        .flat_map(|b| b["events"].as_array().unwrap().clone())
        .collect();
    let bad = all
        .iter()
        .find(|e| e["name"].as_str().unwrap().contains("bad"))
        .unwrap();
    assert_eq!(bad["name"], "<i>bad name</i>");
    // ANSI escapes and controls are removed, markup is left as text
    assert!(!bad["name"].as_str().unwrap().contains('\u{1b}'));
    assert_eq!(bad["values"][0], "xy");
    let rcv = all
        .iter()
        .find(|e| e["full_id"] == "packets_received")
        .expect("received");
    assert_eq!(rcv["group"], "packets");
    assert_eq!(rcv["id"], "received");

    // schema event: merged tabs, built-ins replaced or extended, several views in one tab
    let ev = rec.wait(events::DEBUG_SCHEMA, |s| {
        !s["tabs"].as_array().unwrap().is_empty()
    });
    let tabs = ev["tabs"].as_array().unwrap();
    let find = |n: &str| tabs.iter().find(|t| t["name"] == n).unwrap().clone();
    let mine = find("Mine");
    assert_eq!(mine["kind"], "dynamic");
    assert_eq!(mine["descriptors"].as_array().unwrap().len(), 2);
    assert_eq!(mine["collector_names"], json!(["grp", "grp2"]));
    assert_eq!(find("World")["kind"], "dynamic");
    assert_eq!(find("Empty")["descriptors"][0]["is_empty_tab"], true);
    assert_eq!(find("Server - Memory")["kind"], "prefab");
    let names: Vec<&str> = tabs.iter().map(|t| t["name"].as_str().unwrap()).collect();
    let mut sorted = names.clone();
    sorted.sort_by_key(|n| n.to_lowercase());
    assert_eq!(names, sorted, "sorted by name");
    assert_eq!(c.debug_tabs("live").unwrap(), tabs.to_vec());
    c.debug_disconnect();
}

#[test]
fn tab_switches_turn_collectors_on_and_off() {
    let g = game(v(11));
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    rec.wait_state("connected");
    // `packets` is shared by two tabs: on while either is on
    let states: BTreeMap<String, bool> = [
        ("Server - Bandwidth".to_owned(), true),
        ("Server - Packets".to_owned(), false),
        ("World".to_owned(), false),
    ]
    .into();
    c.debug_tabs_sync(states).unwrap();
    // one message for the collectors to switch on, one for those to switch off
    wait_until("sync", || {
        types(&g)
            .iter()
            .filter(|t| *t == "diagnostics-set-active")
            .count()
            == 2
    });
    let msgs: Vec<Value> = g
        .received()
        .into_iter()
        .filter(|m| m["type"] == "diagnostics-set-active")
        .collect();
    let on = msgs.iter().find(|m| m["active"] == true).unwrap();
    assert_eq!(on["collector_names"], json!(["packets"]));
    let off = msgs.iter().find(|m| m["active"] == false).unwrap();
    let off_names = off["collector_names"].as_array().unwrap();
    assert!(off_names.contains(&json!("entities")) && !off_names.contains(&json!("packets")));

    // turning Bandwidth off keeps nothing on; turning Packets on first keeps `packets` on
    c.debug_tab_active("Server - Packets", true).unwrap();
    c.debug_tab_active("Server - Bandwidth", false).unwrap();
    wait_until("toggles", || {
        g.received()
            .iter()
            .filter(|m| m["type"] == "diagnostics-set-active")
            .count()
            >= 3
    });
    let last: Vec<Value> = g
        .received()
        .into_iter()
        .filter(|m| m["type"] == "diagnostics-set-active")
        .collect();
    // Bandwidth's only collector (`packets`) is still needed by Packets: no off message for it
    assert!(
        last.iter()
            .skip(2)
            .all(|m| !(m["active"] == false && m["collector_names"] == json!(["packets"])))
    );
    assert!(c.debug_tab_active("No such tab", true).is_err());
    c.debug_disconnect();
}

#[test]
fn tabs_are_found_by_the_names_the_webview_was_given() {
    // a game's tab name with a control character reaches the webview cleaned, and comes back so
    let schema = vec![
        json!({"name": "Ti\u{7}b", "stat_group_id": "grp", "data_source": "server", "display_type": "table"}),
    ];
    let g = game(MockConfig {
        schema: Some(schema),
        ..v(11)
    });
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    let ev = rec.wait(events::DEBUG_SCHEMA, |s| {
        !s["tabs"].as_array().unwrap().is_empty()
    });
    assert!(
        ev["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "Tib")
    );
    c.debug_tab_active("Tib", true).unwrap();
    let m = g
        .wait_for(T, |m| m["type"] == "diagnostics-set-active")
        .expect("the collector is switched on");
    assert_eq!(m["collector_names"], json!(["grp"]));
    let on: BTreeMap<String, bool> = [("Tib".to_owned(), false)].into();
    c.debug_tabs_sync(on).unwrap();
    c.debug_disconnect();
}

#[test]
fn debugger_requests_are_checked_and_answered() {
    let mut cfg = v(11);
    cfg.debugger_responses
        .insert("Start Entity System Profiler".into(), Ok(json!(5)));
    cfg.debugger_responses.insert(
        "Stop Entity System Profiler".into(),
        Err("nothing is running".into()),
    );
    let g = game(cfg);
    let rec = Arc::new(Rec::default());
    let c = core();
    assert!(
        c.debug_request("Start CPU Profiler", None).is_err(),
        "no session"
    );
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    rec.wait_state("connected");
    let ok = c
        .debug_request(
            "Start Entity System Profiler",
            Some(json!({"target": "server"})),
        )
        .unwrap();
    assert_eq!(ok.status, "ok");
    assert_eq!(ok.response.unwrap()["args"], 5);
    let fail = c
        .debug_request("Stop Entity System Profiler", None)
        .unwrap();
    assert_eq!(fail.status, "failure");
    assert_eq!(fail.error.as_deref(), Some("nothing is running"));
    // not one of the tabs' requests: never forwarded
    assert!(c.debug_request("Delete Everything", None).is_err());
    c.debug_disconnect();
}

#[test]
fn game_output_is_sanitized_and_notifications_are_marked() {
    let g = game(v(8));
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    rec.wait_state("connected");
    g.send_event(json!({"type": "PrintEvent", "message": "\u{1b}[31mred\u{1b}[0m <img src=x onerror=1>\u{7}", "logLevel": 3}));
    g.send_event(json!({"type": "NotificationEvent", "message": "hello", "logLevel": 2}));
    let out = rec.wait(events::DEBUG_OUTPUT, |o| {
        o["kind"] == "output" && o["level"] == "error"
    });
    assert_eq!(
        out["text"].as_str().unwrap().trim(),
        "red <img src=x onerror=1>"
    );
    let n = rec.wait(events::DEBUG_OUTPUT, |o| o["text"] == "hello");
    assert_eq!(
        (n["kind"].as_str(), n["level"].as_str()),
        (Some("notification"), Some("warn"))
    );
    c.debug_disconnect();
}

#[test]
fn a_detach_frees_the_session() {
    let g = game(v(11));
    let rec = Arc::new(Rec::default());
    let emit = rec.emit();
    let c = core();
    c.debug_attach(connect_req(&g), emit.clone()).unwrap();
    rec.wait_state("connected");
    assert!(
        Arc::strong_count(&emit) > 1,
        "the session holds the emitter"
    );
    assert_eq!(c.debug_disconnect().state, DebugState::None);
    assert!(g.wait_closed(T), "the socket is closed");
    // every thread and listener that held the emitter is gone
    wait_until("the emitter to be released", || {
        Arc::strong_count(&emit) == 1
    });
    assert_eq!(c.debug_status().state, DebugState::None);
    assert!(c.debug_command("say hi").is_err());
    // and a session that ended on its own is dropped by the next status
    let g2 = game(v(11));
    let rec2 = Arc::new(Rec::default());
    let emit2 = rec2.emit();
    c.debug_attach(connect_req(&g2), emit2.clone()).unwrap();
    rec2.wait_state("connected");
    g2.close();
    rec2.wait_state("none");
    wait_until("the ended session to be dropped", || {
        c.debug_status();
        Arc::strong_count(&emit2) == 1
    });
}

fn write_replay(dir: &Path, name: &str, ticks: i64) -> PathBuf {
    let p = dir.join(name);
    let f = std::fs::File::create(&p).unwrap();
    let mut w = ReplayWriter::new(f, Encoding::Utf8).unwrap();
    for t in 0..ticks {
        w.write_event(&stat_event(t, t as f64)).unwrap();
    }
    w.finish().unwrap();
    p
}

#[test]
fn a_replay_opens_paused_and_has_its_controls() {
    let d = tempfile::tempdir().unwrap();
    let f = write_replay(d.path(), "run.mcstats", 400);
    let rec = Arc::new(Rec::default());
    let c = core();
    let o = c
        .debug_replay_open(f.to_str().unwrap(), rec.emit())
        .unwrap();
    assert!(o.paused && !o.reused);
    assert_eq!(o.speed, 20.0);
    assert_eq!(o.name, "run.mcstats");
    // nothing plays before resume
    std::thread::sleep(Duration::from_millis(100));
    assert!(rec.all(events::DEBUG_STATS).is_empty());
    // the first resume starts the stream (and, as upstream's start, resets the speed)
    c.debug_replay_control(&o.id, "resume", None).unwrap();
    rec.wait(events::DEBUG_REPLAY, |e| {
        e["kind"] == "paused" && e["value"] == false
    });
    c.debug_replay_control(&o.id, "speed", Some("160".into()))
        .unwrap();
    rec.wait(events::DEBUG_REPLAY, |e| {
        e["kind"] == "speed" && e["value"] == 160.0
    });
    let b = rec.wait(events::DEBUG_STATS, |_| true);
    assert_eq!(b["view"], o.id.as_str());
    c.debug_replay_control(&o.id, "pause", None).unwrap();
    rec.wait(events::DEBUG_REPLAY, |e| {
        e["kind"] == "paused" && e["value"] == true
    });
    // slower halves, faster doubles, both clamped to 5..=160
    c.debug_replay_control(&o.id, "slower", None).unwrap();
    rec.wait(events::DEBUG_REPLAY, |e| {
        e["kind"] == "speed" && e["value"] == 80.0
    });
    c.debug_replay_control(&o.id, "faster", None).unwrap();
    c.debug_replay_control(&o.id, "faster", None).unwrap();
    c.debug_replay_control(&o.id, "speed", Some("1".into()))
        .unwrap();
    rec.wait(events::DEBUG_REPLAY, |e| {
        e["kind"] == "speed" && e["value"] == 5.0
    });
    assert!(c.debug_replay_control(&o.id, "explode", None).is_err());
    // restart: the view is reset
    c.debug_replay_control(&o.id, "restart", None).unwrap();
    rec.wait(events::DEBUG_REPLAY, |e| e["kind"] == "stopped");
    // the rate went back to the default, and the view is told (it was 5 hz)
    wait_until("the reset speed", || {
        rec.all(events::DEBUG_REPLAY)
            .iter()
            .filter(|e| e["kind"] == "speed" && e["value"] == 20.0)
            .count()
            >= 2
    });
    // one view per file
    let again = c
        .debug_replay_open(f.to_str().unwrap(), rec.emit())
        .unwrap();
    assert!(again.reused);
    assert_eq!(again.id, o.id);
    c.debug_replay_close(&o.id).unwrap();
    assert!(c.debug_replay_control(&o.id, "resume", None).is_err());
    // closing the live view is a no-op; no session was ever made
    assert_eq!(c.debug_status().state, DebugState::None);
}

#[test]
fn replay_paths_are_validated_and_several_can_be_open() {
    let d = tempfile::tempdir().unwrap();
    let rec = Arc::new(Rec::default());
    let c = core();
    assert!(
        c.debug_replay_open("/definitely/not/here.mcstats", rec.emit())
            .is_err()
    );
    assert!(
        c.debug_replay_open(d.path().to_str().unwrap(), rec.emit())
            .is_err(),
        "a folder"
    );
    let a = write_replay(d.path(), "a.mcstats", 3);
    let b = write_replay(d.path(), "b.mcstats", 3);
    let oa = c
        .debug_replay_open(a.to_str().unwrap(), rec.emit())
        .unwrap();
    let ob = c
        .debug_replay_open(b.to_str().unwrap(), rec.emit())
        .unwrap();
    assert_ne!(oa.id, ob.id);
    c.debug_replay_control(&oa.id, "resume", None).unwrap();
    rec.wait(events::DEBUG_STATS, |s| s["view"] == oa.id.as_str());
    assert!(
        rec.all(events::DEBUG_STATS)
            .iter()
            .all(|s| s["view"] != ob.id.as_str())
    );
    // the schema and tabs of a replay view
    assert!(c.debug_tabs(&oa.id).unwrap().len() >= 14);
    assert!(c.debug_tabs("nope").is_err());
    c.debug_shutdown();
    assert!(c.debug_tabs(&oa.id).is_err(), "shutdown closed the views");
}

#[test]
fn replay_threads_and_listeners_are_released_on_close() {
    let d = tempfile::tempdir().unwrap();
    let f = write_replay(d.path(), "r.mcstats", 50);
    let rec = Arc::new(Rec::default());
    let emit = rec.emit();
    let c = core();
    let o = c
        .debug_replay_open(f.to_str().unwrap(), emit.clone())
        .unwrap();
    c.debug_replay_control(&o.id, "resume", None).unwrap();
    rec.wait(events::DEBUG_STATS, |_| true);
    c.debug_replay_close(&o.id).unwrap();
    wait_until("the emitter to be released", || {
        Arc::strong_count(&emit) == 1
    });
}

#[test]
fn exports_go_to_the_project_exports_folder_under_beacon_made_names() {
    let p = project();
    std::fs::write(p.path().join("config.json"), "{}").unwrap();
    let c = core();
    let headers = vec!["Name".to_owned(), "Value".to_owned()];
    let rows = vec![vec!["a,b".to_owned(), "say \"hi\"".to_owned()]];
    let path = c
        .debug_export_csv(
            p.path().to_path_buf(),
            "../../Server Memory!",
            headers.clone(),
            rows.clone(),
        )
        .unwrap();
    let path = PathBuf::from(path);
    let canon = std::fs::canonicalize(p.path()).unwrap();
    assert!(
        path.starts_with(canon.join(".beacon").join("exports")),
        "{path:?}"
    );
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("server-memory-") && name.ends_with(".csv"),
        "{name}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "Name,Value\n\"a,b\",\"say \"\"hi\"\"\""
    );
    // the same name in the same second is a new file, never a replacement
    let again = c
        .debug_export_csv(
            p.path().to_path_buf(),
            "../../Server Memory!",
            headers,
            rows,
        )
        .unwrap();
    assert_ne!(PathBuf::from(&again), path);
    assert!(path.is_file() && PathBuf::from(again).is_file());

    let tr = c
        .debug_export_trends(
            p.path().to_path_buf(),
            true,
            "ms",
            vec![TrendRowIn {
                group_key: "cow".into(),
                category: "minecraft:cow".into(),
                trend_values: vec![1_000_000.0, 2_000_000.0],
            }],
        )
        .unwrap();
    let body = std::fs::read_to_string(&tr).unwrap();
    assert!(tr.contains("entity-trends-"));
    assert!(body.starts_with("TimingUnit,GroupKey,Category,SampleIndex,ElapsedSeconds,TrendValue\nms,cow,minecraft:cow,0,0,1"));
    assert!(
        c.debug_export_trends(p.path().to_path_buf(), false, "s", vec![])
            .is_err()
    );
    // not a project: refused before the game is asked, nothing created
    for bad in [p.path().join("missing"), project().path().to_path_buf()] {
        assert!(c.debug_export_matrix(bad, "server", false, false).is_err());
    }
    let plain = project();
    assert!(
        c.debug_export_matrix(plain.path().to_path_buf(), "server", false, false)
            .is_err()
    );
    assert!(!plain.path().join(".beacon").exists());
    assert!(
        c.debug_export_csv(
            p.path().to_path_buf(),
            "big",
            vec![],
            vec![vec!["x".repeat(33 << 20)]]
        )
        .is_err()
    );
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if src.is_dir() {
            copy_dir(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

#[test]
fn the_matrix_csv_is_written_byte_for_byte_without_crossing_the_webview() {
    // far over the 16 KiB a game string is cut to on its way to the webview, with CRLF lines
    let csv: String = (0..4000)
        .map(|i| format!("entity {i},system,{i}\r\n"))
        .collect();
    assert!(csv.len() > 64 << 10);
    let mut cfg = v(11);
    cfg.debugger_responses
        .insert("Request CSV Entity System Profiler".into(), Ok(json!(csv)));
    let g = game(cfg);
    let rec = Arc::new(Rec::default());
    let p = project();
    std::fs::write(p.path().join("config.json"), "{}").unwrap();
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    rec.wait_state("connected");
    let out = c
        .debug_export_matrix(p.path().to_path_buf(), "client", true, false)
        .unwrap();
    assert_eq!(out.result.status, "ok");
    // the answer for the banner has no CSV in it
    let shown = out.result.response.unwrap().to_string();
    assert!(!shown.contains("entity 1"), "{shown}");
    let path = PathBuf::from(out.path.expect("written"));
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("entity-system-profiler-")
    );
    assert!(
        path.starts_with(
            std::fs::canonicalize(p.path())
                .unwrap()
                .join(".beacon/exports")
        )
    );
    assert_eq!(std::fs::read(&path).unwrap(), csv.as_bytes());
    // the request carried the target and the grouping
    let sent = g
        .received()
        .into_iter()
        .find(|m| m["type"] == "debuggerRequest" || m.to_string().contains("csvArgs"))
        .expect("the request");
    assert!(
        sent.to_string().contains("\"groupEntities\":true"),
        "{sent}"
    );
    // the generic request command refuses it, and a bad target is an error
    assert!(
        c.debug_request("Request CSV Entity System Profiler", None)
            .is_err()
    );
    assert!(
        c.debug_export_matrix(p.path().to_path_buf(), "nowhere", false, false)
            .is_err()
    );
    c.debug_disconnect();
}

#[test]
fn the_open_project_fills_the_attach_defaults() {
    let p = project();
    let root = p.path().join("proj");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/minimal"),
        &root,
    );
    let rec = Arc::new(Rec::default());
    let c = core();
    // the project's dev target gives the roots and the module UUID; the user's fields win
    let st = c
        .debug_attach(
            AttachRequest {
                root: Some(root.clone()),
                mode: Some(Mode::Listen),
                listen_address: Some("127.0.0.1".into()),
                port: Some(0),
                ..AttachRequest::default()
            },
            rec.emit(),
        )
        .unwrap();
    assert_eq!(st.state, DebugState::Listening);
    c.debug_disconnect();
    // a target that does not exist: a readable error, no session
    let err = c
        .debug_attach(
            AttachRequest {
                root: Some(root),
                beacon_target: Some("nope".into()),
                mode: Some(Mode::Listen),
                port: Some(0),
                ..AttachRequest::default()
            },
            rec.emit(),
        )
        .unwrap_err();
    assert!(err.message.contains("Beacon project"), "{}", err.message);
    assert_eq!(c.debug_status().state, DebugState::None);
}

#[test]
fn statuses_carry_an_increasing_number_so_a_late_one_can_be_dropped() {
    let g = game(v(8));
    let rec = Arc::new(Rec::default());
    let c = core();
    let before = c.debug_status().seq;
    let answer = c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    assert!(answer.seq > before);
    rec.wait_state("connected");
    // the event the handshake sent is newer than the state the attach answered with
    let events: Vec<u64> = rec
        .all(events::DEBUG_STATUS)
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect();
    assert!(events.windows(2).all(|w| w[0] < w[1]), "{events:?}");
    let now = c.debug_status();
    assert!(now.seq > *events.last().unwrap());
    let gone = c.debug_disconnect();
    assert!(gone.seq > now.seq);
    assert!(c.debug_status().seq > gone.seq);
    // the number is in the payload the webview reads
    assert!(serde_json::to_value(&gone).unwrap()["seq"].is_u64());
}

#[test]
fn a_detach_during_the_passcode_prompt_asks_nothing_more() {
    // no passcode given, no target chosen, two add-ons: the handshake would ask twice
    let g = game(MockConfig {
        version: 6,
        require_passcode: true,
        passcode: Some("x".into()),
        plugins: vec![("One".into(), P1.into()), ("Two".into(), P2.into())],
        ..MockConfig::default()
    });
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    rec.wait(events::DEBUG_PROMPT, |p| p["kind"] == "passcode");
    let t0 = Instant::now();
    c.debug_disconnect();
    // `close` waits for the reader a little; a reader stuck in a second prompt would cost 2 s
    assert!(
        t0.elapsed() < Duration::from_millis(1500),
        "{:?}",
        t0.elapsed()
    );
    std::thread::sleep(Duration::from_millis(200));
    let asked: Vec<Value> = rec
        .all(events::DEBUG_PROMPT)
        .into_iter()
        .filter(|p| p["kind"] == "passcode" || p["kind"] == "target")
        .collect();
    assert_eq!(asked.len(), 1, "{asked:?}");
}

#[test]
fn prompt_ids_are_never_reused_across_sessions() {
    let rec = Arc::new(Rec::default());
    let c = core();
    let mut ids = vec![];
    for _ in 0..2 {
        let g = game(MockConfig {
            version: 6,
            require_passcode: true,
            passcode: Some("x".into()),
            ..MockConfig::default()
        });
        c.debug_attach(connect_req(&g), rec.emit()).unwrap();
        let before = rec.all(events::DEBUG_PROMPT).len();
        let p = rec.wait(events::DEBUG_PROMPT, |p| {
            p["kind"] == "passcode" && !ids.contains(&p["id"].as_u64().unwrap())
        });
        ids.push(p["id"].as_u64().unwrap());
        assert!(rec.all(events::DEBUG_PROMPT).len() > before);
        c.debug_disconnect();
    }
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn the_target_answer_is_forwarded_as_the_game_spelled_it() {
    let upper = P2.to_uppercase();
    let g = game(MockConfig {
        version: 6,
        plugins: vec![("One".into(), P1.into()), ("Two".into(), P2.into())],
        ..MockConfig::default()
    });
    let rec = Arc::new(Rec::default());
    let c = core();
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    let p = rec.wait(events::DEBUG_PROMPT, |p| p["kind"] == "target");
    c.debug_prompt_answer(p["id"].as_u64().unwrap(), Some(upper))
        .unwrap();
    rec.wait_state("connected");
    assert_eq!(c.debug_status().target.as_deref(), Some(P2));
    c.debug_disconnect();
}

#[test]
fn captures_need_a_project_and_stay_where_they_are_told() {
    let g = game(v(8));
    let rec = Arc::new(Rec::default());
    let c = core();
    let p = project();
    std::fs::write(p.path().join("config.json"), "{}").unwrap();
    let root = Some(p.path().to_path_buf());
    // no project: nothing is listed, written or deleted, whatever the folder says
    for none in [None, Some(project().path().to_path_buf())] {
        assert!(c.debug_captures(none.clone(), Some("/tmp".into())).is_err());
        assert!(
            c.debug_capture_delete(none.clone(), None, "a.cpuprofile")
                .is_err()
        );
    }
    // `..` anywhere, and a root or drive part inside a "relative" folder
    for bad in ["../x", "a/../../x", "..", "/abs/../x"] {
        assert!(
            c.debug_captures(root.clone(), Some(bad.into())).is_err(),
            "{bad}"
        );
    }
    #[cfg(windows)]
    for bad in ["\\x", "C:x"] {
        assert!(
            c.debug_captures(root.clone(), Some(bad.into())).is_err(),
            "{bad}"
        );
    }
    // relative: inside the project; absolute: the user's own folder
    let inside = c.debug_captures(root.clone(), Some("a/b".into())).unwrap();
    assert!(Path::new(&inside.dir).ends_with("a/b"));
    assert!(Path::new(&inside.dir).starts_with(std::fs::canonicalize(p.path()).unwrap()));
    let other = project();
    let abs = c
        .debug_captures(
            root.clone(),
            Some(other.path().to_string_lossy().into_owned()),
        )
        .unwrap();
    assert_eq!(Path::new(&abs.dir), other.path());
    // the profiler stop applies the same rules before asking the game for anything
    c.debug_attach(connect_req(&g), rec.emit()).unwrap();
    rec.wait_state("connected");
    assert!(
        c.debug_profiler_stop(root.clone(), Some("../out".into()))
            .is_err()
    );
    assert!(c.debug_profiler_stop(None, Some("/tmp".into())).is_err());
    c.debug_disconnect();
}

#[cfg(unix)]
#[test]
fn a_linked_beacon_folder_is_not_written_through() {
    let p = project();
    std::fs::write(p.path().join("config.json"), "{}").unwrap();
    let elsewhere = project();
    std::os::unix::fs::symlink(elsewhere.path(), p.path().join(".beacon")).unwrap();
    let c = core();
    assert!(
        c.debug_export_csv(p.path().to_path_buf(), "t", vec!["a".into()], vec![])
            .is_err()
    );
    assert!(
        c.debug_captures(Some(p.path().to_path_buf()), None)
            .is_err()
    );
    assert_eq!(
        std::fs::read_dir(elsewhere.path()).unwrap().count(),
        0,
        "nothing written through the link"
    );
}

#[test]
fn what_the_webview_hands_over_to_export_is_bounded() {
    let p = project();
    std::fs::write(p.path().join("config.json"), "{}").unwrap();
    let c = core();
    let root = p.path().to_path_buf();
    assert!(
        c.debug_export_csv(root.clone(), "t", vec!["h".repeat(5000)], vec![])
            .is_err()
    );
    assert!(
        c.debug_export_csv(root.clone(), "t", vec!["h".into(); 65], vec![])
            .is_err()
    );
    assert!(
        c.debug_export_csv(
            root.clone(),
            "t",
            vec!["h".into()],
            vec![vec!["x".repeat(5000)]]
        )
        .is_err()
    );
    assert!(
        c.debug_export_csv(
            root.clone(),
            "t",
            vec!["h".into()],
            vec![vec!["x".into()]; 200_001]
        )
        .is_err()
    );
    let row = |n: usize| TrendRowIn {
        group_key: "g".into(),
        category: "c".into(),
        trend_values: vec![1.0; n],
    };
    assert!(
        c.debug_export_trends(root.clone(), true, "ns", vec![row(2001)])
            .is_err()
    );
    assert!(
        c.debug_export_trends(root, true, "ns", vec![row(2000)])
            .is_ok()
    );
}
