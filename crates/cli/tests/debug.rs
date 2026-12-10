//! `beacon debug attach` (terminal debugger) scripted through stdin against the mock game, and
//! `beacon debug dap --port 0`.

use beacon_debugger::mock::{MockConfig, MockGame};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const T: Duration = Duration::from_secs(10);

fn attach(dir: &Path, game: &MockGame, extra: &[&str], script: &str) -> Output {
    let port = game.port().to_string();
    let mut c = Command::new(env!("CARGO_BIN_EXE_beacon"));
    c.current_dir(dir)
        .env("BEACON_HOME", dir.join(".home"))
        .args(["debug", "attach", "--host", "127.0.0.1", "--port", &port])
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut ch = c.spawn().unwrap();
    ch.stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    ch.wait_with_output().unwrap()
}

#[test]
fn repl_scripted_commands() {
    let d = tempfile::tempdir().unwrap();
    let mut mock = MockConfig::default().with_stop("main.js", 3);
    mock.stop_on_resume = None;
    mock.version = 5;
    let game = MockGame::listen(mock, "127.0.0.1:0").unwrap();
    let script =
        "help\nexc on\ncmd say hi\n/time set day\nreload\nthreads\nv 7\ne 1+5\nbogus\nc\nq\n";
    let o = attach(d.path(), &game, &[], script);
    let out = String::from_utf8_lossy(&o.stdout);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{out}\n{err}");
    assert!(
        out.contains("attached (protocol 5, target 11111111-2222-3333-4444-555555555555)"),
        "{out}"
    );
    assert!(out.contains("commands:"), "{out}");
    // logged and notified upstream, printed once here
    assert_eq!(out.matches("Failed to find .js files").count(), 1, "{out}");
    assert!(out.contains("count: number = 3"), "{out}");
    assert!(out.contains("list: object = Array(2) [ref 8]"), "{out}");
    assert!(out.contains("= 6"), "{out}");
    assert!(out.contains("error: unknown command `bogus`"), "{out}");
    assert!(err.contains("note: no Beacon dev target resolved"), "{err}");
    assert!(game.wait_closed(T));
    let got = game.received();
    let cmd = |c: &str| json!({"type": "minecraftCommand", "command": {"command": c, "dimension_type": "overworld"}});
    assert_eq!(
        got[1],
        json!({"type": "stopOnException", "stopOnException": true})
    );
    assert_eq!(got[2], cmd("say hi"));
    assert_eq!(got[3], cmd("time set day"));
    assert_eq!(got[4], cmd("reload"));
    assert_eq!(got.last().unwrap(), &json!({"type": "resume"}));
}

#[test]
fn repl_cannot_prompt_on_a_pipe() {
    let d = tempfile::tempdir().unwrap();
    let game = MockGame::listen(
        MockConfig {
            require_passcode: true,
            passcode: Some("pw".into()),
            ..MockConfig::default()
        },
        "127.0.0.1:0",
    )
    .unwrap();
    let o = attach(d.path(), &game, &[], "q\n");
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("pass --passcode"), "{out}");
    // with the passcode it attaches
    let game = MockGame::listen(
        MockConfig {
            require_passcode: true,
            passcode: Some("pw".into()),
            ..MockConfig::default()
        },
        "127.0.0.1:0",
    )
    .unwrap();
    let o = attach(d.path(), &game, &["--passcode", "pw"], "q\n");
    assert_eq!(o.status.code(), Some(0));
    let reply = game
        .wait_for(std::time::Duration::from_secs(5), |m| {
            m["type"] == "protocol"
        })
        .expect("no protocol reply");
    assert_eq!(reply["passcode"], "pw");
}

#[test]
fn repl_attach_failures() {
    let d = tempfile::tempdir().unwrap();
    // no game on the port
    let free = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let o = Command::new(env!("CARGO_BIN_EXE_beacon"))
        .current_dir(d.path())
        .args([
            "debug",
            "attach",
            "--host",
            "127.0.0.1",
            "--port",
            &free.to_string(),
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stdout).contains("Failed to attach debugger"));
    // an explicit target that does not resolve is a usage error
    let o = Command::new(env!("CARGO_BIN_EXE_beacon"))
        .current_dir(d.path())
        .args(["debug", "attach", "--target", "dev"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
}

/// Stops, stack and breakpoints go through source lookups.
#[test]
fn repl_breakpoints_and_stops() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("main.js"), "a\nb\nc\n").unwrap();
    let game =
        MockGame::listen(MockConfig::default().with_stop("main.js", 3), "127.0.0.1:0").unwrap();
    let script = "b main.js:3\nbl\nc\nwait 10\nbt\nf 0\nscopes\nv 7\ne count\nn\nc\nwait 10\nd main.js:3\nq\n";
    let o = attach(d.path(), &game, &["--local-root", "."], script);
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(out.contains("main.js:3 verified"), "{out}");
    assert!(
        out.contains("stopped (breakpoint) thread 1: #0 tick at "),
        "{out}"
    );
    assert!(out.contains("Local ref=7"), "{out}");
    assert!(out.contains("deleted "), "{out}");
}

#[test]
fn dap_over_tcp_prints_its_port() {
    let d = tempfile::tempdir().unwrap();
    let mut ch = Command::new(env!("CARGO_BIN_EXE_beacon"))
        .current_dir(d.path())
        .args(["debug", "dap", "--port", "0"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(ch.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port: u16 = line
        .trim()
        .strip_prefix("DAP_PORT=")
        .unwrap()
        .parse()
        .unwrap();
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let body =
        r#"{"seq":1,"type":"request","command":"initialize","arguments":{"pathFormat":"path"}}"#;
    write!(s, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut r = BufReader::new(s);
    let mut header = String::new();
    r.read_line(&mut header).unwrap();
    assert!(header.starts_with("Content-Length: "), "{header}");
    let _ = ch.kill();
    let _ = ch.wait();
}

#[test]
fn dap_over_stdio() {
    let d = tempfile::tempdir().unwrap();
    let mut ch = Command::new(env!("CARGO_BIN_EXE_beacon"))
        .current_dir(d.path())
        .args(["debug", "dap"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let body = r#"{"seq":1,"type":"request","command":"initialize","arguments":{}}"#;
    let mut w = ch.stdin.take().unwrap();
    write!(w, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    drop(w);
    let o = ch.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(0));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        out.contains("\"supportsConfigurationDoneRequest\":true"),
        "{out}"
    );
}

// ---------------------------------------------------------------------------------------------
// Profiler, stats and request commands of the REPL; reload flags; `beacon debug replay`.
// ---------------------------------------------------------------------------------------------

use beacon_debugger::mock::MockCapture;
use beacon_debugger::replay::{Encoding, ReplayWriter, base64_encode};

#[test]
fn repl_profiler_stats_and_requests() {
    let d = tempfile::tempdir().unwrap();
    let stat = json!({"type": "StatEvent2", "tick": 3, "stats": [{"name": "server", "children": [
        {"name": "tick_ms", "values": [1, 2.5]},
        {"name": "players", "should_aggregate": true, "children": [{"name": "A", "values": [1]}]},
    ]}]});
    let mut mock = MockConfig {
        version: 11,
        stat_events: vec![stat],
        capture: Some(MockCapture {
            data: base64_encode(br#"{"nodes": []}"#),
            base_path: Some("/somewhere/the/game/chose".into()),
        }),
        ..MockConfig::default()
    };
    mock.debugger_responses
        .insert("Start CPU Profiler".into(), Ok(json!(2)));
    mock.debugger_responses
        .insert("Quoted Name".into(), Err("nope".into()));
    let game = MockGame::listen(mock, "127.0.0.1:0").unwrap();
    // the request answer comes after the stat events on the same connection
    let script = "request Start CPU Profiler {\"target\": \"client\"}\n\
                  stats\nstats MEM\nstats tick\nstats on a b\nstats off c\nstats on\n\
                  profile start\nprofile stop caps\nprofiles caps\nprofiles\nprofile bogus\n\
                  request \"Quoted Name\"\nrequest\nrequest X {bad\nq\n";
    let o = attach(d.path(), &game, &[], script);
    let out = String::from_utf8_lossy(&o.stdout);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{out}\n{err}");
    assert!(
        out.contains("\"success\":true") && out.contains("\"args\":2"),
        "{out}"
    );
    assert!(out.contains("server_tick_ms = 2.5"), "{out}");
    assert!(
        out.contains("server_players_consolidated_data: 1 rows"),
        "{out}"
    );
    assert!(out.contains("no statistics match"), "{out}");
    assert!(
        out.contains("error: expected `stats on <collector...>`"),
        "{out}"
    );
    assert!(out.contains("profiler started"), "{out}");
    // saved where the user said, not where the game said
    assert!(out.contains("capture saved: "), "{out}");
    let caps = d.path().join("caps");
    let saved: Vec<_> = std::fs::read_dir(&caps).unwrap().flatten().collect();
    assert_eq!(saved.len(), 1, "{out}");
    let name = saved[0].file_name().to_string_lossy().into_owned();
    assert!(
        name.starts_with("Capture_") && name.ends_with("_JS.cpuprofile"),
        "{name}"
    );
    assert!(out.contains(&name), "profiles lists it: {out}");
    assert!(
        out.contains("no captures in "),
        "the default folder is empty: {out}"
    );
    assert!(
        out.contains("error: expected `profile start` or `profile stop [dir]`"),
        "{out}"
    );
    assert!(out.contains("error: nope"), "{out}");
    assert!(out.contains("error: expected a request name"), "{out}");
    assert!(out.contains("error: bad JSON"), "{out}");
    assert!(game.wait_closed(T));
    let got = game.received();
    assert!(got.contains(&json!({"type": "debugger-request", "request_seq": 1, "request": "Start CPU Profiler", "args": {"target": "client"}})), "{got:?}");
    let active: Vec<_> = got
        .iter()
        .filter(|m| m["type"] == "diagnostics-set-active")
        .collect();
    assert_eq!(active.len(), 2);
    assert_eq!(active[0]["collector_names"], json!(["a", "b"]));
    assert_eq!(active[0]["active"], true);
    assert_eq!(active[1]["active"], false);
    let stop = got.iter().find(|m| m["type"] == "stopProfiler").unwrap();
    assert_eq!(
        stop["captures_path"]
            .as_str()
            .map(|p| std::path::Path::new(p).canonicalize().unwrap()),
        Some(caps.canonicalize().unwrap())
    );
}

#[test]
fn repl_profile_needs_protocol_5_and_stats_on_needs_11() {
    let d = tempfile::tempdir().unwrap();
    let game = MockGame::listen(
        MockConfig {
            version: 4,
            ..MockConfig::default()
        },
        "127.0.0.1:0",
    )
    .unwrap();
    let o = attach(
        d.path(),
        &game,
        &[],
        "profile start\nstats on x\nstats\nq\n",
    );
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("has no profiler (needs 5)"), "{out}");
    assert!(
        out.contains("cannot activate collectors (needs 11)"),
        "{out}"
    );
    assert!(out.contains("no statistics yet"), "{out}");
}

#[test]
fn repl_reload_flags() {
    let d = tempfile::tempdir().unwrap();
    let scripts = d.path().join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("main.js"), "0").unwrap();
    let game = MockGame::listen(
        MockConfig {
            version: 8,
            ..MockConfig::default()
        },
        "127.0.0.1:0",
    )
    .unwrap();
    let port = game.port().to_string();
    let mut ch = Command::new(env!("CARGO_BIN_EXE_beacon"))
        .current_dir(d.path())
        .env("BEACON_HOME", d.path().join(".home"))
        .args(["debug", "attach", "--host", "127.0.0.1", "--port", &port])
        .args([
            "--local-root",
            "scripts",
            "--reload-on-change",
            "--reload-delay",
            "50",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = ch.stdin.take().unwrap();
    // attached means the handshake is done and the watcher runs
    let mut out = BufReader::new(ch.stdout.take().unwrap());
    loop {
        let mut line = String::new();
        assert!(
            out.read_line(&mut line).unwrap() > 0,
            "the REPL ended early"
        );
        if line.starts_with("attached ") {
            break;
        }
    }
    std::fs::write(scripts.join("main.js"), "1").unwrap();
    let seen = game.wait_for(T, |m| m["command"] == "reload");
    assert!(seen.is_some(), "no reload after a source change");
    let say = game
        .received()
        .iter()
        .position(|m| m["command"] == "say §aPerforming Auto-Reload");
    assert!(say.is_some());
    stdin.write_all(b"q\n").unwrap();
    drop(stdin);
    assert_eq!(ch.wait().unwrap().code(), Some(0));
    // the flags that need `--reload-on-change`
    let o = Command::new(env!("CARGO_BIN_EXE_beacon"))
        .current_dir(d.path())
        .args(["debug", "attach", "--reload-delay", "5"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
}

fn write_replay(
    path: &std::path::Path,
    enc: Option<Encoding>,
    ticks: std::ops::RangeInclusive<i64>,
) {
    let events: Vec<_> = ticks
        .map(|t| json!({"type": "StatEvent2", "tick": t, "stats": [{"name": "root", "children": [
            {"name": "mem", "values": [t, t * 2]},
            {"name": "rows", "should_aggregate": true, "children": [{"name": "k", "values": [t]}]},
        ]}]}))
        .collect();
    let mut out = Vec::new();
    match enc {
        Some(e) => {
            let mut w = ReplayWriter::new(&mut out, e).unwrap();
            for ev in &events {
                w.write_event(ev).unwrap();
            }
        }
        None => {
            for ev in &events {
                writeln!(out, "{ev}").unwrap();
            }
        }
    }
    std::fs::write(path, out).unwrap();
}

fn replay(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_beacon"))
        .current_dir(dir)
        .env("BEACON_HOME", dir.join(".home"))
        .args(["debug", "replay"])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn replay_prints_stat_updates_from_every_file_flavour() {
    let d = tempfile::tempdir().unwrap();
    for (name, enc) in [
        ("plain.mcstats", None),
        ("utf8.mcstats", Some(Encoding::Utf8)),
        ("gz.mcstats", Some(Encoding::Base64Gzip)),
    ] {
        write_replay(&d.path().join(name), enc, 10..=12);
        // paced at the top rate, and unpaced
        for speed in ["160", "0"] {
            let o = replay(d.path(), &[name, "--speed", speed]);
            let out = String::from_utf8_lossy(&o.stdout);
            assert_eq!(
                o.status.code(),
                Some(0),
                "{name} {speed}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            assert!(out.contains("tick 10 root_mem = 20"), "{out}");
            assert!(
                out.contains("tick 12 root_rows_consolidated_data: 1 rows"),
                "{out}"
            );
            assert_eq!(
                out.lines().filter(|l| l.contains("root_mem")).count(),
                3,
                "{out}"
            );
            assert!(String::from_utf8_lossy(&o.stderr).contains("replayed 3 of 3 records"));
        }
    }
    // --json: one object per line
    let o = replay(d.path(), &["gz.mcstats", "--speed", "0", "--json"]);
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let mem = lines
        .iter()
        .find(|l| l["full_id"] == "root_mem" && l["tick"] == 11)
        .unwrap();
    assert_eq!(mem["values"], json!([11, 22]));
    assert_eq!(mem["parent_full_id"], "root");
    assert!(
        lines.iter().any(|l| l["id"] == "consolidated_data"
            && l["children_string_values"] == json!([["k", "11"]]))
    );
    // out of range speeds are clamped with a note; the default speed works
    let o = replay(d.path(), &["plain.mcstats", "--speed", "1000"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&o.stderr).contains("clamped"));
}

#[test]
fn replay_json_output_is_valid_with_hostile_names() {
    let d = tempfile::tempdir().unwrap();
    let ev = json!({"type": "StatEvent2", "tick": 1, "stats": [
        {"name": "a\u{7f}\u{85}\u{1b}b", "values": [1]}
    ]});
    std::fs::write(d.path().join("h.mcstats"), format!("{ev}\n")).unwrap();
    let o = replay(d.path(), &["h.mcstats", "--speed", "0", "--json"]);
    assert_eq!(o.status.code(), Some(0));
    let out = String::from_utf8(o.stdout).unwrap();
    assert!(!out.is_empty());
    for l in out.lines() {
        assert!(!l.chars().any(|c| c.is_control()), "{l:?}");
        let v: serde_json::Value = serde_json::from_str(l).unwrap();
        assert_eq!(v["name"], "a\u{7f}\u{85}\u{1b}b");
    }
}

#[test]
fn replay_failures_exit_one() {
    let d = tempfile::tempdir().unwrap();
    let o = replay(d.path(), &["missing.mcstats", "--speed", "0"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("Failed to read replay file."));
    // a bad record: what was read before it still plays
    std::fs::write(
        d.path().join("bad.mcstats"),
        "{\"encoding\":\"base64-gzip\"}\n!!notgzip!!\n",
    )
    .unwrap();
    let o = replay(d.path(), &["bad.mcstats", "--speed", "0"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("Failed to decode replay data."));
    std::fs::write(d.path().join("hdr.mcstats"), "not json\n").unwrap();
    let o = replay(d.path(), &["hdr.mcstats", "--speed", "0"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("Failed to parse replay header."));
    // records before the broken one are printed
    write_replay(&d.path().join("half.mcstats"), None, 1..=2);
    let mut text = std::fs::read_to_string(d.path().join("half.mcstats")).unwrap();
    text.push_str("{oops\n");
    std::fs::write(d.path().join("half.mcstats"), text).unwrap();
    let o = replay(d.path(), &["half.mcstats", "--speed", "0"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| l.contains("root_mem"))
            .count(),
        2
    );
    let o = replay(d.path(), &["half.mcstats", "--speed", "-3"]);
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn replay_to_a_closed_pipe_ends_instead_of_hanging() {
    let d = tempfile::tempdir().unwrap();
    write_replay(&d.path().join("p.mcstats"), None, 1..=50);
    let mut ch = Command::new(env!("CARGO_BIN_EXE_beacon"))
        .current_dir(d.path())
        .args(["--json", "debug", "replay", "p.mcstats", "--speed", "160"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut first = String::new();
    {
        let mut r = BufReader::new(ch.stdout.take().unwrap());
        r.read_line(&mut first).unwrap();
        // the reader goes away, like `| head -1`
    }
    assert!(first.starts_with('{'));
    let end = std::time::Instant::now() + T;
    loop {
        if ch.try_wait().unwrap().is_some() {
            break;
        }
        assert!(std::time::Instant::now() < end, "the replay hung");
        std::thread::sleep(Duration::from_millis(50));
    }
}
