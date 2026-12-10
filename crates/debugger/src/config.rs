//! Attach configuration: the upstream `minecraft-js` attach fields plus Beacon's own
//! (`project`, `beaconTarget`, `beaconOutput`, `listenAddress`).

use crate::reload::ReloadOptions;
use beacon_engine::debug::{self, Mode};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// Everything a session needs to reach the game and map its scripts.
#[derive(Debug, Clone, PartialEq)]
pub struct AttachConfig {
    pub mode: Mode,
    /// Where to connect in `connect` mode (upstream default `localhost`).
    pub host: String,
    pub port: u16,
    /// Where to listen in `listen` mode. Deviation: upstream listens on every interface; the
    /// default here is loopback, remote games need an explicit address.
    pub listen_address: String,
    /// Empty when unset (upstream uses `''`).
    pub local_root: PathBuf,
    pub source_map_root: Option<PathBuf>,
    pub generated_source_root: Option<PathBuf>,
    /// Module name as the game reports it -> the local generated file standing for it.
    pub module_mapping: BTreeMap<String, String>,
    /// Lowercased; `None` when unset or not a UUID.
    pub target_module_uuid: Option<String>,
    pub passcode: Option<String>,
    /// Folder that mapped paths in game output are shown relative to (project root or cwd).
    pub working_dir: PathBuf,
    /// Reload on source change (`reloadOnSourceChanges`); off by default.
    pub reload: ReloadOptions,
}

impl AttachConfig {
    pub fn new(working_dir: PathBuf) -> Self {
        Self {
            mode: Mode::Connect,
            host: "localhost".into(),
            port: debug::DEFAULT_PORT,
            listen_address: "127.0.0.1".into(),
            local_root: PathBuf::new(),
            source_map_root: None,
            generated_source_root: None,
            module_mapping: BTreeMap::new(),
            target_module_uuid: None,
            passcode: None,
            working_dir,
            reload: ReloadOptions::default(),
        }
    }

    /// Sets the target if `uuid` is one (lowercased); anything else leaves it unset, so the
    /// handshake falls back to the only plugin or to selection, like upstream.
    pub fn set_target(&mut self, uuid: Option<&str>) {
        self.target_module_uuid = uuid
            .filter(|u| crate::protocol::is_uuid(u))
            .map(str::to_ascii_lowercase);
    }

    /// Fills the Beacon defaults of `project`'s dev `target` / `output` (absolute roots, dev
    /// module UUID, port, mode, host) into every field the caller did not set explicitly.
    pub fn apply_project(
        &mut self,
        project: &Path,
        target: Option<&str>,
        output: Option<&str>,
        explicit: &Explicit,
    ) -> Result<(), String> {
        let mode = if explicit.mode {
            self.mode
        } else {
            Mode::Connect
        };
        let mut c = debug::resolve(project, target, output, mode).map_err(|d| {
            d.iter()
                .map(|d| format!("{}: {}", d.code.id(), d.message))
                .collect::<Vec<_>>()
                .join("; ")
        })?;
        c.absolutize(project);
        if !explicit.local_root {
            self.local_root = normalize(Path::new(&c.local_root));
        }
        if !explicit.source_map_root {
            self.source_map_root = Some(normalize(Path::new(&c.source_map_root)));
        }
        if !explicit.generated_source_root {
            self.generated_source_root = Some(normalize(Path::new(&c.generated_source_root)));
        }
        if !explicit.target {
            self.set_target(Some(&c.target_module_uuid));
        }
        if !explicit.port {
            self.port = c.port;
        }
        if !explicit.mode {
            self.mode = c.mode;
        }
        if let (false, Some(h)) = (explicit.host, c.host) {
            self.host = h;
        }
        Ok(())
    }

    /// From DAP `attach` arguments. `cwd` resolves a relative `project` and is the working
    /// folder when there is no project. Errors are `(DAP error id, message)`.
    pub fn from_dap(args: &Value, cwd: &Path) -> Result<Self, (i64, String)> {
        let mut a = args.as_object().cloned().unwrap_or_default();
        let env = |k| std::env::var(k).unwrap_or_default();
        expand_env_prefixes(&mut a, &env("LOCALAPPDATA"), &env("APPDATA"));
        let s = |k: &str| a.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
        let project = s("project").map(|p| cwd.join(p));
        let mut c = Self::new(project.clone().unwrap_or_else(|| cwd.to_path_buf()));
        // upstream: `args.port || parseInt(args.inputPort)`, anything else is error 1001
        let port = match a.get("port").and_then(Value::as_u64).filter(|p| *p != 0) {
            Some(p) => Some(p),
            None => s("inputPort").and_then(parse_int),
        };
        let explicit = Explicit {
            local_root: s("localRoot").is_some(),
            source_map_root: s("sourceMapRoot").is_some(),
            generated_source_root: s("generatedSourceRoot").is_some(),
            target: s("targetModuleUuid").is_some(),
            port: port.is_some(),
            mode: s("mode").is_some(),
            host: s("host").is_some(),
        };
        if s("mode") == Some("listen") {
            c.mode = Mode::Listen;
        }
        if let Some(h) = s("host") {
            c.host = h.into();
        }
        if let Some(h) = s("listenAddress") {
            c.listen_address = h.into();
        }
        c.local_root = s("localRoot")
            .map(|p| normalize(Path::new(p)))
            .unwrap_or_default();
        c.source_map_root = s("sourceMapRoot").map(|p| normalize(Path::new(p)));
        c.generated_source_root = s("generatedSourceRoot").map(|p| normalize(Path::new(p)));
        c.set_target(s("targetModuleUuid"));
        c.passcode = a.get("passcode").and_then(Value::as_str).map(str::to_owned);
        if let Some(r) = a.get("reloadOnSourceChanges") {
            c.reload = ReloadOptions::from_json(r);
        }
        if let Some(m) = a.get("moduleMapping").and_then(Value::as_object) {
            c.module_mapping = m
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect();
        }
        let beacon = s("beaconTarget").is_some() || s("beaconOutput").is_some();
        if beacon {
            let root = project.unwrap_or_else(|| cwd.to_path_buf());
            c.apply_project(&root, s("beaconTarget"), s("beaconOutput"), &explicit)
                .map_err(|e| (1005, format!("Failed to resolve the Beacon project: {e}")))?;
        }
        match port {
            Some(p) => {
                c.port = u16::try_from(p).map_err(|_| (1001, invalid_port(&a)))?;
            }
            None if beacon => {}
            None => return Err((1001, invalid_port(&a))),
        }
        Ok(c)
    }
}

/// Which fields the user set; those win over resolved project defaults.
#[derive(Debug, Clone, Default)]
pub struct Explicit {
    pub local_root: bool,
    pub source_map_root: bool,
    pub generated_source_root: bool,
    pub target: bool,
    pub port: bool,
    pub mode: bool,
    pub host: bool,
}

fn invalid_port(a: &Map<String, Value>) -> String {
    let shown = match a.get("inputPort") {
        Some(Value::String(s)) => s.clone(),
        Some(v) if !v.is_null() => v.to_string(),
        _ => "undefined".into(),
    };
    format!("Failed to attach to Minecraft, invalid port \"{shown}\".")
}

/// JS `parseInt(s)` for base 10: leading whitespace, optional sign, then the leading digits.
fn parse_int(s: &str) -> Option<u64> {
    let t = s.trim_start();
    let t = t.strip_prefix('+').unwrap_or(t);
    let digits: String = t.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Upstream `resolveEnvironmentVariables`: a top-level string starting with `%localappdata%`
/// or `%appdata%` (any case) is rebased on `LOCALAPPDATA` / `APPDATA`.
fn expand_env_prefixes(a: &mut Map<String, Value>, local_app_data: &str, app_data: &str) {
    for v in a.values_mut() {
        let Value::String(s) = v else { continue };
        for (var, base) in [("%localappdata%", local_app_data), ("%appdata%", app_data)] {
            if s.get(..var.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(var))
            {
                let rest = s[var.len()..].trim_start_matches(['/', '\\']);
                *s = normalize(&Path::new(base).join(rest))
                    .to_string_lossy()
                    .into_owned();
                break;
            }
        }
    }
}

/// Lexical normalization (`path.normalize`): drops `.`, folds `..` where possible.
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                let last = out.components().next_back();
                match last {
                    Some(Component::Normal(_)) => {
                        out.pop();
                    }
                    Some(Component::RootDir | Component::Prefix(_)) => {}
                    _ => out.push(".."),
                }
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg(v: Value) -> Result<AttachConfig, (i64, String)> {
        AttachConfig::from_dap(&v, Path::new("/w"))
    }

    #[test]
    fn port_rules_follow_upstream() {
        assert_eq!(cfg(json!({"port": 19144})).unwrap().port, 19144);
        assert_eq!(cfg(json!({"inputPort": " 1234x"})).unwrap().port, 1234);
        assert_eq!(cfg(json!({"port": 0, "inputPort": "77"})).unwrap().port, 77);
        let e = cfg(json!({"inputPort": "abc"})).unwrap_err();
        assert_eq!(
            e,
            (
                1001,
                "Failed to attach to Minecraft, invalid port \"abc\".".into()
            )
        );
        let e = cfg(json!({})).unwrap_err();
        assert_eq!(
            e.1,
            "Failed to attach to Minecraft, invalid port \"undefined\"."
        );
        assert_eq!(cfg(json!({"port": 70000})).unwrap_err().0, 1001);
    }

    #[test]
    fn fields_and_defaults() {
        let c = cfg(json!({
            "port": 1, "mode": "listen", "localRoot": "/a/./b/../c",
            "sourceMapRoot": "/m", "targetModuleUuid": "ABCDEF01-2345-6789-ABCD-EF0123456789",
            "passcode": "pw", "moduleMapping": {"@x/y": "/l/y.js", "bad": 3},
        }))
        .unwrap();
        assert_eq!(c.mode, Mode::Listen);
        assert_eq!(c.host, "localhost");
        assert_eq!(c.listen_address, "127.0.0.1");
        assert_eq!(c.local_root, PathBuf::from("/a/c"));
        assert_eq!(c.source_map_root, Some("/m".into()));
        assert_eq!(c.generated_source_root, None);
        assert_eq!(
            c.target_module_uuid.as_deref(),
            Some("abcdef01-2345-6789-abcd-ef0123456789")
        );
        assert_eq!(c.passcode.as_deref(), Some("pw"));
        assert_eq!(c.module_mapping.len(), 1);
        assert_eq!(c.working_dir, PathBuf::from("/w"));
        let c = cfg(json!({"port": 1, "targetModuleUuid": "nope", "project": "p"})).unwrap();
        assert_eq!(c.target_module_uuid, None);
        assert_eq!(c.mode, Mode::Connect);
        assert_eq!(c.working_dir, PathBuf::from("/w/p"));
    }

    #[test]
    fn reload_on_source_changes_option() {
        let c = cfg(json!({"port": 1})).unwrap();
        assert_eq!(c.reload, ReloadOptions::default());
        assert!(!c.reload.enabled && c.reload.delay_ms == 100 && c.reload.glob.is_none());
        let c = cfg(json!({"port": 1, "reloadOnSourceChanges": {"enabled": true, "delay": 7, "globPattern": "a/**"}})).unwrap();
        assert_eq!(
            c.reload,
            ReloadOptions {
                enabled: true,
                delay_ms: 7,
                glob: Some("a/**".into())
            }
        );
    }

    #[test]
    fn localappdata_prefix() {
        let mut a = json!({"sourceMapRoot": "%LocalAppData%/x/y", "localRoot": "%APPDATA%\\r", "n": 1, "o": "keep"})
            .as_object()
            .cloned()
            .unwrap();
        expand_env_prefixes(&mut a, "/lad", "/ad");
        assert_eq!(
            Path::new(a["sourceMapRoot"].as_str().unwrap()),
            Path::new("/lad/x/y")
        );
        assert_eq!(
            Path::new(a["localRoot"].as_str().unwrap()),
            Path::new("/ad/r")
        );
        assert_eq!(a["o"], "keep");
    }

    #[test]
    fn unresolvable_project_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        let e = AttachConfig::from_dap(&json!({"beaconTarget": "dev"}), d.path()).unwrap_err();
        assert_eq!(e.0, 1005);
    }
}
