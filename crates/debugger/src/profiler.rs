//! Script profiler captures: the game sends a base64 `.cpuprofile`; Beacon writes it as
//! `Capture_<time>_JS.cpuprofile` and, when its `$vscode.locations` map back to original
//! sources, as `Capture_<time>_TS.cpuprofile` too (reference: `profiler-utils.ts`).
//!
//! Security: the game names a folder (`capture_base_path`) but is not trusted with it. Files
//! are only ever written into the folder the user passed to `stopProfiler`, under names this
//! module creates, and never over an existing file.
//!
//! Deviations from upstream: a capture without `$vscode.locations` (or without `nodes`) yields
//! the JS file only (upstream throws before writing the TS file, which comes to the same);
//! the TS file's JSON keys are in alphabetical order (the JSON library does not keep the
//! original order), which changes nothing for readers of the format.

use crate::clock::Utc;
use crate::sourcemap::{Position, SourceMaps, base64_decode_lenient};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The files written for one capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureFiles {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub js_path: Option<PathBuf>,
    /// Only when source maps changed something.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts_path: Option<PathBuf>,
}

impl CaptureFiles {
    /// The file to open first: the TS capture if written, else the JS one.
    pub fn preferred(&self) -> Option<&Path> {
        self.ts_path.as_deref().or(self.js_path.as_deref())
    }
}

/// An original position found for one in the compiled script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapped {
    pub source: String,
    pub line: i64,
    pub column: i64,
}

/// Looks `line` / `column` (the capture's line minus one) of compiled file `name` up in
/// `maps`. A line below zero cannot be asked; a line the maps reject is `None`.
pub fn lookup_with(maps: &mut SourceMaps, name: &str, line: i64, column: i64) -> Option<Mapped> {
    let pos = Position {
        line: u32::try_from(line).ok()?,
        column: u32::try_from(column).ok()?,
    };
    let o = maps.original_position(name, pos).ok()?;
    Some(Mapped {
        source: o.source.to_string_lossy().into_owned(),
        line: i64::from(o.line),
        column: i64::from(o.column),
    })
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))
}

/// Upstream `injectSourceMapIntoProfilerCapture`: maps every `$vscode.locations` entry through
/// `lookup(url, lineNumber - 1, columnNumber)` and rewrites its call frame and location, then
/// gives every node whose function name matches a rewritten frame that frame (keyed by name,
/// the last rewrite of a name wins). Returns whether anything was rewritten; `false` also for a
/// capture that lacks `$vscode.locations` or `nodes` (nothing worth writing).
pub fn inject_source_map(
    profile: &mut Value,
    mut lookup: impl FnMut(&str, i64, i64) -> Option<Mapped>,
) -> bool {
    let mut by_name: HashMap<Option<String>, (Value, Value, Value)> = HashMap::new();
    let mut changed = false;
    {
        let Some(entries) = profile
            .pointer_mut("/$vscode/locations")
            .and_then(Value::as_array_mut)
        else {
            return false;
        };
        for entry in entries.iter_mut() {
            let call_frame = &entry["callFrame"];
            if !entry["callFrame"].is_object() || !entry["locations"][0].is_object() {
                continue;
            }
            let (Some(url), Some(line), Some(column)) = (
                call_frame["url"].as_str().map(str::to_owned),
                int(&call_frame["lineNumber"]),
                int(&call_frame["columnNumber"]),
            ) else {
                continue;
            };
            let Some(m) = lookup(&url, line - 1, column) else {
                continue;
            };
            let cf = &mut entry["callFrame"];
            cf["url"] = Value::from(m.source.clone());
            cf["lineNumber"] = Value::from(m.line);
            cf["columnNumber"] = Value::from(m.column);
            let name = cf["functionName"].as_str().map(str::to_owned);
            by_name.insert(
                name,
                (
                    cf["url"].clone(),
                    cf["lineNumber"].clone(),
                    cf["columnNumber"].clone(),
                ),
            );
            let loc = &mut entry["locations"][0];
            loc["lineNumber"] = Value::from(m.line);
            loc["columnNumber"] = Value::from(m.column);
            if loc["source"].is_object() || loc["source"].is_null() {
                loc["source"]["path"] = Value::from(m.source.clone());
                // upstream splits on backslash only, so a path with forward slashes is the name
                let last = m.source.rsplit('\\').next().unwrap_or(&m.source);
                loc["source"]["name"] = Value::from(last);
            }
            changed = true;
        }
    }
    let Some(nodes) = profile.get_mut("nodes").and_then(Value::as_array_mut) else {
        return false;
    };
    for node in nodes {
        let Some(cf) = node.get_mut("callFrame").filter(|c| c.is_object()) else {
            // upstream throws on a node without a call frame: no TS file
            return false;
        };
        let name = cf["functionName"].as_str().map(str::to_owned);
        if let Some((url, line, column)) = by_name.get(&name) {
            cf["url"] = url.clone();
            cf["lineNumber"] = line.clone();
            cf["columnNumber"] = column.clone();
        }
    }
    changed
}

/// Creates `path` if needed and returns its canonical form: the folder captures go into.
pub fn prepare_captures_dir(path: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(path)?;
    // no `\\?\` prefix on Windows: the path goes to the game and into messages
    dunce::canonicalize(path)
}

/// Whether the folder the game named is the folder the user asked for. Only for a warning: the
/// game's path is never written to, and never touched on disk either (resolving it could reach
/// a game-chosen network host), so this compares the text only: separators and trailing slashes
/// are normalized, and the case is ignored on Windows.
pub fn same_folder(game_path: &str, requested: &Path) -> bool {
    fn norm(p: &str) -> String {
        let s = p.replace('\\', "/");
        let s = s.trim_end_matches('/');
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s.to_owned()
        }
    }
    let req = requested.to_string_lossy();
    // a root (`/`) trims to nothing on both sides
    norm(game_path) == norm(&req)
}

/// Writes a new file; an existing file (or a symlink in its place) is an error, never replaced.
fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(data)
}

/// Largest decoded capture that is written at all; a bigger one is refused, nothing written.
pub const MAX_CAPTURE_BYTES: usize = 64 * 1024 * 1024;
/// Largest decoded capture that is parsed to build the TS file; above it only the JS file.
pub const MAX_MAPPED_BYTES: usize = 32 * 1024 * 1024;

fn too_large() -> String {
    format!(
        "Profiler capture is larger than {} MiB and was not saved.",
        MAX_CAPTURE_BYTES >> 20
    )
}

/// Writes one capture into `dir` (the folder the user configured, canonical). `data_b64` is
/// the game's `capture_data`; `lookup` is the source map lookup (see [`inject_source_map`]).
/// The JS file is written first and kept if the TS step fails. Errors are the texts upstream
/// shows: `Failed to write to temp file: <reason>`.
pub fn write_capture(
    dir: &Path,
    data_b64: &str,
    now: &Utc,
    lookup: impl FnMut(&str, i64, i64) -> Option<Mapped>,
) -> Result<CaptureFiles, String> {
    let stamp = now.capture_stamp();
    let fail = |e: io::Error| format!("Failed to write to temp file: {e}");
    // checked on the text first: decoding must not allocate what is refused anyway
    if data_b64.len() / 4 * 3 > MAX_CAPTURE_BYTES {
        return Err(too_large());
    }
    let data = base64_decode_lenient(data_b64);
    if data.len() > MAX_CAPTURE_BYTES {
        return Err(too_large());
    }
    let js = dir.join(format!("Capture_{stamp}_JS.cpuprofile"));
    write_new(&js, &data).map_err(fail)?;
    let mut files = CaptureFiles {
        js_path: Some(js),
        ts_path: None,
    };
    // a very large capture is kept as the JS file only: parsing it would cost several times its size
    if data.len() > MAX_MAPPED_BYTES {
        return Ok(files);
    }
    let Ok(mut profile) = serde_json::from_slice::<Value>(&data) else {
        return Ok(files);
    };
    if inject_source_map(&mut profile, lookup) {
        let ts = dir.join(format!("Capture_{stamp}_TS.cpuprofile"));
        write_new(&ts, profile.to_string().as_bytes()).map_err(fail)?;
        files.ts_path = Some(ts);
    }
    Ok(files)
}

/// The `.cpuprofile` files of `dir`, by name (the home panel's capture list).
pub fn list_captures(dir: &Path) -> io::Result<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| Path::new(n).extension().is_some_and(|e| e == "cpuprofile"))
        .collect();
    names.sort();
    Ok(names)
}

/// Deletes one capture of `dir`. Only a plain `.cpuprofile` file name is accepted: no path
/// separators, no `..`.
pub fn delete_capture(dir: &Path, file_name: &str) -> io::Result<()> {
    let p = Path::new(file_name);
    let plain = p.file_name().is_some_and(|n| n == p.as_os_str())
        && p.extension().is_some_and(|e| e == "cpuprofile")
        && !file_name.contains(['/', '\\']);
    if !plain {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a capture file name: {file_name}"),
        ));
    }
    fs::remove_file(dir.join(file_name))
}

/// Where captures go when the user names no folder: `<project>/.beacon/profiles`.
pub fn default_captures_dir(project: &Path) -> PathBuf {
    project.join(".beacon").join("profiles")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::base64_encode;
    use serde_json::json;

    fn fixture_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sourcemap")
            .join("esbuild")
    }

    fn maps() -> SourceMaps {
        let d = fixture_dir();
        SourceMaps::new(d.clone(), Some(d.join("out")), None, false)
    }

    fn capture() -> Value {
        let frame = |name: &str, line: i64| json!({"functionName": name, "scriptId": "1", "url": "main.js", "lineNumber": line, "columnNumber": 0});
        json!({
            "startTime": 0,
            "nodes": [
                {"id": 1, "callFrame": {"functionName": "(root)", "scriptId": "0", "url": "", "lineNumber": 0, "columnNumber": 0}},
                {"id": 2, "callFrame": frame("main", 12)},
                {"id": 3, "callFrame": frame("main", 40)},
                {"id": 4, "callFrame": frame("unmapped", 9)},
            ],
            "$vscode": {"locations": [
                {"callFrame": frame("main", 12),
                 "locations": [{"lineNumber": 12, "columnNumber": 0,
                                "source": {"name": "main.js", "path": "main.js", "sourceReference": 0}}]},
                // compiled line 9 is a blank line: no mapping
                {"callFrame": frame("unmapped", 10),
                 "locations": [{"lineNumber": 10, "columnNumber": 0, "source": {"name": "main.js", "path": "main.js"}}]},
                {"callFrame": frame("nolocation", 12), "locations": []},
                {"locations": [{}]},
            ]},
        })
    }

    #[test]
    fn locations_are_mapped_and_nodes_follow_by_function_name() {
        let mut p = capture();
        let mut m = maps();
        let changed = inject_source_map(&mut p, |url, l, c| lookup_with(&mut m, url, l, c));
        assert!(changed);
        let main_ts = fixture_dir()
            .join("src")
            .join("main.ts")
            .to_string_lossy()
            .into_owned();
        let loc = &p["$vscode"]["locations"][0];
        assert_eq!(loc["callFrame"]["url"], main_ts.as_str());
        assert_eq!(loc["callFrame"]["lineNumber"], 3);
        assert_eq!(loc["callFrame"]["columnNumber"], 0);
        assert_eq!(loc["locations"][0]["lineNumber"], 3);
        assert_eq!(loc["locations"][0]["source"]["path"], main_ts.as_str());
        // the name splits on a backslash only, as upstream
        let last = main_ts.rsplit('\\').next().unwrap();
        assert_eq!(loc["locations"][0]["source"]["name"], last);
        assert_eq!(loc["locations"][0]["source"]["sourceReference"], 0);
        // every node named `main` gets the frame, whatever its own position
        for i in [1, 2] {
            let cf = &p["nodes"][i]["callFrame"];
            assert_eq!(
                (cf["url"].as_str(), cf["lineNumber"].as_i64()),
                (Some(main_ts.as_str()), Some(3))
            );
            assert_eq!(cf["scriptId"], "1");
        }
        // untouched: the root, the entry that did not map
        assert_eq!(p["nodes"][0]["callFrame"]["url"], "");
        assert_eq!(p["nodes"][3]["callFrame"]["url"], "main.js");
        assert_eq!(p["$vscode"]["locations"][1]["callFrame"]["url"], "main.js");
    }

    #[test]
    fn windows_style_source_names_use_the_last_segment() {
        let mut p = capture();
        let changed = inject_source_map(&mut p, |_, _, _| {
            Some(Mapped {
                source: "C:\\proj\\src\\main.ts".into(),
                line: 3,
                column: 1,
            })
        });
        assert!(changed);
        assert_eq!(
            p["$vscode"]["locations"][0]["locations"][0]["source"]["name"],
            "main.ts"
        );
    }

    #[test]
    fn last_rewrite_of_a_name_wins_and_the_line_is_shifted_by_one() {
        let mut p = capture();
        p["$vscode"]["locations"] = json!([
            {"callFrame": {"functionName": "f", "url": "a.js", "lineNumber": 5, "columnNumber": 2},
             "locations": [{"source": {}}]},
            {"callFrame": {"functionName": "f", "url": "b.js", "lineNumber": 7, "columnNumber": 3},
             "locations": [{"source": {}}]},
        ]);
        p["nodes"][1]["callFrame"]["functionName"] = json!("f");
        let mut asked = Vec::new();
        let changed = inject_source_map(&mut p, |u, l, c| {
            asked.push((u.to_owned(), l, c));
            Some(Mapped {
                source: format!("{u}.ts"),
                line: l,
                column: c,
            })
        });
        assert!(changed);
        assert_eq!(
            asked,
            [("a.js".to_owned(), 4, 2), ("b.js".to_owned(), 6, 3)]
        );
        assert_eq!(p["nodes"][1]["callFrame"]["url"], "b.js.ts");
    }

    #[test]
    fn nothing_mapped_or_unusable_captures_change_nothing() {
        let mut p = capture();
        assert!(!inject_source_map(&mut p, |_, _, _| None));
        for bad in [
            json!({"nodes": []}),
            json!({"$vscode": {"locations": []}}),
            json!([]),
        ] {
            let mut b = bad;
            assert!(!inject_source_map(&mut b, |_, _, _| panic!("no entries")));
        }
        // a node without a call frame aborts the TS output, like upstream's TypeError
        let mut p = capture();
        p["nodes"][0] = json!({"id": 1});
        assert!(!inject_source_map(&mut p, |_, _, _| Some(Mapped {
            source: "x".into(),
            line: 1,
            column: 0
        })));
    }

    #[test]
    fn no_source_map_root_maps_to_the_local_file() {
        // without maps the lookup is the identity on the local root (line - 1 as asked)
        let mut m = SourceMaps::new(PathBuf::from("/proj"), None, None, false);
        let got = lookup_with(&mut m, "main.js", 11, 4).unwrap();
        assert_eq!((got.line, got.column), (11, 4));
        assert!(got.source.ends_with("main.js"), "{}", got.source);
        assert_eq!(lookup_with(&mut m, "main.js", -1, 0), None);
    }

    #[test]
    fn writes_js_and_ts_files_with_timestamped_names() {
        let dir = tempfile::tempdir().unwrap();
        let canon = prepare_captures_dir(&dir.path().join("a/b")).unwrap();
        assert!(canon.is_dir());
        let now = Utc::from_unix_millis(1_796_811_072_345);
        let raw = capture().to_string();
        let mut m = maps();
        let files = write_capture(&canon, &base64_encode(raw.as_bytes()), &now, |u, l, c| {
            lookup_with(&mut m, u, l, c)
        })
        .unwrap();
        let js = canon.join("Capture_2026-12-09T10-11-12.345Z_JS.cpuprofile");
        let ts = canon.join("Capture_2026-12-09T10-11-12.345Z_TS.cpuprofile");
        assert_eq!(
            files,
            CaptureFiles {
                js_path: Some(js.clone()),
                ts_path: Some(ts.clone())
            }
        );
        assert_eq!(files.preferred(), Some(ts.as_path()));
        // the JS file is the game's data, byte for byte
        assert_eq!(fs::read_to_string(&js).unwrap(), raw);
        let ts_json: Value = serde_json::from_str(&fs::read_to_string(&ts).unwrap()).unwrap();
        assert_eq!(ts_json["nodes"][1]["callFrame"]["lineNumber"], 3);
        assert_eq!(list_captures(&canon).unwrap().len(), 2);
        // the same name again is refused, not overwritten
        let again = write_capture(&canon, &base64_encode(b"{}"), &now, |_, _, _| None);
        assert!(
            again
                .unwrap_err()
                .starts_with("Failed to write to temp file")
        );
        assert_eq!(fs::read_to_string(&js).unwrap(), raw);
    }

    #[test]
    fn huge_captures_are_refused_or_not_mapped() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::from_unix_millis(0);
        // over the write cap: an error, nothing on disk (the text is checked before decoding)
        let too_big = "A".repeat(MAX_CAPTURE_BYTES / 3 * 4 + 8);
        let e = write_capture(dir.path(), &too_big, &now, |_, _, _| None).unwrap_err();
        assert!(e.contains("larger than 64 MiB"), "{e}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        // over the parse cap: the JS file only, and the lookup is never asked
        let mut big = br#"{"nodes": [], "pad": ""#.to_vec();
        big.extend(vec![b'x'; MAX_MAPPED_BYTES + 1]);
        big.extend(br#""}"#);
        let f = write_capture(dir.path(), &base64_encode(&big), &now, |_, _, _| {
            panic!("not parsed")
        })
        .unwrap();
        assert!(f.js_path.is_some() && f.ts_path.is_none());
    }

    #[test]
    fn captures_without_mapping_write_only_the_js_file() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::from_unix_millis(0);
        for data in [br#"{"nodes": []}"#.as_slice(), b"not json"] {
            let sub = prepare_captures_dir(&dir.path().join(format!("{}", data.len()))).unwrap();
            let f = write_capture(&sub, &base64_encode(data), &now, |_, _, _| None).unwrap();
            assert!(f.js_path.is_some() && f.ts_path.is_none());
            assert_eq!(f.preferred(), f.js_path.as_deref());
        }
    }

    #[test]
    fn folder_check_list_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let canon = dir.path().canonicalize().unwrap();
        assert!(same_folder(canon.to_str().unwrap(), &canon));
        assert!(!same_folder("/somewhere/else", &canon));
        // text only: separators, trailing slashes; a UNC-like name is not resolved
        assert!(same_folder("/a/b/", Path::new("/a/b")));
        assert!(same_folder("/a\\b", Path::new("/a/b")));
        assert!(!same_folder(
            "\\\\no-such-host.invalid\\share\\x",
            Path::new("/a/b")
        ));
        assert_eq!(same_folder("/A/B", Path::new("/a/b")), cfg!(windows));
        fs::write(canon.join("b.cpuprofile"), "{}").unwrap();
        fs::write(canon.join("a.cpuprofile"), "{}").unwrap();
        fs::write(canon.join("notes.txt"), "x").unwrap();
        fs::write(canon.join("c.cpuprofile.bak"), "x").unwrap();
        assert_eq!(
            list_captures(&canon).unwrap(),
            ["a.cpuprofile", "b.cpuprofile"]
        );
        for bad in [
            "../x.cpuprofile",
            "sub/x.cpuprofile",
            "notes.txt",
            "..",
            "a\\b.cpuprofile",
            "",
        ] {
            assert!(delete_capture(&canon, bad).is_err(), "{bad}");
        }
        delete_capture(&canon, "a.cpuprofile").unwrap();
        assert_eq!(list_captures(&canon).unwrap(), ["b.cpuprofile"]);
        assert!(delete_capture(&canon, "a.cpuprofile").is_err());
        assert!(list_captures(&canon.join("missing")).is_err());
        assert_eq!(
            default_captures_dir(Path::new("/p")),
            Path::new("/p").join(".beacon").join("profiles")
        );
    }
}
