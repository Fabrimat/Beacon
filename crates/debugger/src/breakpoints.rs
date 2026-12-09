//! Source breakpoints -> the game's generated-file breakpoints.
//!
//! The game knows breakpoints per generated file, the editor per original source. Several
//! sources can map into one generated file (a bundle), so every request sends the complete set
//! for that file. Two handlers, picked by the negotiated protocol version:
//! - [`Breakpoints`] (v6+): a `setBreakpoints` request the game answers with a `verified` flag
//!   per line; only the requesting source's statuses go back to the editor;
//! - [`Legacy`] (before v6): one fire-and-forget `breakpoints` message per generated file.
//!
//! Each handler call is split in `prepare` (map positions) and `finish` (read the game's
//! answer) so the session never holds a lock while it waits for the game.

use crate::protocol::Outgoing;
use crate::sourcemap::{self, Position, SourceMaps};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The source-map lookups breakpoints need. Implemented by [`SourceMaps`]; the tests use a
/// fixed table so the merge logic is exercised without real maps.
pub trait Mapper {
    fn generated_remote_path(&mut self, original: &Path) -> Result<String, sourcemap::Error>;
    fn generated_position(
        &mut self,
        original: &Path,
        pos: Position,
    ) -> Result<Option<Position>, sourcemap::Error>;
}

impl Mapper for SourceMaps {
    fn generated_remote_path(&mut self, original: &Path) -> Result<String, sourcemap::Error> {
        SourceMaps::generated_remote_path(self, original)
    }
    fn generated_position(
        &mut self,
        original: &Path,
        pos: Position,
    ) -> Result<Option<Position>, sourcemap::Error> {
        SourceMaps::generated_position(self, original, pos)
    }
}

/// A breakpoint as the editor sets it (DAP `SourceBreakpoint`; the column is passed to the map
/// as is, like upstream).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceBreakpoint {
    pub line: u32,
    pub column: Option<u32>,
}

/// One DAP `Breakpoint` of the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub verified: bool,
    pub message: Option<String>,
}

impl Status {
    pub fn to_json(&self) -> Value {
        match &self.message {
            Some(m) => json!({"verified": self.verified, "message": m}),
            None => json!({"verified": self.verified}),
        }
    }
}

pub const UNVERIFIED: &str = "Breakpoint could not be set, source unknown to MC.";

/// What the session must do with the game between `prepare` and `finish`.
#[derive(Debug, Clone, PartialEq)]
pub enum Prepared {
    /// v6: send `setBreakpoints` with these args, then call [`Handler::finish`] with the body.
    Request {
        args: Value,
        primary: Vec<bool>,
        source: PathBuf,
        clear: bool,
    },
    /// Legacy: send these messages; `statuses` is the answer.
    Messages {
        messages: Vec<Outgoing>,
        statuses: Vec<Status>,
    },
}

/// Insertion-ordered cache of the breakpoints of every source (the order sources were first
/// seen, as a JS `Map` iterates; it decides tie order among equal lines).
#[derive(Default)]
struct Cache(Vec<(PathBuf, Vec<SourceBreakpoint>)>);

impl Cache {
    fn set(&mut self, k: &Path, v: Vec<SourceBreakpoint>) {
        match self.0.iter_mut().find(|(p, _)| p == k) {
            Some(e) => e.1 = v,
            None => self.0.push((k.to_path_buf(), v)),
        }
    }
    fn remove(&mut self, k: &Path) {
        self.0.retain(|(p, _)| p != k);
    }
}

/// Generated file and lines of one source's breakpoints.
fn generate(
    maps: &mut dyn Mapper,
    source: &Path,
    bps: &[SourceBreakpoint],
) -> Result<(String, Vec<u32>), String> {
    let path = maps
        .generated_remote_path(source)
        .map_err(|e| e.to_string())?;
    let mut lines = Vec::with_capacity(bps.len());
    for bp in bps {
        let pos = Position {
            line: bp.line,
            column: bp.column.unwrap_or(0),
        };
        let generated = maps
            .generated_position(source, pos)
            .map_err(|e| e.to_string())?;
        // no mapping: line 0, which the game rejects (and v6 reports as unverified)
        lines.push(generated.map_or(0, |p| p.line));
    }
    Ok((path, lines))
}

/// v6+ handler.
#[derive(Default)]
pub struct Breakpoints {
    cache: Cache,
}

impl Breakpoints {
    fn prepare(
        &mut self,
        maps: &mut dyn Mapper,
        source: &Path,
        bps: &[SourceBreakpoint],
    ) -> Result<Prepared, String> {
        self.cache.set(source, bps.to_vec());
        let (path, lines) = generate(maps, source, bps)?;
        let mut all: Vec<(u32, bool)> = lines.into_iter().map(|l| (l, true)).collect();
        // every other source that lands in the same generated file joins the request
        for (other, other_bps) in &self.cache.0 {
            if other != source {
                let (other_path, other_lines) = generate(maps, other, other_bps)?;
                if other_path == path {
                    all.extend(other_lines.into_iter().map(|l| (l, false)));
                }
            }
        }
        all.sort_by_key(|(l, _)| *l); // stable, like `Array.prototype.sort`
        Ok(Prepared::Request {
            args: json!({"path": path, "breakpoints": all.iter().map(|(l, _)| l).collect::<Vec<_>>()}),
            primary: all.iter().map(|(_, p)| *p).collect(),
            source: source.to_path_buf(),
            clear: bps.is_empty(),
        })
    }

    fn finish(
        &mut self,
        primary: &[bool],
        source: &Path,
        clear: bool,
        body: &Value,
    ) -> Result<Vec<Status>, String> {
        let statuses = body["breakpoints"]
            .as_array()
            .and_then(|a| {
                a.iter()
                    .map(|b| b.get("verified").and_then(Value::as_bool))
                    .collect::<Option<Vec<bool>>>()
            })
            .ok_or("Invalid breakpoints status format from debuggee")?;
        if clear {
            self.cache.remove(source);
        }
        if statuses.len() != primary.len() {
            return Err(
                "Breakpoint count mismatch between generated and received breakpoints".into(),
            );
        }
        Ok(primary
            .iter()
            .zip(statuses)
            .filter(|(p, _)| **p)
            .map(|(_, verified)| Status {
                verified,
                message: (!verified).then(|| UNVERIFIED.to_owned()),
            })
            .collect())
    }
}

/// Pre-v6 handler.
#[derive(Default)]
pub struct Legacy {
    cache: Cache,
}

impl Legacy {
    fn prepare(
        &mut self,
        maps: &mut dyn Mapper,
        source: &Path,
        bps: &[SourceBreakpoint],
    ) -> Result<Prepared, String> {
        self.cache.set(source, bps.to_vec());
        // rebuilt from every source on each change: the game replaces a file's set wholesale
        let mut files: Vec<(String, Vec<u32>)> = Vec::new();
        for (s, s_bps) in &self.cache.0 {
            let (path, lines) = generate(maps, s, s_bps)?;
            match files.iter_mut().find(|(p, _)| *p == path) {
                Some(f) => f.1.extend(lines),
                None => files.push((path, lines)),
            }
        }
        if bps.is_empty() {
            self.cache.remove(source);
        }
        Ok(Prepared::Messages {
            messages: files
                .into_iter()
                .map(|(path, lines)| Outgoing::LegacyBreakpoints { path, lines })
                .collect(),
            // Deviation: upstream answers `{}` (no `breakpoints` array) because the old protocol
            // has no verification. DAP requires the array, so every breakpoint reads as verified.
            statuses: bps
                .iter()
                .map(|_| Status {
                    verified: true,
                    message: None,
                })
                .collect(),
        })
    }
}

/// The handler of a connected session.
pub enum Handler {
    V6(Breakpoints),
    Legacy(Legacy),
}

impl Handler {
    pub fn for_version(breakpoints_as_request: bool) -> Self {
        if breakpoints_as_request {
            Self::V6(Breakpoints::default())
        } else {
            Self::Legacy(Legacy::default())
        }
    }

    pub fn prepare(
        &mut self,
        maps: &mut dyn Mapper,
        source: &Path,
        bps: &[SourceBreakpoint],
    ) -> Result<Prepared, String> {
        match self {
            Self::V6(h) => h.prepare(maps, source, bps),
            Self::Legacy(h) => h.prepare(maps, source, bps),
        }
    }

    /// The statuses for the editor from the game's answer to a [`Prepared::Request`].
    pub fn finish(
        &mut self,
        primary: &[bool],
        source: &Path,
        clear: bool,
        body: &Value,
    ) -> Result<Vec<Status>, String> {
        match self {
            Self::V6(h) => h.finish(primary, source, clear, body),
            Self::Legacy(_) => Err("legacy breakpoints have no request to finish".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `a.ts` and `b.ts` both map into `main.js` (line + 100 / + 200), `c.ts` into `c.js`.
    struct Table;
    impl Mapper for Table {
        fn generated_remote_path(&mut self, p: &Path) -> Result<String, sourcemap::Error> {
            match p.file_name().and_then(|n| n.to_str()) {
                Some("a.ts" | "b.ts") => Ok("main.js".into()),
                Some("c.ts") => Ok("c.js".into()),
                _ => Err(sourcemap::Error("no map".into())),
            }
        }
        fn generated_position(
            &mut self,
            p: &Path,
            pos: Position,
        ) -> Result<Option<Position>, sourcemap::Error> {
            let off = match p.file_name().and_then(|n| n.to_str()) {
                Some("a.ts") => 100,
                Some("b.ts") => 200,
                _ => 0,
            };
            Ok((pos.line != 99).then_some(Position {
                line: pos.line + off,
                column: 0,
            }))
        }
    }

    fn bps(lines: &[u32]) -> Vec<SourceBreakpoint> {
        lines
            .iter()
            .map(|&line| SourceBreakpoint { line, column: None })
            .collect()
    }

    fn request(h: &mut Handler, src: &str, lines: &[u32]) -> (Value, Vec<bool>, bool) {
        match h.prepare(&mut Table, Path::new(src), &bps(lines)).unwrap() {
            Prepared::Request {
                args,
                primary,
                clear,
                ..
            } => (args, primary, clear),
            p => panic!("{p:?}"),
        }
    }

    #[test]
    fn v6_merges_sources_of_one_generated_file() {
        let mut h = Handler::for_version(true);
        let (args, primary, _) = request(&mut h, "/p/b.ts", &[5]);
        assert_eq!(args, json!({"path": "main.js", "breakpoints": [205]}));
        assert_eq!(primary, [true]);
        // c.ts lands elsewhere and must not join
        request(&mut h, "/p/c.ts", &[1]);
        let (args, primary, clear) = request(&mut h, "/p/a.ts", &[150, 3]);
        assert_eq!(
            args,
            json!({"path": "main.js", "breakpoints": [103, 205, 250]})
        );
        assert_eq!(primary, [true, false, true]);
        assert!(!clear);
        // only the primary statuses come back, in line order
        let body =
            json!({"breakpoints": [{"verified": true}, {"verified": true}, {"verified": false}]});
        let st = h
            .finish(&primary, Path::new("/p/a.ts"), false, &body)
            .unwrap();
        assert_eq!(
            st,
            [
                Status {
                    verified: true,
                    message: None
                },
                Status {
                    verified: false,
                    message: Some(UNVERIFIED.into())
                }
            ]
        );
    }

    #[test]
    fn v6_rejects_bad_answers_and_clears_empty_sources() {
        let mut h = Handler::for_version(true);
        let (_, primary, _) = request(&mut h, "/p/a.ts", &[1, 2]);
        let one = json!({"breakpoints": [{"verified": true}]});
        let e = h.finish(&primary, Path::new("/p/a.ts"), false, &one);
        assert!(e.unwrap_err().contains("count mismatch"));
        for bad in [
            json!(null),
            json!({"breakpoints": [{"verified": 1}]}),
            json!({}),
        ] {
            assert!(
                h.finish(&primary, Path::new("/p/a.ts"), false, &bad)
                    .unwrap_err()
                    .contains("Invalid")
            );
        }
        // an unmapped line goes out as 0
        let (args, ..) = request(&mut h, "/p/b.ts", &[99]);
        assert_eq!(args["breakpoints"], json!([0, 101, 102]));
        // clearing a.ts drops it from later merges
        let (_, p, clear) = request(&mut h, "/p/a.ts", &[]);
        assert!(clear);
        h.finish(
            &p,
            Path::new("/p/a.ts"),
            true,
            &json!({"breakpoints": [{"verified": false}]}),
        )
        .unwrap();
        let (args, ..) = request(&mut h, "/p/b.ts", &[1]);
        assert_eq!(args["breakpoints"], json!([201]));
    }

    #[test]
    fn legacy_sends_one_message_per_generated_file() {
        let mut h = Handler::for_version(false);
        let msgs = |p: Prepared| match p {
            Prepared::Messages { messages, statuses } => (messages, statuses),
            p => panic!("{p:?}"),
        };
        h.prepare(&mut Table, Path::new("/p/a.ts"), &bps(&[1]))
            .unwrap();
        h.prepare(&mut Table, Path::new("/p/c.ts"), &bps(&[4]))
            .unwrap();
        let (m, st) = msgs(
            h.prepare(&mut Table, Path::new("/p/b.ts"), &bps(&[2, 3]))
                .unwrap(),
        );
        assert_eq!(
            m.iter().map(Outgoing::to_json).collect::<Vec<_>>(),
            [
                json!({"type": "breakpoints", "path": "main.js", "breakpoints": [
                    {"line": 101, "column": 0}, {"line": 202, "column": 0}, {"line": 203, "column": 0}]}),
                json!({"type": "breakpoints", "path": "c.js", "breakpoints": [
                    {"line": 4, "column": 0}]}),
            ]
        );
        assert_eq!(st.len(), 2);
        assert!(st.iter().all(|s| s.verified));
        // clearing c.ts sends its file with no `breakpoints` once, then forgets it
        let (m, st) = msgs(h.prepare(&mut Table, Path::new("/p/c.ts"), &[]).unwrap());
        assert!(st.is_empty());
        assert_eq!(
            m[1].to_json(),
            json!({"type": "breakpoints", "path": "c.js"})
        );
        let (m, _) = msgs(
            h.prepare(&mut Table, Path::new("/p/a.ts"), &bps(&[1]))
                .unwrap(),
        );
        assert_eq!(m.len(), 1);
        // a source without a map fails the whole request
        assert!(
            h.prepare(&mut Table, Path::new("/p/x.ts"), &bps(&[1]))
                .is_err()
        );
    }
}
