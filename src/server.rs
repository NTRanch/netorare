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
//! Failure taxonomy (fleet-wide): params failures
//! return as protocol errors (`-32602`); domain
//! failures — refusals, missing state — return as
//! `isError` content carrying the stable code as
//! compact JSON. Success payloads are pretty JSON text.

use std::borrow::Cow;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ExtensionCapabilities,
    Implementation, InitializeResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ProtocolVersion, ReadResourceRequestParams, ReadResourceResult, ResourceContents,
    ServerCapabilities, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};

use crate::app;
use crate::tools;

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
    records and provenance chains back. The GGUF \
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

/// The server handler. Stateless in v0: the census
/// reads the filesystem per call and the plans are
/// pure, so no session state exists to guard.
#[derive(Default)]
pub struct NetorareServer;

impl NetorareServer {
    pub fn new() -> Self {
        Self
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
            .build();
        let mut extensions = ExtensionCapabilities::new();
        extensions.insert(app::UI_EXTENSION_ID.to_string(), app::extension_settings());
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
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.to_string();
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let outcome = tokio::task::spawn_blocking(move || tools::dispatch(&name, &arguments)).await;
        match outcome {
            Ok(Ok(payload)) => Ok(CallToolResult::success(vec![ContentBlock::text(
                serde_json::to_string_pretty(&payload).unwrap_or_default(),
            )])
            .into()),
            Ok(Err(failure)) if failure.is_params => {
                Err(ErrorData::invalid_params(failure.message, None))
            }
            Ok(Err(failure)) => Ok(CallToolResult::error(vec![ContentBlock::text(
                serde_json::to_string(&json!({
                    "error": {"code": failure.code, "message": failure.message}
                }))
                .unwrap_or_default(),
            )])
            .into()),
            Err(join) => Err(ErrorData::internal_error(
                format!("tool task failed: {join}"),
                None,
            )),
        }
    }
}
