//! `.mcstats` replay: a recorded stream of `StatEvent2` messages played back at a tick rate,
//! as the reference adapter's replay provider does.
//!
//! File format: text, one record per line. An optional first line is a header JSON
//! (`{"encoding": "utf8" | "base64-gzip"}`; a first line whose `tick` is truthy is data, not a
//! header). With `base64-gzip` every later line is base64 of the gzip of one record.
//!
//! [`ReplayCore`] is the reader and clock without threads or timers (one [`ReplayCore::step`]
//! is one tick), so it tests without wall-clock time. [`ReplayStatsProvider`] drives a core
//! from a pacing thread and fans the records out through a [`StatsProvider`].
//!
//! Deviations from upstream, all on malformed or gappy files:
//! - upstream sends a record only when its `tick` equals a simulated tick that advances only on
//!   a send, so a gap in the tick numbers (or a record behind the clock) stalls the replay for
//!   ever. Here every step sends the next record in file order whatever its tick says: a gap
//!   jumps ahead, as the documented fix.
//! - `set_speed` with text that is not a number is ignored (upstream stores `NaN`).
//! - a line over 8 MiB is a read error, a decompressed record over 8 MiB a decode error, and
//!   reading pauses while the queued records are estimated above 64 MiB.

use crate::stats::{StatMessage, StatValue, StatsProvider};
use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use serde::Serialize;
use serde_json::Value;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const DEFAULT_HZ: f64 = 20.0;
pub const MIN_HZ: f64 = 5.0;
pub const MAX_HZ: f64 = 160.0;
/// The stream is read again when fewer records than this are queued.
pub const PENDING_MIN: usize = 256;
/// The stream is paused once more than this many are queued.
pub const PENDING_MAX: usize = PENDING_MIN * 2;
/// Largest line of a file, and largest decompressed record.
const MAX_RECORD: u64 = 8 * 1024 * 1024;
/// Estimated memory of the queued records: the reader stops filling when it is reached, so
/// many small lines that each expand to a large record cannot exhaust memory.
pub const PENDING_BYTES_MAX: usize = 64 * 1024 * 1024;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What `start()` resolves with upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct ReplayResults {
    pub stat_lines_read: u64,
    pub stat_events_sent: u64,
}

/// How the data lines of a file are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Base64Gzip,
}

pub const MSG_HEADER: &str = "Failed to parse replay header.";
pub const MSG_DECODE: &str = "Failed to decode replay data.";
pub const MSG_PROCESS: &str = "Failed to process replay data.";
pub const MSG_READ: &str = "Failed to read replay file.";

/// What one tick did.
#[derive(Debug, Default, PartialEq)]
pub struct Step {
    /// The record applied this tick, if one was ready.
    pub sent: Option<StatMessage>,
    /// Read errors noticed since the last step, as upstream's notification texts.
    pub notifications: Vec<String>,
    /// Nothing left to read or play: the replay is over.
    pub finished: bool,
}

/// The reader and clock of a replay.
pub struct ReplayCore {
    reader: Option<Box<dyn BufRead + Send>>,
    header_done: bool,
    base64_gzip: bool,
    pending: VecDeque<(StatMessage, usize)>,
    /// Sum of the estimated sizes of `pending`.
    pending_bytes: usize,
    sim_tick: i64,
    seeded: bool,
    results: ReplayResults,
    notices: Vec<String>,
}

impl ReplayCore {
    /// Opens `path` and reads the first batch. A file that cannot be opened is a core that has
    /// already reported [`MSG_READ`] and is finished.
    pub fn open(path: &Path) -> Self {
        match File::open(path) {
            Ok(f) => Self::from_reader(Box::new(BufReader::new(f))),
            Err(_) => {
                let mut c = Self::from_reader(Box::new(io::empty()));
                c.reader = None;
                c.notices.push(MSG_READ.into());
                c
            }
        }
    }

    pub fn from_reader(reader: Box<dyn BufRead + Send>) -> Self {
        let mut c = Self {
            reader: Some(reader),
            header_done: false,
            base64_gzip: false,
            pending: VecDeque::new(),
            pending_bytes: 0,
            sim_tick: 0,
            seeded: false,
            results: ReplayResults::default(),
            notices: Vec::new(),
        };
        c.fill();
        c
    }

    pub fn results(&self) -> ReplayResults {
        self.results
    }

    /// The simulated tick: the tick of the next record to send (0 before the first).
    pub fn sim_tick(&self) -> i64 {
        self.sim_tick
    }

    /// Records read and not yet sent.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Whether the file is still being read.
    pub fn reading(&self) -> bool {
        self.reader.is_some()
    }

    /// One tick: send the next record, read on if the queue ran low, and say whether the replay
    /// is over (stream closed, nothing queued).
    pub fn step(&mut self) -> Step {
        let sent = self.pending.pop_front().map(|(m, w)| {
            self.pending_bytes -= w;
            self.sim_tick = m.tick + 1;
            self.results.stat_events_sent += 1;
            m
        });
        if self.pending.len() < PENDING_MIN {
            self.fill();
        }
        Step {
            sent,
            notifications: std::mem::take(&mut self.notices),
            finished: self.reader.is_none() && self.pending.is_empty(),
        }
    }

    /// Reads lines until more than [`PENDING_MAX`] are queued or the stream ends or fails.
    fn fill(&mut self) {
        while self.pending.len() <= PENDING_MAX && self.pending_bytes < PENDING_BYTES_MAX {
            let Some(r) = self.reader.as_mut() else {
                return;
            };
            match read_line(r) {
                Ok(None) => self.reader = None,
                Ok(Some(line)) => self.on_line(&line),
                Err(_) => self.fail(MSG_READ),
            }
        }
    }

    /// Upstream `_errorCloseReplayStream`: the stream closes, queued records still play.
    fn fail(&mut self, message: &str) {
        self.reader = None;
        self.notices.push(message.into());
    }

    fn on_line(&mut self, raw: &str) {
        if !self.header_done {
            self.header_done = true;
            let Ok(first) = serde_json::from_str::<Value>(raw) else {
                return self.fail(MSG_HEADER);
            };
            // `headerJson.tick` throws on null; a truthy tick means there is no header
            if first.is_null() {
                return self.fail(MSG_HEADER);
            }
            if !truthy(&first["tick"]) {
                self.base64_gzip = first["encoding"].as_str() == Some("base64-gzip");
                return;
            }
        }
        let text = if self.base64_gzip {
            match gunzip_base64(raw) {
                Some(t) => t,
                None => return self.fail(MSG_DECODE),
            }
        } else {
            raw.to_owned()
        };
        let Some(msg) = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| StatMessage::from_value(&v))
        else {
            return self.fail(MSG_PROCESS);
        };
        // the clock starts at the first record
        if !self.seeded {
            self.seeded = true;
            self.sim_tick = msg.tick;
        }
        self.results.stat_lines_read += 1;
        let w = weight(&msg);
        self.pending_bytes += w;
        self.pending.push_back((msg, w));
    }
}

/// A rough size in memory of a record: what the byte budget counts. The stats are bounded when
/// read (see `StatMessage::from_value`), and the flattened ids they will grow into are counted
/// through `id_bytes`.
fn weight(m: &StatMessage) -> usize {
    fn stat(s: &crate::stats::StatModel) -> usize {
        let values = s.values.as_ref().map_or(0, |v| {
            v.iter()
                .map(|x| match x {
                    StatValue::Number(_) => 32,
                    StatValue::Text(t) => 32 + t.len(),
                })
                .sum()
        });
        let kids = s.children.iter().flatten().map(stat).sum::<usize>();
        // the stat and, flattened, a second copy of its name and values
        2 * (96 + s.name.len() + values) + kids
    }
    64 + m.id_bytes + m.stats.iter().map(stat).sum::<usize>()
}

/// JavaScript truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// The next line without its `\n` / `\r\n`; `None` at the end. A final line without a newline
/// is a line; the empty remainder after the last newline is not.
fn read_line(r: &mut Box<dyn BufRead + Send>) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let n = r
        .by_ref()
        .take(MAX_RECORD + 1)
        .read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    } else if buf.len() as u64 > MAX_RECORD {
        return Err(io::ErrorKind::InvalidData.into());
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

fn gunzip_base64(raw: &str) -> Option<String> {
    let bytes = crate::sourcemap::base64_decode_lenient(raw);
    let mut out = Vec::new();
    MultiGzDecoder::new(&bytes[..])
        .take(MAX_RECORD + 1)
        .read_to_end(&mut out)
        .ok()?;
    if out.len() as u64 > MAX_RECORD {
        return None;
    }
    String::from_utf8(out).ok()
}

/// Plays a file as fast as possible, with no clock: every record goes to `provider` in file
/// order, read errors as notifications, then `on_stopped`. Beacon's addition for headless use
/// (upstream always paces); the pacing thread is the only difference from [`ReplayStatsProvider`].
pub fn play_unpaced(path: &Path, provider: &StatsProvider) -> ReplayResults {
    let mut core = ReplayCore::open(path);
    loop {
        let step = core.step();
        if let Some(m) = &step.sent {
            provider.set_stats(m);
        }
        for n in &step.notifications {
            provider.notify(n);
        }
        if step.finished {
            break;
        }
    }
    provider.notify_stopped();
    core.results()
}

/// Clamps a rate to the supported range. `NaN` is not a rate: it gives [`DEFAULT_HZ`].
pub fn clamp_hz(hz: f64) -> f64 {
    if hz.is_nan() {
        return DEFAULT_HZ;
    }
    hz.clamp(MIN_HZ, MAX_HZ)
}

/// JavaScript `parseInt(s)`: leading whitespace, optional sign, leading digits.
fn parse_int(s: &str) -> Option<f64> {
    let t = s.trim_start();
    let (neg, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let digits: String = t.chars().take_while(char::is_ascii_digit).collect();
    let n: f64 = digits.parse().ok()?;
    Some(if neg { -n } else { n })
}

// ---------------------------------------------------------------------------------------------
// The provider: a core on a pacing thread.
// ---------------------------------------------------------------------------------------------

struct Ctl {
    hz: f64,
    paused: bool,
    /// Bumped by `start` and `stop`: a pacing thread of an older generation ends.
    generation: u64,
    /// A run is active (started and not stopped).
    running: bool,
    /// Results of the run in progress, then of the last finished one.
    results: ReplayResults,
    finished: Option<ReplayResults>,
}

struct Shared {
    provider: Arc<StatsProvider>,
    path: std::path::PathBuf,
    ctl: Mutex<Ctl>,
    cv: Condvar,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// A replay as a stats provider: controls like the reference (`start`, `stop`, `pause`,
/// `resume`, `faster`, `slower`, `set_speed`), results by [`ReplayStatsProvider::wait`].
/// Opens paused: nothing plays until `start` or `resume`.
pub struct ReplayStatsProvider {
    shared: Arc<Shared>,
}

impl ReplayStatsProvider {
    /// The provider is named after the file, its id is the path.
    pub fn new(path: &Path) -> Self {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        Self {
            shared: Arc::new(Shared {
                provider: Arc::new(StatsProvider::new(name, path.to_string_lossy())),
                path: path.to_owned(),
                ctl: Mutex::new(Ctl {
                    hz: DEFAULT_HZ,
                    paused: true,
                    generation: 0,
                    running: false,
                    results: ReplayResults::default(),
                    finished: None,
                }),
                cv: Condvar::new(),
                thread: Mutex::new(None),
            }),
        }
    }

    /// Where the stats go: add listeners here.
    pub fn provider(&self) -> Arc<StatsProvider> {
        self.shared.provider.clone()
    }

    pub fn speed(&self) -> f64 {
        lock(&self.shared.ctl).hz
    }

    pub fn is_paused(&self) -> bool {
        lock(&self.shared.ctl).paused
    }

    /// Whether the replay has been started and has not ended.
    pub fn is_running(&self) -> bool {
        lock(&self.shared.ctl).running
    }

    /// Counts so far, or of the last finished run.
    pub fn results(&self) -> ReplayResults {
        let c = lock(&self.shared.ctl);
        if c.running {
            c.results
        } else {
            c.finished.unwrap_or_default()
        }
    }

    /// Always manual: a replay has the controls (a live session does not).
    pub fn manual_control(&self) -> bool {
        true
    }

    /// Upstream `start`: stops any run, reads the file from its start and plays it, running (not
    /// paused). Progress and errors arrive at the provider's listeners.
    pub fn start(&self) {
        self.start_at(None);
    }

    /// `start` at a given rate (clamped) instead of the default: `start` resets the speed like
    /// `stop` does, so a rate set before it would be lost.
    pub fn start_at(&self, hz: Option<f64>) {
        self.stop();
        // a rate that is not finite is ignored (the default applies)
        if let Some(hz) = hz.filter(|h| h.is_finite()) {
            lock(&self.shared.ctl).hz = clamp_hz(hz);
        }
        let sh = self.shared.clone();
        let generation = {
            let mut c = lock(&sh.ctl);
            c.generation += 1;
            c.running = true;
            c.paused = false;
            c.finished = None;
            c.results = ReplayResults::default();
            c.generation
        };
        sh.provider.notify_speed(self.speed());
        sh.provider.notify_paused(false);
        let worker = sh.clone();
        let h = thread::spawn(move || pace(&worker, generation));
        *lock(&sh.thread) = Some(h);
    }

    /// Upstream `stop`: listeners hear `on_stopped`, the run ends with its results, the speed
    /// returns to the default.
    ///
    /// This joins the pacing thread, which calls the listeners: a listener must not block on a
    /// lock the caller of `stop` (or of `drop`) holds, or the two wait for each other for ever.
    pub fn stop(&self) {
        let sh = &self.shared;
        sh.provider.notify_stopped();
        let h = {
            let mut c = lock(&sh.ctl);
            if c.running {
                c.finished = Some(c.results);
            }
            c.running = false;
            c.paused = true;
            c.generation += 1;
            c.hz = DEFAULT_HZ;
            lock(&sh.thread).take()
        };
        sh.cv.notify_all();
        if let Some(h) = h
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
    }

    /// The view's `restart`: stops (stopped is announced, counts and the speed reset); nothing
    /// plays until the next `resume` or `start`.
    pub fn restart(&self) {
        self.stop();
    }

    pub fn pause(&self) {
        {
            let mut c = lock(&self.shared.ctl);
            c.paused = true;
        }
        self.shared.cv.notify_all();
        self.shared.provider.notify_paused(true);
    }

    /// Plays on; the first call of a never started replay starts it.
    pub fn resume(&self) {
        let running = lock(&self.shared.ctl).running;
        if running {
            lock(&self.shared.ctl).paused = false;
            self.shared.cv.notify_all();
            self.shared.provider.notify_paused(false);
        } else {
            self.start();
        }
    }

    /// Doubles the rate, at most [`MAX_HZ`].
    pub fn faster(&self) {
        let hz = self.speed() * 2.0;
        self.set_speed_hz(hz);
    }

    /// Halves the rate, at least [`MIN_HZ`].
    pub fn slower(&self) {
        let hz = self.speed() / 2.0;
        self.set_speed_hz(hz);
    }

    /// Sets the rate in ticks per second, clamped to [`MIN_HZ`]..=[`MAX_HZ`].
    /// A rate that is not finite (`NaN`, infinity) is ignored: the speed is kept.
    pub fn set_speed_hz(&self, hz: f64) {
        if !hz.is_finite() {
            return;
        }
        let hz = clamp_hz(hz);
        lock(&self.shared.ctl).hz = hz;
        // a tick being waited for follows the new rate
        self.shared.cv.notify_all();
        self.shared.provider.notify_speed(hz);
    }

    /// `set_speed` from text (the view's input): `parseInt`, then clamped; text with no number
    /// is ignored.
    pub fn set_speed(&self, text: &str) {
        if let Some(n) = parse_int(text) {
            self.set_speed_hz(n);
        }
    }

    /// Blocks until the current run ends (the file is played out, or `stop` was called) and
    /// returns its results; the results of the last run when none is active.
    pub fn wait(&self) -> ReplayResults {
        let mut c = lock(&self.shared.ctl);
        while c.running {
            c = self.shared.cv.wait(c).unwrap_or_else(|e| e.into_inner());
        }
        c.finished.unwrap_or_default()
    }
}

/// Dropping stops the run like [`ReplayStatsProvider::stop`], with the same rule for listeners:
/// they must not block on locks held by whoever drops the provider (the pacing thread is joined).
impl Drop for ReplayStatsProvider {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The pacing thread of one run: waits one period, steps the core, repeats.
fn pace(sh: &Arc<Shared>, generation: u64) {
    // a panic (a listener's) must not leave `wait` blocked for ever
    let _guard = EndGuard { sh, generation };
    let mut core = ReplayCore::open(&sh.path);
    // upstream reads from the moment the stream opens, errors included
    for n in std::mem::take(&mut core.notices) {
        sh.provider.notify(&n);
    }
    loop {
        // wait one period, unless paused or superseded (a pause cancels the pending tick; a
        // resume waits a full period again)
        {
            let mut c = lock(&sh.ctl);
            let mut since = Instant::now();
            loop {
                if c.generation != generation {
                    return;
                }
                if c.paused {
                    c = sh.cv.wait(c).unwrap_or_else(|e| e.into_inner());
                    since = Instant::now();
                    continue;
                }
                let deadline = since + Duration::from_secs_f64(1.0 / c.hz);
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                c = sh
                    .cv
                    .wait_timeout(c, deadline - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        }
        let step = core.step();
        if let Some(m) = &step.sent {
            sh.provider.set_stats(m);
        }
        for n in &step.notifications {
            sh.provider.notify(n);
        }
        {
            let mut c = lock(&sh.ctl);
            if c.generation != generation {
                return;
            }
            c.results = core.results();
        }
        if step.finished {
            end(sh, generation);
            return;
        }
    }
}

/// Ends the run when the pacing thread unwinds.
struct EndGuard<'a> {
    sh: &'a Arc<Shared>,
    generation: u64,
}

impl Drop for EndGuard<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            finish(self.sh, self.generation);
        }
    }
}

/// The replay played out: the same as `stop`, from the pacing thread.
fn end(sh: &Arc<Shared>, generation: u64) {
    sh.provider.notify_stopped();
    finish(sh, generation);
}

/// Marks the run of `generation` over (a newer run is left alone) and wakes `wait`.
fn finish(sh: &Arc<Shared>, generation: u64) {
    {
        let mut c = lock(&sh.ctl);
        if c.generation != generation {
            return;
        }
        c.finished = Some(c.results);
        c.running = false;
        c.paused = true;
        c.generation += 1;
        c.hz = DEFAULT_HZ;
    }
    sh.cv.notify_all();
}

// ---------------------------------------------------------------------------------------------
// Writing.
// ---------------------------------------------------------------------------------------------

/// Base64 (standard alphabet, padded).
pub fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, b)| a | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Writes a `.mcstats` stream: the header line, then one line per record.
pub struct ReplayWriter<W: Write> {
    out: W,
    encoding: Encoding,
}

impl<W: Write> ReplayWriter<W> {
    /// Writes the header line for `encoding`.
    pub fn new(mut out: W, encoding: Encoding) -> io::Result<Self> {
        let name = match encoding {
            Encoding::Utf8 => "utf8",
            Encoding::Base64Gzip => "base64-gzip",
        };
        writeln!(out, "{{\"encoding\":\"{name}\"}}")?;
        Ok(Self { out, encoding })
    }

    /// One `StatEvent2` (a JSON object with `tick` and `stats`).
    pub fn write_event(&mut self, event: &Value) -> io::Result<()> {
        let json = event.to_string();
        match self.encoding {
            Encoding::Utf8 => writeln!(self.out, "{json}"),
            Encoding::Base64Gzip => {
                let mut z = GzEncoder::new(Vec::new(), Compression::default());
                z.write_all(json.as_bytes())?;
                writeln!(self.out, "{}", base64_encode(&z.finish()?))
            }
        }
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.out.flush()?;
        Ok(self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats::{StatData, StatsListener};
    use serde_json::json;

    fn ev(tick: i64, v: i64) -> Value {
        json!({"type": "StatEvent2", "tick": tick, "stats": [{"name": "s", "values": [v]}]})
    }

    fn file(encoding: Option<Encoding>, events: &[Value]) -> Vec<u8> {
        let mut out = Vec::new();
        match encoding {
            Some(e) => {
                let mut w = ReplayWriter::new(&mut out, e).unwrap();
                for x in events {
                    w.write_event(x).unwrap();
                }
            }
            None => {
                for x in events {
                    writeln!(out, "{x}").unwrap();
                }
            }
        }
        out
    }

    fn core(bytes: Vec<u8>) -> ReplayCore {
        ReplayCore::from_reader(Box::new(io::Cursor::new(bytes)))
    }

    /// Runs a core to its end: (ticks sent, notifications).
    fn drain(c: &mut ReplayCore) -> (Vec<i64>, Vec<String>) {
        let (mut sent, mut notes) = (Vec::new(), Vec::new());
        for _ in 0..10_000 {
            let s = c.step();
            sent.extend(s.sent.map(|m| m.tick));
            notes.extend(s.notifications);
            if s.finished {
                return (sent, notes);
            }
        }
        panic!("never finished");
    }

    #[test]
    fn plain_and_gzip_files_replay_the_same_events() {
        let events: Vec<Value> = (10..15).map(|t| ev(t, t * 2)).collect();
        for enc in [None, Some(Encoding::Utf8), Some(Encoding::Base64Gzip)] {
            let mut c = core(file(enc, &events));
            let (sent, notes) = drain(&mut c);
            assert_eq!(sent, [10, 11, 12, 13, 14], "{enc:?}");
            assert!(notes.is_empty());
            assert_eq!(
                c.results(),
                ReplayResults {
                    stat_lines_read: 5,
                    stat_events_sent: 5
                }
            );
        }
        // the payload really is gzip: a plain reader of the same lines fails to decode
        let bytes = file(Some(Encoding::Base64Gzip), &events);
        assert!(
            String::from_utf8(bytes)
                .unwrap()
                .lines()
                .nth(1)
                .unwrap()
                .starts_with("H4sI")
        );
    }

    #[test]
    fn header_rules() {
        // a first line with a truthy tick is data
        let mut c = core(format!("{}\n{}\n", ev(5, 1), ev(6, 2)).into_bytes());
        assert_eq!(drain(&mut c).0, [5, 6]);
        // tick 0 on the first line is a header (upstream's truthiness test)
        let mut c = core(format!("{}\n{}\n", ev(0, 1), ev(1, 2)).into_bytes());
        assert_eq!(drain(&mut c).0, [1]);
        // an unknown or empty encoding is plain text
        let mut c = core(format!("{{\"encoding\":\"\"}}\n{}\n", ev(1, 1)).into_bytes());
        assert_eq!(drain(&mut c).0, [1]);
        let mut c = core(format!("{{\"encoding\":\"rot13\"}}\n{}\n", ev(1, 1)).into_bytes());
        assert_eq!(drain(&mut c).0, [1]);
        // errors: garbage header, null header
        for first in ["nope", "null", ""] {
            let mut c = core(format!("{first}\n{}\n", ev(1, 1)).into_bytes());
            assert_eq!(
                drain(&mut c),
                (vec![], vec![MSG_HEADER.to_owned()]),
                "{first:?}"
            );
        }
    }

    #[test]
    fn read_errors_close_the_stream_but_queued_records_play() {
        let good = ev(1, 1);
        let mut c = core(format!("{good}\n{}\n{{bad\n{}\n", ev(2, 2), ev(3, 3)).into_bytes());
        assert_eq!(drain(&mut c), (vec![1, 2], vec![MSG_PROCESS.to_owned()]));
        assert_eq!(c.results().stat_lines_read, 2);
        // a blank line in the middle is a process error; a trailing newline is not a line
        let mut c = core(format!("{good}\n\n{}\n", ev(2, 2)).into_bytes());
        assert_eq!(drain(&mut c), (vec![1], vec![MSG_PROCESS.to_owned()]));
        let mut c = core(format!("{good}\r\n{}\r\n", ev(2, 2)).into_bytes());
        assert_eq!(drain(&mut c), (vec![1, 2], vec![]));
        // not an object
        let mut c = core(format!("{good}\n5\n").into_bytes());
        assert_eq!(drain(&mut c).1, [MSG_PROCESS]);
        // bad base64 / gzip
        let mut c = core(b"{\"encoding\":\"base64-gzip\"}\nAAAA\n".to_vec());
        assert_eq!(drain(&mut c), (vec![], vec![MSG_DECODE.to_owned()]));
        // invalid UTF-8
        let mut bytes = format!("{good}\n").into_bytes();
        bytes.extend([0xff, 0xfe, b'\n']);
        let mut c = core(bytes);
        assert_eq!(drain(&mut c), (vec![1], vec![MSG_READ.to_owned()]));
        // a file that is not there
        let mut c = ReplayCore::open(Path::new("/definitely/not/here.mcstats"));
        assert_eq!(drain(&mut c), (vec![], vec![MSG_READ.to_owned()]));
    }

    #[test]
    fn tick_gaps_and_stale_records_do_not_stall() {
        // upstream would wait for tick 3 for ever, then for tick 10, ...
        let events = [ev(1, 1), ev(2, 2), ev(10, 3), ev(11, 4), ev(5, 5)];
        let mut c = core(file(None, &events));
        assert_eq!(c.sim_tick(), 1);
        let s = c.step();
        assert_eq!(s.sent.unwrap().tick, 1);
        assert_eq!(c.sim_tick(), 2);
        assert_eq!(drain(&mut c).0, [2, 10, 11, 5]);
        assert_eq!(c.sim_tick(), 6);
    }

    #[test]
    fn backpressure_reads_in_batches() {
        let events: Vec<Value> = (1..=2000).map(|t| ev(t, t)).collect();
        let mut c = core(file(Some(Encoding::Utf8), &events));
        // the header and records up to the high mark
        assert_eq!(c.pending(), PENDING_MAX + 1);
        assert!(c.reading());
        // no read until the queue drops below the low mark
        let steps_to_refill = PENDING_MAX + 1 - (PENDING_MIN - 1);
        for _ in 0..steps_to_refill - 1 {
            c.step();
        }
        assert_eq!(c.pending(), PENDING_MIN);
        c.step();
        assert_eq!(c.pending(), PENDING_MAX + 1);
        let (sent, _) = drain(&mut c);
        assert_eq!(sent.len() + steps_to_refill, 2000);
        assert_eq!(c.results().stat_events_sent, 2000);
    }

    #[test]
    fn speed_clamp_and_parse() {
        assert_eq!(clamp_hz(1.0), 5.0);
        assert_eq!(clamp_hz(1000.0), 160.0);
        assert_eq!(clamp_hz(60.0), 60.0);
        assert_eq!(clamp_hz(f64::INFINITY), 160.0);
        assert_eq!(clamp_hz(f64::NEG_INFINITY), 5.0);
        assert_eq!(clamp_hz(f64::NAN), DEFAULT_HZ);
        assert_eq!(parse_int(" 40abc"), Some(40.0));
        assert_eq!(parse_int("-3"), Some(-3.0));
        assert_eq!(parse_int("fast"), None);
    }

    #[derive(Default)]
    struct Rec {
        stats: Mutex<Vec<i64>>,
        speeds: Mutex<Vec<f64>>,
        paused: Mutex<Vec<bool>>,
        stopped: Mutex<u32>,
        notes: Mutex<Vec<String>>,
    }
    impl StatsListener for Rec {
        fn on_stat_updated(&self, s: &StatData) {
            lock(&self.stats).push(s.tick);
        }
        fn on_speed_updated(&self, hz: f64) {
            lock(&self.speeds).push(hz);
        }
        fn on_pause_updated(&self, p: bool) {
            lock(&self.paused).push(p);
        }
        fn on_stopped(&self) {
            *lock(&self.stopped) += 1;
        }
        fn on_notification(&self, m: &str) {
            lock(&self.notes).push(m.into());
        }
    }

    fn write_tmp(dir: &Path, name: &str, bytes: Vec<u8>) -> std::path::PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn provider_plays_a_file_and_reports_results() {
        let dir = tempfile::tempdir().unwrap();
        let events: Vec<Value> = (1..=4).map(|t| ev(t, t)).collect();
        let p = write_tmp(
            dir.path(),
            "run.mcstats",
            file(Some(Encoding::Base64Gzip), &events),
        );
        let r = ReplayStatsProvider::new(&p);
        assert_eq!(r.provider().name, "run.mcstats");
        assert!(r.is_paused() && !r.is_running());
        let rec = Arc::new(Rec::default());
        r.provider().add_listener(rec.clone());
        r.set_speed("1000");
        assert_eq!(r.speed(), 160.0);
        r.faster();
        r.set_speed("160");
        r.start_at(Some(160.0));
        let res = r.wait();
        assert_eq!(
            res,
            ReplayResults {
                stat_lines_read: 4,
                stat_events_sent: 4
            }
        );
        assert_eq!(*lock(&rec.stats), [1, 2, 3, 4]);
        // `start` stops first (upstream does too), then the run ends
        assert_eq!(*lock(&rec.stopped), 2);
        assert_eq!(*lock(&rec.speeds), [160.0, 160.0, 160.0, 160.0]);
        // start announced the speed and "not paused"; the speed is back to the default
        assert_eq!(*lock(&rec.paused), [false]);
        assert_eq!(r.speed(), DEFAULT_HZ);
        assert_eq!(r.results(), res);
        assert!(!r.is_running());
        r.set_speed("7");
        r.start();
        assert_eq!(r.speed(), DEFAULT_HZ, "start resets the speed like stop");
        r.stop();
    }

    #[test]
    fn pause_resume_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let events: Vec<Value> = (1..=40).map(|t| ev(t, t)).collect();
        let p = write_tmp(dir.path(), "run.mcstats", file(None, &events));
        let r = ReplayStatsProvider::new(&p);
        let rec = Arc::new(Rec::default());
        r.provider().add_listener(rec.clone());
        r.set_speed("160");
        // resume of a replay that never ran starts it
        r.resume();
        assert!(r.is_running() && !r.is_paused());
        r.pause();
        thread::sleep(Duration::from_millis(60));
        let at_pause = lock(&rec.stats).len();
        thread::sleep(Duration::from_millis(100));
        assert_eq!(lock(&rec.stats).len(), at_pause, "no ticks while paused");
        assert!(r.is_paused());
        assert!(at_pause < 40);
        r.resume();
        let res = r.wait();
        assert_eq!(res.stat_events_sent, 40);
        assert_eq!(*lock(&rec.paused), [false, true, false]);
        // stop in the middle: results so far, stopped announced
        let r = ReplayStatsProvider::new(&p);
        let rec = Arc::new(Rec::default());
        r.provider().add_listener(rec.clone());
        r.start();
        let end = Instant::now() + Duration::from_secs(10);
        while lock(&rec.stats).is_empty() && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
        r.stop();
        let res = r.wait();
        assert!(
            res.stat_events_sent >= 1 && res.stat_events_sent < 40,
            "{res:?}"
        );
        assert!(*lock(&rec.stopped) >= 1);
        assert!(r.is_paused());
        // restart: the run is over, the speed is the default again, `resume` plays from the top
        r.set_speed("160");
        r.start();
        r.restart();
        assert!(!r.is_running() && r.is_paused());
        assert_eq!(r.speed(), DEFAULT_HZ);
        lock(&rec.stats).clear();
        r.set_speed("160");
        r.resume();
        let end = Instant::now() + Duration::from_secs(10);
        while lock(&rec.stats).is_empty() && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
        r.pause();
        assert_eq!(
            lock(&rec.stats).first(),
            Some(&1),
            "plays from the first record"
        );
    }

    #[test]
    fn oversized_records_and_the_byte_budget() {
        // 9 MiB of zeros compresses to a few KiB: a bomb in a short line
        let mut z = GzEncoder::new(Vec::new(), Compression::default());
        let zeros = vec![b'0'; 9 * 1024 * 1024];
        z.write_all(&zeros).unwrap();
        let line = base64_encode(&z.finish().unwrap());
        let mut c = core(format!("{{\"encoding\":\"base64-gzip\"}}\n{line}\n").into_bytes());
        assert_eq!(drain(&mut c), (vec![], vec![MSG_DECODE.to_owned()]));
        // a plain line over the cap is a read error
        let mut big = vec![b'x'; 9 * 1024 * 1024];
        big.push(b'\n');
        let mut c = core(big);
        assert_eq!(drain(&mut c).1, [MSG_READ]);
        // records that are small as text but heavy in memory fill the budget before the
        // count limit: values `[0,0,...]` are 32 bytes each once parsed, twice flattened
        let vals = vec!["0"; 100_000].join(",");
        let rec = format!("{{\"tick\":1,\"stats\":[{{\"name\":\"s\",\"values\":[{vals}]}}]}}\n");
        let c = core(rec.repeat(300).into_bytes());
        assert!(c.pending() < 300, "{}", c.pending());
        assert!(c.pending() * 6_400_000 >= PENDING_BYTES_MAX);
        assert!(c.reading());
    }

    #[test]
    fn a_panicking_listener_does_not_hang_wait() {
        struct Boom;
        impl StatsListener for Boom {
            fn on_stat_updated(&self, _: &StatData) {
                panic!("listener failure");
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let p = write_tmp(dir.path(), "x.mcstats", file(None, &[ev(1, 1), ev(2, 2)]));
        let r = ReplayStatsProvider::new(&p);
        r.provider().add_listener(Arc::new(Boom));
        r.start_at(Some(160.0));
        let _ = r.wait();
        assert!(!r.is_running());
        // and it can be started again
        r.start_at(Some(160.0));
        let _ = r.wait();
    }

    #[test]
    fn speed_changes_apply_to_the_tick_being_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let p = write_tmp(dir.path(), "x.mcstats", file(None, &[ev(1, 1)]));
        let r = ReplayStatsProvider::new(&p);
        r.start_at(Some(MIN_HZ));
        // the first tick is 200 ms away at 5 Hz; speeding up must not wait that out
        thread::sleep(Duration::from_millis(20));
        let t = Instant::now();
        r.set_speed_hz(MAX_HZ);
        let _ = r.wait();
        assert!(
            t.elapsed() < Duration::from_millis(150),
            "{:?}",
            t.elapsed()
        );
    }

    #[test]
    fn non_finite_speeds_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let p = write_tmp(dir.path(), "x.mcstats", file(None, &[ev(1, 1)]));
        let r = ReplayStatsProvider::new(&p);
        r.set_speed_hz(40.0);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            r.set_speed_hz(bad);
            assert_eq!(r.speed(), 40.0);
        }
        r.start_at(Some(f64::NAN));
        assert_eq!(r.speed(), DEFAULT_HZ);
        let _ = r.wait();
    }

    #[test]
    fn provider_reports_open_failures() {
        let r = ReplayStatsProvider::new(Path::new("/definitely/not/here.mcstats"));
        let rec = Arc::new(Rec::default());
        r.provider().add_listener(rec.clone());
        r.start();
        assert_eq!(r.wait(), ReplayResults::default());
        assert_eq!(*lock(&rec.notes), [MSG_READ]);
    }
}
