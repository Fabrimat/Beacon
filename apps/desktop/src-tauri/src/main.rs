// No console window in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Glue only: every `#[tauri::command]` forwards to the `beacon_serve::app::AppCore` method of
//! the same name (tested without a webview in `crates/serve/tests/app.rs`). The set is
//! `beacon_serve::app::COMMANDS`; `capabilities/default.json` allows exactly that set.
//!
//! Commands run on Tauri's thread pool (`async`), and a method still `todo!()` (later briefs)
//! comes back as an error instead of taking the app down.
//!
//! esbuild: the installer ships it as a second externalBin next to `beacon`. On first launch
//! it must be copied into the tools dir under the name and with the `.blake3` sidecar the
//! bundler's `download::verified` expects: `AppCore::first_launch` does it (hash-checked, see
//! `crates/serve/src/app/setup.rs`).

mod smoke;

use beacon_serve::app::{
    AppCore, AppError, AppInfo, AppResult, AttachRequest, CaptureList, DebugOpenReplay,
    DebugRequestResult, DebugStatus, Emit, MatrixExport, PlayReport, ProjectSummary, SettingsDoc,
    SettingsFile, TrendRowIn, TrustPrompt, TrustState,
};
use beacon_serve::update::Decision;
use serde_json::Value;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tauri::{Emitter, Manager, State};

/// Stop flag of the running content-log tail (one at a time): set by the next Play and when
/// the window is destroyed.
#[derive(Default)]
struct TailStop(Mutex<Arc<AtomicBool>>);

impl TailStop {
    /// Stops the current tail and returns the flag for a new one.
    fn renew(&self) -> Arc<AtomicBool> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.store(true, Ordering::Relaxed);
        *g = Arc::new(AtomicBool::new(false));
        g.clone()
    }
}

fn guard<T>(f: impl FnOnce() -> AppResult<T>) -> AppResult<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        Err(AppError {
            code: "internal".into(),
            message: "this action is not available in this build yet".into(),
        })
    })
}

#[tauri::command]
fn app_info(core: State<AppCore>) -> AppInfo {
    core.app_info()
}

#[tauri::command(async)]
fn setup_status(core: State<AppCore>) -> AppResult<beacon_engine::setup::SetupReport> {
    guard(|| core.setup_status())
}

#[tauri::command(async)]
fn setup_run(
    app: tauri::AppHandle,
    core: State<AppCore>,
    accepted: Vec<beacon_engine::setup::Tool>,
    accept_eula: bool,
) -> AppResult<beacon_engine::setup::SetupReport> {
    guard(|| {
        core.setup_run_with(&accepted, accept_eula, &mut |p| {
            let _ = app.emit(beacon_serve::app::events::PROGRESS, p);
        })
    })
}

#[tauri::command(async)]
fn project_open(core: State<AppCore>, root: PathBuf) -> AppResult<ProjectSummary> {
    guard(|| core.project_open(root))
}

#[tauri::command(async)]
fn trust_prompt(core: State<AppCore>, root: PathBuf) -> AppResult<TrustPrompt> {
    guard(|| core.trust_prompt(root))
}

#[tauri::command(async)]
fn trust_grant(core: State<AppCore>, root: PathBuf, shown: Vec<Value>) -> AppResult<TrustState> {
    guard(|| core.trust_grant(root, shown))
}

#[tauri::command]
fn init_questions(core: State<AppCore>) -> Value {
    core.init_questions()
}

#[tauri::command(async)]
fn init_create(core: State<AppCore>, answers: Value) -> AppResult<ProjectSummary> {
    guard(|| core.init_create(answers))
}

#[tauri::command(async)]
fn check(core: State<AppCore>, root: PathBuf) -> AppResult<Vec<beacon_engine::diag::Diagnostic>> {
    guard(|| core.check(root))
}

#[tauri::command(async)]
fn play(
    app: tauri::AppHandle,
    core: State<AppCore>,
    tail: State<TailStop>,
    root: PathBuf,
    target: Option<String>,
) -> AppResult<PlayReport> {
    let stop = tail.renew(); // a new Play ends the previous tail
    let t0 = SystemTime::now();
    let report = guard(|| core.play(root.clone(), target.clone()))?;
    if report.deployed_to.is_some() {
        std::thread::spawn(move || {
            app.state::<AppCore>()
                .content_log_tail(root, target, t0, &stop, |l| {
                    let _ = app.emit(beacon_serve::app::events::CONTENT_LOG, l);
                });
        });
    }
    Ok(report)
}

#[tauri::command(async)]
fn settings_list(core: State<AppCore>, root: PathBuf) -> AppResult<Vec<String>> {
    guard(|| core.settings_list(root))
}

#[tauri::command(async)]
fn settings_read(
    core: State<AppCore>,
    root: PathBuf,
    file: SettingsFile,
) -> AppResult<SettingsDoc> {
    guard(|| core.settings_read(root, file))
}

#[tauri::command(async)]
fn settings_write(
    core: State<AppCore>,
    root: PathBuf,
    file: SettingsFile,
    base: String,
    value: Value,
) -> AppResult<SettingsDoc> {
    guard(|| core.settings_write(root, file, base, value))
}

#[tauri::command(async)]
fn test_run(
    core: State<AppCore>,
    root: PathBuf,
    opts: beacon_engine::gametest::TestOptions,
) -> AppResult<beacon_engine::gametest::TestReport> {
    guard(|| core.test_run(root, opts))
}

#[tauri::command(async)]
fn update_check(core: State<AppCore>) -> AppResult<Decision> {
    guard(|| core.update_check())
}

#[tauri::command(async)]
fn update_install(core: State<AppCore>, version: String) -> AppResult<()> {
    guard(|| core.update_install(version))
}

#[tauri::command(async)]
fn update_rollback(core: State<AppCore>) -> AppResult<()> {
    guard(|| core.update_rollback())
}

/// Events of the Debug screen go out through the app handle (`beacon_serve::app::events`).
fn emitter(app: &tauri::AppHandle) -> Emit {
    let app = app.clone();
    Arc::new(move |name, payload| {
        let _ = app.emit(name, payload);
    })
}

#[tauri::command(async)]
fn debug_status(core: State<AppCore>) -> DebugStatus {
    core.debug_status()
}

#[tauri::command(async)]
fn debug_attach(
    app: tauri::AppHandle,
    core: State<AppCore>,
    request: AttachRequest,
) -> AppResult<DebugStatus> {
    guard(|| core.debug_attach(request, emitter(&app)))
}

#[tauri::command(async)]
fn debug_disconnect(core: State<AppCore>) -> AppResult<DebugStatus> {
    guard(|| Ok(core.debug_disconnect()))
}

#[tauri::command(async)]
fn debug_command(core: State<AppCore>, command: String) -> AppResult<()> {
    guard(|| core.debug_command(&command))
}

#[tauri::command(async)]
fn debug_reload(core: State<AppCore>) -> AppResult<()> {
    guard(|| core.debug_reload())
}

#[tauri::command]
fn debug_prompt_answer(core: State<AppCore>, id: u64, answer: Option<String>) -> AppResult<()> {
    guard(|| core.debug_prompt_answer(id, answer))
}

#[tauri::command(async)]
fn debug_request(
    core: State<AppCore>,
    request: String,
    args: Option<Value>,
) -> AppResult<DebugRequestResult> {
    guard(|| core.debug_request(&request, args))
}

#[tauri::command]
fn debug_tabs(core: State<AppCore>, view: String) -> AppResult<Vec<Value>> {
    guard(|| core.debug_tabs(&view))
}

#[tauri::command(async)]
fn debug_tabs_sync(core: State<AppCore>, states: BTreeMap<String, bool>) -> AppResult<()> {
    guard(|| core.debug_tabs_sync(states))
}

#[tauri::command(async)]
fn debug_tab_active(core: State<AppCore>, tab: String, active: bool) -> AppResult<()> {
    guard(|| core.debug_tab_active(&tab, active))
}

#[tauri::command(async)]
fn debug_profiler_start(core: State<AppCore>) -> AppResult<()> {
    guard(|| core.debug_profiler_start())
}

#[tauri::command(async)]
fn debug_profiler_stop(
    core: State<AppCore>,
    root: Option<PathBuf>,
    dir: Option<String>,
) -> AppResult<String> {
    guard(|| core.debug_profiler_stop(root, dir))
}

#[tauri::command(async)]
fn debug_captures(
    core: State<AppCore>,
    root: Option<PathBuf>,
    dir: Option<String>,
) -> AppResult<CaptureList> {
    guard(|| core.debug_captures(root, dir))
}

#[tauri::command(async)]
fn debug_capture_delete(
    core: State<AppCore>,
    root: Option<PathBuf>,
    dir: Option<String>,
    name: String,
) -> AppResult<()> {
    guard(|| core.debug_capture_delete(root, dir, &name))
}

#[tauri::command(async)]
fn debug_export_csv(
    core: State<AppCore>,
    root: PathBuf,
    name: String,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
) -> AppResult<String> {
    guard(|| core.debug_export_csv(root, &name, headers, rows))
}

#[tauri::command(async)]
fn debug_export_trends(
    core: State<AppCore>,
    root: PathBuf,
    entities: bool,
    unit: String,
    rows: Vec<TrendRowIn>,
) -> AppResult<String> {
    guard(|| core.debug_export_trends(root, entities, &unit, rows))
}

#[tauri::command(async)]
fn debug_export_matrix(
    core: State<AppCore>,
    root: PathBuf,
    target: String,
    group_entities: bool,
    group_systems: bool,
) -> AppResult<MatrixExport> {
    guard(|| core.debug_export_matrix(root, &target, group_entities, group_systems))
}

#[tauri::command(async)]
fn debug_replay_open(
    app: tauri::AppHandle,
    core: State<AppCore>,
    path: String,
) -> AppResult<DebugOpenReplay> {
    guard(|| core.debug_replay_open(&path, emitter(&app)))
}

#[tauri::command(async)]
fn debug_replay_control(
    core: State<AppCore>,
    id: String,
    action: String,
    value: Option<String>,
) -> AppResult<()> {
    guard(|| core.debug_replay_control(&id, &action, value))
}

#[tauri::command(async)]
fn debug_replay_close(core: State<AppCore>, id: String) -> AppResult<()> {
    guard(|| core.debug_replay_close(&id))
}

/// The bundled `beacon` sidecar: Tauri installs an externalBin next to the app executable
/// (triple suffix stripped). It starts the project daemons; never `current_exe` (this app).
fn beacon_exe() -> PathBuf {
    let exe = std::env::current_exe().expect("current exe");
    exe.with_file_name(if cfg!(windows) {
        "beacon.exe"
    } else {
        "beacon"
    })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--smoke") {
        std::process::exit(smoke::run(&args));
    }
    tauri::Builder::default()
        .manage(AppCore::new(beacon_exe()).first_launch())
        .manage(TailStop::default())
        .on_window_event(|w, e| {
            if matches!(e, tauri::WindowEvent::Destroyed) {
                w.state::<TailStop>().renew();
                w.state::<AppCore>().debug_shutdown();
            }
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            setup_status,
            setup_run,
            project_open,
            trust_prompt,
            trust_grant,
            init_questions,
            init_create,
            check,
            play,
            settings_list,
            settings_read,
            settings_write,
            test_run,
            update_check,
            update_install,
            update_rollback,
            debug_status,
            debug_attach,
            debug_disconnect,
            debug_command,
            debug_reload,
            debug_prompt_answer,
            debug_request,
            debug_tabs,
            debug_tabs_sync,
            debug_tab_active,
            debug_profiler_start,
            debug_profiler_stop,
            debug_captures,
            debug_capture_delete,
            debug_export_csv,
            debug_export_trends,
            debug_export_matrix,
            debug_replay_open,
            debug_replay_control,
            debug_replay_close,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Beacon");
}
