//! The Events extension, poll mode: `io.modelcontextprotocol/events`
//! (SEP-3415, Beta) served over netorare's task lifecycle.
//!
//! The classes name the task handle's lifecycle, not the
//! engine's internals — the rider is the task system's
//! second face (`tasks.rs` is the first):
//!
//! - `tasks.task.created` — a task record was created
//!   (it enters `working` at creation; there is no
//!   separate queued status on the task wire, so there
//!   is no separate started class).
//! - `tasks.task.completed` — terminal success; the data
//!   carries the `jobId` of the run the handle fronts.
//! - `tasks.task.failed` — terminal failure, with
//!   `reason`: `engine` | `refusal` | `deadline` — the
//!   three failure sources the task surface itself
//!   distinguishes (an engine outcome, a post-allocation
//!   spec refusal carried as the failed payload, and the
//!   working-deadline outcome-unknown failure).
//! - `tasks.task.cancelled` — a cooperative cancel that
//!   landed before the worker began, so the engine never
//!   ran.
//! - `tasks.task.cancel_requested` — auxiliary, *not* a
//!   status transition: a cancel arrived during `working`
//!   and the run continues. Classed separately so a
//!   poller can distinguish "cancel asked, still running"
//!   from "cancelled".
//!
//! Deliberately absent, with cause: no **progress**
//! class — the task surface reports no progress value
//! and the store tracks none; no **input_required**
//! class — that state is never entered (no netorare
//! task awaits input).
//!
//! Generation discipline: events append at the task
//! store's choke points — creation, `TaskStore::finish`,
//! the pre-dispatch cancel landing, the deadline sweep,
//! and the one `cancel_requested` mutation (which
//! deliberately does not transition). This differs from
//! gunsmith/bespoke's observation-derived discipline
//! for a stated reason: their owned truth is external
//! state (the fleet census on disk), so their events
//! derive from diffing observations. Netorare's owned
//! truth is the in-process task store, and its mutation
//! paths are the single funnel every status change
//! already passes through — appending there observes the
//! owned truth at its choke points. The run tools and
//! the job engine are never instrumented; a job run
//! synchronously (no task handle) emits no events,
//! exactly as it has no task lifecycle.
//!
//! The durable store is `<jobs_root>/events/` beside the
//! job records — netorare's durable operational home.
//! The events must outlive the 24 h task-handle TTL
//! exactly as the job records do. Append-only,
//! sequence-ordered; the head sequence is recovered
//! from the log itself, so sequence numbers stay
//! monotonic across process restarts. Retention is
//! [`RETENTION`]; eviction drops the oldest beyond it,
//! and a cursor naming an evicted sequence is refused
//! [`NR_NO_SUCH_EVENT`] rather than silently truncated.
//! TTL sweeping of terminal task records never removes
//! events — retention is the only eviction.
//!
//! Delivery is POLL ONLY (`events/list` +
//! `events/poll`). Push modes (`events/subscribe`,
//! `events/stream`) are refused `-32601` method-not-found
//! — the estate ruling, no exceptions. A first poll (no
//! cursor) baselines at the head: it returns the head
//! cursor and no events (the fleet discipline — the
//! first observation baselines silently).
//!
//! Failure posture: appending is part of the task
//! store's mutation paths, so a failing disk never
//! fails a task operation — the log keeps serving from
//! memory and the first persistence failure is latched
//! and surfaced by every subsequent `events/list` /
//! `events/poll` as `NR-EVENTS` until the process
//! restarts. The latch is the record; nothing is
//! silently dropped.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::tasks::iso8601_utc;
use crate::tools::Failure;

pub const EXTENSION_ID: &str = "io.modelcontextprotocol/events";
pub const TASK_CREATED: &str = "tasks.task.created";
pub const TASK_COMPLETED: &str = "tasks.task.completed";
pub const TASK_FAILED: &str = "tasks.task.failed";
pub const TASK_CANCELLED: &str = "tasks.task.cancelled";
pub const TASK_CANCEL_REQUESTED: &str = "tasks.task.cancel_requested";

/// Every event class the rider serves, in `events/list`
/// order (lifecycle order).
pub const EVENT_TYPES: &[&str] = &[
    TASK_CREATED,
    TASK_COMPLETED,
    TASK_FAILED,
    TASK_CANCELLED,
    TASK_CANCEL_REQUESTED,
];

/// The failure-reason vocabulary of `tasks.task.failed`.
pub const REASON_ENGINE: &str = "engine";
pub const REASON_REFUSAL: &str = "refusal";
pub const REASON_DEADLINE: &str = "deadline";

/// Events kept in the durable log; older ones are
/// evicted and cursors naming them are refused.
pub const RETENTION: usize = 512;

const CURSOR_PREFIX: &str = "ntev1:";
const ID_PREFIX: &str = "ntev-";
/// The poll interval the server recommends — the task
/// surface's own poll interval (GPU jobs make
/// sub-second polling pure noise on both ends).
const NEXT_POLL_MS: u64 = 5_000;
const DEFAULT_MAX_EVENTS: usize = 50;
const MAX_MAX_EVENTS: usize = 200;

// JSON-RPC codes (SEP-3415 error handling, fleet shapes).
const INVALID_PARAMS: i32 = -32602;
const INTERNAL_ERROR: i32 = -32603;
const NOT_FOUND: i32 = -32023;

/// Stable failure codes in netorare's `NR-` domain style.
pub const NR_EVENTS: &str = "NR-EVENTS";
pub const NR_NO_SUCH_EVENT: &str = "NR-NO-SUCH-EVENT";

// Negotiation note (SEP-3415): a client MAY declare
// this extension in its per-request capabilities, but
// declaration is not a precondition for service — the
// `-32601` fallback is reserved for servers that do not
// offer the extension at all. This server advertises
// it, so `events/list` / `events/poll` serve any
// client (the gunsmith/bespoke fleet shape). An earlier
// shape gated service on declaration and answered
// undeclared clients `-32601` despite the
// advertisement; that was the defect of record cured
// 2026-12-16.

/// A protocol-level failure of an `events/*` request: a
/// JSON-RPC error code, a message, and the typed `data`
/// discriminator where the extension's error table
/// defines one.
#[derive(Debug)]
pub struct EventError {
    pub code: i32,
    pub message: String,
    pub data: Option<Value>,
}

impl EventError {
    fn invalid_params(message: impl Into<String>) -> EventError {
        EventError {
            code: INVALID_PARAMS,
            message: message.into(),
            data: None,
        }
    }

    fn not_found_event(name: &str) -> EventError {
        EventError {
            code: NOT_FOUND,
            message: "NotFound".to_string(),
            data: Some(json!({"kind": "event", "name": name})),
        }
    }

    /// A cursor this server cannot serve: foreign
    /// namespace, evicted sequence, or past the head.
    fn no_such_event(detail: impl Into<String>) -> EventError {
        EventError {
            code: NOT_FOUND,
            message: format!("{NR_NO_SUCH_EVENT}: {}", detail.into()),
            data: Some(json!({"code": NR_NO_SUCH_EVENT, "kind": "cursor"})),
        }
    }

    /// The durable store cannot serve (a latched
    /// persistence failure — see the module docs).
    fn store_failure(detail: impl Into<String>) -> EventError {
        EventError {
            code: INTERNAL_ERROR,
            message: format!("{NR_EVENTS}: {}", detail.into()),
            data: Some(json!({"code": NR_EVENTS})),
        }
    }
}

type EventResult<T> = Result<T, EventError>;

// ---------- event types ----------

fn payload_schema(properties: &[(&str, Value)], required: &[&str]) -> Value {
    let mut props = serde_json::Map::new();
    for (name, schema) in properties {
        props.insert((*name).to_string(), schema.clone());
    }
    json!({
        "type": "object",
        "properties": props,
        "required": required,
    })
}

fn string_prop() -> Value {
    json!({"type": "string"})
}

/// The five event type descriptors `events/list` serves.
/// The set is static (no list-changed notifications),
/// and every type supports poll delivery only. The
/// rider defines no subscription arguments: the poll
/// `name` selects the class, and that is the whole
/// filter surface.
pub fn descriptors() -> Vec<Value> {
    let task_and_tool = payload_schema(
        &[("taskId", string_prop()), ("tool", string_prop())],
        &["taskId", "tool"],
    );
    vec![
        json!({
            "name": TASK_CREATED,
            "title": "Task created",
            "description": "A task record was created for one of the run tools and entered the working state.",
            "delivery": ["poll"],
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "payloadSchema": task_and_tool,
        }),
        json!({
            "name": TASK_COMPLETED,
            "title": "Task completed",
            "description": "A task reached its terminal success state; jobId names the run record the handle fronts (present when the run allocated a job).",
            "delivery": ["poll"],
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "payloadSchema": payload_schema(
                &[
                    ("taskId", string_prop()),
                    ("tool", string_prop()),
                    ("jobId", string_prop()),
                ],
                &["taskId", "tool"],
            ),
        }),
        json!({
            "name": TASK_FAILED,
            "title": "Task failed",
            "description": "A task reached its terminal failure state. reason names the failure source: engine (the run's own failure), refusal (a post-allocation spec refusal carried as the failed payload), or deadline (the working deadline passed with no landed outcome; the outcome is unknown).",
            "delivery": ["poll"],
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "payloadSchema": payload_schema(
                &[
                    ("taskId", string_prop()),
                    ("tool", string_prop()),
                    ("jobId", string_prop()),
                    ("reason", json!({"type": "string", "enum": [REASON_ENGINE, REASON_REFUSAL, REASON_DEADLINE]})),
                ],
                &["taskId", "tool", "reason"],
            ),
        }),
        json!({
            "name": TASK_CANCELLED,
            "title": "Task cancelled",
            "description": "A cooperative cancel landed before the worker began, so the engine never ran. jobId is present when a job had been allocated.",
            "delivery": ["poll"],
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "payloadSchema": payload_schema(
                &[
                    ("taskId", string_prop()),
                    ("tool", string_prop()),
                    ("jobId", string_prop()),
                ],
                &["taskId", "tool"],
            ),
        }),
        json!({
            "name": TASK_CANCEL_REQUESTED,
            "title": "Task cancel requested",
            "description": "Auxiliary, not a status transition: a cancel arrived while the task was working and the run continues to its own outcome.",
            "delivery": ["poll"],
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "payloadSchema": task_and_tool,
        }),
    ]
}

fn is_event_type(name: &str) -> bool {
    EVENT_TYPES.contains(&name)
}

// ---------- the durable log ----------

/// One logged occurrence, as persisted. `seq` and
/// `ts_ms` are store-internal (the wire occurrence
/// carries `eventId`, `name`, `timestamp`, `data`; poll
/// carries its cursor at the response level).
#[derive(Debug, Clone)]
struct LoggedEvent {
    seq: u64,
    ts_ms: u64,
    name: String,
    data: Value,
}

impl LoggedEvent {
    fn occurrence(&self) -> Value {
        json!({
            "eventId": format!("{ID_PREFIX}{}", self.seq),
            "name": self.name,
            "timestamp": iso8601_utc(UNIX_EPOCH + std::time::Duration::from_millis(self.ts_ms)),
            "data": self.data,
        })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// The durable event log: the retained events plus the
/// head sequence, behind one mutex, persisted whole to
/// `<dir>/log.jsonl` on every append (the log is bounded
/// at [`RETENTION`], so a whole-log write is small and
/// atomic by temp-file + rename). The task store appends
/// (see `tasks.rs`); `events/poll` serves from the same
/// in-memory state, so a poll never re-reads the disk.
///
/// Lock ordering: the task store's lock is always taken
/// before this one (appends happen inside store
/// mutations); the poll path takes this lock alone. No
/// path takes them in the other order.
pub struct EventLog {
    inner: Mutex<LogInner>,
}

struct LogInner {
    dir: PathBuf,
    events: Vec<LoggedEvent>,
    head_seq: u64,
    /// The first persistence failure, latched: serving
    /// refuses `NR-EVENTS` while it stands (see the
    /// module docs' failure posture).
    persist_error: Option<String>,
}

impl EventLog {
    /// Open the log under `dir` (created if absent),
    /// recovering the retained events and the head
    /// sequence from `log.jsonl`. A torn final line
    /// (crash mid-write — the write is atomic, so this
    /// is defence in depth) is skipped, never fatal.
    /// I/O failures latch as the store's persist error
    /// rather than failing the open: the server must
    /// still come up, and the latch is how the failure
    /// is reported (module docs).
    pub fn open(dir: PathBuf) -> EventLog {
        let mut inner = LogInner {
            dir,
            events: Vec::new(),
            head_seq: 0,
            persist_error: None,
        };
        if let Err(e) = fs::create_dir_all(&inner.dir) {
            inner.persist_error = Some(format!("create events dir: {e}"));
        } else if let Ok(text) = fs::read_to_string(inner.dir.join("log.jsonl")) {
            for line in text.lines() {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let (Some(seq), Some(name), Some(data)) = (
                    v.get("seq").and_then(Value::as_u64),
                    v.get("name").and_then(Value::as_str),
                    v.get("data").cloned(),
                ) else {
                    continue;
                };
                inner.events.push(LoggedEvent {
                    seq,
                    ts_ms: v.get("ts_ms").and_then(Value::as_u64).unwrap_or(0),
                    name: name.to_string(),
                    data,
                });
            }
            inner.events.sort_by_key(|e| e.seq);
            inner.head_seq = inner.events.last().map(|e| e.seq).unwrap_or(0);
        }
        EventLog {
            inner: Mutex::new(inner),
        }
    }

    /// The log under the jobs root's `events/` directory
    /// (the store's durable home — see the module docs).
    pub fn open_default() -> EventLog {
        EventLog::open(crate::jobs::jobs_root().join("events"))
    }

    /// Append one occurrence: assign the next sequence,
    /// retain the newest [`RETENTION`], persist. Never
    /// fails the caller (the task store's mutation paths
    /// call this); a persistence failure latches and is
    /// surfaced by the serving paths instead.
    pub fn append(&self, name: &str, data: Value) {
        let mut inner = self.inner.lock().expect("event log lock");
        inner.head_seq += 1;
        let seq = inner.head_seq;
        inner.events.push(LoggedEvent {
            seq,
            ts_ms: now_ms(),
            name: name.to_string(),
            data,
        });
        if inner.events.len() > RETENTION {
            let cut = inner.events.len() - RETENTION;
            inner.events.drain(..cut);
        }
        if inner.persist_error.is_none()
            && let Err(e) = persist(&inner)
        {
            inner.persist_error = Some(e);
        }
    }

    /// The latched persistence failure, if any (the
    /// serving paths refuse while it stands).
    fn persist_error(&self) -> Option<String> {
        self.inner
            .lock()
            .expect("event log lock")
            .persist_error
            .clone()
    }
}

/// Rewrite the whole retained log atomically (temp file
/// + rename in the same directory).
fn persist(inner: &LogInner) -> Result<(), String> {
    let mut lines = String::new();
    for e in &inner.events {
        lines.push_str(
            &json!({
                "seq": e.seq,
                "eventId": format!("{ID_PREFIX}{}", e.seq),
                "name": e.name,
                "ts_ms": e.ts_ms,
                "timestamp": e.occurrence()["timestamp"],
                "data": e.data,
            })
            .to_string(),
        );
        lines.push('\n');
    }
    let path = inner.dir.join("log.jsonl");
    let tmp = inner.dir.join("log.jsonl.tmp");
    fs::write(&tmp, lines).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("rename {}: {e}", path.display()))?;
    Ok(())
}

// ---------- events/list ----------

/// `events/list` — the five event types, one page (the
/// set is static, so a pagination cursor is accepted
/// and never continued).
pub fn list(log: &EventLog, params: &Value) -> EventResult<Value> {
    if let Some(error) = log.persist_error() {
        return Err(EventError::store_failure(error));
    }
    if !params.is_null() && !params.is_object() {
        return Err(EventError::invalid_params(
            "events/list params must be an object",
        ));
    }
    Ok(json!({
        "resultType": "complete",
        "events": descriptors(),
    }))
}

// ---------- events/poll ----------

/// `events/poll` params, decoded and validated.
struct ParsedPoll {
    name: String,
    cursor_seq: Option<u64>,
    max_age_ms: Option<u64>,
    max_events: usize,
}

fn parse_poll_params(params: &Value) -> EventResult<ParsedPoll> {
    let Some(obj) = params.as_object() else {
        return Err(EventError::invalid_params(
            "events/poll params must be an object",
        ));
    };
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| EventError::invalid_params("events/poll requires a `name`"))?
        .to_string();
    if !is_event_type(&name) {
        return Err(EventError::not_found_event(&name));
    }
    // The rider defines no subscription arguments; an
    // arguments object is accepted only empty, so a
    // client asking for a filter this surface does not
    // have hears so instead of being silently unfiltered.
    if let Some(args) = obj.get("arguments") {
        let Some(args) = args.as_object() else {
            return Err(EventError::invalid_params(
                "events/poll `arguments` must be an object",
            ));
        };
        if let Some(key) = args.keys().next() {
            return Err(EventError::invalid_params(format!(
                "unknown subscription argument: {key}"
            )));
        }
    }
    let cursor_seq = match obj.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(parse_cursor(text)?),
        Some(_) => {
            return Err(EventError::invalid_params(
                "events/poll `cursor` must be a string or null",
            ));
        }
    };
    let max_age_ms = match obj.get("maxAgeMs") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            EventError::invalid_params("events/poll `maxAgeMs` must be a non-negative integer")
        })?),
    };
    let max_events = match obj.get("maxEvents") {
        None | Some(Value::Null) => DEFAULT_MAX_EVENTS,
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| {
                EventError::invalid_params("events/poll `maxEvents` must be a positive integer")
            })?;
            if n == 0 {
                return Err(EventError::invalid_params(
                    "events/poll `maxEvents` must be a positive integer",
                ));
            }
            usize::try_from(n)
                .unwrap_or(MAX_MAX_EVENTS)
                .min(MAX_MAX_EVENTS)
        }
    };
    Ok(ParsedPoll {
        name,
        cursor_seq,
        max_age_ms,
        max_events,
    })
}

fn format_cursor(seq: u64) -> String {
    format!("{CURSOR_PREFIX}{seq}")
}

/// Parse a cursor. A cursor in another server's
/// namespace (it carries a `<prefix>:` this server did
/// not issue) is foreign and refused `NR-NO-SUCH-EVENT`;
/// a shapeless string is a params failure.
fn parse_cursor(text: &str) -> EventResult<u64> {
    if let Some(rest) = text.strip_prefix(CURSOR_PREFIX) {
        return rest.parse::<u64>().map_err(|_| {
            EventError::invalid_params(format!("cursor is not a netorare events cursor: {text}"))
        });
    }
    if text.contains(':') {
        return Err(EventError::no_such_event(format!(
            "cursor {text} is not a netorare events cursor"
        )));
    }
    Err(EventError::invalid_params(format!(
        "cursor is not a netorare events cursor: {text}"
    )))
}

/// One subscription's serve parameters (the poll
/// request, decoded).
struct ServeRequest {
    name: String,
    cursor_seq: u64,
    max_age_ms: Option<u64>,
    max_events: usize,
    now_ms: u64,
}

/// Serve one subscription from the retained log. Pure:
/// the battery exercises paging, the age floor, and the
/// eviction refusal here without a server.
fn serve(events: &[LoggedEvent], head_seq: u64, req: &ServeRequest) -> EventResult<Value> {
    let first_retained = events.first().map(|e| e.seq).unwrap_or(head_seq + 1);
    if req.cursor_seq > head_seq {
        return Err(EventError::no_such_event(format!(
            "cursor {} is past the head of the log ({head_seq})",
            format_cursor(req.cursor_seq)
        )));
    }
    if req.cursor_seq + 1 < first_retained {
        return Err(EventError::no_such_event(format!(
            "cursor {} names an evicted sequence (retention keeps from {first_retained})",
            format_cursor(req.cursor_seq)
        )));
    }
    let floor = req.max_age_ms.map(|age| req.now_ms.saturating_sub(age));
    let mut truncated = false;
    let mut matching: Vec<&LoggedEvent> = Vec::new();
    for e in events
        .iter()
        .filter(|e| e.seq > req.cursor_seq && e.name == req.name)
    {
        if let Some(floor) = floor
            && e.ts_ms < floor
        {
            truncated = true;
            continue;
        }
        matching.push(e);
    }
    let (page, has_more, out_cursor) = if matching.len() > req.max_events {
        let page: Vec<&LoggedEvent> = matching[..req.max_events].to_vec();
        let last = page.last().map(|e| e.seq).unwrap_or(req.cursor_seq);
        (page, true, last)
    } else {
        (matching, false, head_seq)
    };
    Ok(json!({
        "resultType": "complete",
        "events": page.iter().map(|e| e.occurrence()).collect::<Vec<_>>(),
        "cursor": format_cursor(out_cursor),
        "truncated": truncated,
        "hasMore": has_more,
        "nextPollMs": NEXT_POLL_MS,
    }))
}

/// `events/poll` — serve the subscription from the
/// durable log. A null cursor bootstraps: no events and
/// a fresh cursor at the head (the first observation
/// baselines silently).
pub fn poll(log: &EventLog, params: &Value) -> EventResult<Value> {
    if let Some(error) = log.persist_error() {
        return Err(EventError::store_failure(error));
    }
    let parsed = parse_poll_params(params)?;
    let inner = log.inner.lock().expect("event log lock");
    let Some(cursor_seq) = parsed.cursor_seq else {
        return Ok(json!({
            "resultType": "complete",
            "events": [],
            "cursor": format_cursor(inner.head_seq),
            "truncated": false,
            "hasMore": false,
            "nextPollMs": NEXT_POLL_MS,
        }));
    };
    serve(
        &inner.events,
        inner.head_seq,
        &ServeRequest {
            name: parsed.name,
            cursor_seq,
            max_age_ms: parsed.max_age_ms,
            max_events: parsed.max_events,
            now_ms: now_ms(),
        },
    )
}

// ---------- CLI adapters (the hand surface reads the same ops) ----------

fn to_failure(e: EventError) -> Failure {
    match e.code {
        INVALID_PARAMS => Failure {
            code: "NR-PARAMS",
            message: e.message,
            is_params: true,
        },
        NOT_FOUND => Failure {
            code: NR_NO_SUCH_EVENT,
            message: e.message,
            is_params: false,
        },
        _ => Failure {
            code: NR_EVENTS,
            message: e.message,
            is_params: false,
        },
    }
}

pub fn list_cli(log: &EventLog) -> Result<Value, Failure> {
    list(log, &json!({})).map_err(to_failure)
}

pub fn poll_cli(log: &EventLog, params: &Value) -> Result<Value, Failure> {
    poll(log, params).map_err(to_failure)
}

// ---------- tests ----------

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_log(tag: &str) -> (PathBuf, EventLog) {
        let dir =
            std::env::temp_dir().join(format!("netorare-events-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        (dir.clone(), EventLog::open(dir))
    }

    fn logged(seq: u64, name: &str, ts_ms: u64) -> LoggedEvent {
        LoggedEvent {
            seq,
            ts_ms,
            name: name.to_string(),
            data: json!({"taskId": format!("task-1-{seq}"), "tool": "finetune_run"}),
        }
    }

    fn req(
        name: &str,
        cursor_seq: u64,
        max_age_ms: Option<u64>,
        max_events: usize,
    ) -> ServeRequest {
        ServeRequest {
            name: name.to_string(),
            cursor_seq,
            max_age_ms,
            max_events,
            now_ms: 2_000_000,
        }
    }

    #[test]
    fn descriptors_name_the_five_classes_poll_only() {
        let d = descriptors();
        assert_eq!(d.len(), 5);
        let names: Vec<&str> = d.iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(names, EVENT_TYPES);
        for v in &d {
            assert_eq!(v["delivery"], json!(["poll"]));
        }
        // The failed class carries the reason vocabulary.
        let failed = &d[2];
        assert_eq!(failed["name"], TASK_FAILED);
        assert_eq!(
            failed["payloadSchema"]["properties"]["reason"]["enum"],
            json!([REASON_ENGINE, REASON_REFUSAL, REASON_DEADLINE])
        );
    }

    #[test]
    fn cursor_roundtrip_and_foreign_refusal() {
        assert_eq!(parse_cursor(&format_cursor(42)).unwrap(), 42);
        // Foreign namespaces (the fleet twins') are
        // NR-NO-SUCH-EVENT, not params failures.
        for foreign in ["bsev1:42", "gsev1:42"] {
            let err = parse_cursor(foreign).unwrap_err();
            assert_eq!(err.code, NOT_FOUND, "{foreign}");
            assert!(err.message.contains(NR_NO_SUCH_EVENT), "{foreign}");
        }
        // Shapeless strings are params failures.
        assert_eq!(parse_cursor("nonsense").unwrap_err().code, INVALID_PARAMS);
        assert_eq!(parse_cursor("ntev1:").unwrap_err().code, INVALID_PARAMS);
        assert_eq!(parse_cursor("ntev1:-1").unwrap_err().code, INVALID_PARAMS);
    }

    #[test]
    fn serve_pages_filters_and_signals_age_skips() {
        let events: Vec<LoggedEvent> = (1..=6)
            .map(|i| {
                logged(
                    i,
                    if i % 2 == 0 {
                        TASK_COMPLETED
                    } else {
                        TASK_CREATED
                    },
                    1_000_000 + i * 1000,
                )
            })
            .collect();
        // Full drain of one class from position 0.
        let r = serve(&events, 6, &req(TASK_CREATED, 0, None, 50)).unwrap();
        assert_eq!(r["events"].as_array().unwrap().len(), 3);
        assert_eq!(r["cursor"], "ntev1:6");
        assert_eq!(r["hasMore"], false);
        assert_eq!(r["truncated"], false);
        assert_eq!(r["events"][0]["eventId"], "ntev-1");
        assert_eq!(r["events"][0]["name"], TASK_CREATED);
        // Paging: one at a time, cursor tracks the page.
        let r = serve(&events, 6, &req(TASK_CREATED, 0, None, 1)).unwrap();
        assert_eq!(r["events"].as_array().unwrap().len(), 1);
        assert_eq!(r["hasMore"], true);
        assert_eq!(r["cursor"], "ntev1:1");
        // Resume from the page cursor: the rest, no repeats.
        let r = serve(&events, 6, &req(TASK_CREATED, 1, None, 50)).unwrap();
        let ids: Vec<&str> = r["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["eventId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["ntev-3", "ntev-5"]);
        // Age floor skips everything: truncated, empty, head cursor.
        let r = serve(&events, 6, &req(TASK_CREATED, 0, Some(10), 50)).unwrap();
        assert_eq!(r["events"].as_array().unwrap().len(), 0);
        assert_eq!(r["truncated"], true);
        assert_eq!(r["cursor"], "ntev1:6");
    }

    #[test]
    fn serve_refuses_evicted_and_future_cursors() {
        // Retention window starts at seq 4; a cursor at 1
        // names an evicted sequence.
        let events: Vec<LoggedEvent> = (4..=6)
            .map(|i| logged(i, TASK_CREATED, 1_000_000))
            .collect();
        let err = serve(&events, 6, &req(TASK_CREATED, 1, None, 50)).unwrap_err();
        assert_eq!(err.code, NOT_FOUND);
        assert!(err.message.contains(NR_NO_SUCH_EVENT));
        // A cursor at the window's edge (3 = first retained - 1) serves.
        let r = serve(&events, 6, &req(TASK_CREATED, 3, None, 50)).unwrap();
        assert_eq!(r["events"].as_array().unwrap().len(), 3);
        // A cursor past the head is unknown.
        let err = serve(&events, 6, &req(TASK_CREATED, 99, None, 50)).unwrap_err();
        assert_eq!(err.code, NOT_FOUND);
        // A cursor at the head serves empty.
        let r = serve(&events, 6, &req(TASK_CREATED, 6, None, 50)).unwrap();
        assert_eq!(r["events"].as_array().unwrap().len(), 0);
        assert_eq!(r["cursor"], "ntev1:6");
    }

    #[test]
    fn log_appends_persists_and_recovers_head() {
        let (dir, log) = temp_log("persist");
        log.append(
            TASK_CREATED,
            json!({"taskId": "task-1-1", "tool": "finetune_run"}),
        );
        log.append(
            TASK_COMPLETED,
            json!({"taskId": "task-1-1", "tool": "finetune_run", "jobId": "job-1"}),
        );
        // First poll baselines at the head.
        let r = poll(&log, &json!({"name": TASK_CREATED})).unwrap();
        assert_eq!(r["cursor"], "ntev1:2");
        assert_eq!(r["events"].as_array().unwrap().len(), 0);
        // From the start: both classes are in the one log,
        // name-filtered per poll.
        let r = poll(&log, &json!({"name": TASK_CREATED, "cursor": "ntev1:0"})).unwrap();
        assert_eq!(r["events"].as_array().unwrap().len(), 1);
        assert_eq!(r["events"][0]["data"]["taskId"], "task-1-1");
        // A fresh open recovers the head: sequence stays
        // monotonic across restarts.
        let log2 = EventLog::open(dir.clone());
        let r = poll(&log2, &json!({"name": TASK_COMPLETED})).unwrap();
        assert_eq!(r["cursor"], "ntev1:2");
        log2.append(
            TASK_CREATED,
            json!({"taskId": "task-1-2", "tool": "lora_train"}),
        );
        let r = poll(&log2, &json!({"name": TASK_CREATED, "cursor": "ntev1:2"})).unwrap();
        assert_eq!(r["events"][0]["eventId"], "ntev-3");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_retention_evicts_oldest_and_refuses_their_cursors() {
        let (dir, log) = temp_log("retention");
        for _ in 0..(RETENTION + 3) {
            log.append(TASK_CREATED, json!({"taskId": "t", "tool": "finetune_run"}));
        }
        let r = poll(&log, &json!({"name": TASK_CREATED})).unwrap();
        assert_eq!(r["cursor"], format!("ntev1:{}", RETENTION + 3));
        // Cursor 0 and 2 name evicted sequences; 3 is the
        // window edge and serves the full retained log.
        for evicted in ["ntev1:0", "ntev1:2"] {
            let err = poll(&log, &json!({"name": TASK_CREATED, "cursor": evicted})).unwrap_err();
            assert_eq!(err.code, NOT_FOUND, "{evicted}");
        }
        let r = poll(&log, &json!({"name": TASK_CREATED, "cursor": "ntev1:3"})).unwrap();
        let page = r["events"].as_array().unwrap();
        assert_eq!(page.len(), DEFAULT_MAX_EVENTS);
        assert_eq!(page[0]["eventId"], "ntev-4");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_params_refuse_bad_shapes() {
        let (_dir, log) = temp_log("params");
        // Unknown event type: NotFound with the kind discriminator.
        let err = poll(&log, &json!({"name": "nope"})).unwrap_err();
        assert_eq!(err.code, NOT_FOUND);
        assert_eq!(err.data.unwrap()["kind"], "event");
        // Missing name / bad shapes: InvalidParams.
        assert_eq!(poll(&log, &json!({})).unwrap_err().code, INVALID_PARAMS);
        assert_eq!(
            poll(&log, &json!({"name": TASK_CREATED, "cursor": 7}))
                .unwrap_err()
                .code,
            INVALID_PARAMS
        );
        assert_eq!(
            poll(
                &log,
                &json!({"name": TASK_CREATED, "arguments": {"bogus": 1}})
            )
            .unwrap_err()
            .code,
            INVALID_PARAMS
        );
        assert_eq!(
            poll(&log, &json!({"name": TASK_CREATED, "maxEvents": 0}))
                .unwrap_err()
                .code,
            INVALID_PARAMS
        );
        // A foreign cursor over the wire path: NR-NO-SUCH-EVENT.
        let err = poll(&log, &json!({"name": TASK_CREATED, "cursor": "bsev1:0"})).unwrap_err();
        assert_eq!(err.code, NOT_FOUND);
        assert!(err.message.contains(NR_NO_SUCH_EVENT));
    }
}
