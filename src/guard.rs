//! Era guard: the byte-level front door of the server.
//!
//! Ported from ardor's era guard — the fleet's generic
//! stdio front door (D-113 pattern); it carries no
//! server-specific strings and is shared by shape, not by
//! dependency: each estate server vendors its own copy.
//!
//! rmcp's service layer enforces the modern era at the message level
//! (discover negotiation, per-request `_meta` validation) once the
//! handler pins `supported_protocol_versions` to 2026-07-28 — but it
//! silently drops lines it cannot parse, and it will still *answer*
//! an `initialize` request (with the unsupported-version refusal)
//! only by failing the whole serve. This guard sits in front of the
//! SDK on stdio and owns the framing contract the hand-rolled server
//! always had:
//!
//! - malformed JSON → `-32700` (id null), oversized line → `-32700`,
//!   non-object request → `-32600`; the server stays alive throughout
//! - `initialize` (any version) → the designed modern-only refusal,
//!   `-32022` naming the supported versions; the connection and the
//!   process stay up, so a probe can continue with modern frames
//! - unknown methods → `-32601`, answered here so the message text
//!   matches the baseline exactly; only `server/discover`,
//!   `tools/list`, `resources/list`, shape-validated
//!   `tools/call` / `resources/read`, the SEP-2663
//!   `tasks/get` / `tasks/update` / `tasks/cancel` frames,
//!   and the SEP-3415 `events/list` / `events/poll` frames
//!   are forwarded to the SDK
//! - `ping` carrying the modern era's `_meta` fields → answered
//!   here with an empty result: ping is a stateless liveness
//!   check, and the SDK has no ping handler — a forwarded modern
//!   ping draws `-32601` once the service has served a request
//!   (measured on the installed build, 2026-12-08). A `ping`
//!   frame without those fields is forwarded untouched, so the
//!   SDK's `_meta` era refusals (`-32022` legacy, `-32602`
//!   missing/malformed) are preserved exactly.
//! - notifications (no `id`) are dropped silently, as before
//!
//! Forwarded frames pass through byte-for-byte except that a missing
//! or non-object `params` on discover/list/ping is normalized to `{}`
//! (the baseline ignored those params entirely).

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, Stdin, Stdout,
    WriteHalf,
};
use tokio::sync::Mutex;

/// The one protocol version this server speaks.
pub const MODERN_VERSION: &str = "2026-07-28";
/// Maximum bytes in one JSON-RPC line (the baseline's bound).
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const UNSUPPORTED_PROTOCOL_VERSION: i32 = -32022;

/// Stdout shared by the guard (its own error frames) and the pump
/// (SDK responses); one line is written per lock, never interleaved.
pub type SharedStdout = Arc<Mutex<Stdout>>;

/// Response-ordering state shared by the guard and the pump: the
/// ids of forwarded requests whose SDK response has not yet been
/// written to stdout. The guard never writes one of its own frames
/// while an earlier forwarded request is unanswered (without this,
/// a guard frame — answered instantly — overtakes the SDK's first
/// response, which pays the service bootstrap latency).
pub struct Ordering {
    outstanding: Mutex<Vec<Value>>,
    drained: tokio::sync::Notify,
}

impl Ordering {
    pub fn new() -> Arc<Self> {
        Arc::new(Ordering {
            outstanding: Mutex::new(Vec::new()),
            drained: tokio::sync::Notify::new(),
        })
    }

    async fn track(&self, id: Value) {
        self.outstanding.lock().await.push(id);
    }

    async fn complete(&self, id: &Value) {
        {
            let mut queue = self.outstanding.lock().await;
            if let Some(pos) = queue.iter().position(|q| q == id) {
                queue.remove(pos);
            }
        }
        self.drained.notify_waiters();
    }

    /// Wait until no forwarded request is unanswered. Bounded: if
    /// the SDK died mid-request its response will never come, and
    /// the guard must go on answering framing errors regardless.
    async fn wait_drained(&self) {
        let deadline = std::time::Duration::from_secs(5);
        let _ = tokio::time::timeout(deadline, async {
            loop {
                let notified = self.drained.notified();
                if self.outstanding.lock().await.is_empty() {
                    return;
                }
                notified.await;
            }
        })
        .await;
    }
}

fn error_frame(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// The designed refusal of legacy-era contact (CHECKLIST 1.8 shape:
/// the SDK's own `unsupported_protocol_version` payload).
fn unsupported_version_frame(id: Value, requested: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": UNSUPPORTED_PROTOCOL_VERSION,
            "message": "Unsupported protocol version",
            "data": {"requested": requested, "supported": [MODERN_VERSION]}
        }
    })
}

/// What the guard does with one inbound line.
#[derive(Debug, PartialEq)]
enum Action {
    /// Forward this (possibly params-normalized) frame to the SDK.
    Forward(Value),
    /// Answer it here; the SDK never sees it.
    Respond(Value),
    /// Drop silently (blank line, notification).
    Drop,
}

/// Classify one line. Pure: unit-tested without any transport.
fn classify(line: &[u8]) -> Action {
    let text = String::from_utf8_lossy(line);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Action::Drop;
    }
    let value: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => {
            return Action::Respond(error_frame(Value::Null, PARSE_ERROR, "parse error"));
        }
    };
    let Some(object) = value.as_object() else {
        return Action::Respond(error_frame(
            Value::Null,
            INVALID_REQUEST,
            "request must be a JSON object",
        ));
    };
    // No `id` key: a notification. The baseline acknowledged every
    // notification silently; the modern era needs none of them here.
    if !object.contains_key("id") {
        return Action::Drop;
    }
    let id = object.get("id").cloned().unwrap_or(Value::Null);
    let method = object.get("method").and_then(Value::as_str).unwrap_or("");
    match method {
        "initialize" => {
            let requested = object
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str)
                .map_or(Value::Null, |v| Value::String(v.to_string()));
            Action::Respond(unsupported_version_frame(id, requested))
        }
        "server/discover"
        | "tools/list"
        | "resources/list"
        | "prompts/list"
        | "resources/templates/list" => Action::Forward(normalize_params(value)),
        "ping" => {
            if ping_is_modern(&value) {
                Action::Respond(json!({"jsonrpc": "2.0", "id": id, "result": {}}))
            } else {
                Action::Forward(normalize_params(value))
            }
        }
        // SEP-2663 task operations ride to the SDK verbatim:
        // the Tasks surface lives in the handler, and the
        // guard has no shape contract of its own for them.
        // (Fathom's guard was taught the same arm; without
        // it, every tasks/* frame dies here as method not
        // found.)
        "tasks/get" | "tasks/update" | "tasks/cancel" => Action::Forward(value),
        // SEP-3415 poll mode rides verbatim the same way:
        // the Events surface lives in the handler, which
        // serves any client (a client's declaration of
        // the extension is optional under SEP-3415, never
        // a gate). The push modes
        // (`events/subscribe` / `events/stream`) get no
        // arm: they fall to the default below and are
        // refused -32601 here, at the door.
        "events/list" | "events/poll" => Action::Forward(value),
        "tools/call" => match validate_call(object) {
            Ok(()) => Action::Forward(value),
            Err(message) => Action::Respond(error_frame(id, INVALID_PARAMS, &message)),
        },
        "resources/read" => match validate_read(object) {
            Ok(()) => Action::Forward(value),
            Err(message) => Action::Respond(error_frame(id, INVALID_PARAMS, &message)),
        },
        _ => Action::Respond(error_frame(id, METHOD_NOT_FOUND, "method not found")),
    }
}

/// The baseline ignored `params` on discover/list/ping entirely; a
/// missing or non-object value is normalized to `{}` so the SDK's
/// typed envelope always parses.
fn normalize_params(mut value: Value) -> Value {
    let object = value.as_object_mut().expect("classified object");
    match object.get("params") {
        Some(p) if p.is_object() => {}
        _ => {
            object.insert("params".to_string(), json!({}));
        }
    }
    value
}

/// Whether a frame's `params._meta` carries the modern era's
/// required fields, as the SDK validates them on every forwarded
/// request: `io.modelcontextprotocol/protocolVersion` naming the
/// modern version, and `io.modelcontextprotocol/clientCapabilities`
/// present as an object.
fn ping_is_modern(value: &Value) -> bool {
    let Some(meta) = value
        .get("params")
        .and_then(|p| p.get("_meta"))
        .and_then(Value::as_object)
    else {
        return false;
    };
    let version_ok = meta
        .get("io.modelcontextprotocol/protocolVersion")
        .and_then(Value::as_str)
        == Some(MODERN_VERSION);
    let caps_ok = meta
        .get("io.modelcontextprotocol/clientCapabilities")
        .is_some_and(Value::is_object);
    version_ok && caps_ok
}

/// Shape-check a `tools/call` frame against the baseline's params
/// contract, so malformed calls get the baseline's exact `-32602`
/// messages instead of dying inside the SDK's typed parser.
fn validate_call(object: &serde_json::Map<String, Value>) -> Result<(), String> {
    let Some(params) = object.get("params").filter(|p| p.is_object()) else {
        return Err("tools/call requires a tool name".to_string());
    };
    match params.get("name").and_then(Value::as_str) {
        Some(name) if !name.is_empty() => {}
        _ => return Err("tools/call requires a tool name".to_string()),
    }
    if let Some(arguments) = params.get("arguments")
        && !arguments.is_object()
    {
        return Err("arguments must be a JSON object".to_string());
    }
    Ok(())
}

/// Shape-check a `resources/read` frame: `params` must carry
/// a string `uri`, so a URI-less read gets the baseline's
/// `-32602` here instead of dying inside the SDK's typed
/// parser. A well-shaped read forwards; the handler owns the
/// unknown-URI refusal.
fn validate_read(object: &serde_json::Map<String, Value>) -> Result<(), String> {
    let Some(params) = object.get("params").filter(|p| p.is_object()) else {
        return Err("resources/read requires a uri".to_string());
    };
    match params.get("uri") {
        Some(Value::String(_)) => Ok(()),
        _ => Err("resources/read requires a uri".to_string()),
    }
}

async fn write_frame(stdout: &SharedStdout, frame: &Value) {
    let mut line = serde_json::to_string(frame).unwrap_or_default();
    line.push('\n');
    let mut out = stdout.lock().await;
    let _ = out.write_all(line.as_bytes()).await;
    let _ = out.flush().await;
}

async fn write_bytes(stdout: &SharedStdout, bytes: &[u8]) {
    let mut out = stdout.lock().await;
    let _ = out.write_all(bytes).await;
    let _ = out.flush().await;
}

/// One inbound line, bounded exactly as the baseline bounded it: the
/// error trips when the content (excluding the newline) reaches
/// [`MAX_LINE_BYTES`]; an oversized line's remainder is drained.
enum LineOutcome {
    Line(Vec<u8>),
    Oversized,
    Eof,
}

async fn next_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<LineOutcome> {
    let mut out: Vec<u8> = Vec::new();
    let mut content_len = 0usize;
    let mut oversized = false;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(if oversized {
                LineOutcome::Oversized
            } else if out.is_empty() && content_len == 0 {
                LineOutcome::Eof
            } else {
                LineOutcome::Line(out)
            });
        }
        match chunk.iter().position(|&b| b == b'\n') {
            Some(pos) => {
                content_len += pos;
                if content_len >= MAX_LINE_BYTES {
                    oversized = true;
                }
                if !oversized {
                    out.extend_from_slice(&chunk[..pos]);
                }
                reader.consume(pos + 1);
                return Ok(if oversized {
                    LineOutcome::Oversized
                } else {
                    LineOutcome::Line(out)
                });
            }
            None => {
                let len = chunk.len();
                content_len += len;
                if content_len >= MAX_LINE_BYTES {
                    oversized = true;
                    out.clear();
                } else {
                    out.extend_from_slice(chunk);
                }
                reader.consume(len);
            }
        }
    }
}

/// Run the guard until stdin reaches EOF, then shut the duplex
/// write side down: a split write half signals end-of-input to the
/// SDK service only through an explicit shutdown, never by being
/// dropped (both halves share ownership of the stream).
pub async fn run(
    stdin: Stdin,
    mut to_server: WriteHalf<DuplexStream>,
    stdout: SharedStdout,
    ordering: Arc<Ordering>,
) -> std::io::Result<()> {
    let result = forward_loop(stdin, &mut to_server, &stdout, &ordering).await;
    let _ = to_server.shutdown().await;
    result
}

async fn forward_loop(
    stdin: Stdin,
    to_server: &mut WriteHalf<DuplexStream>,
    stdout: &SharedStdout,
    ordering: &Ordering,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stdin);
    loop {
        match next_line(&mut reader).await? {
            LineOutcome::Eof => return Ok(()),
            LineOutcome::Oversized => {
                ordering.wait_drained().await;
                write_frame(
                    stdout,
                    &error_frame(Value::Null, PARSE_ERROR, "request line exceeds size bound"),
                )
                .await;
            }
            LineOutcome::Line(bytes) => match classify(&bytes) {
                Action::Drop => {}
                Action::Respond(frame) => {
                    ordering.wait_drained().await;
                    write_frame(stdout, &frame).await;
                }
                Action::Forward(frame) => {
                    if let Some(id) = frame.get("id").cloned() {
                        ordering.track(id).await;
                    }
                    let mut line = serde_json::to_string(&frame).unwrap_or_default();
                    line.push('\n');
                    to_server.write_all(line.as_bytes()).await?;
                    to_server.flush().await?;
                }
            },
        }
    }
}

/// Copy SDK responses from the duplex to stdout, one line at a time,
/// marking each answered request id complete for the guard's
/// ordering wait.
pub async fn pump(
    mut from_server: ReadHalf<DuplexStream>,
    stdout: SharedStdout,
    ordering: Arc<Ordering>,
) {
    let mut reader = BufReader::new(&mut from_server);
    let mut line: Vec<u8> = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                write_bytes(&stdout, &line).await;
                if let Ok(frame) = serde_json::from_slice::<Value>(&line)
                    && let Some(id) = frame.get("id")
                {
                    ordering.complete(id).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify_str(s: &str) -> Action {
        classify(s.as_bytes())
    }

    #[test]
    fn blank_lines_and_notifications_drop() {
        assert_eq!(classify_str("  \n"), Action::Drop);
        assert_eq!(
            classify_str("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}"),
            Action::Drop
        );
        // Even a notification-shaped initialize is a notification.
        assert_eq!(
            classify_str("{\"jsonrpc\":\"2.0\",\"method\":\"initialize\",\"params\":{}}"),
            Action::Drop
        );
    }

    #[test]
    fn framing_errors_match_the_baseline() {
        match classify_str("this is not json") {
            Action::Respond(f) => {
                assert_eq!(f["error"]["code"], PARSE_ERROR);
                assert_eq!(f["id"], Value::Null);
            }
            other => panic!("expected respond, got {other:?}"),
        }
        match classify_str("[1,2,3]") {
            Action::Respond(f) => assert_eq!(f["error"]["code"], INVALID_REQUEST),
            other => panic!("expected respond, got {other:?}"),
        }
    }

    #[test]
    fn initialize_is_refused_with_supported_versions() {
        let frame = "{\"id\":7,\"jsonrpc\":\"2.0\",\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\"}}";
        match classify_str(frame) {
            Action::Respond(f) => {
                assert_eq!(f["id"], 7);
                assert_eq!(f["error"]["code"], UNSUPPORTED_PROTOCOL_VERSION);
                assert_eq!(f["error"]["data"]["requested"], "2025-06-18");
                assert_eq!(f["error"]["data"]["supported"], json!(["2026-07-28"]));
            }
            other => panic!("expected respond, got {other:?}"),
        }
    }

    #[test]
    fn unknown_methods_are_method_not_found() {
        match classify_str("{\"id\":1,\"jsonrpc\":\"2.0\",\"method\":\"no/such-method\"}") {
            Action::Respond(f) => {
                assert_eq!(f["error"]["code"], METHOD_NOT_FOUND);
                assert_eq!(f["error"]["message"], "method not found");
            }
            other => panic!("expected respond, got {other:?}"),
        }
    }

    #[test]
    fn empty_list_methods_forward_to_the_sdk() {
        // prompts/list and resources/templates/list are not
        // unknown methods: they forward so the handler answers
        // empty lists instead of the guard's -32601.
        for frame in [
            "{\"id\":1,\"method\":\"prompts/list\",\"params\":{}}",
            "{\"id\":2,\"method\":\"resources/templates/list\",\"params\":{}}",
        ] {
            match classify_str(frame) {
                Action::Forward(_) => {}
                other => panic!("expected forward for {frame}, got {other:?}"),
            }
        }
    }

    #[test]
    fn malformed_calls_get_baseline_params_errors() {
        for (frame, message) in [
            (
                "{\"id\":1,\"method\":\"tools/call\",\"params\":{}}",
                "tools/call requires a tool name",
            ),
            (
                "{\"id\":1,\"method\":\"tools/call\"}",
                "tools/call requires a tool name",
            ),
            (
                "{\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"x\",\"arguments\":\"nope\"}}",
                "arguments must be a JSON object",
            ),
        ] {
            match classify_str(frame) {
                Action::Respond(f) => {
                    assert_eq!(f["error"]["code"], INVALID_PARAMS);
                    assert_eq!(f["error"]["message"], message);
                }
                other => panic!("expected respond for {frame}, got {other:?}"),
            }
        }
    }

    #[test]
    fn valid_modern_frames_forward() {
        for frame in [
            "{\"id\":1,\"method\":\"server/discover\",\"params\":{\"_meta\":{}}}",
            "{\"id\":2,\"method\":\"tools/list\",\"params\":{\"_meta\":{}}}",
            "{\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"list_projects\",\"arguments\":{},\"_meta\":{}}}",
        ] {
            match classify_str(frame) {
                Action::Forward(_) => {}
                other => panic!("expected forward for {frame}, got {other:?}"),
            }
        }
        // Non-object params on tools/list normalize to {}.
        match classify_str("{\"id\":9,\"method\":\"tools/list\",\"params\":\"x\"}") {
            Action::Forward(f) => assert_eq!(f["params"], json!({})),
            other => panic!("expected forward, got {other:?}"),
        }
    }

    #[test]
    fn resources_frames_forward_and_reads_are_shape_validated() {
        for frame in [
            "{\"id\":1,\"method\":\"resources/list\",\"params\":{\"_meta\":{}}}",
            "{\"id\":2,\"method\":\"resources/read\",\"params\":{\"uri\":\"ui://netorare/model-census-board\",\"_meta\":{}}}",
        ] {
            match classify_str(frame) {
                Action::Forward(_) => {}
                other => panic!("expected forward for {frame}, got {other:?}"),
            }
        }
        for frame in [
            "{\"id\":1,\"method\":\"resources/read\"}",
            "{\"id\":2,\"method\":\"resources/read\",\"params\":{}}",
            "{\"id\":3,\"method\":\"resources/read\",\"params\":{\"uri\":7}}",
        ] {
            match classify_str(frame) {
                Action::Respond(f) => {
                    assert_eq!(f["error"]["code"], INVALID_PARAMS);
                    assert_eq!(f["error"]["message"], "resources/read requires a uri");
                }
                other => panic!("expected respond for {frame}, got {other:?}"),
            }
        }
    }

    #[test]
    fn tasks_frames_forward_verbatim() {
        // SEP-2663: task requests ride to the SDK untouched —
        // no params normalization, no shape contract at the
        // guard. Without this arm every tasks/* frame died
        // here as -32601.
        for frame in [
            "{\"id\":1,\"method\":\"tasks/get\",\"params\":{\"taskId\":\"task-1-1\"}}",
            "{\"id\":2,\"method\":\"tasks/update\",\"params\":{\"taskId\":\"task-1-1\"}}",
            "{\"id\":3,\"method\":\"tasks/cancel\",\"params\":{\"taskId\":\"task-1-1\"}}",
        ] {
            match classify_str(frame) {
                Action::Forward(f) => {
                    assert_eq!(
                        f,
                        serde_json::from_str::<Value>(frame).expect("frame parses")
                    );
                }
                other => panic!("expected forward for {frame}, got {other:?}"),
            }
        }
        // A notification-shaped tasks frame is still a
        // notification: dropped, as every notification is.
        assert_eq!(
            classify_str("{\"jsonrpc\":\"2.0\",\"method\":\"tasks/get\",\"params\":{}}"),
            Action::Drop
        );
    }

    #[test]
    fn events_frames_forward_verbatim_and_push_modes_refuse() {
        // SEP-3415: poll-mode requests ride to the SDK
        // untouched, like the tasks frames; the handler
        // owns the extension's negotiation and errors.
        for frame in [
            "{\"id\":1,\"method\":\"events/list\",\"params\":{}}",
            "{\"id\":2,\"method\":\"events/poll\",\"params\":{\"name\":\"tasks.task.created\",\"cursor\":null}}",
        ] {
            match classify_str(frame) {
                Action::Forward(f) => {
                    assert_eq!(
                        f,
                        serde_json::from_str::<Value>(frame).expect("frame parses")
                    );
                }
                other => panic!("expected forward for {frame}, got {other:?}"),
            }
        }
        // Push modes are refused at the door: no arm, so
        // the default answers -32601 method not found.
        for frame in [
            "{\"id\":3,\"method\":\"events/subscribe\",\"params\":{}}",
            "{\"id\":4,\"method\":\"events/stream\",\"params\":{}}",
        ] {
            match classify_str(frame) {
                Action::Respond(f) => {
                    assert_eq!(f["error"]["code"], -32601);
                    assert_eq!(f["error"]["message"], "method not found");
                }
                other => panic!("expected respond for {frame}, got {other:?}"),
            }
        }
        // A notification-shaped events frame is dropped,
        // as every notification is.
        assert_eq!(
            classify_str("{\"jsonrpc\":\"2.0\",\"method\":\"events/poll\",\"params\":{}}"),
            Action::Drop
        );
    }

    #[test]
    fn modern_ping_is_answered_at_the_guard() {
        let frame = "{\"id\":4,\"method\":\"ping\",\"params\":{\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\",\"io.modelcontextprotocol/clientCapabilities\":{}}}}";
        match classify_str(frame) {
            Action::Respond(f) => {
                assert_eq!(f["id"], 4);
                assert_eq!(f["result"], json!({}));
                assert!(f.get("error").is_none());
            }
            other => panic!("expected respond, got {other:?}"),
        }
    }

    #[test]
    fn non_modern_ping_forwards_to_the_sdks_era_refusals() {
        // Legacy-era _meta: forwarded, so the SDK refuses it
        // (-32022). Missing or malformed _meta: forwarded, so the
        // SDK refuses it (-32602). The guard answers only a
        // modern-era ping; the era discipline is unchanged.
        for frame in [
            "{\"id\":1,\"method\":\"ping\",\"params\":{\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2025-06-18\",\"io.modelcontextprotocol/clientCapabilities\":{}}}}",
            "{\"id\":2,\"method\":\"ping\"}",
            "{\"id\":3,\"method\":\"ping\",\"params\":{}}",
            "{\"id\":4,\"method\":\"ping\",\"params\":{\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\"}}}",
        ] {
            match classify_str(frame) {
                Action::Forward(_) => {}
                other => panic!("expected forward for {frame}, got {other:?}"),
            }
        }
    }
}
