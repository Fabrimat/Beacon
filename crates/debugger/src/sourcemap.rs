//! Source maps: original (TS) <-> generated (JS) positions and the game's script paths.
//! Lines are 1-based, columns 0-based (the source-map convention).
//!
//! The lookup semantics (bias search, sticky bias switch, path keys) deliberately follow the
//! npm `source-map` 0.7 consumer that the Mojang VS Code extension is built on, so breakpoints
//! land on the same lines in both debuggers.

use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A position in a generated or original file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    pub column: u32,
}

/// An original-source position resolved from a generated one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginalPosition {
    pub source: PathBuf,
    pub line: u32,
    pub column: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}

// ---------------------------------------------------------------------------------------------
// Path helpers. Lexical only (no filesystem access, no canonicalize), and parameterised on the
// path flavour so the Windows behaviour is testable on any host.
// ---------------------------------------------------------------------------------------------

const WIN: bool = cfg!(windows);

fn sep(windows: bool) -> char {
    if windows { '\\' } else { '/' }
}

fn is_sep(c: char, windows: bool) -> bool {
    c == '/' || (windows && c == '\\')
}

/// Splits `p` into its root (`/`, `C:\`, `C:`, `\\host\share\`, `\`) and the remainder.
fn split_root(p: &str, windows: bool) -> (&str, &str) {
    let b = p.as_bytes();
    if windows {
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            let n = if b.len() >= 3 && is_sep(b[2] as char, true) {
                3
            } else {
                2
            };
            return p.split_at(n);
        }
        if b.len() >= 2 && is_sep(b[0] as char, true) && is_sep(b[1] as char, true) {
            // UNC: \\host\share[\]
            let rest = &p[2..];
            let mut seps = 0;
            let mut end = p.len();
            for (i, c) in rest.char_indices() {
                if is_sep(c, true) {
                    seps += 1;
                    if seps == 2 {
                        end = 2 + i + 1;
                        break;
                    }
                }
            }
            return p.split_at(end);
        }
    }
    if b.first().is_some_and(|&c| is_sep(c as char, windows)) {
        return p.split_at(1);
    }
    ("", p)
}

pub fn is_absolute_for(p: &str, windows: bool) -> bool {
    let (root, _) = split_root(p, windows);
    if windows {
        // "C:foo" is drive-relative, not absolute.
        root.len() >= 3 || root.len() == 1
    } else {
        !root.is_empty()
    }
}

/// Lexical normalisation like Node's `path.normalize`: resolves `.` and `..`, collapses
/// separators, and on Windows converts `/` to `\` and uppercases the drive letter.
/// Trailing separators are dropped (both sides of every comparison go through here).
pub fn normalize_path_for(p: &str, windows: bool) -> String {
    let (root, rest) = split_root(p, windows);
    let mut root_out: String = if windows {
        root.chars()
            .map(|c| if c == '/' { '\\' } else { c })
            .collect()
    } else {
        root.to_string()
    };
    if windows && root_out.len() >= 2 && root_out.as_bytes()[1] == b':' {
        let drive = root_out.as_bytes()[0].to_ascii_uppercase() as char;
        root_out = format!("{drive}{}", &root_out[1..]);
    }
    // A bare "C:" root is drive-relative, so `..` may still climb out of it.
    let anchored = !root_out.is_empty() && (!windows || root_out.ends_with('\\'));
    let mut parts: Vec<&str> = Vec::new();
    for comp in rest.split(|c| is_sep(c, windows)) {
        match comp {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !anchored {
                    parts.push("..");
                }
            }
            c => parts.push(c),
        }
    }
    let joined = parts.join(&sep(windows).to_string());
    if joined.is_empty() && root_out.is_empty() {
        return ".".to_string();
    }
    format!("{root_out}{joined}")
}

pub fn normalize_path(p: &str) -> String {
    normalize_path_for(p, WIN)
}

/// The game expects forward slashes on every platform.
pub fn normalize_path_for_remote(p: &str) -> String {
    p.replace('\\', "/")
}

fn join_for(base: &str, rel: &str, windows: bool) -> String {
    if base.is_empty() {
        return normalize_path_for(rel, windows);
    }
    normalize_path_for(&format!("{base}{}{rel}", sep(windows)), windows)
}

/// `path.resolve(base, p)` for an absolute `base`.
fn resolve_for(base: &str, p: &str, windows: bool) -> String {
    if is_absolute_for(p, windows) {
        normalize_path_for(p, windows)
    } else {
        join_for(base, p, windows)
    }
}

fn dirname_for(p: &str, windows: bool) -> String {
    let n = normalize_path_for(p, windows);
    let (root, rest) = split_root(&n, windows);
    match rest.rfind(|c| is_sep(c, windows)) {
        Some(i) => format!("{root}{}", &rest[..i]),
        None if !root.is_empty() => root.to_string(),
        None => ".".to_string(),
    }
}

fn basename_for(p: &str, windows: bool) -> String {
    let (_, rest) = split_root(p, windows);
    let rest = rest.trim_end_matches(|c| is_sep(c, windows));
    rest.rsplit(|c| is_sep(c, windows))
        .next()
        .unwrap_or("")
        .to_string()
}

/// `path.relative(from, to)`: both are resolved lexically first. Returns `to` unchanged when
/// the roots differ (different drives).
fn relative_for(from: &str, to: &str, windows: bool) -> String {
    let f = normalize_path_for(from, windows);
    let t = normalize_path_for(to, windows);
    let (froot, frest) = split_root(&f, windows);
    let (troot, trest) = split_root(&t, windows);
    let same_root = if windows {
        froot.eq_ignore_ascii_case(troot)
    } else {
        froot == troot
    };
    if !same_root {
        return t;
    }
    let eq = |a: &str, b: &str| {
        if windows {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    let parts = |s: &'_ str| -> Vec<String> {
        s.split(|c| is_sep(c, windows))
            .filter(|s| !s.is_empty() && *s != ".")
            .map(str::to_string)
            .collect()
    };
    let (fparts, tparts) = (parts(frest), parts(trest));
    let mut common = 0;
    while common < fparts.len() && common < tparts.len() && eq(&fparts[common], &tparts[common]) {
        common += 1;
    }
    let mut out: Vec<&str> = vec![".."; fparts.len() - common];
    out.extend(tparts[common..].iter().map(String::as_str));
    out.join(&sep(windows).to_string())
}

/// Node's `path.extname`: the last `.suffix` of the base name, none for dotfiles.
fn extname(name: &str) -> &str {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rfind('.') {
        Some(i) if i > 0 => &base[i..],
        _ => "",
    }
}

// ---------------------------------------------------------------------------------------------
// VLQ and source map v3 parsing.
// ---------------------------------------------------------------------------------------------

fn b64_digit(c: u8) -> Option<u32> {
    match c {
        b'A'..=b'Z' => Some((c - b'A') as u32),
        b'a'..=b'z' => Some((c - b'a') as u32 + 26),
        b'0'..=b'9' => Some((c - b'0') as u32 + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Decodes one base64 VLQ value from `bytes` starting at `*i`, advancing `*i`.
fn vlq_decode(bytes: &[u8], i: &mut usize) -> Result<i64, String> {
    let mut result: i64 = 0;
    let mut shift = 0u32;
    loop {
        let Some(&c) = bytes.get(*i) else {
            return Err("Expected more digits in base 64 VLQ value.".to_string());
        };
        let Some(digit) = b64_digit(c) else {
            return Err(format!(
                "Invalid base 64 character '{}' in mappings.",
                c as char
            ));
        };
        *i += 1;
        if shift > 55 {
            return Err("Base 64 VLQ value is too large.".to_string());
        }
        result += ((digit & 31) as i64) << shift;
        shift += 5;
        if digit & 32 == 0 {
            break;
        }
    }
    let magnitude = result >> 1;
    Ok(if result & 1 == 1 {
        -magnitude
    } else {
        magnitude
    })
}

#[derive(Debug, Clone, Copy)]
struct Mapping {
    gen_line: u32,
    gen_col: u32,
    source: Option<u32>,
    orig_line: u32,
    orig_col: u32,
}

fn add_checked(base: i64, delta: i64, what: &str) -> Result<i64, String> {
    let v = base
        .checked_add(delta)
        .ok_or_else(|| format!("{what} out of range in mappings."))?;
    if !(0..u32::MAX as i64).contains(&v) {
        return Err(format!("{what} out of range in mappings."));
    }
    Ok(v)
}

fn parse_mappings(mappings: &str, source_count: usize) -> Result<Vec<Mapping>, String> {
    let bytes = mappings.as_bytes();
    let mut out = Vec::new();
    let (mut gen_line, mut gen_col) = (1u32, 0i64);
    let (mut source, mut orig_line, mut orig_col) = (0i64, 0i64, 0i64);
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b';' => {
                gen_line = gen_line
                    .checked_add(1)
                    .ok_or_else(|| "Too many lines in mappings.".to_string())?;
                gen_col = 0;
                i += 1;
                continue;
            }
            b',' => {
                i += 1;
                continue;
            }
            _ => {}
        }
        let mut seg: Vec<i64> = Vec::with_capacity(5);
        while i < bytes.len() && bytes[i] != b',' && bytes[i] != b';' {
            seg.push(vlq_decode(bytes, &mut i)?);
        }
        gen_col = add_checked(gen_col, seg[0], "Generated column")?;
        let mut m = Mapping {
            gen_line,
            gen_col: gen_col as u32,
            source: None,
            orig_line: 0,
            orig_col: 0,
        };
        if seg.len() > 1 {
            if seg.len() == 2 {
                return Err("Found a source, but no line and column".to_string());
            }
            if seg.len() == 3 {
                return Err("Found a source and line, but no column".to_string());
            }
            source = add_checked(source, seg[1], "Source index")?;
            if source as usize >= source_count {
                return Err(format!("No element indexed by {source}"));
            }
            orig_line = add_checked(orig_line, seg[2], "Original line")?;
            orig_col = add_checked(orig_col, seg[3], "Original column")?;
            // The name delta (5th field) is irrelevant here: names are ignored.
            m.source = Some(source as u32);
            // Original lines are exposed 1-based, as the source-map library does.
            m.orig_line = orig_line as u32 + 1;
            m.orig_col = orig_col as u32;
        }
        out.push(m);
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Bias {
    /// Largest element <= needle.
    GreatestLowerBound,
    /// Smallest element >= needle.
    LeastUpperBound,
}

impl Bias {
    fn flipped(self) -> Bias {
        match self {
            Bias::GreatestLowerBound => Bias::LeastUpperBound,
            Bias::LeastUpperBound => Bias::GreatestLowerBound,
        }
    }
}

/// Index of the mapping `bias` selects for `needle`, mirroring the wasm consumer of source-map
/// 0.7.4: Rust's `binary_search_by` (exact match: whichever equal element the search lands on),
/// otherwise the neighbour on the biased side. Equal keys are therefore NOT normalised to the
/// first or last of a run; the arrays are fully ordered so the result is deterministic.
fn search<T, K: Ord>(hay: &[T], needle: &K, key: impl Fn(&T) -> K, bias: Bias) -> Option<usize> {
    let mut size = hay.len();
    if size == 0 {
        return None;
    }
    let mut base = 0usize;
    while size > 1 {
        let half = size / 2;
        let mid = base + half;
        if key(&hay[mid]).cmp(needle) != Ordering::Greater {
            base = mid;
        }
        size -= half;
    }
    match key(&hay[base]).cmp(needle) {
        Ordering::Equal => Some(base),
        Ordering::Less => match bias {
            // the insertion point is base + 1
            Bias::LeastUpperBound => (base + 1 < hay.len()).then_some(base + 1),
            Bias::GreatestLowerBound => Some(base),
        },
        Ordering::Greater => match bias {
            Bias::LeastUpperBound => Some(base),
            Bias::GreatestLowerBound => base.checked_sub(1),
        },
    }
}

/// A parsed source map v3 (sections / indexed maps are not supported).
struct ParsedMap {
    /// Sources with `sourceRoot` prefixed, as the library's `sources` getter returns them.
    sources: Vec<String>,
    /// Sorted by generated line, column.
    by_generated: Vec<Mapping>,
    /// Mappings that have a source, sorted by source, original line, original column.
    by_original: Vec<Mapping>,
}

fn normalize_url(s: &str) -> String {
    let abs = s.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for comp in s.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !abs {
                    parts.push("..");
                }
            }
            c => parts.push(c),
        }
    }
    let joined = parts.join("/");
    if abs {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

fn source_url(root: &str, source: &str) -> String {
    let mut s = normalize_url(source);
    // an absolute source under an absolute root stays as it is (the library relativises and
    // re-joins it, which is a no-op)
    let abs_under_abs_root = root.starts_with('/') && s.starts_with('/');
    if !root.is_empty() && !abs_under_abs_root {
        let mut prefix = root.to_string();
        if !prefix.ends_with('/') && !s.starts_with('/') {
            prefix.push('/');
        }
        s = normalize_url(&format!("{prefix}{s}"));
    }
    s
}

impl ParsedMap {
    fn parse(json: &serde_json::Value) -> Result<ParsedMap, String> {
        let obj = json
            .as_object()
            .ok_or_else(|| "Source map is not a JSON object.".to_string())?;
        match obj.get("version").and_then(|v| v.as_i64()) {
            Some(3) => {}
            other => {
                return Err(format!(
                    "Unsupported version: {}",
                    other.map_or("none".to_string(), |v| v.to_string())
                ));
            }
        }
        if obj.contains_key("sections") {
            return Err("Indexed source maps (sections) are not supported.".to_string());
        }
        let raw_sources = obj
            .get("sources")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "Source map has no 'sources' array.".to_string())?;
        let root = obj.get("sourceRoot").and_then(|v| v.as_str()).unwrap_or("");
        let mut sources = Vec::with_capacity(raw_sources.len());
        for s in raw_sources {
            let s = s
                .as_str()
                .ok_or_else(|| "Source map 'sources' must be strings.".to_string())?;
            sources.push(source_url(root, s));
        }
        let mappings = obj
            .get("mappings")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Source map has no 'mappings' string.".to_string())?;
        let mut by_generated = parse_mappings(mappings, sources.len())?;
        // source-less segments sort after sourced ones at the same generated position
        by_generated.sort_by_key(|m| {
            (
                m.gen_line,
                m.gen_col,
                m.source.is_none(),
                m.source,
                m.orig_line,
                m.orig_col,
            )
        });
        let mut by_original: Vec<Mapping> = by_generated
            .iter()
            .copied()
            .filter(|m| m.source.is_some())
            .collect();
        by_original.sort_by_key(|m| (m.source, m.orig_line, m.orig_col, m.gen_line, m.gen_col));
        Ok(ParsedMap {
            sources,
            by_generated,
            by_original,
        })
    }

    /// `generatedPositionFor` for the source at `source`; None when not found.
    fn generated_for(&self, source: u32, line: u32, col: u32, bias: Bias) -> Option<Position> {
        let needle = (source, line, col);
        let idx = search(
            &self.by_original,
            &needle,
            |m| (m.source.unwrap_or(u32::MAX), m.orig_line, m.orig_col),
            bias,
        )?;
        let m = self.by_original[idx];
        if m.source == Some(source) {
            Some(Position {
                line: m.gen_line,
                column: m.gen_col,
            })
        } else {
            None
        }
    }

    /// `originalPositionFor`: (source index, line, column) or None.
    fn original_for(&self, line: u32, col: u32, bias: Bias) -> Option<(u32, u32, u32)> {
        let needle = (line, col);
        let idx = search(
            &self.by_generated,
            &needle,
            |m| (m.gen_line, m.gen_col),
            bias,
        )?;
        let m = self.by_generated[idx];
        if m.gen_line == line {
            // A segment without a source yields no original line.
            m.source.map(|s| (s, m.orig_line, m.orig_col))
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Loading.
// ---------------------------------------------------------------------------------------------

/// Lenient base64 decoding (like Node's `Buffer.from(s, 'base64')`): url-safe alphabet accepted,
/// unknown characters skipped, decoding stops at the first `=`.
pub(crate) fn base64_decode_lenient(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        if c == b'=' {
            break;
        }
        let Some(d) = b64_digit(c) else { continue };
        acc = (acc << 6) | d;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// Finds the first `//# sourceMappingURL=data:application/json;...base64,<payload>` and returns
/// the payload (the part after the last `base64,` on that line, like the greedy upstream regex).
fn find_inline_map(js: &str) -> Option<&str> {
    const PREFIX: &str = "//# sourceMappingURL=data:application/json;";
    for line in js.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        let mut from = 0;
        while let Some(pos) = line[from..].find(PREFIX) {
            let rest = &line[from + pos + PREFIX.len()..];
            if let Some(i) = rest.rfind("base64,") {
                return Some(&rest[i + "base64,".len()..]);
            }
            from += pos + PREFIX.len();
        }
    }
    None
}

/// Files under `root` with extension `ext`, breadth-first, sorted by name within a directory so
/// the "first map wins" rule is deterministic. Paths are relative to `root`.
fn list_files(root: &Path, ext: &str) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut queue: VecDeque<PathBuf> = VecDeque::from([PathBuf::new()]);
    while let Some(rel) = queue.pop_front() {
        let mut entries: Vec<_> = std::fs::read_dir(root.join(&rel))?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name();
            let rel_path = rel.join(&name);
            if e.file_type()?.is_dir() {
                queue.push_back(rel_path);
            } else if extname(&name.to_string_lossy()) == ext {
                // symlinks to files are accepted, symlinked directories are not followed
                out.push(rel_path);
            }
        }
    }
    Ok(out)
}

/// Everything needed to translate for one (map, original source) pair.
struct MapInfo {
    /// Folder of the map file; relative source paths in the map resolve against it.
    map_dir: String,
    /// Path of the generated file relative to the generated root.
    generated_relative: String,
    map: Arc<ParsedMap>,
    /// Index of this original source within the map.
    source_index: u32,
}

enum LoadError {
    /// Passed through verbatim.
    Plain(String),
    /// Wrapped in the generic "failed to load" message.
    Internal(String),
}

/// Loads maps lazily from `source_map_root` (recursive) and caches them until `clear_cache`.
pub struct SourceMaps {
    local_root: String,
    source_map_root: Option<String>,
    generated_source_root: Option<String>,
    inline: bool,
    loaded: bool,
    /// Normalized absolute original path -> map.
    original_lookup: HashMap<String, Arc<MapInfo>>,
    /// Normalized generated relative path -> map (first wins).
    generated_lookup: HashMap<String, Arc<MapInfo>>,
    /// Shared by both directions, as upstream; flips for good once the alternate bias works.
    bias: Bias,
}

impl SourceMaps {
    pub fn new(
        local_root: PathBuf,
        source_map_root: Option<PathBuf>,
        generated_source_root: Option<PathBuf>,
        inline: bool,
    ) -> Self {
        let norm = |p: PathBuf| normalize_path(&p.to_string_lossy());
        SourceMaps {
            local_root: norm(local_root),
            source_map_root: source_map_root
                .filter(|p| !p.as_os_str().is_empty())
                .map(norm),
            generated_source_root: generated_source_root
                .filter(|p| !p.as_os_str().is_empty())
                .map(norm),
            inline,
            loaded: false,
            original_lookup: HashMap::new(),
            generated_lookup: HashMap::new(),
            bias: Bias::LeastUpperBound,
        }
    }

    /// Maps rooted at the folder of a `moduleMapping` entry's file (mirrors upstream's
    /// per-module map creation).
    pub fn for_module(local_root: PathBuf, mapped_file_path: &Path) -> Self {
        let dir = dirname_for(&mapped_file_path.to_string_lossy(), WIN);
        SourceMaps::new(local_root, Some(PathBuf::from(dir)), None, false)
    }

    pub fn clear_cache(&mut self) {
        self.loaded = false;
        self.original_lookup.clear();
        self.generated_lookup.clear();
    }

    fn load(&mut self) -> Result<(), Error> {
        let Some(root) = self.source_map_root.clone() else {
            return Ok(());
        };
        if self.loaded {
            return Ok(());
        }
        // generated js files are assumed to live with the map files unless set otherwise
        if self.generated_source_root.is_none() {
            self.generated_source_root = Some(root.clone());
        }
        match self.load_from(&root) {
            Ok(()) => {
                self.loaded = true;
                Ok(())
            }
            Err(e) => {
                self.original_lookup.clear();
                self.generated_lookup.clear();
                Err(Error(match e {
                    LoadError::Plain(m) => m,
                    LoadError::Internal(m) => format!(
                        "Failed to load source maps at [{root}], check that 'sourceMapRoot' is set correctly.\nInternal Error: {m}"
                    ),
                }))
            }
        }
    }

    fn load_from(&mut self, root: &str) -> Result<(), LoadError> {
        if !Path::new(root).exists() {
            return Err(LoadError::Plain(format!(
                "Failed to load source maps, invalid path sourceMapRoot:[{root}]"
            )));
        }
        let generated_root = self
            .generated_source_root
            .clone()
            .unwrap_or_else(|| root.to_string());
        let ext = if self.inline { ".js" } else { ".map" };
        let files =
            list_files(Path::new(root), ext).map_err(|e| LoadError::Internal(e.to_string()))?;

        for rel in files {
            let map_name = rel.to_string_lossy().into_owned();
            let map_full = resolve_for(root, &map_name, WIN);
            let bytes = std::fs::read(&map_full)
                .map_err(|e| LoadError::Internal(format!("{map_full}: {e}")))?;
            let text = String::from_utf8_lossy(&bytes);

            let (json, file): (serde_json::Value, String) = if self.inline {
                let payload = find_inline_map(&text).ok_or_else(|| {
                    LoadError::Plain(format!(
                        "Failed to load inline source maps for file: {map_name}"
                    ))
                })?;
                let decoded = base64_decode_lenient(payload);
                let json = serde_json::from_slice(&decoded)
                    .map_err(|e| LoadError::Internal(format!("{map_name}: {e}")))?;
                (json, basename_for(&map_name, WIN))
            } else {
                let json: serde_json::Value =
                    serde_json::from_str(text.trim_start_matches('\u{feff}'))
                        .map_err(|e| LoadError::Internal(format!("{map_name}: {e}")))?;
                // A .map file is assumed to align 1:1 with a .js file when it names none.
                let file = match json.get("file").and_then(|v| v.as_str()) {
                    Some(f) => f.to_string(),
                    None => basename_for(&map_name, WIN).replacen(".map", "", 1),
                };
                (json, file)
            };
            let map = ParsedMap::parse(&json)
                .map_err(|e| LoadError::Internal(format!("{map_name}: {e}")))?;

            let map_dir = dirname_for(&map_full, WIN);
            let generated_abs = resolve_for(&map_dir, &file, WIN);
            let generated_relative = relative_for(&generated_root, &generated_abs, WIN);
            let map = Arc::new(map);

            for (idx, original) in map.sources.iter().enumerate() {
                let original_abs = if is_absolute_for(original, WIN) {
                    normalize_path(original)
                } else {
                    resolve_for(&map_dir, &normalize_path_for_remote(original), WIN)
                };
                let info = Arc::new(MapInfo {
                    map_dir: map_dir.clone(),
                    generated_relative: generated_relative.clone(),
                    map: Arc::clone(&map),
                    source_index: idx as u32,
                });
                self.original_lookup
                    .insert(normalize_path(&original_abs), Arc::clone(&info));
                // several originals can end up in one generated file, which has one map
                self.generated_lookup
                    .entry(normalize_path(&generated_relative))
                    .or_insert(info);
            }
        }
        Ok(())
    }

    fn map_for_original(&mut self, original: &Path) -> Result<Option<Arc<MapInfo>>, Error> {
        self.load()?;
        Ok(self
            .original_lookup
            .get(&normalize_path(&original.to_string_lossy()))
            .cloned())
    }

    /// The game's name for the generated file of `original` (`/`-separated, relative to the
    /// generated root), or the path relative to the local root when no map covers it.
    pub fn generated_remote_path(&mut self, original: &Path) -> Result<String, Error> {
        let info = self.map_for_original(original)?;
        match info {
            Some(info) if self.source_map_root.is_some() => {
                Ok(normalize_path_for_remote(&info.generated_relative))
            }
            _ => {
                let s = original.to_string_lossy();
                // upstream (v1.61.0): an unmapped TypeScript source is a build or project mismatch
                if s.ends_with(".ts") {
                    return Err(Error(format!(
                        "Could not find source map for {s}. Did you forget to build or are you trying to debug a file from a different project?"
                    )));
                }
                Ok(normalize_path_for_remote(&relative_for(
                    &self.local_root,
                    &s,
                    WIN,
                )))
            }
        }
    }

    /// Generated position of an original position; `Ok(None)` when the map has no mapping.
    /// Without a map covering `original` the position is returned unchanged.
    pub fn generated_position(
        &mut self,
        original: &Path,
        pos: Position,
    ) -> Result<Option<Position>, Error> {
        let Some(info) = self.map_for_original(original)? else {
            return Ok(Some(pos));
        };
        if pos.line == 0 {
            return Err(Error(
                "Line must be greater than or equal to 1, got 0".to_string(),
            ));
        }
        let (src, line, col) = (info.source_index, pos.line, pos.column);
        let mut found = info.map.generated_for(src, line, col, self.bias);
        if found.is_none() {
            // default bias did not find a result, try the alternate
            found = info.map.generated_for(src, line, col, self.bias.flipped());
            if found.is_some() {
                self.bias = self.bias.flipped();
            }
        }
        Ok(found)
    }

    /// Original position of a position in the generated file the game names `remote`.
    pub fn original_position(
        &mut self,
        remote: &str,
        pos: Position,
    ) -> Result<OriginalPosition, Error> {
        if self.source_map_root.is_none() {
            return Ok(OriginalPosition {
                source: PathBuf::from(resolve_for(&self.local_root, remote, WIN)),
                line: pos.line,
                column: pos.column,
            });
        }
        self.load()?;
        if pos.line == 0 {
            return Err(Error(
                "Line must be greater than or equal to 1, got 0".to_string(),
            ));
        }
        if let Some(info) = self.generated_lookup.get(&normalize_path(remote)).cloned() {
            let mut found = info.map.original_for(pos.line, pos.column, self.bias);
            if found.is_none() {
                found = info
                    .map
                    .original_for(pos.line, pos.column, self.bias.flipped());
                if found.is_some() {
                    self.bias = self.bias.flipped();
                }
            }
            if let Some((src, line, column)) = found {
                // the map folder plus the map's (relative) source is the absolute original
                let source = resolve_for(&info.map_dir, &info.map.sources[src as usize], WIN);
                return Ok(OriginalPosition {
                    source: PathBuf::from(source),
                    line,
                    column,
                });
            }
        }
        Err(Error(format!(
            "Could not map original position for {remote} at line {}.",
            pos.line
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vlq(s: &str) -> Vec<i64> {
        let mut i = 0;
        let mut out = vec![];
        while i < s.len() {
            out.push(vlq_decode(s.as_bytes(), &mut i).unwrap());
        }
        out
    }

    #[test]
    fn vlq_known_vectors() {
        assert_eq!(vlq("A"), [0]);
        assert_eq!(vlq("C"), [1]);
        assert_eq!(vlq("D"), [-1]);
        assert_eq!(vlq("E"), [2]);
        assert_eq!(vlq("F"), [-2]);
        // multi-char
        assert_eq!(vlq("gB"), [16]);
        assert_eq!(vlq("hB"), [-16]);
        assert_eq!(vlq("2H"), [123]);
        assert_eq!(vlq("w+B"), [1000]);
        assert_eq!(vlq("AAgBC"), [0, 0, 16, 1]);
    }

    #[test]
    fn vlq_errors_not_panics() {
        let mut i = 0;
        assert!(vlq_decode(b"g", &mut i).is_err());
        let mut i = 0;
        assert!(vlq_decode(b"!", &mut i).is_err());
        let mut i = 0;
        assert!(vlq_decode(&[b'g'; 40], &mut i).is_err());
        assert!(parse_mappings("AAAA,CACA", 1).is_ok());
        assert!(parse_mappings("AAA", 1).is_err()); // 3 fields
        assert!(parse_mappings("AC", 1).is_err()); // 2 fields
        assert!(parse_mappings("AAAA", 0).is_err()); // source out of range
        assert!(parse_mappings("DAAA", 1).is_err()); // negative generated column
        assert!(parse_mappings("AAAA;;;AAAA,g", 1).is_err()); // dangling continuation
    }

    #[test]
    fn mappings_decode_lines_and_deltas() {
        let m = parse_mappings("AAAA;AACA,CAAC", 1).unwrap();
        assert_eq!(m.len(), 3);
        let t = |m: &Mapping| (m.gen_line, m.gen_col, m.orig_line, m.orig_col);
        assert_eq!(t(&m[0]), (1, 0, 1, 0));
        assert_eq!(t(&m[1]), (2, 0, 2, 0));
        assert_eq!(t(&m[2]), (2, 1, 2, 1));
        // one-field segments have no source
        let m = parse_mappings("A,C", 0).unwrap();
        assert!(m.iter().all(|m| m.source.is_none()));
    }

    #[test]
    fn search_bias_and_ties() {
        let hay = [10, 20, 20, 30];
        let k = |x: &i32| *x;
        // equal keys: wherever Rust's binary search lands, not the first or last of the run
        assert_eq!(search(&hay, &20, k, Bias::LeastUpperBound), Some(2));
        assert_eq!(search(&hay, &25, k, Bias::LeastUpperBound), Some(3));
        assert_eq!(search(&hay, &25, k, Bias::GreatestLowerBound), Some(2));
        assert_eq!(search(&hay, &5, k, Bias::LeastUpperBound), Some(0));
        assert_eq!(search(&hay, &5, k, Bias::GreatestLowerBound), None);
        assert_eq!(search(&hay, &35, k, Bias::LeastUpperBound), None);
        assert_eq!(search(&hay, &35, k, Bias::GreatestLowerBound), Some(3));
        assert_eq!(search(&[] as &[i32], &1, k, Bias::LeastUpperBound), None);
    }

    #[test]
    fn windows_normalization() {
        let n = |p| normalize_path_for(p, true);
        assert_eq!(n("c:/Users/me/./proj/../x.ts"), "C:\\Users\\me\\x.ts");
        assert_eq!(n("C:\\a\\\\b\\..\\c"), "C:\\a\\c");
        assert_eq!(n("c:\\.."), "C:\\");
        assert_eq!(n("src/a.ts"), "src\\a.ts");
        assert_eq!(n("..\\x"), "..\\x");
        assert_eq!(n("\\\\host\\share\\a\\..\\b"), "\\\\host\\share\\b");
        // lookups treat both separators the same
        assert_eq!(n("c:/a/b.ts"), n("C:\\a\\b.ts"));
        assert!(is_absolute_for("C:\\a", true));
        assert!(is_absolute_for("C:/a", true));
        assert!(!is_absolute_for("C:a", true));
        assert!(!is_absolute_for("a\\b", true));
        assert_eq!(normalize_path_for_remote("a\\b\\c.js"), "a/b/c.js");
        assert_eq!(
            relative_for("C:\\proj", "c:\\proj\\scripts\\a.ts", true),
            "scripts\\a.ts"
        );
        assert_eq!(relative_for("C:\\proj", "D:\\x", true), "D:\\x");
        assert_eq!(dirname_for("C:\\proj\\maps\\a.map", true), "C:\\proj\\maps");
        assert_eq!(dirname_for("C:\\", true), "C:\\");
        assert_eq!(basename_for("scripts\\a.js.map", true), "a.js.map");
        assert_eq!(
            resolve_for("C:\\proj", "..\\other\\a.ts", true),
            "C:\\other\\a.ts"
        );
    }

    #[test]
    fn posix_normalization() {
        let n = |p| normalize_path_for(p, false);
        assert_eq!(n("/a/./b/../c//d"), "/a/c/d");
        assert_eq!(n("/.."), "/");
        assert_eq!(n("../a"), "../a");
        assert_eq!(n(""), ".");
        assert_eq!(n("a/.."), ".");
        assert_eq!(relative_for("/proj", "/proj/src/a.ts", false), "src/a.ts");
        assert_eq!(
            relative_for("/proj/maps", "/proj/src/a.ts", false),
            "../src/a.ts"
        );
        assert_eq!(relative_for("/proj", "/proj", false), "");
        assert_eq!(dirname_for("a.js", false), ".");
        assert_eq!(dirname_for("/a.js", false), "/");
        assert_eq!(extname("a.js.map"), ".map");
        assert_eq!(extname(".map"), "");
        assert_eq!(extname("dir.x/a"), "");
    }

    #[test]
    fn source_urls_apply_source_root() {
        assert_eq!(source_url("", "a/b.ts"), "a/b.ts");
        assert_eq!(source_url("src", "a.ts"), "src/a.ts");
        assert_eq!(source_url("src/", "./a.ts"), "src/a.ts");
        assert_eq!(source_url("/abs/root", "a.ts"), "/abs/root/a.ts");
        assert_eq!(source_url("/abs/root", "/other/a.ts"), "/other/a.ts");
        assert_eq!(source_url("../x", "../a.ts"), "../a.ts");
    }

    #[test]
    fn inline_payload_and_base64() {
        let js = "var a;\n//# sourceMappingURL=data:application/json;charset=utf-8;base64,eyJhIjoxfQ==\n";
        assert_eq!(find_inline_map(js), Some("eyJhIjoxfQ=="));
        assert_eq!(base64_decode_lenient("eyJhIjoxfQ=="), br#"{"a":1}"#);
        assert_eq!(base64_decode_lenient("eyJhIjoxfQ"), br#"{"a":1}"#);
        assert!(find_inline_map("//# sourceMappingURL=a.js.map").is_none());
    }
}
