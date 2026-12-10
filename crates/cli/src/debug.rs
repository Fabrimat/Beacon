//! `beacon debug-config` (6.6): prints the resolved `minecraft-js` attach configuration of a
//! dev target/output, for editors other than VS Code (whose extension resolves it itself).
//! `beacon debug dap|attach`: Beacon's own debugger (crates/debugger) on DAP or a terminal.

use super::{Opts, print_diags};
use beacon_debugger::config::{AttachConfig, Explicit, normalize};
use beacon_debugger::replay::{self, MAX_HZ, MIN_HZ, ReplayStatsProvider};
use beacon_debugger::stats::{StatData, StatsListener, StatsProvider};
use beacon_debugger::{dap, repl};
use beacon_engine::debug::{self, Mode};
use beacon_engine::diag::{Diagnostic, exit};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(clap::Args)]
pub struct DebugArgs {
    /// Dev target (default: the first dev target).
    #[arg(long)]
    target: Option<String>,
    /// Output (default: the first output, else `main`).
    #[arg(long)]
    output: Option<String>,
    /// `connect` (the editor connects to the listening game) or `listen` (default `connect`).
    #[arg(long, default_value = "connect", value_parser = ["connect", "listen"])]
    mode: String,
    /// Roots as absolute paths instead of `${workspaceFolder}/...`.
    #[arg(long)]
    absolute: bool,
}

pub fn run(o: &Opts, a: &DebugArgs) -> i32 {
    match resolve(o, a) {
        Ok(c) => {
            // the config is JSON either way; `--json` is accepted for symmetry
            println!("{}", serde_json::to_string_pretty(&c).expect("json"));
            exit::OK
        }
        Err(d) => {
            print_diags(&d);
            exit::USAGE
        }
    }
}

fn resolve(o: &Opts, a: &DebugArgs) -> Result<debug::LaunchConfig, Vec<Diagnostic>> {
    let mode = if a.mode == "listen" {
        Mode::Listen
    } else {
        Mode::Connect
    };
    let mut c = debug::resolve(&o.project, a.target.as_deref(), a.output.as_deref(), mode)?;
    if a.absolute {
        c.absolutize(&o.project);
    }
    Ok(c)
}

/// `beacon debug`: Beacon's own script debugger (crates/debugger).
#[derive(clap::Subcommand)]
pub enum DebugCmd {
    /// DAP server for any DAP client: stdio, or TCP with `--port` (`0` prints `DAP_PORT=<port>`).
    Dap(DapArgs),
    /// Attach to the game and debug from the terminal (commands on stdin; `help` lists them).
    Attach(Box<AttachArgs>),
    /// Play a recorded `.mcstats` statistics file and print the stat updates (`--json`: one
    /// JSON object per line). Exit 1 when the file cannot be read or decoded.
    Replay(ReplayArgs),
}

#[derive(clap::Args)]
pub struct ReplayArgs {
    /// The `.mcstats` file.
    file: PathBuf,
    /// Ticks per second, 5 to 160 (default 20); `0` plays as fast as possible.
    #[arg(long, value_name = "hz", default_value_t = 20.0)]
    speed: f64,
}

#[derive(clap::Args)]
pub struct DapArgs {
    /// Serve DAP on this TCP port instead of stdio (connections one after another).
    #[arg(long)]
    port: Option<u16>,
    /// Address to serve DAP on with `--port`.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
}

#[derive(clap::Args)]
pub struct AttachArgs {
    /// Dev target whose debug mirror and module UUID to use (default: the first dev target).
    #[arg(long)]
    target: Option<String>,
    /// Output whose debug mirror and module UUID to use (default: the first output).
    #[arg(long)]
    output: Option<String>,
    /// `connect` (to a listening game) or `listen` (for `/script debugger connect`).
    #[arg(long, value_parser = ["connect", "listen"])]
    mode: Option<String>,
    /// Host to connect to (default `localhost`, or the project's).
    #[arg(long)]
    host: Option<String>,
    /// Game debugger port (default 19144).
    #[arg(long)]
    port: Option<u16>,
    /// Address to listen on in `listen` mode (default 127.0.0.1; set it for a remote game).
    #[arg(long, value_name = "address")]
    listen_address: Option<String>,
    /// Passcode, when the game asks for one.
    #[arg(long)]
    passcode: Option<String>,
    /// Script module UUID to debug.
    #[arg(long, value_name = "uuid")]
    target_module_uuid: Option<String>,
    /// Local root of the scripts (no source maps).
    #[arg(long, value_name = "dir")]
    local_root: Option<PathBuf>,
    /// Folder with the source maps.
    #[arg(long, value_name = "dir")]
    source_map_root: Option<PathBuf>,
    /// Folder with the generated scripts, if not the source map folder.
    #[arg(long, value_name = "dir")]
    generated_source_root: Option<PathBuf>,
    /// Run `say` and `reload` in the game when a source file changes (protocol 4+).
    #[arg(long)]
    reload_on_change: bool,
    /// Milliseconds to wait after the last change before reloading (default 100).
    #[arg(long, value_name = "ms", requires = "reload_on_change")]
    reload_delay: Option<u64>,
    /// Watch files matching this glob (relative to the project) instead of the source maps or
    /// the local root.
    #[arg(long, value_name = "glob", requires = "reload_on_change")]
    reload_glob: Option<String>,
}

pub fn debug(o: &Opts, cmd: &DebugCmd) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_default();
    let project = normalize(&cwd.join(&o.project));
    match cmd {
        DebugCmd::Dap(a) => match a.port {
            None => {
                dap::serve_stdio(project);
                exit::OK
            }
            Some(port) => {
                let r = dap::serve_tcp(&a.host, port, project, |addr| {
                    if !addr.ip().is_loopback() {
                        eprintln!(
                            "warning: the DAP server listens on {addr}, reachable from other machines. \
                             Nothing authenticates DAP clients: anyone who can connect can attach \
                             the debugger and run game commands. Prefer 127.0.0.1."
                        );
                    }
                    if port == 0 {
                        println!("DAP_PORT={}", addr.port());
                        let _ = std::io::stdout().flush();
                    }
                });
                match r {
                    Ok(()) => exit::OK,
                    Err(e) => {
                        eprintln!("error: DAP server on {}:{port}: {e}", a.host);
                        exit::INTERNAL
                    }
                }
            }
        },
        DebugCmd::Attach(a) => attach(a, project, &cwd),
        DebugCmd::Replay(a) => replay_cmd(o, a, &cwd),
    }
}

fn attach(a: &AttachArgs, project: PathBuf, cwd: &Path) -> i32 {
    let mut c = AttachConfig::new(project.clone());
    let abs = |p: &PathBuf| normalize(&cwd.join(p));
    if a.mode.as_deref() == Some("listen") {
        c.mode = Mode::Listen;
    }
    if let Some(h) = &a.host {
        c.host = h.clone();
    }
    if let Some(p) = a.port {
        c.port = p;
    }
    if let Some(l) = &a.listen_address {
        c.listen_address = l.clone();
    }
    c.passcode = a.passcode.clone();
    if let Some(u) = &a.target_module_uuid {
        if !beacon_debugger::protocol::is_uuid(u) {
            eprintln!("error: --target-module-uuid {u:?} is not a UUID");
            return exit::USAGE;
        }
        c.set_target(Some(u));
    }
    c.reload.enabled = a.reload_on_change;
    if let Some(d) = a.reload_delay {
        c.reload.delay_ms = d;
    }
    c.reload.glob = a.reload_glob.clone();
    c.local_root = a.local_root.as_ref().map(abs).unwrap_or_default();
    c.source_map_root = a.source_map_root.as_ref().map(abs);
    c.generated_source_root = a.generated_source_root.as_ref().map(abs);
    let explicit = Explicit {
        local_root: a.local_root.is_some(),
        source_map_root: a.source_map_root.is_some(),
        generated_source_root: a.generated_source_root.is_some(),
        target: a.target_module_uuid.is_some(),
        port: a.port.is_some(),
        mode: a.mode.is_some(),
        host: a.host.is_some(),
    };
    let r = c.apply_project(
        &project,
        a.target.as_deref(),
        a.output.as_deref(),
        &explicit,
    );
    match r {
        Ok(()) => {}
        // asked for a target/output: it must resolve
        Err(e) if a.target.is_some() || a.output.is_some() => {
            eprintln!("error: {e}");
            return exit::USAGE;
        }
        // otherwise the project defaults are a convenience
        Err(_) if a.local_root.is_none() && a.source_map_root.is_none() => {
            eprintln!(
                "note: no Beacon dev target resolved in {}: debugging without source maps",
                project.display()
            );
        }
        Err(_) => {}
    }
    repl::run_stdio(c, cwd)
}

/// Prints stat updates as the replay plays them.
struct Printer {
    json: bool,
    failed: AtomicBool,
}

impl Printer {
    fn emit(&self, line: &str) {
        // a closed pipe (`| head -1`) ends the replay quietly, like any filter's reader going away
        if writeln!(std::io::stdout().lock(), "{line}").is_err() {
            std::process::exit(exit::OK);
        }
    }
}

/// One stat as a JSON line: DEL and C1 controls (which serde_json leaves raw) become `\u00XX`
/// so the file's text cannot drive a terminal; the line stays valid JSON.
fn json_line(s: &StatData) -> String {
    let raw = serde_json::to_string(s).expect("json");
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c == '\u{7f}' || ('\u{80}'..='\u{9f}').contains(&c) {
            out.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

impl StatsListener for Printer {
    fn on_stat_updated(&self, s: &StatData) {
        let line = if self.json {
            // already valid JSON (serde_json escapes C0): DEL and C1 are escaped as JSON too
            return self.emit(&json_line(s));
        } else if !s.children_string_values.is_empty() {
            format!(
                "tick {} {}: {} rows",
                s.tick,
                s.full_id,
                s.children_string_values.len()
            )
        } else if let Some(v) = s.values.last() {
            format!("tick {} {} = {}", s.tick, s.full_id, v.to_js_string())
        } else {
            return;
        };
        // stat ids and values come from the file: never let them drive the terminal
        self.emit(&beacon_debugger::repl::escape_controls(&line));
    }

    fn on_notification(&self, message: &str) {
        eprintln!("error: {message}");
        self.failed.store(true, Ordering::SeqCst);
    }
}

fn replay_cmd(o: &Opts, a: &ReplayArgs, cwd: &Path) -> i32 {
    if !a.speed.is_finite() || a.speed < 0.0 {
        eprintln!("error: --speed must be 0 or a number of ticks per second");
        return exit::USAGE;
    }
    let file = cwd.join(&a.file);
    let printer = Arc::new(Printer {
        json: o.json,
        failed: AtomicBool::new(false),
    });
    let results = if a.speed == 0.0 {
        let p = StatsProvider::new("replay", file.to_string_lossy());
        p.add_listener(printer.clone());
        replay::play_unpaced(&file, &p)
    } else {
        if !(MIN_HZ..=MAX_HZ).contains(&a.speed) {
            eprintln!(
                "note: --speed {} is outside {MIN_HZ} to {MAX_HZ} ticks per second and was clamped",
                a.speed
            );
        }
        let r = ReplayStatsProvider::new(&file);
        r.provider().add_listener(printer.clone());
        r.start_at(Some(a.speed));
        r.wait()
    };
    eprintln!(
        "replayed {} of {} records",
        results.stat_events_sent, results.stat_lines_read
    );
    if printer.failed.load(Ordering::SeqCst) {
        exit::DIAGNOSTICS
    } else {
        exit::OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beacon_debugger::stats::{StatMessage, flatten};

    #[test]
    fn json_lines_escape_del_and_c1_and_stay_valid() {
        let m = StatMessage::from_value(&serde_json::json!({"tick": 1, "stats": [
            {"name": "a\u{7f}b\u{85}c\u{1b}d", "values": ["\u{9f}x"]}
        ]}))
        .unwrap();
        let line = json_line(&flatten(&m)[0]);
        assert!(!line.chars().any(|c| c.is_control()), "{line:?}");
        assert!(line.contains("\\u007f") && line.contains("\\u0085") && line.contains("\\u009f"));
        let back: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(back["name"], "a\u{7f}b\u{85}c\u{1b}d");
        assert_eq!(back["values"][0], "\u{9f}x");
    }
}
