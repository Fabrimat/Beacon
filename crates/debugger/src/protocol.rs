//! Messages of the game's script-debugger protocol. Field names are the game's (mixed
//! snake_case / camelCase), so they are spelled out by hand rather than derived.
//!
//! Protocol versions (as announced by the game in its `ProtocolEvent`):
//! 1 initial; 2 target module UUID; 3 plugin list + target selection; 4 passcode (and game
//! commands); 5 profiler captures (command message shape changes); 6 breakpoints as a request
//! the game can reject; 7 debugger requests (`debugger-request` / `debuggee-response`); 8 new
//! serialization (commands, profiler messages, legacy breakpoints and debugger requests lose
//! their nesting); 9 diagnostics descriptors (`SchemaEvent`); 10 empty diagnostics tabs (a
//! descriptor field); 11 per-tab diagnostics activation (`diagnostics-set-active`).
//!
//! Parity target: the minecraft-debugger v1.61.0 release (`ac0b589`).

use serde_json::{Map, Value, json};

/// Highest protocol version this debugger speaks.
pub const SUPPORTED_VERSION: i64 = 11;
pub const V_TARGET_UUID: i64 = 2;
pub const V_TARGET_SELECTION: i64 = 3;
pub const V_PASSCODE: i64 = 4;
pub const V_PROFILER: i64 = 5;
pub const V_BREAKPOINTS_REQUEST: i64 = 6;
pub const V_DEBUGGER_REQUESTS: i64 = 7;
pub const V_FLAT_MESSAGES: i64 = 8;
pub const V_DIAGNOSTICS_SET_ACTIVE: i64 = 11;

/// Log levels as the game sends them (the numbering of `@vscode/debugadapter`'s `LogLevel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Verbose = 0,
    Log = 1,
    Warn = 2,
    Error = 3,
    Stop = 4,
}

impl LogLevel {
    /// Unknown or missing levels read as `Log`.
    pub fn from_value(v: &Value) -> Self {
        match v.as_i64() {
            Some(0) => Self::Verbose,
            Some(2) => Self::Warn,
            Some(3) => Self::Error,
            Some(4) => Self::Stop,
            _ => Self::Log,
        }
    }
}

/// What the game may do, by negotiated version.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub supports_commands: bool,
    pub supports_profiler: bool,
    pub supports_breakpoints_as_request: bool,
    pub supports_debugger_requests: bool,
}

impl Capabilities {
    pub fn for_version(v: i64) -> Self {
        Self {
            supports_commands: v >= V_PASSCODE,
            supports_profiler: v >= V_PROFILER,
            supports_breakpoints_as_request: v >= V_BREAKPOINTS_REQUEST,
            supports_debugger_requests: v >= V_DEBUGGER_REQUESTS,
        }
    }
}

/// A behavior pack with scripts, as listed by the game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plugin {
    pub name: String,
    pub module_uuid: String,
}

/// Messages to the game.
#[derive(Debug, Clone, PartialEq)]
pub enum Outgoing {
    Request {
        request_seq: u64,
        command: String,
        args: Value,
    },
    /// Handshake reply: echoes the game's version.
    Protocol {
        version: i64,
        target_module_uuid: Option<String>,
        passcode: Option<String>,
    },
    Resume,
    StopOnException(bool),
    /// Pre-v6 breakpoints: the full set of generated lines of one file, fire and forget. Sent
    /// flat (`path` and `breakpoints` at the top level) at every version, as v1.61.0 does.
    LegacyBreakpoints {
        path: String,
        lines: Vec<u32>,
    },
    /// A slash command (without the slash); the shape depends on the protocol version.
    Command {
        command: String,
        version: i64,
    },
    StartProfiler {
        target_module_uuid: Option<String>,
        version: i64,
    },
    StopProfiler {
        captures_path: String,
        target_module_uuid: Option<String>,
        version: i64,
    },
    /// v7+: a named request the game answers with a `debuggee-response`.
    DebuggerRequest {
        request_seq: u64,
        request: String,
        args: Option<Value>,
        version: i64,
    },
    /// v11+: turns diagnostics collectors on or off.
    DiagnosticsSetActive {
        collector_names: Vec<String>,
        active: bool,
    },
}

/// Inserts `v` under `k` only when present: the game reads absent and `null` differently.
fn put(m: &mut Map<String, Value>, k: &str, v: Option<&str>) {
    if let Some(v) = v {
        m.insert(k.into(), Value::String(v.into()));
    }
}

/// Profiler messages: fields under `profiler` before v8, at the top level from v8.
fn profiler(kind: &str, mut fields: Map<String, Value>, version: i64) -> Value {
    if version >= V_FLAT_MESSAGES {
        fields.insert("type".into(), json!(kind));
        Value::Object(fields)
    } else {
        json!({"type": kind, "profiler": fields})
    }
}

impl Outgoing {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Request {
                request_seq,
                command,
                args,
            } => {
                let mut r = Map::new();
                r.insert("request_seq".into(), json!(request_seq));
                r.insert("command".into(), json!(command));
                if !args.is_null() {
                    r.insert("args".into(), args.clone());
                }
                json!({"type": "request", "request": r})
            }
            Self::Protocol {
                version,
                target_module_uuid,
                passcode,
            } => {
                let mut m = Map::new();
                m.insert("type".into(), json!("protocol"));
                m.insert("version".into(), json!(version));
                put(&mut m, "target_module_uuid", target_module_uuid.as_deref());
                put(&mut m, "passcode", passcode.as_deref());
                Value::Object(m)
            }
            Self::Resume => json!({"type": "resume"}),
            Self::StopOnException(on) => json!({"type": "stopOnException", "stopOnException": on}),
            Self::LegacyBreakpoints { path, lines } => {
                let mut b = Map::new();
                b.insert("type".into(), json!("breakpoints"));
                b.insert("path".into(), json!(path));
                if !lines.is_empty() {
                    let l: Vec<Value> = lines
                        .iter()
                        .map(|l| json!({"line": l, "column": 0}))
                        .collect();
                    b.insert("breakpoints".into(), Value::Array(l));
                }
                Value::Object(b)
            }
            Self::DebuggerRequest {
                request_seq,
                request,
                args,
                version,
            } => {
                let mut r = Map::new();
                r.insert("request_seq".into(), json!(request_seq));
                r.insert("request".into(), json!(request));
                if let Some(a) = args {
                    r.insert("args".into(), a.clone());
                }
                if *version >= V_FLAT_MESSAGES {
                    r.insert("type".into(), json!("debugger-request"));
                    Value::Object(r)
                } else {
                    json!({"type": "debugger-request", "request": r})
                }
            }
            Self::DiagnosticsSetActive {
                collector_names,
                active,
            } => json!({
                "type": "diagnostics-set-active",
                "collector_names": collector_names,
                "active": active,
            }),
            Self::Command { command, version }
                if *version < V_PROFILER || *version >= V_FLAT_MESSAGES =>
            {
                json!({"type": "minecraftCommand", "command": command, "dimension_type": "overworld"})
            }
            Self::Command { command, .. } => json!({
                "type": "minecraftCommand",
                "command": {"command": command, "dimension_type": "overworld"},
            }),
            Self::StartProfiler {
                target_module_uuid,
                version,
            } => {
                let mut p = Map::new();
                put(&mut p, "target_module_uuid", target_module_uuid.as_deref());
                profiler("startProfiler", p, *version)
            }
            Self::StopProfiler {
                captures_path,
                target_module_uuid,
                version,
            } => {
                let mut p = Map::new();
                p.insert("captures_path".into(), json!(captures_path));
                put(&mut p, "target_module_uuid", target_module_uuid.as_deref());
                profiler("stopProfiler", p, *version)
            }
        }
    }
}

/// The game's `ProtocolEvent`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProtocolInfo {
    /// Missing or non-integer reads as 0 (rejected as too old, like upstream).
    pub version: i64,
    pub plugins: Vec<Plugin>,
    pub require_passcode: bool,
}

/// Events from the game.
#[derive(Debug, Clone, PartialEq)]
pub enum GameEvent {
    Stopped {
        reason: String,
        thread: i64,
    },
    Thread {
        reason: String,
        thread: i64,
    },
    Print {
        message: String,
        level: LogLevel,
    },
    Notification {
        message: String,
        level: LogLevel,
    },
    Protocol(ProtocolInfo),
    /// `StatEvent2`, kept raw.
    Stat(Value),
    /// `ProfilerCapture` (`capture_base_path`, base64 `capture_data`), kept raw.
    ProfilerCapture(Value),
    /// `SchemaEvent` (v9+): diagnostics tab descriptors, kept raw.
    Schema(Vec<Value>),
}

/// Messages from the game.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Event(GameEvent),
    Response {
        request_seq: u64,
        body: Value,
        error: Option<String>,
    },
    /// `debuggee-response` (v7+): the answer to a debugger request. Like upstream, the payload
    /// (`request_seq`, `success`, `response_message`, `args`) is read from its `event` field.
    DebuggeeResponse(Value),
    /// A message of an unknown type (upstream logs it as an error); `NO TYPE` when absent.
    Unknown(String),
    /// Unknown event type or unusable message: ignored.
    Other,
}

fn string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

impl Incoming {
    /// Lenient: missing fields read as empty / zero, unknown types as `Other`.
    pub fn parse(v: &Value) -> Self {
        match v["type"].as_str() {
            Some("event") => Self::parse_event(&v["event"]).map_or(Self::Other, Self::Event),
            Some("response") => {
                let Some(request_seq) = v["request_seq"].as_u64() else {
                    return Self::Other;
                };
                // upstream treats any truthy `error` as a failure
                let error = match &v["error"] {
                    Value::Null | Value::Bool(false) => None,
                    Value::String(s) if s.is_empty() => None,
                    e => Some(string(e)),
                };
                Self::Response {
                    request_seq,
                    body: v["body"].clone(),
                    error,
                }
            }
            Some("debuggee-response") => Self::DebuggeeResponse(v["event"].clone()),
            Some(t) => Self::Unknown(t.to_owned()),
            None => Self::Unknown("NO TYPE".into()),
        }
    }

    fn parse_event(e: &Value) -> Option<GameEvent> {
        let thread = || e["thread"].as_i64().unwrap_or(0);
        Some(match e["type"].as_str()? {
            "StoppedEvent" => GameEvent::Stopped {
                reason: string(&e["reason"]),
                thread: thread(),
            },
            "ThreadEvent" => GameEvent::Thread {
                reason: string(&e["reason"]),
                thread: thread(),
            },
            "PrintEvent" => GameEvent::Print {
                message: string(&e["message"]),
                level: LogLevel::from_value(&e["logLevel"]),
            },
            "NotificationEvent" => GameEvent::Notification {
                message: string(&e["message"]),
                level: LogLevel::from_value(&e["logLevel"]),
            },
            "ProtocolEvent" => GameEvent::Protocol(ProtocolInfo {
                version: e["version"].as_i64().unwrap_or(0),
                plugins: e["plugins"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| Plugin {
                        name: string(&p["name"]),
                        module_uuid: string(&p["module_uuid"]),
                    })
                    .collect(),
                require_passcode: e["require_passcode"].as_bool().unwrap_or(false),
            }),
            "StatEvent2" => GameEvent::Stat(e.clone()),
            "ProfilerCapture" => GameEvent::ProfilerCapture(e.clone()),
            "SchemaEvent" => {
                GameEvent::Schema(e["descriptors"].as_array().cloned().unwrap_or_default())
            }
            _ => return None,
        })
    }
}

/// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, hex digits of either case.
pub fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_shape_by_version() {
        let c = |version| {
            Outgoing::Command {
                command: "say hi".into(),
                version,
            }
            .to_json()
        };
        assert_eq!(
            c(4),
            json!({"type": "minecraftCommand", "command": "say hi", "dimension_type": "overworld"})
        );
        assert_eq!(
            c(5),
            json!({"type": "minecraftCommand", "command": {"command": "say hi", "dimension_type": "overworld"}})
        );
        assert_eq!(c(7), c(5));
        assert_eq!(c(8), c(4));
        let start = |version| {
            Outgoing::StartProfiler {
                target_module_uuid: Some("u".into()),
                version,
            }
            .to_json()
        };
        assert_eq!(
            start(7),
            json!({"type": "startProfiler", "profiler": {"target_module_uuid": "u"}})
        );
        assert_eq!(
            start(8),
            json!({"type": "startProfiler", "target_module_uuid": "u"})
        );
    }

    #[test]
    fn optional_fields_are_absent() {
        let p = Outgoing::Protocol {
            version: 2,
            target_module_uuid: None,
            passcode: None,
        };
        assert_eq!(p.to_json(), json!({"type": "protocol", "version": 2}));
        let b = Outgoing::LegacyBreakpoints {
            path: "main.js".into(),
            lines: vec![],
        };
        assert_eq!(
            b.to_json(),
            json!({"type": "breakpoints", "path": "main.js"})
        );
        let b = Outgoing::LegacyBreakpoints {
            path: "main.js".into(),
            lines: vec![3],
        };
        assert_eq!(
            b.to_json(),
            json!({"type": "breakpoints", "path": "main.js", "breakpoints": [{"line": 3, "column": 0}]})
        );
        let r = |version, args| {
            Outgoing::DebuggerRequest {
                request_seq: 9,
                request: "tp".into(),
                args,
                version,
            }
            .to_json()
        };
        assert_eq!(
            r(7, None),
            json!({"type": "debugger-request", "request": {"request_seq": 9, "request": "tp"}})
        );
        assert_eq!(
            r(8, Some(json!({"x": 1}))),
            json!({"type": "debugger-request", "request_seq": 9, "request": "tp", "args": {"x": 1}})
        );
        assert_eq!(
            Outgoing::DiagnosticsSetActive {
                collector_names: vec!["a".into()],
                active: true
            }
            .to_json(),
            json!({"type": "diagnostics-set-active", "collector_names": ["a"], "active": true})
        );
        assert_eq!(
            Outgoing::StopProfiler {
                captures_path: "/c".into(),
                target_module_uuid: Some("u".into()),
                version: 5,
            }
            .to_json(),
            json!({"type": "stopProfiler", "profiler": {"captures_path": "/c", "target_module_uuid": "u"}})
        );
    }

    #[test]
    fn parse_events_and_responses() {
        let p = Incoming::parse(&json!({"type": "event", "event": {
            "type": "ProtocolEvent", "version": 6, "require_passcode": true,
            "plugins": [{"name": "a", "module_uuid": "u"}]}}));
        assert_eq!(
            p,
            Incoming::Event(GameEvent::Protocol(ProtocolInfo {
                version: 6,
                plugins: vec![Plugin {
                    name: "a".into(),
                    module_uuid: "u".into()
                }],
                require_passcode: true
            }))
        );
        let r = Incoming::parse(&json!({"type": "response", "request_seq": 4, "error": "nope"}));
        assert_eq!(
            r,
            Incoming::Response {
                request_seq: 4,
                body: Value::Null,
                error: Some("nope".into())
            }
        );
        for v in [
            json!({"type": "event", "event": {"type": "Mystery"}}),
            json!({"type": "event"}),
            json!({"type": "response"}),
        ] {
            assert_eq!(Incoming::parse(&v), Incoming::Other);
        }
        assert_eq!(
            Incoming::parse(&json!(null)),
            Incoming::Unknown("NO TYPE".into())
        );
        assert_eq!(
            Incoming::parse(&json!([])),
            Incoming::Unknown("NO TYPE".into())
        );
        assert_eq!(
            Incoming::parse(&json!({"type": "nope"})),
            Incoming::Unknown("nope".into())
        );
        assert_eq!(
            Incoming::parse(&json!({"type": "debuggee-response", "event": {"request_seq": 2}})),
            Incoming::DebuggeeResponse(json!({"request_seq": 2}))
        );
        assert_eq!(
            Incoming::parse(
                &json!({"type": "event", "event": {"type": "SchemaEvent", "descriptors": [{"name": "a"}]}})
            ),
            Incoming::Event(GameEvent::Schema(vec![json!({"name": "a"})]))
        );
        let s = Incoming::parse(
            &json!({"type": "event", "event": {"type": "StoppedEvent", "reason": "breakpoint", "thread": 7}}),
        );
        assert_eq!(
            s,
            Incoming::Event(GameEvent::Stopped {
                reason: "breakpoint".into(),
                thread: 7
            })
        );
    }

    #[test]
    fn uuid_check() {
        assert!(is_uuid("0123abcd-ABCD-4567-89ab-0123456789AB"));
        assert!(!is_uuid("0123abcd-ABCD-4567-89ab-0123456789A"));
        assert!(!is_uuid("0123abcdXABCD-4567-89ab-0123456789AB"));
        assert!(!is_uuid("not a uuid"));
    }
}
