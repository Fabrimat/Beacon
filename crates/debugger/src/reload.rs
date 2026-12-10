//! Reload on source change: the file watcher behind the source map cache and the optional
//! `say` + `reload` commands (reference: `createSourceMapFileWatcher`).
//!
//! What is watched (first match wins, as upstream):
//! 1. reload enabled with a glob: files under the project root matching the glob;
//! 2. a `sourceMapRoot`: its `.map` and `.js` files (the cache must follow the maps);
//! 3. reload enabled: the `.js` files under `localRoot`.
//!
//! Changes are debounced: every change restarts a timer of `delay`, and when it runs out the
//! callback fires once. Only creations, modifications and removals count: reading a file (what
//! the source map loader does) must not trigger a reload.

use globset::{Glob, GlobBuilder, GlobMatcher};
use notify::{EventKind, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

/// Default debounce, as upstream's `reloadOnSourceChanges.delay`.
pub const DEFAULT_DELAY_MS: u64 = 100;
/// The commands of one reload, in order.
pub const RELOAD_COMMANDS: [&str; 2] = ["say §aPerforming Auto-Reload", "reload"];

/// The `reloadOnSourceChanges` settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloadOptions {
    pub enabled: bool,
    /// Debounce in milliseconds (0 is allowed).
    pub delay_ms: u64,
    /// Glob relative to the project root; used only when `enabled`.
    pub glob: Option<String>,
}

impl Default for ReloadOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            delay_ms: DEFAULT_DELAY_MS,
            glob: None,
        }
    }
}

impl ReloadOptions {
    /// From the DAP `reloadOnSourceChanges` attach argument (`enabled`, `delay`,
    /// `globPattern`); anything missing or of the wrong type is the default.
    pub fn from_json(v: &serde_json::Value) -> Self {
        Self {
            enabled: v["enabled"].as_bool().unwrap_or(false),
            delay_ms: v["delay"]
                .as_f64()
                .filter(|d| d.is_finite())
                .map_or(DEFAULT_DELAY_MS, |d| d.max(0.0) as u64),
            glob: v["globPattern"]
                .as_str()
                .filter(|g| !g.is_empty())
                .map(str::to_owned),
        }
    }
}

/// Which files of the watched folder count.
#[derive(Debug, Clone)]
pub enum Filter {
    /// `.map` and `.js`.
    Maps,
    /// `.js`.
    Js,
    /// Relative to `root`.
    Glob(GlobMatcher),
}

/// What to watch.
#[derive(Debug, Clone)]
pub struct WatchPlan {
    pub root: PathBuf,
    pub filter: Filter,
}

impl WatchPlan {
    fn accepts(&self, path: &Path) -> bool {
        let ext = |e: &[&str]| path.extension().is_some_and(|x| e.iter().any(|e| x == *e));
        match &self.filter {
            Filter::Maps => ext(&["map", "js"]),
            Filter::Js => ext(&["js"]),
            // what Beacon itself writes under the project (captures, exports) is not a source
            Filter::Glob(g) => path
                .strip_prefix(&self.root)
                .is_ok_and(|rel| !is_beacon_output(rel) && g.is_match(rel)),
        }
    }
}

/// Picks what to watch; `None` when nothing needs watching. A glob that does not parse is an
/// error (the caller may plan again without it).
pub fn plan(
    opts: &ReloadOptions,
    project_root: &Path,
    source_map_root: Option<&Path>,
    local_root: &Path,
) -> Result<Option<WatchPlan>, String> {
    if let (true, Some(g)) = (opts.enabled, &opts.glob) {
        // `*` stays within a folder, `**` crosses folders (the editor's glob rules)
        let glob: Glob = GlobBuilder::new(g)
            .literal_separator(true)
            .build()
            .map_err(|e| format!("invalid reload glob {g:?}: {e}"))?;
        // the backend may report resolved paths (`/private/var` for `/var`): match against the
        // canonical root, which is also the one watched
        let root = dunce::canonicalize(project_root).unwrap_or_else(|_| project_root.to_owned());
        return Ok(Some(WatchPlan {
            root,
            filter: Filter::Glob(glob.compile_matcher()),
        }));
    }
    if let Some(root) = source_map_root.filter(|r| !r.as_os_str().is_empty()) {
        return Ok(Some(WatchPlan {
            root: root.to_owned(),
            filter: Filter::Maps,
        }));
    }
    if opts.enabled && !local_root.as_os_str().is_empty() {
        return Ok(Some(WatchPlan {
            root: local_root.to_owned(),
            filter: Filter::Js,
        }));
    }
    Ok(None)
}

/// Whether `rel` (relative to the project root) is under `.beacon/profiles` or `.beacon/exports`:
/// files Beacon writes, which a broad glob must not turn into reloads. Only used with the glob,
/// which is rooted at the project; a watch rooted inside `.beacon` (the debug mirror's source
/// maps) never goes through it.
fn is_beacon_output(rel: &Path) -> bool {
    let mut c = rel.components();
    c.next().is_some_and(|x| x.as_os_str() == ".beacon")
        && c.next()
            .is_some_and(|x| x.as_os_str() == "profiles" || x.as_os_str() == "exports")
}

/// Whether a filesystem event is a change of content or presence (not a read or an open).
fn is_change(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) | EventKind::Any
    )
}

/// Debounces: `on_event` runs for every change at once; `on_change` runs once `delay` after the
/// last change of a burst. Returns when the sender is gone (a pending burst is dropped).
pub fn debounce(
    rx: &mpsc::Receiver<()>,
    delay: Duration,
    on_event: impl Fn(),
    on_change: impl Fn(),
) {
    while rx.recv().is_ok() {
        on_event();
        loop {
            match rx.recv_timeout(delay) {
                Ok(()) => on_event(),
                Err(RecvTimeoutError::Timeout) => {
                    on_change();
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

/// A running watch; dropping it stops the watcher and ends the debounce thread.
pub struct SourceWatcher {
    _watcher: notify::RecommendedWatcher,
}

/// Starts watching per `plan`. `on_event` runs on the debounce thread for every change (cheap:
/// the session marks its source map cache stale), `on_change` once per burst, `delay` after the
/// last change. Neither may hold anything that keeps the watcher alive.
pub fn watch(
    plan: WatchPlan,
    delay: Duration,
    on_event: impl Fn() + Send + 'static,
    on_change: impl Fn() + Send + 'static,
) -> Result<SourceWatcher, String> {
    let (tx, rx) = mpsc::channel();
    let p = plan.clone();
    let mut w = notify::recommended_watcher(move |r: notify::Result<notify::Event>| {
        if let Ok(e) = r
            && is_change(&e.kind)
            && e.paths.iter().any(|path| p.accepts(path))
        {
            let _ = tx.send(());
        }
    })
    .map_err(|e| e.to_string())?;
    w.watch(&plan.root, RecursiveMode::Recursive)
        .map_err(|e| e.to_string())?;
    thread::spawn(move || debounce(&rx, delay, on_event, on_change));
    Ok(SourceWatcher { _watcher: w })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn options_from_dap_arguments() {
        assert_eq!(
            ReloadOptions::from_json(&json!(null)),
            ReloadOptions::default()
        );
        let o = ReloadOptions::from_json(
            &json!({"enabled": true, "delay": -5, "globPattern": "src/**/*.js"}),
        );
        assert_eq!(
            o,
            ReloadOptions {
                enabled: true,
                delay_ms: 0,
                glob: Some("src/**/*.js".into())
            }
        );
        let o =
            ReloadOptions::from_json(&json!({"enabled": "yes", "delay": 250.7, "globPattern": ""}));
        assert_eq!(
            o,
            ReloadOptions {
                enabled: false,
                delay_ms: 250,
                glob: None
            }
        );
    }

    fn root(p: &WatchPlan) -> &Path {
        &p.root
    }

    #[test]
    fn plan_picks_the_watch_in_upstream_order() {
        let (proj, maps, local) = (Path::new("/p"), Path::new("/m"), Path::new("/l"));
        let on = ReloadOptions {
            enabled: true,
            glob: Some("scripts/**/*.js".into()),
            ..Default::default()
        };
        let p = plan(&on, proj, Some(maps), local).unwrap().unwrap();
        assert_eq!(root(&p), proj);
        assert!(p.accepts(Path::new("/p/scripts/a/b.js")));
        assert!(p.accepts(Path::new("/p/scripts/b.js")));
        assert!(!p.accepts(Path::new("/p/scripts/b.ts")));
        assert!(!p.accepts(Path::new("/p/other/b.js")));
        assert!(!p.accepts(Path::new("/elsewhere/scripts/b.js")));
        // a glob without reload enabled does not count
        let off = ReloadOptions {
            glob: on.glob.clone(),
            ..Default::default()
        };
        let p = plan(&off, proj, Some(maps), local).unwrap().unwrap();
        assert_eq!(root(&p), maps);
        assert!(p.accepts(Path::new("/m/x/a.map")) && p.accepts(Path::new("/m/a.js")));
        assert!(!p.accepts(Path::new("/m/a.ts")));
        // reload on, no maps: localRoot js; reload off, no maps: nothing
        let p = plan(
            &ReloadOptions {
                enabled: true,
                ..Default::default()
            },
            proj,
            None,
            local,
        )
        .unwrap()
        .unwrap();
        assert_eq!(root(&p), local);
        assert!(p.accepts(Path::new("/l/a.js")) && !p.accepts(Path::new("/l/a.map")));
        assert!(
            plan(&ReloadOptions::default(), proj, None, local)
                .unwrap()
                .is_none()
        );
        assert!(
            plan(
                &ReloadOptions {
                    enabled: true,
                    ..Default::default()
                },
                proj,
                None,
                Path::new("")
            )
            .unwrap()
            .is_none()
        );
        // `*` stays in a folder; braces alternate
        let g = ReloadOptions {
            enabled: true,
            glob: Some("src/*.{js,json}".into()),
            ..Default::default()
        };
        let p = plan(&g, proj, None, local).unwrap().unwrap();
        assert!(p.accepts(Path::new("/p/src/a.json")) && !p.accepts(Path::new("/p/src/x/a.js")));
        // Beacon's own captures and exports never trigger a reload, the rest of `.beacon` may
        let all = ReloadOptions {
            enabled: true,
            glob: Some("**/*".into()),
            ..Default::default()
        };
        let p = plan(&all, proj, None, local).unwrap().unwrap();
        assert!(p.accepts(Path::new("/p/a/b.js")));
        assert!(!p.accepts(Path::new("/p/.beacon/profiles/x.cpuprofile")));
        assert!(!p.accepts(Path::new("/p/.beacon/exports/x.csv")));
        assert!(p.accepts(Path::new("/p/.beacon/debug/x.js")));
        assert!(p.accepts(Path::new("/p/src/.beacon/profiles/x.js")));
        let bad = ReloadOptions {
            enabled: true,
            glob: Some("src/[".into()),
            ..Default::default()
        };
        assert!(
            plan(&bad, proj, None, local)
                .unwrap_err()
                .contains("invalid reload glob")
        );
    }

    #[test]
    fn only_changes_count() {
        use notify::event::{AccessKind, CreateKind, ModifyKind, RemoveKind};
        assert!(is_change(&EventKind::Create(CreateKind::File)));
        assert!(is_change(&EventKind::Modify(ModifyKind::Any)));
        assert!(is_change(&EventKind::Remove(RemoveKind::File)));
        assert!(!is_change(&EventKind::Access(AccessKind::Any)));
        assert!(!is_change(&EventKind::Other));
    }

    #[test]
    fn a_burst_fires_once_after_the_delay() {
        let (tx, rx) = mpsc::channel();
        let events = Arc::new(AtomicUsize::new(0));
        let changes = Arc::new(AtomicUsize::new(0));
        let (e, c) = (events.clone(), changes.clone());
        let h = thread::spawn(move || {
            debounce(
                &rx,
                Duration::from_millis(400),
                move || {
                    e.fetch_add(1, Ordering::SeqCst);
                },
                move || {
                    c.fetch_add(1, Ordering::SeqCst);
                },
            )
        });
        // five changes 40 ms apart: the timer keeps restarting
        for _ in 0..5 {
            tx.send(()).unwrap();
            thread::sleep(Duration::from_millis(40));
        }
        assert_eq!(changes.load(Ordering::SeqCst), 0);
        thread::sleep(Duration::from_millis(600));
        assert_eq!(
            (
                events.load(Ordering::SeqCst),
                changes.load(Ordering::SeqCst)
            ),
            (5, 1)
        );
        // a later change is a new burst
        tx.send(()).unwrap();
        thread::sleep(Duration::from_millis(900));
        assert_eq!(changes.load(Ordering::SeqCst), 2);
        // a burst cut off by the watcher going away is dropped
        tx.send(()).unwrap();
        drop(tx);
        h.join().unwrap();
        assert_eq!(changes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_real_watch_sees_writes_but_not_reads() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.js"), "1").unwrap();
        let changes = Arc::new(AtomicUsize::new(0));
        let c = changes.clone();
        let plan = WatchPlan {
            root: root.clone(),
            filter: Filter::Js,
        };
        let _w = watch(
            plan,
            Duration::from_millis(100),
            || {},
            move || {
                c.fetch_add(1, Ordering::SeqCst);
            },
        )
        .unwrap();
        // FSEvents (macOS) can report the creation of a.js, made before the watch started, a
        // little later: let startup events settle and forget them
        thread::sleep(Duration::from_millis(1500));
        changes.store(0, Ordering::SeqCst);
        for _ in 0..3 {
            let _ = std::fs::read(root.join("a.js")).unwrap();
        }
        thread::sleep(Duration::from_millis(400));
        assert_eq!(changes.load(Ordering::SeqCst), 0, "a read is not a change");
        std::fs::write(root.join("b.txt"), "x").unwrap();
        thread::sleep(Duration::from_millis(400));
        assert_eq!(
            changes.load(Ordering::SeqCst),
            0,
            "a .txt file is not watched"
        );
        for i in 0..3 {
            std::fs::write(root.join("a.js"), format!("{i}")).unwrap();
        }
        thread::sleep(Duration::from_millis(600));
        assert_eq!(changes.load(Ordering::SeqCst), 1);
    }
}
