//! Live statistics: the game's `StatEvent2` messages, flattened into per-stat updates the way
//! the reference adapter's stats provider does (ids, full ids, parent ids, aggregation of
//! children into `consolidated_data`), and the listener API front ends consume.
//!
//! Nothing in here owns a timer. The reference panel batches updates with a 16 ms flush timer;
//! here a [`StatBatcher`] listener collects them and the UI drains it on its own schedule
//! (suggested period: [`STAT_BATCH_FLUSH_DELAY_MS`]). Listeners are called on the thread that
//! feeds the provider (the session's reader thread, or the replay thread); they must not block
//! and must not call back into the session.

use crate::diagnostics::DiagnosticsTabDescriptor;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// Delay the reference panel waits before posting queued updates as one batch.
pub const STAT_BATCH_FLUSH_DELAY_MS: u64 = 16;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A stat value: the game sends numbers and strings.
#[derive(Debug, Clone, PartialEq)]
pub enum StatValue {
    Number(f64),
    Text(String),
}

impl Serialize for StatValue {
    /// A number with no fraction is written as an integer (`12`, not `12.0`), like JavaScript.
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Number(n) if n.fract() == 0.0 && n.abs() < 9e15 => s.serialize_i64(*n as i64),
            Self::Number(n) => s.serialize_f64(*n),
            Self::Text(t) => s.serialize_str(t),
        }
    }
}

impl StatValue {
    pub fn as_number(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            Self::Text(_) => None,
        }
    }

    /// JavaScript's `value.toString()`, used when children are folded into string rows.
    pub fn to_js_string(&self) -> String {
        match self {
            Self::Number(n) => js_number_to_string(*n),
            Self::Text(s) => s.clone(),
        }
    }
}

/// `Number.prototype.toString()` for the radix 10 case: `12.0` is `12`, `1e21` is `1e+21`,
/// `-0` is `0`.
pub fn js_number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if n == 0.0 {
        return "0".into();
    }
    let a = n.abs();
    if !(1e-6..1e21).contains(&a) {
        // Rust prints `1.5e-7` / `1e21`; JavaScript spells a positive exponent `e+21`
        let s = format!("{n:e}");
        return match s.split_once('e') {
            Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
            _ => s,
        };
    }
    format!("{n}")
}

/// One stat of a `StatEvent2`.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct StatModel {
    pub name: String,
    pub children: Option<Vec<StatModel>>,
    /// The last value is this tick's, earlier ones are previous ticks.
    pub values: Option<Vec<StatValue>>,
    pub should_aggregate: bool,
}

/// Deepest nesting of stats kept; a deeper stat (and what is below it) is dropped.
pub const MAX_DEPTH: usize = 16;
/// Longest stat name kept, in bytes (cut on a character boundary).
pub const MAX_NAME_BYTES: usize = 256;
/// Most stats kept from one message.
pub const MAX_NODES: usize = 20_000;
/// Most bytes of flattened ids (`full_id` plus `parent_full_id` of every stat) kept from one
/// message: flattening repeats the ancestors' names in every descendant's ids.
pub const MAX_ID_BYTES: usize = 8 << 20;
/// Most distinct `full_id`s a [`StatsStore`] keeps.
pub const MAX_STORE_ENTRIES: usize = 20_000;

/// What one message may still use while it is read; what is over is dropped and counted.
struct Budget {
    nodes: usize,
    id_bytes: usize,
    /// Stats left out (a dropped stat counts once, not its descendants).
    dropped: usize,
    /// Bytes of flattened ids of the stats kept.
    used_id_bytes: usize,
}

fn truncate_name(s: &str) -> String {
    if s.len() <= MAX_NAME_BYTES {
        return s.to_owned();
    }
    let mut end = MAX_NAME_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

impl StatModel {
    /// `parent_id_len`: length of the parent's `full_id` (`None` for a top-level stat).
    fn from_value(
        v: &Value,
        depth: usize,
        parent_id_len: Option<usize>,
        budget: &mut Budget,
    ) -> Option<Self> {
        let name = truncate_name(v["name"].as_str().unwrap_or_default());
        let id_len = parent_id_len.map_or(name.len(), |p| p + 1 + name.len());
        let cost = id_len + parent_id_len.unwrap_or(0);
        if depth >= MAX_DEPTH || budget.nodes == 0 || cost > budget.id_bytes {
            budget.dropped += 1;
            return None;
        }
        budget.nodes -= 1;
        budget.id_bytes -= cost;
        budget.used_id_bytes += cost;
        let values = v.get("values").and_then(Value::as_array).map(|a| {
            a.iter()
                .filter_map(|x| match x {
                    Value::Number(n) => n.as_f64().map(StatValue::Number),
                    Value::String(s) => Some(StatValue::Text(s.clone())),
                    Value::Bool(b) => Some(StatValue::Text(b.to_string())),
                    _ => None,
                })
                .collect()
        });
        let children = v
            .get("children")
            .and_then(Value::as_array)
            .map(|a| Self::list_from_values(a, depth + 1, Some(id_len), budget));
        Some(Self {
            name,
            children,
            values,
            // JavaScript truthiness of the field
            should_aggregate: match &v["should_aggregate"] {
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
                Value::String(s) => !s.is_empty(),
                Value::Array(_) | Value::Object(_) => true,
                Value::Null => false,
            },
        })
    }

    fn list_from_values(
        a: &[Value],
        depth: usize,
        parent_id_len: Option<usize>,
        budget: &mut Budget,
    ) -> Vec<Self> {
        let mut out = Vec::new();
        for (i, v) in a.iter().enumerate() {
            if budget.nodes == 0 {
                // nothing more fits: do not even look at the rest
                budget.dropped += a.len() - i;
                break;
            }
            out.extend(Self::from_value(v, depth, parent_id_len, budget));
        }
        out
    }
}

/// A `StatEvent2`.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct StatMessage {
    pub tick: i64,
    pub stats: Vec<StatModel>,
    /// Stats the message had beyond the limits ([`MAX_DEPTH`], [`MAX_NODES`], [`MAX_ID_BYTES`]),
    /// left out; a dropped stat counts once, not the stats below it.
    #[serde(skip)]
    pub dropped: usize,
    /// Bytes of flattened ids of the stats kept (what flattening will allocate for ids).
    #[serde(skip)]
    pub id_bytes: usize,
}

impl StatMessage {
    /// Reads a message leniently: a missing `tick` is 0, a missing `stats` is empty, values that
    /// are neither numbers nor strings are dropped. Memory is bounded whatever the game sends:
    /// names are cut to [`MAX_NAME_BYTES`], nesting to [`MAX_DEPTH`], and the stats kept are at
    /// most [`MAX_NODES`] (see `dropped`). `None` when `v` is not an object.
    pub fn from_value(v: &Value) -> Option<Self> {
        let o = v.as_object()?;
        let tick = match o.get("tick") {
            Some(Value::Number(n)) => n
                .as_i64()
                .or_else(|| n.as_f64().map(|f| f.floor() as i64))
                .unwrap_or(0),
            _ => 0,
        };
        let mut budget = Budget {
            nodes: MAX_NODES,
            id_bytes: MAX_ID_BYTES,
            dropped: 0,
            used_id_bytes: 0,
        };
        let stats = o
            .get("stats")
            .and_then(Value::as_array)
            .map(|a| StatModel::list_from_values(a, 0, None, &mut budget))
            .unwrap_or_default();
        Some(Self {
            tick,
            stats,
            dropped: budget.dropped,
            id_bytes: budget.used_id_bytes,
        })
    }
}

/// One flattened stat: what listeners receive.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatData {
    pub name: String,
    pub parent_name: String,
    pub id: String,
    pub full_id: String,
    pub parent_id: String,
    pub parent_full_id: String,
    pub values: Vec<StatValue>,
    pub children_string_values: Vec<Vec<String>>,
    pub should_aggregate: bool,
    pub tick: i64,
}

/// Id of the extra stat that carries an aggregated stat's children.
pub const CONSOLIDATED_DATA_ID: &str = "consolidated_data";

/// The stat's own data (upstream `_fireStatUpdated`'s `statData`).
fn stat_data(stat: &StatModel, tick: i64, parent: Option<&StatData>) -> StatData {
    StatData {
        name: stat.name.clone(),
        parent_name: parent.map(|p| p.name.clone()).unwrap_or_default(),
        id: stat.name.clone(),
        full_id: match parent {
            Some(p) => format!("{}_{}", p.full_id, stat.name),
            None => stat.name.clone(),
        },
        parent_id: parent.map(|p| p.id.clone()).unwrap_or_default(),
        parent_full_id: parent.map(|p| p.full_id.clone()).unwrap_or_default(),
        values: stat.values.clone().unwrap_or_default(),
        children_string_values: Vec::new(),
        should_aggregate: stat.should_aggregate,
        tick,
    }
}

/// Upstream `StatsProvider.aggregateData`: the `consolidated_data` stat of `stat`, one row per
/// child that has values: `[child name, every value as a string]`.
pub fn aggregate(stat: &StatModel, tick: i64, parent: Option<&StatData>) -> StatData {
    let full = match parent {
        Some(p) => format!("{}_{}", p.full_id, stat.name),
        None => stat.name.clone(),
    };
    let rows = stat
        .children
        .iter()
        .flatten()
        .filter_map(|c| {
            let values = c.values.as_ref().filter(|v| !v.is_empty())?;
            let mut row = vec![c.name.clone()];
            row.extend(values.iter().map(StatValue::to_js_string));
            Some(row)
        })
        .collect();
    StatData {
        name: stat.name.clone(),
        parent_name: stat.name.clone(),
        id: CONSOLIDATED_DATA_ID.into(),
        full_id: format!("{full}_{CONSOLIDATED_DATA_ID}"),
        parent_id: stat.name.clone(),
        parent_full_id: full,
        values: stat.values.clone().unwrap_or_default(),
        children_string_values: rows,
        should_aggregate: stat.should_aggregate,
        tick,
    }
}

fn flatten_into(stat: &StatModel, tick: i64, parent: Option<&StatData>, out: &mut Vec<StatData>) {
    let data = stat_data(stat, tick, parent);
    out.push(data.clone());
    if stat.should_aggregate {
        // the children are folded into one stat and not visited
        out.push(aggregate(stat, tick, parent));
    } else {
        for child in stat.children.iter().flatten() {
            flatten_into(child, tick, Some(&data), out);
        }
    }
}

/// Every stat of `msg`, depth first, each once.
pub fn flatten(msg: &StatMessage) -> Vec<StatData> {
    let mut out = Vec::new();
    for s in &msg.stats {
        flatten_into(s, msg.tick, None, &mut out);
    }
    out
}

/// The `statistic-updated` message the reference panel posts to its view for a stat.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatUpdate {
    pub should_aggregate: bool,
    pub values: Vec<StatValue>,
    pub children_string_values: Vec<Vec<String>>,
    pub id: String,
    pub name: String,
    pub group_name: String,
    pub group: String,
    pub full_id: String,
    pub time: i64,
    pub group_full_id: String,
}

impl From<&StatData> for StatUpdate {
    fn from(s: &StatData) -> Self {
        Self {
            should_aggregate: s.should_aggregate,
            values: s.values.clone(),
            children_string_values: s.children_string_values.clone(),
            id: s.id.clone(),
            name: s.name.clone(),
            group_name: s.parent_name.clone(),
            group: s.parent_id.clone(),
            full_id: s.full_id.clone(),
            time: s.tick,
            group_full_id: s.parent_full_id.clone(),
        }
    }
}

/// Receives what a provider emits. Every method has an empty default.
pub trait StatsListener: Send + Sync {
    fn on_stat_updated(&self, _stat: &StatData) {}
    /// Replay speed in ticks per second.
    fn on_speed_updated(&self, _hz: f64) {}
    fn on_pause_updated(&self, _paused: bool) {}
    fn on_stopped(&self) {}
    /// A message upstream shows as an information pop-up (replay read errors).
    fn on_notification(&self, _message: &str) {}
    fn on_schema_received(&self, _schema: &[DiagnosticsTabDescriptor]) {}
}

/// Handle of a registered listener, for [`StatsProvider::remove_listener`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListenerId(u64);

#[derive(Default)]
struct ProviderState {
    listeners: Vec<(u64, Arc<dyn StatsListener>)>,
    next_id: u64,
    schema: Option<Vec<DiagnosticsTabDescriptor>>,
}

/// Fans stats, schema and replay state out to listeners. A listener added after a schema was
/// received gets it at once.
pub struct StatsProvider {
    pub name: String,
    pub unique_id: String,
    state: Mutex<ProviderState>,
}

impl StatsProvider {
    pub fn new(name: impl Into<String>, unique_id: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            unique_id: unique_id.into(),
            state: Mutex::default(),
        }
    }

    pub fn add_listener(&self, l: Arc<dyn StatsListener>) -> ListenerId {
        let (id, cached) = {
            let mut st = lock(&self.state);
            st.next_id += 1;
            let id = st.next_id;
            st.listeners.push((id, l.clone()));
            (id, st.schema.clone())
        };
        if let Some(s) = cached {
            l.on_schema_received(&s);
        }
        ListenerId(id)
    }

    pub fn remove_listener(&self, id: ListenerId) {
        lock(&self.state).listeners.retain(|(i, _)| *i != id.0);
    }

    /// A snapshot, so a listener may add or remove listeners from its callback.
    fn listeners(&self) -> Vec<Arc<dyn StatsListener>> {
        lock(&self.state)
            .listeners
            .iter()
            .map(|(_, l)| l.clone())
            .collect()
    }

    /// Flattens `msg` once and hands every stat to every listener.
    pub fn set_stats(&self, msg: &StatMessage) {
        let stats = flatten(msg);
        for l in self.listeners() {
            for s in &stats {
                l.on_stat_updated(s);
            }
        }
    }

    pub fn set_schema(&self, schema: Vec<DiagnosticsTabDescriptor>) {
        lock(&self.state).schema = Some(schema.clone());
        for l in self.listeners() {
            l.on_schema_received(&schema);
        }
    }

    /// Upstream `clearSchema`: an empty schema, which listeners also receive.
    pub fn clear_schema(&self) {
        self.set_schema(Vec::new());
    }

    /// The last schema received (empty before any).
    pub fn schema(&self) -> Vec<DiagnosticsTabDescriptor> {
        lock(&self.state).schema.clone().unwrap_or_default()
    }

    pub fn notify_speed(&self, hz: f64) {
        for l in self.listeners() {
            l.on_speed_updated(hz);
        }
    }

    pub fn notify_paused(&self, paused: bool) {
        for l in self.listeners() {
            l.on_pause_updated(paused);
        }
    }

    pub fn notify_stopped(&self) {
        for l in self.listeners() {
            l.on_stopped();
        }
    }

    pub fn notify(&self, message: &str) {
        for l in self.listeners() {
            l.on_notification(message);
        }
    }
}

/// Collects stat updates for a UI that polls: [`StatBatcher::drain`] takes everything queued so
/// far, in order (one flush of the reference panel). Bounded: past `capacity` the oldest
/// updates are dropped, so a front end that stops polling cannot grow memory.
pub struct StatBatcher {
    capacity: usize,
    queue: Mutex<VecDeque<StatUpdate>>,
}

impl StatBatcher {
    pub const DEFAULT_CAPACITY: usize = 100_000;

    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            queue: Mutex::default(),
        }
    }

    pub fn drain(&self) -> Vec<StatUpdate> {
        lock(&self.queue).drain(..).collect()
    }

    pub fn len(&self) -> usize {
        lock(&self.queue).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for StatBatcher {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CAPACITY)
    }
}

impl StatsListener for StatBatcher {
    fn on_stat_updated(&self, stat: &StatData) {
        let mut q = lock(&self.queue);
        if q.len() >= self.capacity {
            q.pop_front();
        }
        q.push_back(stat.into());
    }
}

/// Keeps the latest update of every stat by `full_id` (the REPL's `stats` summary, a UI's
/// current-values view). At most [`MAX_STORE_ENTRIES`] ids: a new id past that is refused and
/// counted (see [`StatsStore::dropped`]), the ones kept still update.
#[derive(Default)]
pub struct StatsStore {
    latest: Mutex<BTreeMap<String, StatData>>,
    dropped: AtomicU64,
}

impl StatsStore {
    /// Every stat's latest update, ordered by `full_id`.
    pub fn snapshot(&self) -> Vec<StatData> {
        lock(&self.latest).values().cloned().collect()
    }

    pub fn get(&self, full_id: &str) -> Option<StatData> {
        lock(&self.latest).get(full_id).cloned()
    }

    pub fn clear(&self) {
        lock(&self.latest).clear();
        self.dropped.store(0, Ordering::Relaxed);
    }

    /// Updates refused because the store was full of other ids.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl StatsListener for StatsStore {
    fn on_stat_updated(&self, stat: &StatData) {
        let mut m = lock(&self.latest);
        if m.len() >= MAX_STORE_ENTRIES && !m.contains_key(&stat.full_id) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        m.insert(stat.full_id.clone(), stat.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(v: Value) -> StatMessage {
        StatMessage::from_value(&v).unwrap()
    }

    fn ids(v: &[StatData]) -> Vec<(&str, &str, &str)> {
        v.iter()
            .map(|s| (s.id.as_str(), s.full_id.as_str(), s.parent_full_id.as_str()))
            .collect()
    }

    #[test]
    fn values_serialize_like_javascript_numbers() {
        let v = serde_json::to_string(&[
            StatValue::Number(12.0),
            StatValue::Number(0.5),
            StatValue::Text("x".into()),
        ])
        .unwrap();
        assert_eq!(v, "[12,0.5,\"x\"]");
    }

    #[test]
    fn js_number_formatting() {
        for (n, s) in [
            (12.0, "12"),
            (-3.5, "-3.5"),
            (0.0, "0"),
            (-0.0, "0"),
            (0.000001, "0.000001"),
            (1.5e-7, "1.5e-7"),
            (1e21, "1e+21"),
            (123456789012345680000.0, "123456789012345680000"),
            (f64::NAN, "NaN"),
            (f64::NEG_INFINITY, "-Infinity"),
        ] {
            assert_eq!(js_number_to_string(n), s, "{n}");
        }
    }

    #[test]
    fn flattening_builds_ids_depth_first() {
        let m = msg(json!({"type": "StatEvent2", "tick": 7, "stats": [
            {"name": "server", "children": [
                {"name": "Mem", "values": [1, 2.0], "children": [
                    {"name": "Heap", "values": [3]}
                ]},
                {"name": "Net"},
            ]},
        ]}));
        let flat = flatten(&m);
        assert_eq!(
            ids(&flat),
            [
                ("server", "server", ""),
                ("Mem", "server_Mem", "server"),
                ("Heap", "server_Mem_Heap", "server_Mem"),
                ("Net", "server_Net", "server"),
            ]
        );
        let heap = &flat[2];
        assert_eq!(heap.parent_name, "Mem");
        assert_eq!(heap.parent_id, "Mem");
        assert_eq!(heap.tick, 7);
        assert_eq!(heap.values, [StatValue::Number(3.0)]);
        // ids keep the case the game sent, values default to empty
        assert_eq!(flat[3].values, []);
        assert_eq!(flat[0].parent_name, "");
        assert_eq!(flat[1].values.len(), 2);
    }

    #[test]
    fn aggregation_folds_children_into_consolidated_data() {
        let m = msg(json!({"tick": 3, "stats": [{"name": "root", "children": [
            {"name": "players", "should_aggregate": true, "values": [9], "children": [
                {"name": "Alex", "values": [1, 2.50, "x"]},
                {"name": "Bob", "values": []},
                {"name": "Eve"},
                {"name": "Cy", "values": ["only text"]},
            ]},
        ]}]}));
        let flat = flatten(&m);
        assert_eq!(
            ids(&flat),
            [
                ("root", "root", ""),
                ("players", "root_players", "root"),
                (
                    "consolidated_data",
                    "root_players_consolidated_data",
                    "root_players"
                ),
            ]
        );
        let c = &flat[2];
        assert_eq!(c.name, "players");
        assert_eq!(c.parent_name, "players");
        assert_eq!(c.parent_id, "players");
        assert!(c.should_aggregate);
        assert_eq!(c.values, [StatValue::Number(9.0)]);
        assert_eq!(
            c.children_string_values,
            [vec!["Alex", "1", "2.5", "x"], vec!["Cy", "only text"]]
        );
        // a top-level aggregate has no parent prefix
        let top = flatten(&msg(json!({"tick": 1, "stats": [
            {"name": "t", "should_aggregate": true, "children": [{"name": "a", "values": [5]}]}
        ]})));
        assert_eq!(top[1].full_id, "t_consolidated_data");
        assert_eq!(top[1].parent_full_id, "t");
        assert_eq!(top[1].children_string_values, [vec!["a", "5"]]);
    }

    #[test]
    fn sparse_and_odd_messages_parse() {
        let m = msg(json!({"type": "StatEvent2", "tick": 5}));
        assert_eq!(
            m,
            StatMessage {
                tick: 5,
                ..Default::default()
            }
        );
        assert!(flatten(&m).is_empty());
        assert_eq!(StatMessage::from_value(&json!(3)), None);
        let m = msg(json!({"stats": [{"values": [1, null, true, {"a": 1}, "s"]}]}));
        assert_eq!(m.tick, 0);
        assert_eq!(
            m.stats[0].values,
            Some(vec![
                StatValue::Number(1.0),
                StatValue::Text("true".into()),
                StatValue::Text("s".into())
            ])
        );
    }

    #[derive(Default)]
    struct Rec(Mutex<Vec<String>>);
    impl StatsListener for Rec {
        fn on_stat_updated(&self, s: &StatData) {
            lock(&self.0).push(s.full_id.clone());
        }
        fn on_schema_received(&self, s: &[DiagnosticsTabDescriptor]) {
            lock(&self.0).push(format!("schema:{}", s.len()));
        }
    }

    #[test]
    fn provider_traverses_once_for_every_listener_and_caches_the_schema() {
        let p = StatsProvider::new("game", "id");
        let (a, b) = (Arc::new(Rec::default()), Arc::new(Rec::default()));
        let ia = p.add_listener(a.clone());
        p.add_listener(b.clone());
        p.set_stats(&msg(json!({"tick": 1, "stats": [
            {"name": "x", "children": [{"name": "y"}]}
        ]})));
        assert_eq!(*lock(&a.0), ["x", "x_y"]);
        assert_eq!(*lock(&b.0), ["x", "x_y"]);
        p.set_schema(vec![
            DiagnosticsTabDescriptor::from_value(&json!({"name": "t"})).unwrap(),
        ]);
        // a late listener gets the cached schema, a removed one nothing more
        let late = Arc::new(Rec::default());
        p.add_listener(late.clone());
        assert_eq!(*lock(&late.0), ["schema:1"]);
        p.remove_listener(ia);
        p.clear_schema();
        assert_eq!(lock(&a.0).len(), 3);
        assert_eq!(lock(&b.0).last().unwrap(), "schema:0");
        assert!(p.schema().is_empty());
    }

    #[test]
    fn batcher_drains_in_order_and_is_bounded() {
        let p = StatsProvider::new("g", "g");
        let b = Arc::new(StatBatcher::new(3));
        let store = Arc::new(StatsStore::default());
        p.add_listener(b.clone());
        p.add_listener(store.clone());
        for tick in 1..=4 {
            p.set_stats(&msg(
                json!({"tick": tick, "stats": [{"name": "s", "values": [tick]}]}),
            ));
        }
        assert_eq!(b.len(), 3);
        let got = b.drain();
        assert_eq!(got.iter().map(|u| u.time).collect::<Vec<_>>(), [2, 3, 4]);
        assert!(b.is_empty());
        let u = &got[0];
        assert_eq!(
            (
                u.group.as_str(),
                u.group_full_id.as_str(),
                u.full_id.as_str()
            ),
            ("", "", "s")
        );
        assert_eq!(store.get("s").unwrap().tick, 4);
        assert_eq!(store.snapshot().len(), 1);
    }

    fn nested(depth: usize, name: &str) -> Value {
        let mut v = json!({"name": name, "values": [1]});
        for _ in 1..depth {
            v = json!({"name": name, "children": [v]});
        }
        v
    }

    #[test]
    fn nesting_and_names_are_bounded() {
        let long = "é".repeat(125_000);
        let m = msg(json!({"tick": 1, "stats": [nested(60, &long)]}));
        assert_eq!(m.dropped, 1);
        let flat = flatten(&m);
        assert_eq!(flat.len(), MAX_DEPTH);
        for s in &flat {
            assert!(s.name.len() <= MAX_NAME_BYTES && s.name.is_char_boundary(s.name.len()));
        }
        let ids: usize = flat
            .iter()
            .map(|s| s.full_id.len() + s.parent_full_id.len())
            .sum();
        assert_eq!(ids, m.id_bytes);
        assert!(ids <= MAX_ID_BYTES);
    }

    #[test]
    fn wide_messages_keep_at_most_max_nodes() {
        let kids: Vec<Value> = (0..MAX_NODES + 50)
            .map(|i| json!({"name": format!("n{i}")}))
            .collect();
        let m = msg(json!({"stats": [{"name": "r", "children": kids}]}));
        assert_eq!(flatten(&m).len(), MAX_NODES);
        assert_eq!(m.dropped, 51);
    }

    #[test]
    fn flattened_ids_are_bounded() {
        // many stats, each deep with long names: ids repeat the ancestors
        let tree = nested(MAX_DEPTH, &"x".repeat(MAX_NAME_BYTES));
        let stats: Vec<Value> = (0..2_000).map(|_| tree.clone()).collect();
        let m = msg(json!({"stats": stats}));
        let flat = flatten(&m);
        let ids: usize = flat
            .iter()
            .map(|s| s.full_id.len() + s.parent_full_id.len())
            .sum();
        assert!(ids <= MAX_ID_BYTES, "{ids}");
        assert!(m.dropped > 0);
    }

    #[test]
    fn store_refuses_new_ids_past_the_cap() {
        let store = StatsStore::default();
        let mk = |id: String, tick| {
            let mut d = flatten(&msg(json!({"tick": tick, "stats": [{"name": "a"}]}))).remove(0);
            d.full_id = id;
            d
        };
        for i in 0..MAX_STORE_ENTRIES {
            store.on_stat_updated(&mk(format!("s{i}"), 1));
        }
        store.on_stat_updated(&mk("extra".into(), 1));
        assert_eq!(store.snapshot().len(), MAX_STORE_ENTRIES);
        assert_eq!(store.dropped(), 1);
        assert!(store.get("extra").is_none());
        // a known id still updates
        store.on_stat_updated(&mk("s5".into(), 9));
        assert_eq!(store.get("s5").unwrap().tick, 9);
        assert_eq!(store.dropped(), 1);
        store.clear();
        assert_eq!(store.dropped(), 0);
    }
}
