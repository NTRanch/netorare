//! The rmcp server: tool surface and handler dispatch.
//!
//! Netorare is born on the fleet's standardized pattern
//! (D-113, proven in ardor and boudoir): rmcp owns the
//! envelope, the era guard (see `guard.rs`) owns the
//! stdio front door, and this type owns the tools.
//! Domain work lives in `tools.rs`.
//!
//! Modern-only posture lives in two places: the era
//! guard refuses `initialize` before the SDK sees it,
//! and [`ServerHandler::supported_protocol_versions`]
//! pins this handler to 2026-07-28, so `server/discover`
//! advertises exactly one version and the SDK validates
//! every request's `_meta` against it.
//!
//! The MCP Apps surface (SEP-1865) rides this handler: the
//! capabilities advertise `io.modelcontextprotocol/ui`, and
//! `model_census` links the model-census-board App resource
//! (see `app.rs`). Its text result is unchanged — the App is
//! an enhancement, never the only path to the census.
//!
//! The MCP Tasks surface (SEP-2663) rides it too: the
//! capabilities advertise `io.modelcontextprotocol/tasks`,
//! and a client that declares the extension may call the
//! three run tools (`finetune_run`, `lora_train`,
//! `abliteration_run`) as durable tasks — the call returns
//! a task handle, a worker thread runs the ordinary
//! dispatch, and the terminal state carries the run's real
//! result (see `tasks.rs`). The task is a handle over the
//! same job the engine runs: the run record it lands is
//! the record `job_show` reads. Unnegotiated clients keep
//! the synchronous surface, byte for byte.
//!
//! The MCP Events surface (SEP-3415, poll mode) rides
//! alongside: the capabilities advertise
//! `io.modelcontextprotocol/events`, and a client that
//! declares it may read the task lifecycle — created,
//! completed, failed, cancelled, and the auxiliary
//! cancel-requested — through `events/list` and
//! `events/poll` over a durable, cursor-resumable log
//! (see `events.rs`). Push modes are refused
//! method-not-found, and so is any `events/*` call from
//! a client that did not declare the extension.
//!
//! Failure taxonomy (fleet-wide): params failures
//! return as protocol errors (`-32602`); domain
//! failures — refusals, missing state — return as
//! `isError` content carrying the stable code as
//! compact JSON. Success payloads are pretty JSON text.

use std::borrow::Cow;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ContentBlock,
    CreateTaskResult, CustomRequest, CustomResult, ErrorCode, GetTaskParams, GetTaskResult,
    Implementation, InitializeResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ProtocolVersion, ReadResourceRequestParams, ReadResourceResult, ResourceContents,
    ServerCapabilities, TaskPayload, Tool, UpdateTaskParams,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};

use crate::app;
use crate::events::{self, EventLog};
use crate::tasks::{TASKS_MAX, TaskCall, TaskStore, TaskStoreFull};
use crate::tools;

/// JSON-RPC invalid-params, the protocol error code the
/// synchronous surface raises for a params failure — and
/// therefore the code a task's `failed` payload carries
/// when the failure is a params failure (see
/// [`dispatch_to_task_payload`]).
const INVALID_PARAMS: i32 = -32602;

const INSTRUCTIONS: &str = "Netorare — the NTRanch NSFW fleet's model-alignment server, \
    twilight's NSFW sibling. It aligns the fleet's model-modification work — abliteration, \
    fine-tuning, LoRA training and management, skills, and tool-call alignment — so one \
    surface can work on any aspect of the NSFW fleet's models. Census and plan tools are \
    live (fleet_census, model_census, alignment_plan, netorare_info), and so are the \
    tracks: finetune_run, lora_train, and abliteration_run execute real jobs \
    (a netorare-job/1 spec, inline or by spec_path) through the estate sequence — \
    ingest gate, dataset-manifest verification, GPU device wait that never preempts, \
    trainer adapter, declared gates (identity via the g-ident stage, the estate \
    media-QA gate, or any gate command), and registration with full provenance \
    behind the adapter gate stack: every output is artefact-scanned before \
    registration (gguf-radar / the estate model-gate, fail-closed), and a job \
    declaring no gates registers its outputs UNGATED, never serving-eligible. \
    job_list, job_show, artefact_registry, and artefact_verify read the run \
    records and provenance chains back. A client that declares the Tasks \
    extension (io.modelcontextprotocol/tasks) may call the three run tools as \
    durable tasks instead: the call returns a task handle, the job runs through \
    the same engine, tasks/get polls it to a terminal state carrying the run \
    record, and tasks/cancel cancels cooperatively. A client that declares the \
    Events extension (io.modelcontextprotocol/events) may also poll that \
    lifecycle — tasks.task.created, tasks.task.completed, tasks.task.failed \
    (with its reason), tasks.task.cancelled, and the auxiliary \
    tasks.task.cancel_requested — via events/list and events/poll over a \
    durable, cursor-resumable log (poll mode only; push modes are refused). The GGUF \
    intake gate binds every artefact: gguf-radar scan before first load, the 2026-11 \
    poisoned repos hard-excluded by name. Runs are primo-local only. Rose serves; \
    Netorare aligns. NSFW-side only: nothing here crosses to the SFW side.";

fn s() -> Value {
    json!({"type": "string"})
}

fn o() -> Value {
    json!({"type": "object"})
}

/// Build one schema object from (name, schema) pairs + required.
fn schema(props: &[(&str, Value)], required: &[&str]) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    map.insert("type".to_string(), json!("object"));
    let mut properties = serde_json::Map::new();
    for (name, prop) in props {
        properties.insert((*name).to_string(), prop.clone());
    }
    map.insert("properties".to_string(), Value::Object(properties));
    if !required.is_empty() {
        map.insert(
            "required".to_string(),
            Value::Array(required.iter().map(|r| json!(r)).collect()),
        );
    }
    map.insert("additionalProperties".to_string(), json!(false));
    map
}

/// The tool catalog: hand-written raw schemas (no
/// schemars), one entry per tool in `tools::dispatch`.
fn tool_definitions() -> Vec<Tool> {
    let specs: Vec<(&str, &str, serde_json::Map<String, Value>)> = vec![
        (
            "netorare_info",
            "Server identity, version, the five alignment areas, and the honest live/gated state of the v0 surface.",
            schema(&[], &[]),
        ),
        (
            "fleet_census",
            "The alignment map of record: the five domain areas (abliteration, fine_tuning, lora, skills, tool_calls), each area's estate home, Netorare's role, its v0 state, and the intake and serving laws.",
            schema(&[], &[]),
        ),
        (
            "model_census",
            "Read-only census of model artefacts under `root` (one level of subdirectories): path, kind, size, and GGUF intake state (unscanned | hard-excluded | not-a-gguf). Presence is never clearance: the census loads nothing.",
            schema(&[("root", s())], &["root"]),
        ),
        (
            "alignment_plan",
            "The gated plan for one alignment operation: area (abliteration | fine_tuning | lora | skills | tool_calls) and target. Executes nothing; names the steps, gates, and provenance a run must satisfy.",
            schema(&[("area", s()), ("target", s())], &["area", "target"]),
        ),
        (
            "dataset_manifest_create",
            "Create a netorare-dataset-manifest/1 for the dataset at `root`: every file hashed, the submitter's `provenance` block carried verbatim, a manifest hash over the file list. With `out`, the manifest is also written to that path. A fine-tune or LoRA job may only run against a manifest that verifies.",
            schema(
                &[("root", s()), ("provenance", o()), ("out", s())],
                &["root"],
            ),
        ),
        (
            "dataset_manifest_verify",
            "Verify a dataset manifest (by `manifest_path` or inline `manifest`) against the live tree: every recorded file present and unchanged, nothing added. The verdict names exactly what drifted.",
            schema(&[("manifest_path", s()), ("manifest", o())], &[]),
        ),
        (
            "abliteration_run",
            "Run an abliteration job (a netorare-job/1 spec, inline as `spec` or by `spec_path`): ingest gate, Apostate R0 direction, before/after measurement on the track probe sets, surgery on a copy (the original is re-hashed to prove it untouched), the two-directional verdict, and registration. Checkpoint directories only; a GGUF base refuses by name. Returns the full run record.",
            schema(&[("spec", o()), ("spec_path", s())], &[]),
        ),
        (
            "finetune_run",
            "Run a fine-tune job (a netorare-job/1 spec, inline as `spec` or by `spec_path`): ingest gate, dataset-manifest verification, device wait, trainer adapter (ai_toolkit | torch_script), declared gates, and registration of every output with its provenance chain. Returns the full run record.",
            schema(&[("spec", o()), ("spec_path", s())], &[]),
        ),
        (
            "lora_train",
            "Run a LoRA training job through the fine-tune track (a netorare-job/1 spec, inline as `spec` or by `spec_path`): the ai-toolkit adapter is the LoRA shape of record. Same gates and registration as finetune_run. Returns the full run record.",
            schema(&[("spec", o()), ("spec_path", s())], &[]),
        ),
        (
            "job_list",
            "List run records under the jobs root (NETORARE_JOBS_DIR), newest first: job id, track, status, and gate verdicts for every submitted job.",
            schema(&[], &[]),
        ),
        (
            "job_show",
            "Read one job's full run record by `job_id`.",
            schema(&[("job_id", s())], &["job_id"]),
        ),
        (
            "artefact_registry",
            "Read the artefact registry: every registered output with its provenance chain — base hash, dataset manifest hash (or direction artefact for abliteration), recipe, gate verdicts, the leg-1 output scan, and serving eligibility (zero-gate jobs register UNGATED with the reason named).",
            schema(&[], &[]),
        ),
        (
            "artefact_verify",
            "Re-verify a registered artefact's provenance chain link by link (Adapter gate stack leg 2): the output's bytes against its registered hash, the base artefact against its pinned base_sha256 (tree hash for checkpoint directories), and — when `manifest_path` is supplied — the dataset manifest freeze against the live tree. Returns per-link states and an overall ok; a link that was not re-checked says so. An unregistered artefact is NR-NOT-FOUND.",
            schema(&[("artefact", s()), ("manifest_path", s())], &["artefact"]),
        ),
    ];
    specs
        .into_iter()
        .map(|(name, description, input_schema)| {
            let mut tool = Tool::default();
            tool.name = name.into();
            tool.description = Some(description.into());
            tool.input_schema = Arc::new(input_schema);
            if name == "model_census" {
                tool.meta = Some(app::tool_ui_meta());
            }
            tool
        })
        .collect()
}

use std::sync::Arc;

/// The server handler. The census reads the filesystem
/// per call and the plans are pure; the session state is
/// the Tasks store (see `tasks.rs`) and the Events log
/// it appends to (see `events.rs`), each behind its own
/// mutex.
pub struct NetorareServer {
    tasks: Arc<TaskStore>,
    events: Arc<EventLog>,
}

impl Default for NetorareServer {
    fn default() -> Self {
        Self::new()
    }
}

impl NetorareServer {
    pub fn new() -> Self {
        let events = Arc::new(EventLog::open_default());
        Self {
            tasks: Arc::new(TaskStore::with_event_log(Arc::clone(&events))),
            events,
        }
    }

    /// SEP-2663 task creation for one task-capable call:
    /// preflight the call (the run tools' spec refusals,
    /// produced synchronously and shaped exactly as the
    /// synchronous dispatch shapes them — a task is only
    /// created for a call that would execute), create the
    /// record with the working deadline derived from the
    /// job spec, release it to a worker, and answer with
    /// the `CreateTaskResult` seed state.
    fn call_tool_as_task(
        &self,
        name: String,
        arguments: Value,
    ) -> Result<CallToolResponse, ErrorData> {
        let spec = match tools::preflight_run(&name, &arguments) {
            Ok(spec) => spec,
            Err(failure) if failure.is_params => {
                return Err(ErrorData::invalid_params(failure.message, None));
            }
            Err(failure) => return Ok(domain_error_result(&failure).into()),
        };
        let task = match self
            .tasks
            .create(&name, crate::tasks::working_deadline_ms(&spec))
        {
            Ok(task) => task,
            Err(TaskStoreFull) => {
                return Err(ErrorData::internal_error(
                    format!(
                        "netorare task store is full ({TASKS_MAX} records); \
                         retry after a terminal task expires"
                    ),
                    None,
                ));
            }
        };
        let task_id = task.task_id.clone();
        self.spawn_task_worker(
            task_id,
            TaskCall {
                name,
                args: arguments,
            },
        );
        Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
    }

    /// Execute one released task call on a worker thread:
    /// the ordinary tool dispatch — the same `tools::dispatch`
    /// the synchronous path runs, job engine and all — with
    /// the outcome landed in the task store as the task's
    /// terminal state. A plain thread, never a runtime
    /// worker: a GPU job runs for minutes to hours and the
    /// runtime has two workers for the whole server.
    fn spawn_task_worker(&self, task_id: String, call: TaskCall) {
        let store = Arc::clone(&self.tasks);
        std::thread::spawn(move || {
            if !store.begin_execution(&task_id) {
                return;
            }
            let payload = dispatch_to_task_payload(&call.name, &call.args);
            store.finish(&task_id, payload);
        });
    }
}

/// The success shape shared by the synchronous path and
/// the task worker: the payload as pretty JSON text.
fn success_result(payload: Value) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&payload).unwrap_or_default(),
    )])
}

/// The domain-failure shape shared by both paths: an
/// `isError` result carrying the stable code as compact
/// JSON (see the module docs' taxonomy).
fn domain_error_result(failure: &tools::Failure) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(
        serde_json::to_string(&json!({
            "error": {"code": failure.code, "message": failure.message}
        }))
        .unwrap_or_default(),
    )])
}

/// Run one task call through the ordinary dispatch and
/// shape its outcome as the task's terminal payload. An
/// executed call completes with its wire result inlined —
/// the same `CallToolResult` the synchronous call returns,
/// `isError` envelope included. The one exception is a
/// params failure: on the synchronous surface that is a
/// protocol error, not a result, so here it is the task's
/// `failed` payload carrying the same `-32602` code and
/// message (the case is a spec refusal the engine raises
/// after job allocation — see `tasks.rs`).
fn dispatch_to_task_payload(name: &str, args: &Value) -> TaskPayload {
    match tools::dispatch(name, args) {
        Ok(payload) => result_to_task_payload(success_result(payload)),
        Err(failure) if failure.is_params => TaskPayload::Failed {
            error: crate::tasks::error_object(INVALID_PARAMS, &failure.message),
        },
        Err(failure) => result_to_task_payload(domain_error_result(&failure)),
    }
}

/// Convert a finished call's result to its terminal task
/// payload: the result inlined as the `completed` payload's
/// `result` object. The `failed` payload is reserved for
/// runs that never landed an outcome (the store's working
/// deadline, and the params case above).
fn result_to_task_payload(result: CallToolResult) -> TaskPayload {
    let value = serde_json::to_value(&result).expect("a CallToolResult serializes");
    match value {
        Value::Object(object) => TaskPayload::Completed { result: object },
        // Unreachable by construction (a CallToolResult always
        // serializes to an object); -32603 is JSON-RPC internal
        // error.
        _ => TaskPayload::Failed {
            error: crate::tasks::error_object(-32603, "the tool returned a non-object result"),
        },
    }
}

impl ServerHandler for NetorareServer {
    fn get_info(&self) -> InitializeResult {
        let mut server_info = Implementation::default();
        server_info.name = "netorare".to_string();
        server_info.version = env!("CARGO_PKG_VERSION").to_string();
        let mut info = InitializeResult::default();
        info.protocol_version = ProtocolVersion::V_2026_07_28;
        let mut capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .enable_tasks()
            .build();
        // `enable_tasks` seeds the extensions map with the
        // Tasks key; the Apps and Events keys join it — the
        // map is extended, never replaced, or one
        // advertisement would silently drop another. The
        // Events settings name the one delivery mode the
        // rider serves: poll.
        let mut extensions = capabilities.extensions.take().unwrap_or_default();
        extensions.insert(app::UI_EXTENSION_ID.to_string(), app::extension_settings());
        extensions.insert(
            events::EXTENSION_ID.to_string(),
            json!({"delivery": ["poll"]})
                .as_object()
                .expect("a literal object")
                .clone(),
        );
        capabilities.extensions = Some(extensions);
        info.capabilities = capabilities;
        info.server_info = server_info;
        info.instructions = Some(INSTRUCTIONS.to_string());
        info
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28])
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult {
            tools: tool_definitions(),
            ..Default::default()
        })
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult {
            resources: vec![app::board_resource()],
            ..Default::default()
        })
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, ErrorData> {
        if request.uri != app::BOARD_URI {
            return Err(ErrorData::invalid_params(
                format!("unknown resource: {}", request.uri),
                None,
            ));
        }
        let outcome = tokio::task::spawn_blocking(app::render_board).await;
        match outcome {
            Ok(Ok(html)) => {
                Ok(
                    ReadResourceResult::new(vec![ResourceContents::TextResourceContents {
                        uri: app::BOARD_URI.to_string(),
                        mime_type: Some(app::APP_MIME_TYPE.to_string()),
                        text: html,
                        meta: Some(app::resource_ui_meta()),
                    }])
                    .into(),
                )
            }
            Ok(Err(message)) => Err(ErrorData::internal_error(message, None)),
            Err(join) => Err(ErrorData::internal_error(
                format!("render task failed: {join}"),
                None,
            )),
        }
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.to_string();
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        // SEP-2663: a client that negotiated the Tasks
        // extension and calls a task-capable tool gets a
        // task; every other call keeps the synchronous path.
        let tasks_negotiated = context
            .meta
            .client_capabilities()
            .is_some_and(|caps| caps.supports_tasks());
        if tasks_negotiated && crate::tasks::is_task_capable(&name) {
            return self.call_tool_as_task(name, arguments);
        }
        let outcome = tokio::task::spawn_blocking(move || tools::dispatch(&name, &arguments)).await;
        match outcome {
            Ok(Ok(payload)) => Ok(success_result(payload).into()),
            Ok(Err(failure)) if failure.is_params => {
                Err(ErrorData::invalid_params(failure.message, None))
            }
            Ok(Err(failure)) => Ok(domain_error_result(&failure).into()),
            Err(join) => Err(ErrorData::internal_error(
                format!("tool task failed: {join}"),
                None,
            )),
        }
    }

    /// SEP-3415 Events: the extension's methods arrive as
    /// custom requests (rmcp has no typed shape for them).
    /// Poll mode only — `events/subscribe` and
    /// `events/stream` fall to the same method-not-found
    /// as any unknown method, which is the spec's fallback
    /// for modes a server does not offer. Negotiation is
    /// enforced here: the guard forwards `events/*`
    /// frames verbatim (the tasks arm's pattern), so a
    /// client that did not declare the extension is
    /// refused method-not-found by this check, exactly as
    /// an unnegotiated `tools/call` never reaches the
    /// task path.
    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let method = request.method.clone();
        match method.as_str() {
            "events/list" | "events/poll" => {
                let declared = context
                    .meta
                    .client_capabilities()
                    .is_some_and(|caps| events::client_declares(&caps));
                if !declared {
                    return Err(ErrorData::new(ErrorCode::METHOD_NOT_FOUND, method, None));
                }
                let params = request.params.unwrap_or(Value::Null);
                let outcome = if method == "events/list" {
                    events::list(&self.events, &params)
                } else {
                    events::poll(&self.events, &params)
                };
                outcome
                    .map(CustomResult::new)
                    .map_err(|e| ErrorData::new(ErrorCode(e.code), e.message, e.data))
            }
            _ => Err(ErrorData::new(ErrorCode::METHOD_NOT_FOUND, method, None)),
        }
    }

    /// SEP-2663 `tasks/get`: the task's current state; an
    /// unknown (or TTL-swept) id refuses as invalid params.
    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        match self.tasks.snapshot(&request.task_id) {
            Some(detailed) => Ok(GetTaskResult::new(detailed)),
            None => Err(ErrorData::invalid_params(
                format!("unknown task: {}", request.task_id),
                None,
            )),
        }
    }

    /// SEP-2663 `tasks/update`: no netorare task ever awaits
    /// input (the job's gates are declared in its spec and
    /// evaluated by the engine inside the run — see
    /// [`crate::tasks`]), so this always refuses, naming the
    /// task's actual state.
    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.tasks
            .update(&request.task_id)
            .map_err(|message| ErrorData::invalid_params(message, None))
    }

    /// SEP-2663 `tasks/cancel`: cooperative cancellation
    /// (see [`crate::tasks::TaskStore::cancel`]).
    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.tasks
            .cancel(&request.task_id)
            .map_err(|message| ErrorData::invalid_params(message, None))
    }
}
