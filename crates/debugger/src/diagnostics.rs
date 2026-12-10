//! The non-visual half of the diagnostics views: the game's tab descriptors (`SchemaEvent`), the
//! rules that turn them into tabs, the script-diagnostics resolver, table search, CSV export and
//! the request names and argument shapes of the Entity Systems and CPU profiler tabs.
//! Behaviour follows the reference adapter's webview logic (reimplemented, not copied).

use crate::clock::Utc;
use crate::stats::{StatUpdate, StatValue, js_number_to_string};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Stat group scripts use for custom diagnostics.
pub const SCRIPT_DIAGNOSTICS_STAT_GROUP: &str = "scripting_stats_root";

macro_rules! string_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
        #[serde(into = "String")]
        pub enum $name {
            $($variant,)+
            /// A value this version does not know; kept as sent.
            Other(String),
        }

        impl From<&str> for $name {
            fn from(s: &str) -> Self {
                match s {
                    $($text => Self::$variant,)+
                    other => Self::Other(other.to_owned()),
                }
            }
        }

        impl From<$name> for String {
            fn from(v: $name) -> String {
                match v {
                    $($name::$variant => $text.to_owned(),)+
                    $name::Other(s) => s,
                }
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::Other(String::new())
            }
        }
    };
}

string_enum! {
    /// Where a tab's data comes from.
    DataSource { Server = "server", Client = "client", ServerScript = "server_script" }
}

string_enum! {
    /// Which control shows a view.
    DisplayType {
        LineChart = "line_chart",
        StackedLineChart = "stacked_line_chart",
        StackedBarChart = "stacked_bar_chart",
        Table = "table",
        MultiColumnTable = "multi_column_table",
        DynamicPropertiesTable = "dynamic_properties_table",
    }
}

/// One view of a diagnostics tab, as the game describes it (Cereal, snake_case names). Fields
/// of a newer game this model does not know stay in `extra` and serialize back.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct DiagnosticsTabDescriptor {
    pub name: String,
    pub stat_group_id: String,
    pub data_source: DataSource,
    pub display_type: DisplayType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tick_range: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_scalar: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_search_box: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statistic_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statistic_ids: Option<Vec<String>>,
    /// Protocol 10+: the tab exists (for its collectors) but shows no view.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_empty_tab: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

const KNOWN_FIELDS: [&str; 15] = [
    "name",
    "stat_group_id",
    "data_source",
    "display_type",
    "title",
    "y_label",
    "tick_range",
    "value_scalar",
    "target_value",
    "key_label",
    "value_labels",
    "show_search_box",
    "statistic_id",
    "statistic_ids",
    "is_empty_tab",
];

impl DiagnosticsTabDescriptor {
    /// Reads one descriptor leniently: a field of an unexpected type reads as absent. `None`
    /// when `v` is not an object.
    pub fn from_value(v: &Value) -> Option<Self> {
        let o = v.as_object()?;
        let s = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_owned);
        let n = |k: &str| o.get(k).and_then(Value::as_f64);
        let strings = |k: &str| {
            o.get(k).and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
        };
        Some(Self {
            name: s("name").unwrap_or_default(),
            stat_group_id: s("stat_group_id").unwrap_or_default(),
            data_source: DataSource::from(s("data_source").unwrap_or_default().as_str()),
            display_type: DisplayType::from(s("display_type").unwrap_or_default().as_str()),
            title: s("title"),
            y_label: s("y_label"),
            tick_range: n("tick_range"),
            value_scalar: n("value_scalar"),
            target_value: n("target_value"),
            key_label: s("key_label"),
            value_labels: strings("value_labels"),
            show_search_box: o.get("show_search_box").and_then(Value::as_bool),
            statistic_id: s("statistic_id"),
            statistic_ids: strings("statistic_ids"),
            is_empty_tab: o.get("is_empty_tab").and_then(Value::as_bool),
            extra: o
                .iter()
                .filter(|(k, _)| !KNOWN_FIELDS.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        })
    }

    /// Descriptors of a `SchemaEvent`; entries that are not objects are skipped.
    pub fn list_from_values(values: &[Value]) -> Vec<Self> {
        values.iter().filter_map(Self::from_value).collect()
    }

    pub fn is_table(&self) -> bool {
        matches!(
            self.display_type,
            DisplayType::Table | DisplayType::MultiColumnTable
        )
    }
}

/// A tab the front end ships itself (the reference's prefabs), reduced to what merging needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefabTab {
    pub name: String,
    pub collector_names: Vec<String>,
}

/// A tab of the diagnostics view after merging the game's schema into the built-in tabs.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MergedTab {
    Prefab {
        name: String,
        collector_names: Vec<String>,
    },
    Dynamic {
        name: String,
        descriptors: Vec<DiagnosticsTabDescriptor>,
        collector_names: Vec<String>,
    },
}

impl MergedTab {
    pub fn name(&self) -> &str {
        match self {
            Self::Prefab { name, .. } | Self::Dynamic { name, .. } => name,
        }
    }

    pub fn collector_names(&self) -> &[String] {
        match self {
            Self::Prefab {
                collector_names, ..
            }
            | Self::Dynamic {
                collector_names, ..
            } => collector_names,
        }
    }

    /// A dynamic tab with a visible `client` view gets the Client box.
    pub fn shows_client_box(&self) -> bool {
        self.shows(&DataSource::Client)
    }

    /// A dynamic tab with a visible `server_script` view gets the Script Plugin box.
    pub fn shows_script_box(&self) -> bool {
        self.shows(&DataSource::ServerScript)
    }

    fn shows(&self, source: &DataSource) -> bool {
        match self {
            Self::Dynamic { descriptors, .. } => descriptors
                .iter()
                .any(|d| d.is_empty_tab != Some(true) && d.data_source == *source),
            Self::Prefab { .. } => false,
        }
    }

    /// The views to draw: dynamic tabs skip descriptors with `is_empty_tab`.
    pub fn views(&self) -> Vec<&DiagnosticsTabDescriptor> {
        match self {
            Self::Dynamic { descriptors, .. } => descriptors
                .iter()
                .filter(|d| d.is_empty_tab != Some(true))
                .collect(),
            Self::Prefab { .. } => Vec::new(),
        }
    }
}

/// The reference view's merge: a descriptor named like a prefab replaces it, several with one
/// name become several views of one tab, new names are appended; the result is sorted by name.
pub fn merge_tabs(prefabs: &[PrefabTab], schema: &[DiagnosticsTabDescriptor]) -> Vec<MergedTab> {
    let mut merged: Vec<MergedTab> = prefabs
        .iter()
        .map(|p| MergedTab::Prefab {
            name: p.name.clone(),
            collector_names: p.collector_names.clone(),
        })
        .collect();
    for d in schema {
        let existing = merged.iter().position(|t| t.name() == d.name);
        if let Some(MergedTab::Dynamic {
            descriptors,
            collector_names,
            ..
        }) = existing.map(|i| &mut merged[i])
        {
            descriptors.push(d.clone());
            if !collector_names.contains(&d.stat_group_id) {
                collector_names.push(d.stat_group_id.clone());
            }
            continue;
        }
        let tab = MergedTab::Dynamic {
            name: d.name.clone(),
            descriptors: vec![d.clone()],
            collector_names: vec![d.stat_group_id.clone()],
        };
        match existing {
            Some(i) => merged[i] = tab,
            None => merged.push(tab),
        }
    }
    // `localeCompare`: case-insensitive first, case as the tie break
    merged.sort_by(|a, b| {
        let (x, y) = (a.name(), b.name());
        x.to_lowercase()
            .cmp(&y.to_lowercase())
            .then_with(|| y.cmp(x))
    });
    merged
}

/// What the script-diagnostics view of `descriptor` shows of `event`, if anything: the event as
/// is, or (older flat packets of a table) a rewritten `consolidated_data` row.
pub fn resolve_script_diagnostics_update(
    descriptor: &DiagnosticsTabDescriptor,
    event: &StatUpdate,
) -> Option<StatUpdate> {
    let group = descriptor.stat_group_id.as_str();
    let stat_id = descriptor.statistic_id.as_deref()?;
    if group != SCRIPT_DIAGNOSTICS_STAT_GROUP {
        return None;
    }
    let is_table = descriptor.is_table();
    // legacy shared-root updates also carry string rows, not just numeric chart series
    if !is_table && event.values.iter().any(|v| v.as_number().is_none()) {
        return None;
    }
    let allowed = |id: &str| {
        descriptor
            .statistic_ids
            .as_ref()
            .is_none_or(|ids| ids.iter().any(|i| i == id))
    };
    if event.group_full_id == format!("{group}_{stat_id}") {
        return if is_table {
            (event.id == "consolidated_data" && !event.children_string_values.is_empty())
                .then(|| event.clone())
        } else {
            (!event.values.is_empty() && allowed(&event.id)).then(|| event.clone())
        };
    }
    if event.group_full_id != group || event.values.is_empty() {
        return None;
    }
    // legacy flat packets have no view ownership; only line charts named a single stat
    if descriptor.display_type == DisplayType::LineChart {
        return (event.id == stat_id).then(|| event.clone());
    }
    if !allowed(&event.id) {
        return None;
    }
    if is_table {
        let values: &[StatValue] = if descriptor.display_type == DisplayType::Table {
            &event.values[event.values.len() - 1..]
        } else {
            &event.values
        };
        let mut row = vec![event.name.clone()];
        row.extend(values.iter().map(StatValue::to_js_string));
        return Some(StatUpdate {
            id: "consolidated_data".into(),
            values: Vec::new(),
            children_string_values: vec![row],
            ..event.clone()
        });
    }
    Some(event.clone())
}

/// A table's search box: a case-insensitive substring match over every cell, the query trimmed.
pub fn matches_table_search(query: &str, cells: &[String]) -> bool {
    let q = query.trim().to_lowercase();
    cells.iter().any(|c| c.to_lowercase().contains(&q))
}

/// One CSV cell.
#[derive(Debug, Clone, PartialEq)]
pub enum CsvCell {
    Text(String),
    Number(f64),
}

impl CsvCell {
    fn serialized(&self) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Number(n) => js_number_to_string(*n),
        }
    }
}

impl From<&str> for CsvCell {
    fn from(s: &str) -> Self {
        Self::Text(s.to_owned())
    }
}
impl From<String> for CsvCell {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}
impl From<f64> for CsvCell {
    fn from(n: f64) -> Self {
        Self::Number(n)
    }
}

/// A value is quoted when it holds a comma, a quote, `\n` or `\r`; quotes are doubled.
pub fn escape_csv_value(v: &str) -> String {
    if v.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v.to_owned()
    }
}

fn csv_row<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    values
        .into_iter()
        .map(escape_csv_value)
        .collect::<Vec<_>>()
        .join(",")
}

/// The reference `TableCsvExporter`: the header row, then one line per row in header order (a
/// missing key is an empty cell), joined with `\n` and without a trailing newline.
///
/// Like the reference exporter, cells that start with `=`, `+`, `-` or `@` are written as they
/// are (no formula neutralizing): a spreadsheet may evaluate them.
pub fn export_csv_rows(headers: &[&str], rows: &[BTreeMap<&str, CsvCell>]) -> String {
    let mut lines = vec![csv_row(headers.iter().copied())];
    for row in rows {
        let cells: Vec<String> = headers
            .iter()
            .map(|h| row.get(h).map(CsvCell::serialized).unwrap_or_default())
            .collect();
        lines.push(csv_row(cells.iter().map(String::as_str)));
    }
    lines.join("\n")
}

/// Plain text rows (a table view's cells) as CSV with the same quoting, and the same lack of
/// formula neutralizing (see [`export_csv_rows`]).
pub fn export_csv_text(headers: &[String], rows: &[Vec<String>]) -> String {
    let mut lines = vec![csv_row(headers.iter().map(String::as_str))];
    lines.extend(rows.iter().map(|r| csv_row(r.iter().map(String::as_str))));
    lines.join("\n")
}

// ---------------------------------------------------------------------------------------------
// Entity Systems profiler.
// ---------------------------------------------------------------------------------------------

/// Debugger request names of the Entity Systems tabs (sent with `Session::debugger_request`).
pub const REQ_START_ENTITY_SYSTEM_PROFILER: &str = "Start Entity System Profiler";
pub const REQ_STOP_ENTITY_SYSTEM_PROFILER: &str = "Stop Entity System Profiler";
pub const REQ_CLEAR_ENTITY_SYSTEM_PROFILER: &str = "Clear Entity System Profiler";
pub const REQ_FILTER_MULTI_ENTITY: &str = "Filter Multi Entity System Profiler";
pub const REQ_FILTER_SINGLE_ENTITY: &str = "Filter Single Entity System Profiler";
pub const REQ_FILTER_BY_SYSTEM: &str = "Filter By System Entity System Profiler";
pub const REQ_CSV_ENTITY_SYSTEM_PROFILER: &str = "Request CSV Entity System Profiler";
/// Debugger request names of the Client - CPU Profiler tab.
pub const REQ_START_CPU_PROFILER: &str = "Start CPU Profiler";
pub const REQ_STOP_CPU_PROFILER: &str = "Stop CPU Profiler";

/// ECS versions the game reports as the `args` of the start response; they gate features.
pub mod ecs_version {
    pub const BASELINE: i64 = 1;
    pub const SYSTEM_FILTERING: i64 = 2;
    pub const ENTITY_DETAILS: i64 = 3;
    pub const MATRIX_CSV_EXPORT: i64 = 4;
    pub const SERVER_PROFILER: i64 = 5;
}

/// Which side a profiler request is for (`args.target`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestTarget {
    Client,
    Server,
}

impl RequestTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Server => "server",
        }
    }
}

/// `{target}`: the args of the plain Entity Systems requests (start, stop, clear).
pub fn target_args(target: RequestTarget) -> Value {
    json!({ "target": target.as_str() })
}

/// `{target, entityIds}` for the two entity filters.
pub fn filter_entities_args(target: RequestTarget, entity_ids: &[String]) -> Value {
    json!({ "target": target.as_str(), "entityIds": entity_ids })
}

/// `{target, systemIds}` for the by-system filter.
pub fn filter_systems_args(target: RequestTarget, system_ids: &[String]) -> Value {
    json!({ "target": target.as_str(), "systemIds": system_ids })
}

/// `{target, csvArgs: {groupEntities, groupSystems}}`; the response `args` is the CSV text.
pub fn csv_request_args(target: RequestTarget, group_entities: bool, group_systems: bool) -> Value {
    json!({
        "target": target.as_str(),
        "csvArgs": {"groupEntities": group_entities, "groupSystems": group_systems},
    })
}

/// Trend durations of the tab, in sparkline points: `(label, points)`; the default is 100.
pub const TREND_DURATIONS: [(&str, u32); 6] = [
    ("15 seconds", 25),
    ("30 seconds", 50),
    ("1 minute", 100),
    ("2 minutes", 200),
    ("5 minutes", 500),
    ("10 minutes", 1000),
];
pub const DEFAULT_TREND_POINTS: u32 = 100;
/// Seconds between two sparkline samples (12 ticks at 20 ticks per second).
pub const SPARKLINE_SAMPLE_INTERVAL_SECONDS: f64 = 12.0 / 20.0;
/// Placeholder category of systems the game did not categorize.
pub const UNCATEGORIZED_SYSTEM_GROUP: &str = "INVALID CATEGORY";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingUnit {
    Ns,
    Us,
    Ms,
}

impl TimingUnit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ns => "ns",
            Self::Us => "us",
            Self::Ms => "ms",
        }
    }
}

/// `x.toFixed(digits)` read back as a number.
fn round_to(x: f64, digits: usize) -> f64 {
    format!("{x:.digits$}").parse().unwrap_or(x)
}

/// A timing in ns shown in `unit`: ms to 3 decimals, us to 1, ns as is; not finite is 0.
pub fn convert_timing_value_from_ns(value: f64, unit: TimingUnit) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    match unit {
        TimingUnit::Ms => round_to(value / 1_000_000.0, 3),
        TimingUnit::Us => round_to(value / 1_000.0, 1),
        TimingUnit::Ns => value,
    }
}

/// A table row of the trend export: its group key, its category and the sampled values (ns).
#[derive(Debug, Clone, PartialEq)]
pub struct TrendRow {
    pub group_key: String,
    pub category: String,
    pub trend_values: Vec<f64>,
}

pub const TREND_CSV_HEADERS: [&str; 6] = [
    "TimingUnit",
    "GroupKey",
    "Category",
    "SampleIndex",
    "ElapsedSeconds",
    "TrendValue",
];

/// The trend CSV of an entity or system table: one line per sample; a row with no samples is
/// one line with empty sample columns.
pub fn trend_csv(rows: &[TrendRow], unit: TimingUnit, sample_interval_seconds: f64) -> String {
    let mut out: Vec<BTreeMap<&str, CsvCell>> = Vec::new();
    for r in rows {
        let base = |m: &mut BTreeMap<&str, CsvCell>| {
            m.insert("TimingUnit", unit.as_str().into());
            m.insert("GroupKey", r.group_key.as_str().into());
            m.insert("Category", r.category.as_str().into());
        };
        if r.trend_values.is_empty() {
            let mut m = BTreeMap::new();
            base(&mut m);
            for h in &TREND_CSV_HEADERS[3..] {
                m.insert(h, CsvCell::Text(String::new()));
            }
            out.push(m);
            continue;
        }
        for (i, v) in r.trend_values.iter().enumerate() {
            let mut m = BTreeMap::new();
            base(&mut m);
            m.insert("SampleIndex", CsvCell::Number(i as f64));
            m.insert(
                "ElapsedSeconds",
                CsvCell::Number(round_to(i as f64 * sample_interval_seconds, 3)),
            );
            m.insert(
                "TrendValue",
                CsvCell::Number(convert_timing_value_from_ns(*v, unit)),
            );
            out.push(m);
        }
    }
    export_csv_rows(&TREND_CSV_HEADERS, &out)
}

/// `entity-trends-<time>.csv` or `system-trends-<time>.csv` (UTC).
pub fn trend_file_name(entities: bool, now: &Utc) -> String {
    let kind = if entities { "entity" } else { "system" };
    format!("{kind}-trends-{}.csv", now.export_stamp())
}

/// `entity-system-profiler-<time>.csv`: the file of the matrix export.
pub fn matrix_file_name(now: &Utc) -> String {
    format!("entity-system-profiler-{}.csv", now.export_stamp())
}

/// The command of the entity details' teleport button: the selected client to the entity's
/// dimension and position. `None` without a client, a dimension or finite coordinates.
pub fn teleport_command(client: &str, dimension: &str, position: [f64; 3]) -> Option<String> {
    let dimension = dimension.trim();
    if client.trim().is_empty() || dimension.is_empty() || position.iter().any(|c| !c.is_finite()) {
        return None;
    }
    let coords = position.map(js_number_to_string).join(" ");
    Some(format!(
        "/execute in {dimension} run tp {} {coords}",
        serde_json::to_string(client).ok()?
    ))
}

// ---------------------------------------------------------------------------------------------
// Client CPU profiler.
// ---------------------------------------------------------------------------------------------

/// The stat groups the flame chart reads: the three lanes and the scope paths.
pub fn is_whisker_group(group: &str) -> bool {
    matches!(group, "low" | "mid" | "high" | "indents")
}

/// The chart's group filter `.*<client>.*whisker.*`: a stat group that has the client name and
/// then `whisker` somewhere after it. `client` is matched as plain text.
pub fn whisker_group_matches(group_full_id: &str, client: &str) -> bool {
    group_full_id
        .find(client)
        .is_some_and(|i| group_full_id[i + client.len()..].contains("whisker"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(v: Value) -> DiagnosticsTabDescriptor {
        DiagnosticsTabDescriptor::from_value(&v).unwrap()
    }

    fn upd(
        group_full_id: &str,
        id: &str,
        values: Vec<StatValue>,
        rows: Vec<Vec<&str>>,
    ) -> StatUpdate {
        StatUpdate {
            should_aggregate: false,
            values,
            children_string_values: rows
                .into_iter()
                .map(|r| r.into_iter().map(str::to_owned).collect())
                .collect(),
            id: id.into(),
            name: id.to_uppercase(),
            group_name: String::new(),
            group: String::new(),
            full_id: format!("{group_full_id}_{id}"),
            time: 1,
            group_full_id: group_full_id.into(),
        }
    }

    fn nums(v: &[f64]) -> Vec<StatValue> {
        v.iter().map(|n| StatValue::Number(*n)).collect()
    }

    #[test]
    fn descriptor_keeps_unknown_fields_and_survives_odd_types() {
        let v = json!({
            "name": "Custom", "stat_group_id": "g", "data_source": "server_script",
            "display_type": "table", "show_search_box": true, "tick_range": 120.5,
            "value_labels": ["a", "b"], "is_empty_tab": false,
            "future_field": {"x": 1}, "another": [1, 2],
        });
        let x = d(v.clone());
        assert_eq!(x.data_source, DataSource::ServerScript);
        assert_eq!(x.display_type, DisplayType::Table);
        assert_eq!(x.tick_range, Some(120.5));
        assert_eq!(x.value_labels, Some(vec!["a".into(), "b".into()]));
        assert_eq!(x.extra["future_field"], json!({"x": 1}));
        // round trips (unset optional fields stay absent)
        assert_eq!(serde_json::to_value(&x).unwrap(), v);
        // unknown enum values and wrong types
        let y = d(
            json!({"name": 5, "data_source": "cloud", "display_type": "radar", "tick_range": "soon"}),
        );
        assert_eq!(y.name, "");
        assert_eq!(y.data_source, DataSource::Other("cloud".into()));
        assert_eq!(y.tick_range, None);
        assert_eq!(serde_json::to_value(&y.display_type).unwrap(), "radar");
        assert!(DiagnosticsTabDescriptor::from_value(&json!(3)).is_none());
        assert_eq!(
            DiagnosticsTabDescriptor::list_from_values(&[json!("x"), json!({"name": "a"})]).len(),
            1
        );
    }

    #[test]
    fn tabs_merge_like_the_view() {
        let prefabs = [
            PrefabTab {
                name: "Server - Timing".into(),
                collector_names: vec!["t".into()],
            },
            PrefabTab {
                name: "World".into(),
                collector_names: vec![],
            },
        ];
        let schema = [
            d(
                json!({"name": "World", "stat_group_id": "w1", "data_source": "server", "display_type": "line_chart"}),
            ),
            d(
                json!({"name": "World", "stat_group_id": "w2", "data_source": "client", "display_type": "table"}),
            ),
            d(
                json!({"name": "World", "stat_group_id": "w1", "data_source": "server", "display_type": "table", "is_empty_tab": true}),
            ),
            d(
                json!({"name": "alpha", "stat_group_id": "a", "data_source": "server", "display_type": "table", "is_empty_tab": true}),
            ),
        ];
        let tabs = merge_tabs(&prefabs, &schema);
        assert_eq!(
            tabs.iter().map(MergedTab::name).collect::<Vec<_>>(),
            ["alpha", "Server - Timing", "World"]
        );
        let world = &tabs[2];
        assert_eq!(world.collector_names(), ["w1", "w2"]);
        assert_eq!(world.views().len(), 2);
        assert!(world.shows_client_box() && !world.shows_script_box());
        assert!(tabs[0].views().is_empty());
        assert!(matches!(tabs[1], MergedTab::Prefab { .. }));
        // no schema: just the prefabs
        assert_eq!(merge_tabs(&prefabs, &[]).len(), 2);
    }

    #[test]
    fn script_diagnostics_resolution() {
        let g = SCRIPT_DIAGNOSTICS_STAT_GROUP;
        let chart = d(
            json!({"name": "n", "stat_group_id": g, "data_source": "server_script",
            "display_type": "line_chart", "statistic_id": "hp", "statistic_ids": ["a", "b"]}),
        );
        // owned view: its group, ids filtered
        let owned = format!("{g}_hp");
        let a = upd(&owned, "a", nums(&[1.0]), vec![]);
        assert_eq!(
            resolve_script_diagnostics_update(&chart, &a),
            Some(a.clone())
        );
        assert_eq!(
            resolve_script_diagnostics_update(&chart, &upd(&owned, "z", nums(&[1.0]), vec![])),
            None
        );
        assert_eq!(
            resolve_script_diagnostics_update(&chart, &upd(&owned, "a", vec![], vec![])),
            None
        );
        // strings never reach a chart
        let text = upd(&owned, "a", vec![StatValue::Text("x".into())], vec![]);
        assert_eq!(resolve_script_diagnostics_update(&chart, &text), None);
        // flat legacy: a line chart matches the stat id
        let flat = upd(g, "hp", nums(&[4.0]), vec![]);
        assert_eq!(
            resolve_script_diagnostics_update(&chart, &flat),
            Some(flat.clone())
        );
        // other groups, no statistic id, wrong group
        assert_eq!(
            resolve_script_diagnostics_update(&chart, &upd("other", "hp", nums(&[1.0]), vec![])),
            None
        );
        let mut plain = chart.clone();
        plain.statistic_id = None;
        assert_eq!(resolve_script_diagnostics_update(&plain, &a), None);
        plain.statistic_id = Some("hp".into());
        plain.stat_group_id = "x".into();
        assert_eq!(resolve_script_diagnostics_update(&plain, &a), None);

        let table = d(
            json!({"name": "n", "stat_group_id": g, "data_source": "server_script",
            "display_type": "table", "statistic_id": "rows"}),
        );
        let owned = format!("{g}_rows");
        let rows = upd(&owned, "consolidated_data", vec![], vec![vec!["k", "v"]]);
        assert_eq!(
            resolve_script_diagnostics_update(&table, &rows),
            Some(rows.clone())
        );
        let empty = upd(&owned, "consolidated_data", vec![], vec![]);
        assert_eq!(resolve_script_diagnostics_update(&table, &empty), None);
        assert_eq!(
            resolve_script_diagnostics_update(
                &table,
                &upd(&owned, "other", vec![], vec![vec!["k"]])
            ),
            None
        );
        // legacy flat packet: one row; `table` keeps the last value only
        let legacy = upd(g, "x", nums(&[1.0, 2.5]), vec![]);
        let got = resolve_script_diagnostics_update(&table, &legacy).unwrap();
        assert_eq!(got.id, "consolidated_data");
        assert!(got.values.is_empty());
        assert_eq!(got.children_string_values, [vec!["X", "2.5"]]);
        let mut multi = table.clone();
        multi.display_type = DisplayType::MultiColumnTable;
        let got = resolve_script_diagnostics_update(&multi, &legacy).unwrap();
        assert_eq!(got.children_string_values, [vec!["X", "1", "2.5"]]);
        multi.statistic_ids = Some(vec!["y".into()]);
        assert_eq!(resolve_script_diagnostics_update(&multi, &legacy), None);
        // legacy tables take string values
        let s = upd(g, "x", vec![StatValue::Text("t".into())], vec![]);
        assert!(resolve_script_diagnostics_update(&table, &s).is_some());
    }

    #[test]
    fn table_search_is_case_insensitive_over_cells() {
        let cells = ["Zombie".to_string(), "12".to_string()];
        assert!(matches_table_search("  zOM ", &cells));
        assert!(matches_table_search("2", &cells));
        assert!(!matches_table_search("creeper", &cells));
        assert!(matches_table_search("", &cells));
        assert!(!matches_table_search("", &[]));
    }

    #[test]
    fn csv_escaping_and_layout() {
        assert_eq!(escape_csv_value("plain"), "plain");
        assert_eq!(escape_csv_value("a,b"), "\"a,b\"");
        assert_eq!(escape_csv_value("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(escape_csv_value("l1\nl2"), "\"l1\nl2\"");
        assert_eq!(escape_csv_value("cr\rx"), "\"cr\rx\"");
        let mut r1 = BTreeMap::new();
        r1.insert("a", CsvCell::from("x,y"));
        r1.insert("b", CsvCell::from(2.0));
        let mut r2 = BTreeMap::new();
        r2.insert("b", CsvCell::from(0.5));
        assert_eq!(
            export_csv_rows(&["a", "b", "c"], &[r1, r2]),
            "a,b,c\n\"x,y\",2,\n,0.5,"
        );
        assert_eq!(export_csv_rows(&["h"], &[]), "h");
        assert_eq!(
            export_csv_text(&["k".into(), "v".into()], &[vec!["a\"".into(), "1".into()]]),
            "k,v\n\"a\"\"\",1"
        );
    }

    #[test]
    fn trend_export() {
        assert_eq!(
            convert_timing_value_from_ns(1_234_567.0, TimingUnit::Ms),
            1.235
        );
        assert_eq!(convert_timing_value_from_ns(1_234.0, TimingUnit::Us), 1.2);
        assert_eq!(
            convert_timing_value_from_ns(1_234.0, TimingUnit::Ns),
            1234.0
        );
        assert_eq!(convert_timing_value_from_ns(f64::NAN, TimingUnit::Ms), 0.0);
        let rows = [
            TrendRow {
                group_key: "zombie".into(),
                category: "Zombie, big".into(),
                trend_values: vec![2_000_000.0, 4_500_000.0],
            },
            TrendRow {
                group_key: "pig".into(),
                category: "Pig".into(),
                trend_values: vec![],
            },
        ];
        assert_eq!(
            trend_csv(&rows, TimingUnit::Ms, SPARKLINE_SAMPLE_INTERVAL_SECONDS),
            "TimingUnit,GroupKey,Category,SampleIndex,ElapsedSeconds,TrendValue\n\
             ms,zombie,\"Zombie, big\",0,0,2\n\
             ms,zombie,\"Zombie, big\",1,0.6,4.5\n\
             ms,pig,Pig,,,"
        );
        let t = Utc::from_unix_millis(1_796_811_072_345);
        assert_eq!(
            trend_file_name(true, &t),
            "entity-trends-20261209-101112.csv"
        );
        assert_eq!(
            trend_file_name(false, &t),
            "system-trends-20261209-101112.csv"
        );
        assert_eq!(
            matrix_file_name(&t),
            "entity-system-profiler-20261209-101112.csv"
        );
    }

    #[test]
    fn request_shapes_and_helpers() {
        assert_eq!(
            target_args(RequestTarget::Server),
            json!({"target": "server"})
        );
        assert_eq!(
            filter_entities_args(RequestTarget::Client, &["1".into()]),
            json!({"target": "client", "entityIds": ["1"]})
        );
        assert_eq!(
            filter_systems_args(RequestTarget::Client, &[]),
            json!({"target": "client", "systemIds": []})
        );
        assert_eq!(
            csv_request_args(RequestTarget::Client, true, false),
            json!({"target": "client", "csvArgs": {"groupEntities": true, "groupSystems": false}})
        );
        assert_eq!(
            teleport_command("Alex \"A\"", "overworld", [1.5, 64.0, -3.0]).unwrap(),
            "/execute in overworld run tp \"Alex \\\"A\\\"\" 1.5 64 -3"
        );
        assert_eq!(teleport_command("", "overworld", [0.0; 3]), None);
        assert_eq!(teleport_command("a", " ", [0.0; 3]), None);
        assert_eq!(teleport_command("a", "nether", [f64::NAN, 0.0, 0.0]), None);
        assert!(is_whisker_group("indents") && !is_whisker_group("other"));
        assert!(whisker_group_matches("client_Alex_whisker_x", "Alex"));
        assert!(!whisker_group_matches("client_whisker_Alex", "Alex"));
        assert!(!whisker_group_matches("client_Alex", "Alex"));
    }
}
