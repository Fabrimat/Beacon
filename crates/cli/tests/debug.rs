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
