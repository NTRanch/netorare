//! The MCP Tasks extension surface (SEP-2663,
//! `io.modelcontextprotocol/tasks`): netorare's three run
//! tools as durable tasks.
//!
//! The shape, in plain words: a client that declares the
//! extension in its capabilities may call a task-capable
//! tool (see [`TASK_CAPABLE_TOOLS`]) and get back a
//! `CreateTaskResult` — a task handle — instead of blocking
//! for minutes to hours on a GPU job. The run itself is the
//! ordinary tool dispatch (`crate::tools::dispatch`), job
//! engine and all, executed on a worker thread; the client
//! polls `tasks/get` for status, and the terminal state
//! carries the run's real result — the same `CallToolResult`
//! the synchronous call would have returned, `isError`
//! envelope included. Clients that do not declare the
//! extension never see any of this: their calls keep the
//! synchronous behaviour, byte for byte.
//!
//! The task is a handle over the SAME job, never a parallel
//! universe: the worker runs the engine unchanged, the
//! engine allocates the job and writes its run record under
//! the jobs root, and the task's terminal payload is that
//! record (it carries the `job_id`), so the handle and the
//! job store cannot disagree. `job_list` / `job_show`
//! remain the census view over the same records, before,
//! during, and after any task.
//!
//! Which tools are task-capable: exactly the three run
//! tools — `finetune_run`, `lora_train`, `abliteration_run`.
//! They are the server's only long-running calls (GPU jobs,
//! minutes to hours, already tracked by the hand-rolled job
//! store this surface formalises). Every other tool is a
//! read or a plan measured in milliseconds and stays
//! synchronous however it is called.
//!
//! No approval hold: no netorare task ever awaits input.
//! The server's gates are the job's own declared gates plus
//! the ingest law, and the engine evaluates all of them
//! inside the run — there is no operator decision pending
//! for a client to answer, so `tasks/update` is implemented
//! but has nothing to answer: it refuses with the task's
//! actual state. (Fathom's surface takes the same posture
//! for a different gate — its config policy layer; here the
//! gate travels inside the job spec itself.)
//!
//! Refusal parity: the spec-shape refusals the synchronous
//! dispatch produces before a job exists (no spec, foreign
//! track, the engines' pre-allocation validation) are
//! produced before a task is created, synchronously,
//! through the same validators the engines themselves run
//! first (`tools::preflight_run`) — a task is only created
//! for a call that would execute. The one spec refusal the
//! fine-tune engine raises after allocation (a spec naming
//! no `dataset_manifest`) cannot be a create-time refusal
//! in task mode; it lands instead as the task's `failed`
//! terminal payload, carrying the same `-32602` code and
//! message the synchronous surface raises for it.
//!
//! Bounds (Tiger Style): the store holds at most
//! [`TASKS_MAX`] records and refuses new tasks when full
//! rather than evicting; terminal records are swept once
//! their TTL elapses (the on-disk job record outlives the
//! handle regardless — `job_show` is the durable read).
//! Cancellation is cooperative — a cancel that arrives
//! before the worker begins lands as `cancelled` and the
//! engine never runs; a cancel that arrives while the
//! engine is executing does not rewrite its outcome (the
//! engine is one blocking call with no mid-run checkpoint;
//! the landed run record stands, as it does on fathom's
//! surface for a run already executing). A task may sit in
//! `working` for at most its working deadline; past that
//! the run is presumed wedged and the record is failed with
//! a typed outcome-unknown error the next time the store
//! touches it, so a dead worker can neither hang a polling
//! client forever nor brick the bounded store.
//!
//! Constants, adapted to netorare's GPU-job reality (the
//! divergences from fathom's surface, stated): the
//! terminal TTL is 24 h, not fathom's 1 h — a training run
//! is commonly submitted, polled across a working day, and
//! collected the next morning; the advertised poll interval
//! is 5 s, not 250 ms — minute-to-hour jobs make sub-second
//! polling pure noise; and the working deadline is not a
//! constant at all but derived per task from the job spec's
//! own declared bounds ([`working_deadline_ms`]) — the
//! engine's steps are each deadline-bound (device wait,
//! adapter, declared gates), so the honest deadline for a
//! task is the sum of its own job's bounds, floored and
//! capped. Fathom's flat 4 h would falsely fail a
//! legitimate max-length job here (the adapter alone may
//! run 24 h).
//!
//! The Events rider ([`crate::events`], SEP-3415) reads
//! this store's lifecycle: when the store carries an
//! event log (the served surface wires one), every
//! mutation path here — creation, `finish`, the
//! pre-dispatch cancel landing, the deadline sweep, and
//! the `cancel_requested` flag — appends its event at
//! the moment it makes the change. The store's paths
//! are the rider's only generation points; nothing in
//! the engine or the run tools is instrumented.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rmcp::model::{DetailedTask, JsonObject, Task, TaskPayload, TaskStatus};
use serde_json::{Map, Value, json};

use crate::events::{
    EventLog, REASON_DEADLINE, REASON_ENGINE, REASON_REFUSAL, TASK_CANCEL_REQUESTED,
    TASK_CANCELLED, TASK_COMPLETED, TASK_CREATED, TASK_FAILED,
};

/// The task-capable tools: the three run tools (see the
/// module docs for the rule). Alphabetical; membership is
/// by exact tool name, decided here and nowhere else.
pub const TASK_CAPABLE_TOOLS: &[&str] = &["abliteration_run", "finetune_run", "lora_train"];

/// Whether a tool name is in the task-capable set.
pub fn is_task_capable(name: &str) -> bool {
    TASK_CAPABLE_TOOLS.binary_search(&name).is_ok()
}

/// Most task records one store holds. A full store refuses
/// new tasks; it never evicts a record a client may still
/// poll. (Mirrors the fathom/phlow task stores' bound.)
pub const TASKS_MAX: usize = 1024;

/// Advertised task TTL: a terminal record is retained at
/// least this long after creation and may be discarded
/// afterwards. 24 h — see the module docs for why this
/// diverges from fathom's 1 h. The job record on disk is
/// retained independently of this handle TTL.
pub const TASK_TTL_MS: u64 = 86_400_000;

/// Suggested polling interval advertised on every task.
/// 5 s — see the module docs for why this diverges from
/// fathom's 250 ms.
pub const TASK_POLL_INTERVAL_MS: u64 = 5_000;

/// Floor and cap for the derived working deadline
/// ([`working_deadline_ms`]): no task's deadline is
/// shorter than 2 h (ingest hashing of a large checkpoint
/// tree is mechanical but not instant, and it carries no
/// declared bound of its own), and none exceeds 7 days
/// (past that, boundedness itself is the point — a run
/// that old is presumed wedged whatever its spec declared).
pub const WORKING_DEADLINE_FLOOR_MS: u64 = 7_200_000;
pub const WORKING_DEADLINE_CAP_MS: u64 = 604_800_000;

/// Slack added to every derived deadline for the steps
/// that carry no declared bound: ingest hashing, output
/// discovery, registration.
const DERIVATION_SLACK_SECS: u64 = 3_600;

/// Derive a task's working deadline from its job spec: the
/// sum of the engine's own per-step bounds for that job,
/// plus slack, floored and capped (see
/// [`WORKING_DEADLINE_FLOOR_MS`] / [`WORKING_DEADLINE_CAP_MS`]).
///
/// The bounds, by source: the device wait's deadline is
/// the spec's `device.idle.deadline_secs` (default 8 h —
/// `device::DeviceRequest::from_spec`); the fine-tune
/// track's adapter deadline is `run_deadline_secs`
/// (default 1 h, the engine clamps it to 24 h —
/// `jobs::run_finetune_job`); each declared gate carries
/// its runner's cap (command 1800 s; media-QA 900 s per
/// file; identity 600 s per pair — `jobs::run_gate` and
/// its gate runners); the abliteration track's steps are
/// fixed caps (apostate inspect 120 s, extract 3600 s,
/// three worker steps at 3600 s — `abliteration`). If the
/// engine's constants change, this derivation must follow;
/// the deadline is only honest while it dominates every
/// step bound of the job it guards.
pub fn working_deadline_ms(spec: &Value) -> u64 {
    let device_secs = spec["device"]["idle"]["deadline_secs"]
        .as_u64()
        .unwrap_or(8 * 3600);
    let work_secs = if spec["track"].as_str() == Some("abliteration") {
        // inspect (120) + extract (3600) + measure / apply /
        // measure (3 × 3600), all fixed caps in the track.
        120 + 3_600 + 3 * 3_600
    } else {
        let adapter_secs = spec["run_deadline_secs"]
            .as_u64()
            .unwrap_or(3_600)
            .min(86_400);
        let gates_secs: u64 = spec["gates"]
            .as_array()
            .map(|gates| gates.iter().map(gate_bound_secs).sum())
            .unwrap_or(0);
        adapter_secs + gates_secs
    };
    let total_ms = (device_secs + work_secs + DERIVATION_SLACK_SECS) * 1_000;
    total_ms.clamp(WORKING_DEADLINE_FLOOR_MS, WORKING_DEADLINE_CAP_MS)
}

/// One declared gate's worst-case seconds, from its
/// runner's own caps (see [`working_deadline_ms`]).
fn gate_bound_secs(gate: &Value) -> u64 {
    match gate["kind"].as_str() {
        Some("media_qa") => {
            let files = gate["files"].as_array().map_or(1, |f| f.len() as u64);
            900 * files.max(1)
        }
        Some("identity") => {
            let pairs = gate["pairs"].as_array().map_or(1, |p| p.len() as u64);
            600 * pairs.max(1)
        }
        // `command` (1800 s cap) and any unknown kind (the
        // runner fails it fast; bound it at the command cap).
        _ => 1_800,
    }
}

/// Typed failure carried by a task failed for exceeding its
/// working deadline: the run never landed an outcome, so
/// the honest terminal state is failure with the outcome
/// unknown (the fleet's async-tool discipline wording,
/// shared with phlow's and fathom's Tasks surfaces).
pub const WORKING_DEADLINE_MESSAGE: &str = "task working deadline exceeded: \
    the run did not reach a terminal state within its working \
    deadline; its outcome is unknown";

/// JSON-RPC internal error, the code the working-deadline
/// failure object carries.
const INTERNAL_ERROR: i32 = -32603;

/// JSON-RPC invalid-params, the code a post-allocation
/// spec refusal carries as a task's `failed` payload (see
/// `server::dispatch_to_task_payload`) — the marker the
/// Events rider classifies as a `refusal` failure.
const INVALID_PARAMS: i32 = -32602;

/// Source of fallback nonce material for task ids when the OS
/// randomness source is unavailable (see [`mint_task_id`]).
static FALLBACK_NONCE: AtomicU64 = AtomicU64::new(0);

/// Mint an unguessable task id: `task-` plus 128 bits of
/// randomness as hex. SEP-2663 (Final) requires task ids to
/// be unguessable — there is no `tasks/list` precisely because
/// ids cannot be enumerated — so an id must never be a
/// sequence a client could predict or walk. This store
/// originally minted `task-{serial}-{counter}` ids (the fleet
/// task stores' pattern of its build-out); those ids were
/// enumerable, and this helper is the cure (2026-12-12, MCP
/// Tasks wiring lane). The `task-` prefix is kept so logs
/// stay greppable; it carries no information.
fn mint_task_id() -> String {
    let mut bytes = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| {
            use std::io::Read;
            f.read_exact(&mut bytes)
        })
        .is_ok();
    if !filled {
        // Fallback: SplitMix64 over time, pid, and a nonce —
        // never sequential, never the counter itself.
        let mut state = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
            ^ (u64::from(std::process::id()) << 32)
            ^ FALLBACK_NONCE
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for byte in &mut bytes {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            *byte = (z ^ (z >> 31)) as u8;
        }
    }
    let mut id = String::with_capacity(37);
    id.push_str("task-");
    for byte in bytes {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

/// A validated tool call released to a worker: everything
/// the worker needs to dispatch it unchanged.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskCall {
    /// The tool's wire name.
    pub name: String,
    /// The call's arguments object.
    pub args: Value,
}

/// One task record. The wire state is rebuilt from the
/// record on every read ([`TaskStore::snapshot`]), so the
/// record is the single source of truth.
struct TaskRecord {
    /// Current status payload (its `status()` is the task status).
    payload: TaskPayload,
    /// The run tool this task fronts (the Events rider's
    /// `tool` datum; the store is the only place that
    /// knows it once the call is released to a worker).
    tool: String,
    /// ISO 8601 creation timestamp (wire).
    created_at: String,
    /// ISO 8601 last-transition timestamp (wire).
    last_updated_at: String,
    /// When the record reached a terminal state (TTL sweeping).
    terminal_at: Option<Instant>,
    /// A cooperative cancel arrived while the task was working.
    cancel_requested: bool,
    /// When the record entered `working`; `None` in every other
    /// state. The working deadline is measured from here.
    working_since: Option<Instant>,
    /// This task's working deadline, derived from its job
    /// spec at creation ([`working_deadline_ms`]).
    working_deadline: Duration,
}

impl TaskRecord {
    /// The wire `Task` metadata for the current state.
    fn wire_task(&self, id: &str) -> Task {
        Task::new(
            id.to_owned(),
            self.payload.status(),
            self.created_at.clone(),
            self.last_updated_at.clone(),
        )
        .with_ttl_ms(TASK_TTL_MS)
        .with_poll_interval_ms(TASK_POLL_INTERVAL_MS)
    }

    /// Note a state transition: refresh the wire timestamp
    /// and, on reaching a terminal state, start the TTL clock.
    fn transition(&mut self) {
        self.last_updated_at = iso8601_utc(SystemTime::now());
        if self.payload.status().is_terminal() && self.terminal_at.is_none() {
            self.terminal_at = Some(Instant::now());
        }
        // The working clock runs exactly while the record is
        // in `working`: entering the state (re)starts it,
        // leaving the state clears it. (The one mutation that
        // stays in `working` — recording a cancel request —
        // does not call `transition`, so the clock keeps its
        // start.)
        self.working_since = if matches!(self.payload, TaskPayload::Working) {
            Some(Instant::now())
        } else {
            None
        };
    }

    /// Whether the record has sat in `working` past its own
    /// deadline and its run must be presumed wedged.
    fn working_overdue(&self, now: Instant) -> bool {
        match self.working_since {
            Some(since) => {
                matches!(self.payload, TaskPayload::Working)
                    && now.duration_since(since) >= self.working_deadline
            }
            None => false,
        }
    }

    /// Fail the record if it is past its working deadline;
    /// returns whether it transitioned. A worker that lands
    /// its outcome afterwards still records it through
    /// [`TaskStore::finish`] — the same posture as a
    /// mid-execution cancel, where the landed outcome stands.
    fn apply_working_deadline(&mut self, now: Instant) -> bool {
        if !self.working_overdue(now) {
            return false;
        }
        self.payload = TaskPayload::Failed {
            error: error_object(INTERNAL_ERROR, WORKING_DEADLINE_MESSAGE),
        };
        self.transition();
        true
    }

    /// Whether the record is a terminal record past its TTL
    /// and may be discarded.
    fn expired(&self, now: Instant) -> bool {
        match self.terminal_at {
            Some(terminal) => now.duration_since(terminal) >= Duration::from_millis(TASK_TTL_MS),
            None => false,
        }
    }
}

/// The task store: bounded, TTL-swept, behind one mutex.
/// All state transitions happen here; the handler owns only
/// the worker threads that execute released calls.
pub struct TaskStore {
    inner: Mutex<StoreInner>,
    /// The Events rider's log, when the store fronts a
    /// served surface (the server wires it; bare stores
    /// in tests carry none and emit nothing). Every
    /// status change the store makes appends its event
    /// here — the store's mutation paths are the rider's
    /// generation choke points (see [`crate::events`]).
    /// Lock ordering: this store's lock is taken before
    /// the log's, never the reverse.
    events: Option<Arc<EventLog>>,
}

struct StoreInner {
    records: BTreeMap<String, TaskRecord>,
}

impl TaskStore {
    /// A new, empty store.
    pub fn new() -> TaskStore {
        TaskStore {
            inner: Mutex::new(StoreInner {
                records: BTreeMap::new(),
            }),
            events: None,
        }
    }

    /// A new, empty store appending lifecycle events to
    /// `events` (the served surface's shape — see
    /// [`crate::events`]).
    pub fn with_event_log(events: Arc<EventLog>) -> TaskStore {
        TaskStore {
            events: Some(events),
            ..TaskStore::new()
        }
    }

    /// Append one lifecycle event to the rider's log, if
    /// this store carries one.
    fn emit(&self, name: &str, data: Value) {
        if let Some(log) = &self.events {
            log.append(name, data);
        }
    }

    /// Emit the deadline-failure events for the records
    /// `fail_overdue_working` just transitioned.
    fn emit_deadline_failures(&self, transitioned: &[(String, String)]) {
        for (id, tool) in transitioned {
            self.emit(
                TASK_FAILED,
                json!({"taskId": id, "tool": tool, "reason": REASON_DEADLINE}),
            );
        }
    }

    /// Create a task record in `working` with the given
    /// working deadline (derived from the job spec by
    /// [`working_deadline_ms`]) and return its wire seed
    /// state; the caller spawns its worker with its own copy
    /// of the call.
    ///
    /// Fails with [`TaskStoreFull`] when the store is at
    /// bound after sweeping expired records.
    pub fn create(&self, tool: &str, working_deadline_ms: u64) -> Result<Task, TaskStoreFull> {
        let mut inner = self.inner.lock().expect("task store lock");
        sweep_expired(&mut inner);
        let transitioned = fail_overdue_working(&mut inner);
        self.emit_deadline_failures(&transitioned);
        if inner.records.len() >= TASKS_MAX {
            return Err(TaskStoreFull);
        }
        // Unguessable id (see `mint_task_id`); re-mint on the
        // astronomically unlikely collision with a live record.
        let id = loop {
            let candidate = mint_task_id();
            if !inner.records.contains_key(&candidate) {
                break candidate;
            }
        };
        let now = iso8601_utc(SystemTime::now());
        let record = TaskRecord {
            payload: TaskPayload::Working,
            tool: tool.to_string(),
            created_at: now.clone(),
            last_updated_at: now,
            terminal_at: None,
            cancel_requested: false,
            working_since: Some(Instant::now()),
            working_deadline: Duration::from_millis(working_deadline_ms),
        };
        let task = record.wire_task(&id);
        inner.records.insert(id.clone(), record);
        self.emit(TASK_CREATED, json!({"taskId": id, "tool": tool}));
        Ok(task)
    }

    /// The current wire state of one task, or `None` if the
    /// id is unknown (including swept past its TTL).
    pub fn snapshot(&self, id: &str) -> Option<DetailedTask> {
        let mut inner = self.inner.lock().expect("task store lock");
        let transitioned = fail_overdue_working(&mut inner);
        self.emit_deadline_failures(&transitioned);
        if let Some(record) = inner.records.get(id)
            && record.expired(Instant::now())
        {
            inner.records.remove(id);
            return None;
        }
        inner
            .records
            .get(id)
            .map(|record| DetailedTask::new(record.wire_task(id), record.payload.clone()))
    }

    /// `tasks/update` has nothing to answer on this server:
    /// no netorare task is ever created awaiting input (see
    /// the module docs — the job's gates are declared in its
    /// spec and evaluated by the engine inside the run). The
    /// refusal names the task's actual state; an unknown id
    /// refuses as unknown.
    pub fn update(&self, id: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().expect("task store lock");
        let transitioned = fail_overdue_working(&mut inner);
        self.emit_deadline_failures(&transitioned);
        let Some(record) = inner.records.get(id) else {
            return Err(format!("unknown task: {id}"));
        };
        Err(format!(
            "task {id} is not awaiting input (status: {})",
            status_name(record.payload.status())
        ))
    }

    /// Cooperative cancellation. A working task records the
    /// request (its worker observes it before dispatch — a
    /// run already executing keeps its outcome); a terminal
    /// task is a no-op acknowledgement.
    pub fn cancel(&self, id: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().expect("task store lock");
        let transitioned = fail_overdue_working(&mut inner);
        self.emit_deadline_failures(&transitioned);
        let Some(record) = inner.records.get_mut(id) else {
            return Err(format!("unknown task: {id}"));
        };
        // The rider's one auxiliary event: the cancel
        // request landing on a working record. It is not
        // a transition (the record stays `working`, its
        // clock keeps its start), and a repeat cancel
        // changes no fact, so it emits nothing.
        if matches!(record.payload, TaskPayload::Working) && !record.cancel_requested {
            record.cancel_requested = true;
            let tool = record.tool.clone();
            self.emit(TASK_CANCEL_REQUESTED, json!({"taskId": id, "tool": tool}));
        }
        Ok(())
    }

    /// A worker's pre-dispatch check: `false` means the task
    /// was cancelled while queued and must not execute (the
    /// record is already terminal `cancelled`).
    pub fn begin_execution(&self, id: &str) -> bool {
        let mut inner = self.inner.lock().expect("task store lock");
        let Some(record) = inner.records.get_mut(id) else {
            return false;
        };
        if record.apply_working_deadline(Instant::now()) {
            let tool = record.tool.clone();
            self.emit(
                TASK_FAILED,
                json!({"taskId": id, "tool": tool, "reason": REASON_DEADLINE}),
            );
            return false;
        }
        if record.cancel_requested && matches!(record.payload, TaskPayload::Working) {
            record.payload = TaskPayload::Cancelled;
            record.transition();
            let tool = record.tool.clone();
            self.emit(TASK_CANCELLED, json!({"taskId": id, "tool": tool}));
            return false;
        }
        true
    }

    /// Land a finished worker's outcome as the task's
    /// terminal state. A cancel that arrived mid-execution
    /// does not rewrite the outcome (cooperative
    /// cancellation).
    pub fn finish(&self, id: &str, payload: TaskPayload) {
        let mut inner = self.inner.lock().expect("task store lock");
        let event = inner.records.get_mut(id).and_then(|record| {
            record.payload = payload;
            record.transition();
            terminal_event(id, record)
        });
        if let Some((name, data)) = event {
            self.emit(name, data);
        }
    }
}

/// The lifecycle event a record's freshly-landed
/// terminal payload names, with its data. `None` for a
/// non-terminal payload (a worker only ever lands
/// terminal states; anything else is not an event).
fn terminal_event(id: &str, record: &TaskRecord) -> Option<(&'static str, Value)> {
    match &record.payload {
        TaskPayload::Completed { result } => {
            let mut data = json!({"taskId": id, "tool": record.tool});
            if let Some(job_id) = completed_job_id(result) {
                data["jobId"] = Value::String(job_id);
            }
            Some((TASK_COMPLETED, data))
        }
        TaskPayload::Failed { error } => Some((
            TASK_FAILED,
            json!({
                "taskId": id,
                "tool": record.tool,
                "reason": failed_reason(error),
            }),
        )),
        TaskPayload::Cancelled => {
            Some((TASK_CANCELLED, json!({"taskId": id, "tool": record.tool})))
        }
        _ => None,
    }
}

/// The `job_id` inside a completed payload's inlined
/// result: the run record rides as the result's first
/// text content (see `server::result_to_task_payload`),
/// and the record carries its own id. A result that is
/// not a run record (a domain-failure envelope) has no
/// job id to name.
fn completed_job_id(result: &JsonObject) -> Option<String> {
    let text = result
        .get("content")?
        .as_array()?
        .first()?
        .get("text")?
        .as_str()?;
    let record: Value = serde_json::from_str(text).ok()?;
    record.get("job_id")?.as_str().map(str::to_owned)
}

/// Classify a `failed` payload's source for the rider's
/// `reason` datum, from the failure object the surface
/// itself produced: the deadline failure carries its
/// typed message; a post-allocation spec refusal
/// carries the params code; anything else is the
/// engine's own failure.
fn failed_reason(error: &JsonObject) -> &'static str {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if message == WORKING_DEADLINE_MESSAGE {
        return REASON_DEADLINE;
    }
    if error.get("code").and_then(Value::as_i64) == Some(i64::from(INVALID_PARAMS)) {
        return REASON_REFUSAL;
    }
    REASON_ENGINE
}

impl Default for TaskStore {
    fn default() -> TaskStore {
        TaskStore::new()
    }
}

/// The store is at its record bound; the task was not created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskStoreFull;

/// Drop terminal records past their TTL.
fn sweep_expired(inner: &mut StoreInner) {
    let now = Instant::now();
    inner.records.retain(|_, record| !record.expired(now));
}

/// Fail every record past its working deadline (see
/// [`TaskRecord::apply_working_deadline`]). Applied lazily
/// at the store's entry points: the store has no timer
/// thread, so a wedged task transitions the next time any
/// call touches the store — and a polling client therefore
/// always observes the terminal truth rather than `working`
/// forever. Returns the (id, tool) pairs that
/// transitioned, so the caller can emit their
/// deadline-failure events.
fn fail_overdue_working(inner: &mut StoreInner) -> Vec<(String, String)> {
    let now = Instant::now();
    let mut transitioned = Vec::new();
    for (id, record) in inner.records.iter_mut() {
        if record.apply_working_deadline(now) {
            transitioned.push((id.clone(), record.tool.clone()));
        }
    }
    transitioned
}

/// The wire name of a task status (the extension's snake_case).
fn status_name(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Working => "working",
        TaskStatus::InputRequired => "input_required",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
        _ => "unknown",
    }
}

/// A JSON-RPC error object (the `failed` payload's `error`).
pub fn error_object(code: i32, message: &str) -> JsonObject {
    let mut error = Map::new();
    error.insert("code".to_owned(), Value::from(code));
    error.insert("message".to_owned(), Value::String(message.to_owned()));
    error
}

/// Format a system time as an ISO 8601 UTC timestamp
/// (`YYYY-MM-DDTHH:MM:SSZ`). The civil conversion is Howard
/// Hinnant's `civil_from_days`; the crate carries no date
/// dependency for this one format.
pub fn iso8601_utc(time: SystemTime) -> String {
    let duration = time.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    let secs = duration.as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year_base = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year_base + 1 } else { year_base };
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn minted_task_ids_are_unguessable_and_well_shaped() {
        // SEP-2663: ids are unguessable — `task-` plus 128 bits
        // of randomness as hex, never a sequence.
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..256 {
            let id = mint_task_id();
            assert_eq!(id.len(), 37, "task- + 32 hex chars: {id}");
            assert!(id.starts_with("task-"), "{id}");
            assert!(
                id[5..].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                "lowercase hex body: {id}"
            );
            assert!(seen.insert(id), "ids must not repeat");
        }
        // Adversarial: the old serial-counter shape (task-1-1,
        // task-1-2, …) must be unreachable.
        assert!(!seen.contains("task-1-1"));
        // Two stores mint disjoint ids (no shared sequence).
        let a = TaskStore::new();
        let b = TaskStore::new();
        let first_a = a.create("finetune_run", 60_000).expect("create").task_id;
        let first_b = b.create("finetune_run", 60_000).expect("create").task_id;
        assert_ne!(first_a, first_b);
    }

    #[test]
    fn iso8601_known_epochs() {
        assert_eq!(iso8601_utc(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(
            iso8601_utc(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            "2023-11-14T22:13:20Z"
        );
        assert_eq!(
            iso8601_utc(UNIX_EPOCH + Duration::from_secs(1_767_225_600)),
            "2026-01-01T00:00:00Z"
        );
        // Leap day: 2028-02-29T12:00:00Z.
        assert_eq!(
            iso8601_utc(UNIX_EPOCH + Duration::from_secs(1_835_438_400)),
            "2028-02-29T12:00:00Z"
        );
    }

    #[test]
    fn task_capable_set_is_the_three_run_tools() {
        // Sorted and duplicate-free (binary-search membership
        // depends on the sort).
        assert!(
            TASK_CAPABLE_TOOLS.windows(2).all(|pair| pair[0] < pair[1]),
            "the set must be strictly sorted"
        );
        assert_eq!(TASK_CAPABLE_TOOLS.len(), 3);
        for name in ["abliteration_run", "finetune_run", "lora_train"] {
            assert!(is_task_capable(name), "{name} must be task-capable");
        }
        // Non-members: the census reads and the job-store
        // views stay synchronous — the handle formalises the
        // runs, it does not swallow the store's own reads.
        for name in [
            "netorare_info",
            "fleet_census",
            "model_census",
            "alignment_plan",
            "job_list",
            "job_show",
            "artefact_registry",
            "artefact_verify",
            "dataset_manifest_create",
            "dataset_manifest_verify",
        ] {
            assert!(!is_task_capable(name), "{name} must stay synchronous");
        }
    }

    #[test]
    fn deadline_derivation_sums_the_specs_own_bounds() {
        // Default fine-tune spec: device 8 h + adapter 1 h +
        // no gates + 1 h slack = 10 h.
        let spec = json!({"track": "finetune", "name": "x"});
        assert_eq!(working_deadline_ms(&spec), 36_000_000);
        // The adapter deadline is the engine's clamp, not the
        // spec's ask: an over-max declaration derives from
        // 24 h, and two command gates add their caps.
        let spec = json!({
            "track": "lora",
            "run_deadline_secs": 999_999,
            "gates": [{"kind": "command"}, {"kind": "command"}],
        });
        assert_eq!(
            working_deadline_ms(&spec),
            (28_800 + 86_400 + 2 * 1_800 + 3_600) * 1_000
        );
        // Per-file / per-pair gate caps scale with the
        // declared sets.
        let spec = json!({
            "track": "finetune",
            "gates": [
                {"kind": "media_qa", "files": ["a", "b", "c"]},
                {"kind": "identity", "pairs": [{"a": "x", "b": "y"}]},
            ],
        });
        assert_eq!(
            working_deadline_ms(&spec),
            (28_800 + 3_600 + 3 * 900 + 600 + 3_600) * 1_000
        );
        // Abliteration: the track's fixed step caps.
        let spec = json!({"track": "abliteration"});
        assert_eq!(
            working_deadline_ms(&spec),
            (28_800 + 120 + 3_600 + 3 * 3_600 + 3_600) * 1_000
        );
        // The device deadline is the spec's own declaration.
        let spec = json!({"track": "finetune", "device": {"idle": {"deadline_secs": 60}}});
        assert_eq!(working_deadline_ms(&spec), (60 + 3_600 + 3_600) * 1_000);
    }

    #[test]
    fn deadline_derivation_is_floored_and_capped() {
        // A zero-bound spec still gets the floor: ingest and
        // registration carry no declared bound.
        let spec = json!({
            "track": "finetune",
            "device": {"idle": {"deadline_secs": 0}},
            "run_deadline_secs": 0,
        });
        assert_eq!(working_deadline_ms(&spec), WORKING_DEADLINE_FLOOR_MS);
        // An absurd device declaration cannot unbound the
        // store: the cap is the boundedness guarantee.
        let spec = json!({
            "track": "finetune",
            "device": {"idle": {"deadline_secs": 999_999_999}},
        });
        assert_eq!(working_deadline_ms(&spec), WORKING_DEADLINE_CAP_MS);
    }

    #[test]
    fn working_task_lifecycle() {
        let store = TaskStore::new();
        let task = store.create("finetune_run", 60_000).expect("create");
        assert_eq!(task.status, TaskStatus::Working);
        assert_eq!(task.ttl_ms, Some(TASK_TTL_MS));
        assert_eq!(task.poll_interval_ms, Some(TASK_POLL_INTERVAL_MS));
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Working);
        assert!(store.begin_execution(&task.task_id));
        store.finish(
            &task.task_id,
            TaskPayload::Completed {
                result: error_object(0, "unused"),
            },
        );
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Completed);
    }

    /// Age a record's working clock past its deadline.
    fn age_working_past_deadline(store: &TaskStore, id: &str, deadline_ms: u64) {
        let mut inner = store.inner.lock().expect("task store lock");
        let record = inner.records.get_mut(id).expect("record");
        record.working_since = Some(
            Instant::now()
                .checked_sub(Duration::from_millis(deadline_ms + 1_000))
                .expect("system uptime exceeds the working deadline"),
        );
    }

    #[test]
    fn working_task_past_deadline_fails_with_outcome_unknown() {
        let store = TaskStore::new();
        let task = store.create("finetune_run", 60_000).expect("create");
        age_working_past_deadline(&store, &task.task_id, 60_000);
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Failed);
        match &snapshot.payload {
            TaskPayload::Failed { error } => {
                assert_eq!(
                    error.get("message").and_then(Value::as_str),
                    Some(WORKING_DEADLINE_MESSAGE)
                );
            }
            other => panic!("expected failed payload, got {other:?}"),
        }
        // The failed record is retained for its terminal TTL,
        // not swept on the spot: a later poll reads the same
        // terminal state.
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Failed);
    }

    #[test]
    fn working_task_within_its_own_deadline_is_untouched() {
        // The deadline is per-record: a short-deadline record
        // ages out on its own clock while a long-deadline
        // record of the same age keeps working.
        let store = TaskStore::new();
        let short = store.create("finetune_run", 60_000).expect("create short");
        let long = store
            .create("finetune_run", WORKING_DEADLINE_CAP_MS)
            .expect("create long");
        age_working_past_deadline(&store, &short.task_id, 60_000);
        age_working_past_deadline(&store, &long.task_id, 60_000);
        let snapshot = store.snapshot(&short.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Failed);
        let snapshot = store.snapshot(&long.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Working);
    }

    #[test]
    fn create_applies_the_deadline_to_wedged_records() {
        let store = TaskStore::new();
        let wedged = store.create("finetune_run", 60_000).expect("create");
        age_working_past_deadline(&store, &wedged.task_id, 60_000);
        let _second = store.create("finetune_run", 60_000).expect("create");
        let snapshot = store.snapshot(&wedged.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Failed);
    }

    #[test]
    fn cancel_working_task_stops_its_worker_before_dispatch() {
        let store = TaskStore::new();
        let task = store.create("finetune_run", 60_000).expect("create");
        store.cancel(&task.task_id).expect("cancel");
        assert!(!store.begin_execution(&task.task_id));
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Cancelled);
    }

    #[test]
    fn cancel_terminal_task_is_a_noop_ack() {
        let store = TaskStore::new();
        let task = store.create("finetune_run", 60_000).expect("create");
        store.finish(&task.task_id, TaskPayload::Cancelled);
        store.cancel(&task.task_id).expect("cancel");
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Cancelled);
    }

    #[test]
    fn update_and_cancel_refuse_unknown_tasks() {
        let store = TaskStore::new();
        assert_eq!(
            store.update("task-nope-1").unwrap_err(),
            "unknown task: task-nope-1"
        );
        assert!(store.cancel("task-nope-1").is_err());
        // A working task is not awaiting input: netorare
        // tasks never are (the job's gates ride in its spec).
        let task = store.create("finetune_run", 60_000).expect("create");
        let refusal = store.update(&task.task_id).unwrap_err();
        assert!(
            refusal.contains("is not awaiting input (status: working)"),
            "refusal was: {refusal}"
        );
    }

    #[test]
    fn lifecycle_emits_events_at_the_choke_points() {
        let dir =
            std::env::temp_dir().join(format!("netorare-tasks-events-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = Arc::new(EventLog::open(dir.clone()));
        let store = TaskStore::with_event_log(Arc::clone(&log));
        let poll = |name: &str| {
            crate::events::poll(&log, &json!({"name": name, "cursor": "ntev1:0"})).expect("poll")
        };

        // created + completed, the job id extracted from
        // the inlined run record.
        let first = store.create("finetune_run", 60_000).expect("create");
        let record_text =
            serde_json::to_string(&json!({"job_id": "job-7", "status": "registered"}))
                .expect("record text");
        let mut result = Map::new();
        result.insert(
            "content".to_string(),
            json!([{"type": "text", "text": record_text}]),
        );
        result.insert("isError".to_string(), json!(false));
        store.finish(&first.task_id, TaskPayload::Completed { result });

        // cancel_requested (auxiliary, once) then the
        // pre-dispatch cancelled landing.
        let second = store.create("lora_train", 60_000).expect("create");
        store.cancel(&second.task_id).expect("cancel");
        store.cancel(&second.task_id).expect("repeat cancel");
        assert!(!store.begin_execution(&second.task_id));

        // The deadline sweep fails a wedged record.
        let third = store.create("abliteration_run", 60_000).expect("create");
        age_working_past_deadline(&store, &third.task_id, 60_000);
        let _ = store.snapshot(&third.task_id);

        // Post-allocation refusal and engine failure land
        // through finish, classified by their payloads.
        let fourth = store.create("finetune_run", 60_000).expect("create");
        store.finish(
            &fourth.task_id,
            TaskPayload::Failed {
                error: error_object(INVALID_PARAMS, "job spec lacks dataset_manifest"),
            },
        );
        let fifth = store.create("finetune_run", 60_000).expect("create");
        store.finish(
            &fifth.task_id,
            TaskPayload::Failed {
                error: error_object(INTERNAL_ERROR, "engine blew up"),
            },
        );

        let created = poll(TASK_CREATED);
        let created_events = created["events"].as_array().expect("created events");
        assert_eq!(created_events.len(), 5);
        assert_eq!(created_events[0]["data"]["taskId"], first.task_id);
        assert_eq!(created_events[0]["data"]["tool"], "finetune_run");
        assert_eq!(created_events[1]["data"]["tool"], "lora_train");

        let completed = poll(TASK_COMPLETED);
        let completed_events = completed["events"].as_array().expect("completed events");
        assert_eq!(completed_events.len(), 1);
        assert_eq!(completed_events[0]["data"]["taskId"], first.task_id);
        assert_eq!(completed_events[0]["data"]["jobId"], "job-7");

        // Exactly one aux event despite the repeat cancel.
        let aux = poll(TASK_CANCEL_REQUESTED);
        assert_eq!(aux["events"].as_array().expect("aux events").len(), 1);
        assert_eq!(aux["events"][0]["data"]["taskId"], second.task_id);

        let cancelled = poll(TASK_CANCELLED);
        assert_eq!(cancelled["events"].as_array().expect("cancelled").len(), 1);
        assert_eq!(cancelled["events"][0]["data"]["taskId"], second.task_id);

        let failed = poll(TASK_FAILED);
        let reasons: Vec<&str> = failed["events"]
            .as_array()
            .expect("failed events")
            .iter()
            .map(|e| e["data"]["reason"].as_str().expect("reason"))
            .collect();
        assert_eq!(reasons, [REASON_DEADLINE, REASON_REFUSAL, REASON_ENGINE]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_store_refuses_until_a_terminal_record_expires() {
        let store = TaskStore::new();
        let mut first = None;
        for _ in 0..TASKS_MAX {
            let task = store
                .create("finetune_run", 60_000)
                .expect("create under the bound");
            if first.is_none() {
                first = Some(task.task_id.clone());
            }
        }
        assert!(
            store.create("finetune_run", 60_000).is_err(),
            "a full store refuses"
        );
        // Finish one record and age it past its terminal TTL:
        // the next create sweeps it and succeeds.
        let first = first.expect("a first task");
        store.finish(&first, TaskPayload::Cancelled);
        {
            let mut inner = store.inner.lock().expect("task store lock");
            let record = inner.records.get_mut(&first).expect("record");
            record.terminal_at = Some(
                Instant::now()
                    .checked_sub(Duration::from_millis(TASK_TTL_MS + 1_000))
                    .expect("system uptime exceeds the task TTL"),
            );
        }
        assert!(
            store.create("finetune_run", 60_000).is_ok(),
            "the sweep frees the bound"
        );
        assert!(store.snapshot(&first).is_none(), "the record is gone");
    }
}
