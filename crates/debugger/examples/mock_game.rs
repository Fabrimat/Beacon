//! A scriptable game endpoint for manual runs and adapter comparisons.
//!
//! mock_game (--listen PORT | --connect HOST:PORT) [--version N] [--plugin name=uuid]...
//!           [--passcode X] [--stop FILE:LINE]
//!
//! `--listen 0` prints `MOCK_PORT=<port>`. `--stop main.js:12` verifies that breakpoint, stops
//! there after `resume` / `continue` and answers stackTrace / scopes / variables / evaluate
//! with a small fixed scene. Every received message is printed to stderr as JSON. Exits when
//! the debugger disconnects.

use beacon_debugger::mock::{MockConfig, MockGame};
use std::net::ToSocketAddrs;
use std::time::Duration;

fn usage(m: &str) -> ! {
    eprintln!("mock_game: {m}");
    eprintln!(
        "usage: mock_game (--listen PORT | --connect HOST:PORT) [--version N] [--plugin name=uuid]... [--passcode X] [--stop FILE:LINE]"
    );
    std::process::exit(2)
}

fn main() {
    let mut cfg = MockConfig {
        plugins: Vec::new(),
        ..MockConfig::default()
    };
    let (mut listen, mut connect) = (None, None);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || {
            args.next()
                .unwrap_or_else(|| usage(&format!("{a} needs a value")))
        };
        match a.as_str() {
            "--listen" => listen = Some(val().parse::<u16>().unwrap_or_else(|_| usage("bad port"))),
            "--connect" => connect = Some(val()),
            "--version" => cfg.version = val().parse().unwrap_or_else(|_| usage("bad version")),
            "--plugin" => {
                let v = val();
                let (n, u) = v
                    .split_once('=')
                    .unwrap_or_else(|| usage("--plugin name=uuid"));
                cfg.plugins.push((n.into(), u.into()));
            }
            "--passcode" => {
                cfg.require_passcode = true;
                cfg.passcode = Some(val());
            }
            "--stop" => {
                let v = val();
                let (f, l) = v
                    .rsplit_once(':')
                    .unwrap_or_else(|| usage("--stop FILE:LINE"));
                cfg = cfg.with_stop(f, l.parse().unwrap_or_else(|_| usage("bad line")));
            }
            _ => usage(&format!("unknown argument {a}")),
        }
    }
    let game = match (listen, connect) {
        (Some(p), None) => {
            let g =
                MockGame::listen(cfg, ("127.0.0.1", p)).unwrap_or_else(|e| usage(&e.to_string()));
            println!("MOCK_PORT={}", g.port());
            g
        }
        (None, Some(hp)) => {
            let addr = hp
                .to_socket_addrs()
                .ok()
                .and_then(|mut a| a.next())
                .unwrap_or_else(|| usage("bad --connect address"));
            MockGame::connect(cfg, addr, Duration::from_secs(30))
                .unwrap_or_else(|e| usage(&e.to_string()))
        }
        _ => usage("give exactly one of --listen and --connect"),
    };
    let mut seen = 0;
    loop {
        let closed = game.wait_closed(Duration::from_millis(100));
        let r = game.received();
        for m in &r[seen..] {
            eprintln!("{m}");
        }
        seen = r.len();
        if closed {
            break;
        }
    }
}
